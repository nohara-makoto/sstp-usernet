//! Review 8298218292 C: serve-level wiring for multiple explicit
//! `[l2_vxlan.ports]` entries.
//!
//! One L2 lifecycle with two VXLAN-role ports (one connector each) is started
//! with two ordinary UDP peers on loopback. The test proves real bidirectional
//! byte-exact Ethernet forwarding (learned unicast both ways and a flood), then
//! shuts the server down and checks that both underlay UDP ports are released
//! for rebind. No TUN/NIC/raw socket, no host port publish, no external
//! reachability; the peers are loopback test doubles.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve;
use sstp_usernet::tls::TlsStore;
use tokio::net::UdpSocket;
use tokio::time::timeout;

static N: AtomicU64 = AtomicU64::new(0);

const MAC_A: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const MAC_B: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];
const BROADCAST: [u8; 6] = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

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

/// Return the inner Ethernet frame of the first valid VXLAN/IPv4 outer frame
/// received from `server` (the server's specific underlay port), or None on
/// timeout. Frames from any other source (including a local echo) are ignored.
async fn recv_inner_from(
    sock: &UdpSocket,
    server: SocketAddr,
    vni: u32,
    limit: Duration,
) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 2048];
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match timeout(remaining, sock.recv_from(&mut buf)).await {
            Ok(Ok((len, addr))) if addr == server => {
                let frame = &buf[..len];
                if frame.len() < 8 + 14 || frame[0] != 0x08 {
                    continue;
                }
                if frame[1..4] != [0, 0, 0] || frame[7] != 0 {
                    continue;
                }
                let v = u32::from_be_bytes([0, frame[4], frame[5], frame[6]]) & 0x00FF_FFFF;
                if v != vni {
                    continue;
                }
                return Some(frame[8..].to_vec());
            }
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => panic!("peer recv error: {e}"),
            Err(_) => return None,
        }
    }
}

fn append_multi_l2(text: &str, s1: &str, peer1: &str, s2: &str, peer2: &str) -> String {
    let mut out = text.to_string();
    out.push_str("\n[l2_lifecycle]\n");
    out.push_str("[[l2_lifecycle.links]]\n");
    out.push_str("vni = 100\n");
    out.push_str("segment = 100\n");
    out.push_str("[[l2_lifecycle.links.ports]]\n");
    out.push_str("port = 1\n");
    out.push_str("role = \"vxlans\"\n");
    out.push_str("attach = true\n");
    out.push_str("[[l2_lifecycle.links.ports]]\n");
    out.push_str("port = 2\n");
    out.push_str("role = \"vxlans\"\n");
    out.push_str("attach = true\n");
    out.push_str("\n[l2_vxlan]\n");
    out.push_str("enabled = true\n");
    out.push_str("underlay_mtu = 1500\n");
    out.push_str("[[l2_vxlan.ports]]\n");
    out.push_str(&format!(
        "bind = \"{s1}\"\npeer = \"{peer1}\"\nvni = 100\nport = 1\n"
    ));
    out.push_str("[[l2_vxlan.ports]]\n");
    out.push_str(&format!(
        "bind = \"{s2}\"\npeer = \"{peer2}\"\nvni = 100\nport = 2\n"
    ));
    out
}

fn generated_config(dir: &std::path::Path) -> sstp_usernet::init::GeneratedInfo {
    generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: Vec::new(),
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .expect("init config")
}

#[tokio::test]
async fn l2_vxlan_multi_port_real_peers_both_directions_and_release() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-l2vxmulti-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");

    // Two peers on loopback; each server port is paired with the other peer.
    let peer_a = UdpSocket::bind("127.0.0.1:0").await.expect("peer a bind");
    let peer_b = UdpSocket::bind("127.0.0.1:0").await.expect("peer b bind");
    let a_addr = peer_a.local_addr().expect("peer a addr");
    let b_addr = peer_b.local_addr().expect("peer b addr");

    // Reserve both underlay ports before writing the config.
    let holder1 = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve port 1");
    let holder2 = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve port 2");
    let s1: SocketAddr = holder1.local_addr().expect("server port 1");
    let s2: SocketAddr = holder2.local_addr().expect("server port 2");
    drop(holder1);
    drop(holder2);

    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let cfg_text = append_multi_l2(
        &text,
        &s1.to_string(),
        &b_addr.to_string(),
        &s2.to_string(),
        &a_addr.to_string(),
    );
    std::fs::write(&cfg_path, cfg_text).expect("write config");

    let cfg = ResolvedConfig::load(&cfg_path).expect("config resolves");
    let ports = cfg.l2_vxlan.as_ref().expect("two l2 vxlan entries");
    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0].bind, s1);
    assert_eq!(ports[0].peer, b_addr);
    assert_eq!(ports[1].bind, s2);
    assert_eq!(ports[1].peer, a_addr);

    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let handle = serve::run_on_managed(listener, store, cfg)
        .await
        .expect("serve with two l2_vxlan ports");

    // Ready + learn: B broadcasts on its server port 2; A receives the same
    // inner bytes egressing port 1. This also learns B on A's port 1.
    let b_ready = eth_frame(BROADCAST, MAC_B, b"ready-from-b");
    peer_b
        .send_to(&vxlan_outer(100, &b_ready), s1)
        .await
        .expect("b ready send");
    let a_ready = recv_inner_from(&peer_a, s2, 100, Duration::from_secs(5))
        .await
        .expect("a receives b broadcast");
    assert_eq!(a_ready, b_ready, "byte-exact broadcast b->a");

    // A unicasts to B using the MAC learned above; B must receive it egressing
    // its port 2 and learn A.
    let a_to_b = eth_frame(MAC_B, MAC_A, b"a-to-b-unicast");
    peer_a
        .send_to(&vxlan_outer(100, &a_to_b), s2)
        .await
        .expect("a unicast send");
    let b_rx = recv_inner_from(&peer_b, s1, 100, Duration::from_secs(5))
        .await
        .expect("b receives a unicast");
    assert_eq!(b_rx, a_to_b, "byte-exact unicast a->b");

    // B unicasts back to A using the MAC learned on B's port 2.
    let b_to_a = eth_frame(MAC_A, MAC_B, b"b-to-a-unicast");
    peer_b
        .send_to(&vxlan_outer(100, &b_to_a), s1)
        .await
        .expect("b unicast send");
    let a_rx = recv_inner_from(&peer_a, s2, 100, Duration::from_secs(5))
        .await
        .expect("a receives b unicast");
    assert_eq!(a_rx, b_to_a, "byte-exact unicast b->a");

    // Flood from A reaches B on its port 2 (and is not misrouted to a foreign
    // port/VNI; only port 2 is accepted here).
    let a_flood = eth_frame(BROADCAST, MAC_A, b"a-flood");
    peer_a
        .send_to(&vxlan_outer(100, &a_flood), s2)
        .await
        .expect("a flood send");
    let b_flood = recv_inner_from(&peer_b, s1, 100, Duration::from_secs(5))
        .await
        .expect("b receives flood");
    assert_eq!(b_flood, a_flood, "byte-exact flood a->b");

    handle.shutdown().await;

    // Both explicit underlay UDP ports must be released for rebind.
    let rel1 = std::net::UdpSocket::bind(s1);
    let rel2 = std::net::UdpSocket::bind(s2);
    assert!(rel1.is_ok(), "server port {s1} not released after shutdown");
    assert!(rel2.is_ok(), "server port {s2} not released after shutdown");
    drop(rel1);
    drop(rel2);
}
