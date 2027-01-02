//! Review 8299732821 B / 8303019492 B: a later `serve()` startup failure must
//! not leave L2 VXLAN underlay sockets/tasks/port leases behind.
//!
//! Fixture: two real `[l2_vxlan.ports]` connectors plus one legal independent
//! L3 VXLAN underlay bind on loopback UDP ports are prepared and their tasks
//! spawned, then a deliberately invalid optional WSTP sidecar (missing key
//! files) fails the last fallible startup step. The server must return an
//! error *after* stopping both L2 connectors and aborting/reaping the L3
//! uplink task, so all three underlay ports can be rebound immediately and a
//! fresh server can reuse the same ports. The WSTP key files never exist;
//! nothing else touches the network. No TUN/NIC/raw socket, no external
//! reachability.
//!
//! Second fixture: an invalid IP plan must be rejected before the L2 runtime
//! or its UDP ports are created, even when those ports are already held by the
//! test (so a late implementation would fail with a bind error instead).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve;
use sstp_usernet::tls::TlsStore;
use tokio::net::UdpSocket;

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

/// One independent legal L3 VXLAN underlay bind (separate VNI/link from the
/// L2 lifecycle, so the three UDP ports are genuinely independent).
fn append_l3_vxlan(text: &str, bind: &str) -> String {
    let mut out = text.to_string();
    out.push_str("\n[network.vxlan]\n");
    out.push_str("enabled = true\n");
    out.push_str(&format!("bind = \"{bind}\"\n"));
    out.push_str("peer = \"127.0.0.1:4789\"\n");
    out.push_str("vni = 200\n");
    out.push_str("link_cidr = \"172.31.255.0/30\"\n");
    out.push_str("local_ip = \"172.31.255.1\"\n");
    out.push_str("local_mac = \"02:00:00:00:00:01\"\n");
    out.push_str("gateway_ip = \"172.31.255.2\"\n");
    out.push_str("gateway_mac = \"02:00:00:00:00:02\"\n");
    out.push_str("routes = [\"10.20.0.0/16\"]\n");
    out.push_str("underlay_mtu = 1500\n");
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

fn reserve_port() -> (SocketAddr, std::net::UdpSocket) {
    let holder = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve port");
    let addr = holder.local_addr().expect("holder addr");
    (addr, holder)
}

fn read_key(config_text: &str, key: &str) -> String {
    for line in config_text.lines() {
        let t = line.trim();
        let prefix = format!("{key} = ");
        if let Some(rest) = t.strip_prefix(&prefix) {
            return rest.trim().trim_matches('"').to_string();
        }
    }
    panic!("missing {key} in config");
}

async fn assert_ports_rebindable(ports: &[(&str, SocketAddr)], deadline: Duration) {
    let started = Instant::now();
    for (label, addr) in ports {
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
    let elapsed = started.elapsed();
    eprintln!("[cleanup] all {} ports rebound in {elapsed:?}", ports.len());
    assert!(
        elapsed < deadline,
        "ports not fully released within {deadline:?}: {elapsed:?}"
    );
}

#[tokio::test]
async fn serve_startup_failure_releases_l2_and_l3_underlay_ports() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sstp-l2vx-startup-cleanup-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // Reserve all three underlay ports, then release them so the server can
    // bind. p1/p2 are the L2 connectors, p3 is the independent L3 uplink.
    let (p1, h1) = reserve_port();
    let (p2, h2) = reserve_port();
    let (p3, h3) = reserve_port();
    drop(h1);
    drop(h2);
    drop(h3);

    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let mut broken = append_l2_config(&text, &p1.to_string(), &p2.to_string());
    broken = append_l3_vxlan(&broken, &p3.to_string());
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
        "fixture must prepare two L2 connectors"
    );
    assert!(cfg.vxlan.is_some(), "fixture must prepare one L3 uplink");

    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");

    let started = Instant::now();
    let err = match serve::run_on_managed(listener, store, cfg).await {
        Ok(_) => panic!("startup must fail on the broken WSTP sidecar"),
        Err(e) => e,
    };
    let elapsed = started.elapsed();
    eprintln!("[cleanup] serve returned after {elapsed:?} (err: {err})");
    assert!(
        elapsed < Duration::from_secs(2),
        "startup cleanup too slow: {elapsed:?}"
    );
    assert!(
        err.contains("wstp server key read"),
        "expected the late WSTP startup failure, got: {err}"
    );

    // The cleanup awaited both L2 connector tasks and aborted/reaped the L3
    // uplink task before returning, so all three ports must be free for
    // rebind. A leftover socket/lease would make these binds fail (the
    // connectors do not set SO_REUSEADDR). The measured elapsed time above is
    // the observation; the deadline here is the explicit bounded bound.
    let ports = [("p1", p1), ("p2", p2), ("p3", p3)];
    assert_ports_rebindable(&ports, Duration::from_secs(2)).await;

    // The ports must be reusable by a fresh server with the same underlay and
    // no broken sidecar: start, let it run briefly, shut down, and confirm the
    // ports are still free afterwards (including the L3 uplink).
    let good_path = dir.join("config").join("good.toml");
    let good_text = append_l2_config(&text, &p1.to_string(), &p2.to_string());
    let good_text = append_l3_vxlan(&good_text, &p3.to_string());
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
    assert_ports_rebindable(&ports, Duration::from_secs(2)).await;
}

