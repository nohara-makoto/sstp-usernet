//! Review 8299732821 B: a later `serve()` startup failure must not leave
//! L2 VXLAN underlay sockets/tasks/port leases behind.
//!
//! Fixture: two real `[l2_vxlan.ports]` connectors on loopback UDP ports are
//! prepared and their tasks spawned, then a deliberately invalid optional
//! WSTP sidecar (missing key files) fails the last fallible startup step.
//! The server must return an error *after* stopping both connectors, so both
//! underlay ports can be rebound immediately and a fresh server can reuse the
//! same ports. The WSTP key files never exist; nothing else touches the
//! network. No TUN/NIC/raw socket, no external reachability.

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

fn append_l2_config(text: &str, p1: &str, p2: &str) -> String {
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
        "bind = \"{p1}\"\npeer = \"127.0.0.1:26001\"\nvni = 100\nport = 1\n"
    ));
    out.push_str("[[l2_vxlan.ports]]\n");
    out.push_str(&format!(
        "bind = \"{p2}\"\npeer = \"127.0.0.1:26002\"\nvni = 100\nport = 2\n"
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
async fn serve_startup_failure_releases_l2_underlay_ports() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sstp-l2vx-startup-cleanup-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // Reserve both underlay ports, then release them so the server can bind.
    let holder1 = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve p1");
    let p1: SocketAddr = holder1.local_addr().expect("p1 addr");
    drop(holder1);
    let holder2 = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve p2");
    let p2: SocketAddr = holder2.local_addr().expect("p2 addr");
    drop(holder2);

    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let mut broken = append_l2_config(&text, &p1.to_string(), &p2.to_string());
    broken.push_str("\n[wstp]\nenabled = true\n");
    broken.push_str(&format!(
        "key_prefix = \"{}\"\n",
        dir.join("missing-key").display()
    ));
    std::fs::write(&cfg_path, broken).expect("write config");

    let cfg = ResolvedConfig::load(&cfg_path).expect("config resolves");
    assert_eq!(
        cfg.l2_vxlan.as_ref().expect("two l2_vxlan entries").len(),
        2,
        "fixture must prepare two connectors"
    );

    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");

    let started = std::time::Instant::now();
    let err = match serve::run_on_managed(listener, store, cfg).await {
        Ok(_) => panic!("startup must fail on the broken WSTP sidecar"),
        Err(e) => e,
    };
    eprintln!(
        "[cleanup] serve returned after {:?} (err: {err})",
        started.elapsed()
    );
    assert!(
        err.contains("wstp server key read"),
        "expected the late WSTP startup failure, got: {err}"
    );

    // The cleanup awaited both connector tasks before returning, so both
    // underlay ports must be free for rebind. A leftover socket/lease would
    // make these binds fail (the connectors do not set SO_REUSEADDR).
    for (label, addr) in [("p1", p1), ("p2", p2)] {
        let mut released = None;
        for _ in 0..50 {
            match UdpSocket::bind(addr).await {
                Ok(s) => {
                    released = Some(s);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => panic!("{label} bind error: {e}"),
            }
        }
        let _released = released.unwrap_or_else(|| panic!("{label} not released within 5s"));
        drop(_released);
    }

    // The ports must be reusable by a fresh server with the same underlay and
    // no broken sidecar: start, let it run briefly, shut down, and confirm the
    // ports are still free afterwards.
    let good_path = dir.join("config").join("good.toml");
    let good_text = append_l2_config(&text, &p1.to_string(), &p2.to_string());
    std::fs::write(&good_path, good_text).expect("write good config");
    let good_cfg = ResolvedConfig::load(&good_path).expect("good config resolves");
    let good_store = Arc::new(
        TlsStore::load(&good_cfg.cert_file, &good_cfg.key_file, Some("localhost")).expect("tls"),
    );
    let good_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("good listener");
    let handle = serve::run_on_managed(good_listener, good_store, good_cfg)
        .await
        .expect("fresh server starts on the released ports");
    tokio::time::sleep(Duration::from_millis(200)).await;
    handle.shutdown().await;
    for (label, addr) in [("p1", p1), ("p2", p2)] {
        let rebound = timeout(Duration::from_secs(2), async {
            let s = UdpSocket::bind(addr).await;
            assert!(
                s.is_ok(),
                "{label} not released after clean shutdown: {s:?}"
            );
        })
        .await;
        assert!(rebound.is_ok(), "{label} cleanup timed out");
    }
}
