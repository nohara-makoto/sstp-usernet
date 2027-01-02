//! Standalone static test harness for the real release CLI (not a product
//! binary, not shipped in the container image unless a review build copies it).
//!
//! Usage: `l2vxlan-harness <server-binary> <config.toml>`
//!
//! Starts `<server-binary> serve --config <derived-config>`, runs two ordinary
//! UDP peers on loopback against the two `[l2_vxlan.ports]` bind addresses in
//! the config (port 1 peer B, port 2 peer A), rewrites the peer addresses in a
//! temporary derived config to the harness peers (and makes relative cert/user
//! paths absolute), checks byte-exact learned unicast both ways and a flood,
//! terminates the server, and checks that both underlay UDP ports are released
//! for rebind. Exits 0 only if every check passes. No TUN/NIC/raw socket, no
//! host port publish, no external reach.

use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const MAC_A: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const MAC_B: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];
const BROADCAST: [u8; 6] = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
const VNI: u32 = 100;

fn eth_frame(dst: [u8; 6], src: [u8; 6], payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(&dst);
    frame.extend_from_slice(&src);
    frame.extend_from_slice(&0x0800u16.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn vxlan_outer(vni: u32, inner: &[u8]) -> Vec<u8> {
    let mut f = vec![0x08, 0, 0, 0];
    f.push((vni >> 16) as u8);
    f.push((vni >> 8) as u8);
    f.push(vni as u8);
    f.push(0);
    f.extend_from_slice(inner);
    f
}

fn field_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (k, v) = line.split_once('=')?;
    if k.trim() != key {
        return None;
    }
    Some(v.trim().trim_matches('"'))
}

/// Extract the two `[l2_vxlan.ports]` (bind, peer) pairs in order.
fn parse_ports(
    config: &str,
) -> Result<((SocketAddr, SocketAddr), (SocketAddr, SocketAddr)), String> {
    struct Cur {
        bind: Option<SocketAddr>,
        peer: Option<SocketAddr>,
    }
    let mut ports: Vec<(SocketAddr, SocketAddr)> = Vec::new();
    let mut cur = Cur {
        bind: None,
        peer: None,
    };
    let mut in_port = false;
    for line in config.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if t.starts_with("[[l2_vxlan.ports]]") {
                if cur.bind.is_some() || cur.peer.is_some() {
                    match (cur.bind.take(), cur.peer.take()) {
                        (Some(b), Some(p)) => ports.push((b, p)),
                        _ => return Err("incomplete l2_vxlan port (missing bind/peer)".into()),
                    }
                }
                cur = Cur {
                    bind: None,
                    peer: None,
                };
                in_port = true;
                continue;
            }
            in_port = false;
            cur = Cur {
                bind: None,
                peer: None,
            };
            continue;
        }
        if !in_port {
            continue;
        }
        if let Some(v) = field_value(t, "bind") {
            cur.bind = Some(
                v.parse::<SocketAddr>()
                    .map_err(|_| format!("invalid l2_vxlan bind '{v}'"))?,
            );
        } else if let Some(v) = field_value(t, "peer") {
            cur.peer = Some(
                v.parse::<SocketAddr>()
                    .map_err(|_| format!("invalid l2_vxlan peer '{v}'"))?,
            );
        }
    }
    if cur.bind.is_some() || cur.peer.is_some() {
        match (cur.bind, cur.peer) {
            (Some(b), Some(p)) => ports.push((b, p)),
            _ => return Err("incomplete l2_vxlan port at EOF".into()),
        }
    }
    if ports.len() != 2 {
        return Err(format!(
            "expected exactly 2 l2_vxlan.ports entries, found {}",
            ports.len()
        ));
    }
    Ok((ports[0], ports[1]))
}

/// Make relative cert/user paths absolute so the derived config in /tmp works.
fn absolutize_paths(config: &str, base: &Path) -> String {
    let mut out = config.to_string();
    for key in ["cert_file", "key_file", "users_file"] {
        let marker = format!("{key} = \"");
        let Some(pos) = out.find(&marker) else {
            continue;
        };
        let start = pos + marker.len();
        let Some(rel_end) = out[start..].find('"') else {
            continue;
        };
        let end = start + rel_end;
        let value = &out[start..end];
        if !value.starts_with('/') {
            let abs = base.join(value);
            out.replace_range(start..end, &abs.to_string_lossy());
        }
    }
    out
}

fn recv_inner(sock: &UdpSocket, server: SocketAddr, timeout: Duration) -> Option<Vec<u8>> {
    sock.set_read_timeout(Some(timeout)).ok()?;
    let mut buf = [0u8; 2048];
    loop {
        match sock.recv_from(&mut buf) {
            Ok((len, addr)) if addr == server => {
                let f = &buf[..len];
                if f.len() >= 22 && f[0] == 0x08 && f[1..4] == [0, 0, 0] && f[7] == 0 {
                    let v = u32::from_be_bytes([0, f[4], f[5], f[6]]) & 0x00FF_FFFF;
                    if v == VNI {
                        return Some(f[8..].to_vec());
                    }
                }
            }
            Ok(_) => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                return None
            }
            Err(e) => {
                eprintln!("peer recv error: {e}");
                return None;
            }
        }
    }
}