#[tokio::test]
async fn invalid_ip_plan_rejected_before_l2_socket_creation() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-ipam-before-l2-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");

    let (p1, _h1) = reserve_port();
    let (p2, _h2) = reserve_port();

    let info = generated_config(&dir);
    let cfg_path = info.config_path.clone();
    let text = std::fs::read_to_string(&cfg_path).expect("read config");
    let server_ip = read_key(&text, "server_ip");

    // Hold the L2 ports so any late L2 creation would fail with a bind error
    // instead of the IP-plan error; the holders stay alive across serve().
    // The public config path rejects a fixed IP equal to server_ip in
    // UsersFile::validate (before any L2 work), and IpAllocator::new would
    // reject the same plan with "IPAM validation"; the IpAllocator-specific
    // plan rejection is covered by the session unit test. The invariant here
    // is ordering: no L2 runtime/connector/UDP socket is created before all
    // IP-plan validation completes.
    let broken = append_l2_config(&text, &p1.to_string(), &p2.to_string());
    let users = std::fs::read_to_string(&info.users_path).expect("read users");
    let users = users.replace(
        "enabled = true",
        &format!("enabled = true\nip = \"{server_ip}\""),
    );
    std::fs::write(&info.users_path, users).expect("write users");
    std::fs::write(&cfg_path, broken).expect("write config");

    let cfg = ResolvedConfig::load(&cfg_path).expect("config resolves");
    assert_eq!(
        cfg.l2_vxlan.as_ref().expect("two l2_vxlan entries").len(),
        2,
        "fixture must prepare two L2 connectors"
    );

    let store =
        Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).expect("tls"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");

    let started = Instant::now();
    let err = match serve::run_on_managed(listener, store, cfg).await {
        Ok(_) => panic!("startup must fail on the invalid IP plan"),
        Err(e) => e,
    };
    let elapsed = started.elapsed();
    eprintln!("[cleanup] ipam startup returned after {elapsed:?} (err: {err})");
    assert!(
        err.contains("fixed ip equals server_ip") || err.contains("IPAM validation"),
        "expected early IP-plan rejection, got: {err}"
    );
    assert!(
        !err.contains("AddrInUse") && !err.contains("l2_vxlan bind"),
        "L2 ports were touched before IP-plan validation: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "IPAM path too slow: {elapsed:?}"
    );

    // The L2 ports were never opened by the server: after dropping the test
    // holders they must bind immediately.
    drop(_h1);
    drop(_h2);
    let ports = [("p1", p1), ("p2", p2)];
    assert_ports_rebindable(&ports, Duration::from_secs(2)).await;
}
