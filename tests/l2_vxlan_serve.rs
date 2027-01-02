//! Review 8289251789 C: serve-level wiring for the real L2 VXLAN underlay.
//!
//! Starts the actual server through `serve::run_on_managed` with an
//! `[l2_lifecycle]` port 1 = VXLAN and port 2 = Ethernet, plus
//! `[l2_vxlan]`, and connects it to an in-process UDP peer. This proves the
//! production wiring (config -> runtime lease -> UDP connector -> Core) and
//! that an explicit bind failure fails closed before the supervisor starts.
//! The peer is an ordinary UDP socket on loopback; no TUN/NIC/raw socket and
//! no external reachability. A separate integration test covers two real
//! runtimes, stats, and normal stop/join/release.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::l2_runtime::L2PortHandle;
use sstp_usernet::serve;
use sstp_usernet::tls::TlsStore;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;

static N: AtomicU64 = AtomicU64::new(0);

const MAC_A: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const MAC_X: [u8; 6] = [0x02, 0, 0, 0, 0, 0x06];
const MAC_Y: [u8; 6] = [0x02, 0, 0, 0, 0, 0x07];
const MAC_Z: [u8; 6] = [0x02, 0, 0, 0, 0, 0x09];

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

fn parse_vxlan(frame: &[u8], vni: u32) -> Option<&[u8]> {
    if frame.len() < 8 + 14 || frame[0] != 0x08 {
        return None;
    }
    if frame[1..4] != [0, 0, 0] || frame[7] != 0 {
        return None;
    }
    let v = u32::from_be_bytes([0, frame[4], frame[5], frame[6]]) & 0x00FF_FFFF;
    if v != vni {
        return None;
    }
    Some(&frame[8..])
}

fn append_l2_config(text: &str, bind: &str, peer: &str) -> String {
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
    out.push_str("role = \"ethernet\"\n");
    out.push_str("macs = [\"02:00:00:00:00:01\", \"02:00:00:00:00:02\"]\n");
    out.push_str("\n[l2_vxlan]\n");
    out.push_str(&format!("enabled = true\nbind = \"{bind}\"\npeer = \"{peer}\"\nvni = 100\nport = 1\nunderlay_mtu = 1500\n"));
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
async fn serve_l2_vxlan_real_peer_and_shutdown() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-l2vxserve-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // The fake peer is bound first so its address is known; the server bind
    // is reserved and released immediately before the real bind.
    let fake = UdpSocket::bind("127.0.0.1:0").await.expect("fake bind");
    let fake_addr = fake.local_addr().expect("fake addr");
    let holder = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve server");
    let server_addr = holder.local_addr().expect("server addr");
    drop(holder);

    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let cfg_text = append_l2_config(&text, &server_addr.to_string(), &fake_addr.to_string());
    std::fs::write(&cfg_path, cfg_text).expect("write config");

    let cfg = ResolvedConfig::load(&cfg_path).expect("config resolves");
    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let mut handle = serve::run_on_managed(listener, store, cfg)
        .await
        .expect("serve with l2_vxlan");

    // Fake UDP peer: decapsulate server frames and inject encapsulated
    // frames back to the server.
    let (inject_tx, mut inject_rx) = mpsc::channel::<Vec<u8>>(16);
    let (observed_tx, mut observed_rx) = mpsc::channel::<Vec<u8>>(16);
    let peer = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        loop {
            tokio::select! {
                Some(inner) = inject_rx.recv() => {
                    let outer = vxlan_outer(100, &inner);
                    if fake.send_to(&outer, server_addr).await.is_err() {
                        break;
                    }
                }
                res = fake.recv_from(&mut buf) => match res {
                    Ok((len, _)) => {
                        let frame = buf[..len].to_vec();
                        if let Some(inner) = parse_vxlan(&frame, 100) {
                            if observed_tx.send(inner.to_vec()).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                },
            }
        }
    });

    // The connector holds the VXLAN port lease before this handle is
    // returned; the Ethernet port is still available.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut eth = handle.l2_port(100, 2).expect("ethernet port2");

    let a2z = eth_frame(MAC_Z, MAC_A, b"serve-a2z");
    eth.try_send(a2z.clone()).expect("send a2z");
    let got = timeout(Duration::from_secs(3), observed_rx.recv())
        .await
        .expect("peer timeout")
        .expect("peer frame");
    assert_eq!(got, a2z, "serve must forward an Ethernet frame over UDP");

    let x2y = eth_frame(MAC_Y, MAC_X, b"serve-x2y");
    inject_tx.send(x2y.clone()).await.expect("inject");
    let got = timeout(Duration::from_secs(3), async {
        match &mut eth {
            L2PortHandle::Eth(h) => h.recv().await,
            L2PortHandle::Vxlans(h) => h.recv().await,
        }
    })
    .await
    .expect("server timeout")
    .expect("server frame");
    assert_eq!(got, x2y, "serve must deliver a UDP frame to Ethernet");

    handle.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn serve_l2_vxlan_bind_failure_fails_closed() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-l2vxlbind-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Keep the bind address occupied so the explicit UDP bind must fail.
    let held = std::net::UdpSocket::bind("127.0.0.1:0").expect("held bind");
    let bind_addr = held.local_addr().expect("held addr");
    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let cfg_text = append_l2_config(&text, &bind_addr.to_string(), "127.0.0.1:4789");
    std::fs::write(&cfg_path, cfg_text).expect("write config");

    let cfg = ResolvedConfig::load(&cfg_path).expect("config resolves");
    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let result = serve::run_on_managed(listener, store, cfg).await;
    let err = match result {
        Ok(_) => panic!("bind failure must fail closed"),
        Err(err) => err,
    };
    assert!(
        err.contains("l2_vxlan bind") || err.contains("Address already in use"),
        "unexpected error: {err}"
    );
    drop(held);
}