fn step(
    name: &str,
    send: &UdpSocket,
    dst: SocketAddr,
    frame: &[u8],
    recv: &UdpSocket,
    src: SocketAddr,
    expected: &[u8],
) -> bool {
    if send.send_to(&vxlan_outer(VNI, frame), dst).is_err() {
        println!("RESULT {name}=SEND_ERROR");
        return false;
    }
    match recv_inner(recv, src, Duration::from_secs(5)) {
        Some(got) if got == expected => {
            println!("RESULT {name}=byte_exact");
            true
        }
        Some(_) => {
            println!("RESULT {name}=MISMATCH");
            false
        }
        None => {
            println!("RESULT {name}=TIMEOUT");
            false
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: {} <server-binary> <config.toml>", args[0]);
        std::process::exit(2);
    }
    let server_bin = &args[1];
    let config_path = PathBuf::from(&args[2]);
    let config = std::fs::read_to_string(&config_path).expect("read config");
    let (port1, port2) = match parse_ports(&config) {
        Ok(v) => v,
        Err(e) => {
            println!("RESULT config_parse=FAIL ({e})");
            std::process::exit(2);
        }
    };
    let (s1, peer1_old) = port1;
    let (s2, peer2_old) = port2;
    println!("HARNESS ports s1={s1} s2={s2} (old peers {peer1_old}/{peer2_old})");

    let a = UdpSocket::bind("127.0.0.1:0").expect("peer a bind");
    let b = UdpSocket::bind("127.0.0.1:0").expect("peer b bind");
    let a_addr = a.local_addr().expect("peer a addr");
    let b_addr = b.local_addr().expect("peer b addr");

    // Derive a config whose l2_vxlan peers are the harness peers, in /tmp with
    // absolute cert/user paths, so the original config stays untouched.
    let mut derived = config
        .replace(
            &format!("peer = \"{peer1_old}\""),
            &format!("peer = \"{b_addr}\""),
        )
        .replace(
            &format!("peer = \"{peer2_old}\""),
            &format!("peer = \"{a_addr}\""),
        );
    let base = config_path.parent().unwrap_or_else(|| Path::new("."));
    derived = absolutize_paths(&derived, base);
    let derived_path =
        std::env::temp_dir().join(format!("l2vxlan-harness-{}.toml", std::process::id()));
    std::fs::write(&derived_path, derived).expect("write derived config");

    let mut child: Child = Command::new(server_bin)
        .arg("serve")
        .arg("--config")
        .arg(&derived_path)
        .spawn()
        .expect("spawn server");

    let mut ok = true;

    // Ready + learn: B broadcasts to s1 (port 1 peer B); A must receive it
    // egressing s2 (port 2 peer A).
    let ready = eth_frame(BROADCAST, MAC_B, b"ready-from-b");
    let mut ready_ok = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let _ = b.send_to(&vxlan_outer(VNI, &ready), s1);
        if let Some(got) = recv_inner(&a, s2, Duration::from_secs(1)) {
            if got == ready {
                ready_ok = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    println!("RESULT ready={}", if ready_ok { "ok" } else { "FAIL" });
    ok &= ready_ok;
    if !ready_ok {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&derived_path);
        std::process::exit(1);
    }

    let a_to_b = eth_frame(MAC_B, MAC_A, b"a-to-b-unicast");
    ok &= step("a2b_unicast", &a, s2, &a_to_b, &b, s1, &a_to_b);

    let b_to_a = eth_frame(MAC_A, MAC_B, b"b-to-a-unicast");
    ok &= step("b2a_unicast", &b, s1, &b_to_a, &a, s2, &b_to_a);

    let a_flood = eth_frame(BROADCAST, MAC_A, b"a-flood");
    ok &= step("a_flood", &a, s2, &a_flood, &b, s1, &a_flood);

    // Terminate the server (OS closes the sockets) and check rebind.
    let _ = child.kill();
    let _ = child.wait();
    let r1 = UdpSocket::bind(s1);
    let r2 = UdpSocket::bind(s2);
    let rebind = r1.is_ok() && r2.is_ok();
    println!(
        "RESULT rebind_port1={}",
        if r1.is_ok() { "ok" } else { "FAIL" }
    );
    println!(
        "RESULT rebind_port2={}",
        if r2.is_ok() { "ok" } else { "FAIL" }
    );
    ok &= rebind;
    drop(r1);
    drop(r2);
    let _ = std::fs::remove_file(&derived_path);

    println!("RESULT overall={}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}
