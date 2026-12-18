//! C1.3 integration: the client's active smoltcp TCP stack over a real
//! SSTP/PPP session, relayed by the server's user-mode NAT to a TCP echo
//! server reached through the server's virtual gateway (loopback target).
//!
//! The client and server are separate components in the same test process but
//! use independent sockets/tasks; the relay path is exercised end to end
//! (SSTP -> PPP -> server router/NAT -> echo server -> back). These are
//! deterministic local tests with dummy credentials and a dedicated test CA;
//! no external/customer/production system is involved.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_client::wire::{connect, WireConfig, WireSession};
use sstp_client::Flow;
use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct EchoServer {
    addr: SocketAddr,
}

impl EchoServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind echo listener");
        let addr = listener.local_addr().expect("echo addr");
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (mut r, mut w) = stream.into_split();
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        match r.read(&mut buf).await {
                            Ok(0) => break,
                            Ok(n) => {
                                if w.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
        });
        Self { addr }
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }
}

struct TestServer {
    handle: Option<ServerHandle>,
    dir: PathBuf,
    addr: SocketAddr,
    ca_der: Vec<u8>,
}

impl TestServer {
    async fn start(gateway_port: u16) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-c13-{}-{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let config_dir = dir.join("config");
        let info = generate(&InitOptions {
            output_dir: config_dir,
            listen: "127.0.0.1:0".into(),
            server_name: "localhost".into(),
            cert_mode: CertMode::Test,
            client_to_client: true,
            external_access: true,
            allow_cidrs: vec![],
            icmp_echo: "auto".into(),
            username: "alice".into(),
            password: "clientPass".into(),
        })
        .expect("generate test config");
        // Allow the virtual gateway to relay to the local echo server on the
        // test-only gateway port. This is the server's documented gateway path.
        let cfg_path = info.config_path.clone();
        let mut text = std::fs::read_to_string(&cfg_path).expect("read generated config");
        text = text.replace(
            "[network.gateway]\ntcp_ports = []\nudp_ports = []",
            &format!(
                "[network.gateway]\ntcp_ports = [{}]\nudp_ports = []",
                gateway_port
            ),
        );
        std::fs::write(&cfg_path, text).expect("write gateway config");
        let cfg = ResolvedConfig::load(&info.config_path).expect("load config");
        let store = Arc::new(
            TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost"))
                .expect("load TLS store"),
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");
        let handle = serve::run_on_managed(listener, store, cfg)
            .await
            .expect("start server");
        let ca_der =
            std::fs::read(info.test_ca_path.as_ref().expect("test CA")).expect("read test CA");
        Self {
            handle: Some(handle),
            dir,
            addr,
            ca_der,
        }
    }

    fn config(&self) -> WireConfig {
        WireConfig::new(
            self.addr,
            "localhost",
            self.ca_der.clone(),
            "alice",
            "clientPass",
            Duration::from_secs(10),
        )
    }

    async fn shutdown(mut self) {
        if let Some(h) = self.handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(9), h.shutdown()).await;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn connect_with(make: impl Fn() -> WireConfig) -> WireSession {
    let mut last = None;
    for _ in 0..30 {
        match connect(make()).await {
            Ok(s) => return s,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    panic!("connect failed after retries: {last:?}");
}

async fn connect_ok(server: &TestServer) -> WireSession {
    connect_with(|| server.config()).await
}

async fn connect_ok_max(server: &TestServer, max_flows: usize) -> WireSession {
    connect_with(move || {
        let mut cfg = server.config();
        cfg.max_flows = max_flows;
        cfg
    })
    .await
}

async fn echo_roundtrip(flow: &mut Flow, payload: &[u8]) -> Vec<u8> {
    flow.write_all(payload).await.expect("flow write");
    flow.flush().await.expect("flow flush");
    let mut out = vec![0u8; payload.len()];
    let mut read = 0;
    while read < payload.len() {
        let n = flow.read(&mut out[read..]).await.expect("flow read");
        assert!(n > 0, "unexpected EOF before echo complete");
        read += n;
    }
    out
}

#[tokio::test]
async fn tcp_echo_basic_and_bidirectional() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok(&server).await;
    assert!(s.is_ready());
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());
    let mut flow = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open flow");

    // Client -> server -> echo -> back.
    let request = b"hello C1.3 tcp";
    let echoed = echo_roundtrip(&mut flow, request).await;
    assert_eq!(echoed, request);

    // A second concurrent connection on the same session (no re-auth).
    drop(flow);
    let mut flow2 = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open flow2");
    let request2 = b"second-flow";
    let echoed2 = echo_roundtrip(&mut flow2, request2).await;
    assert_eq!(echoed2, request2);
    drop(flow2);

    s.close().await.expect("close");
    server.shutdown().await;
}
#[tokio::test]
async fn tcp_half_close_then_eof() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok(&server).await;
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());
    let mut flow = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open flow");

    let payload = b"half-close-payload";
    flow.write_all(payload)
        .await
        .expect("write before shutdown");
    flow.flush().await.expect("flush");
    // Application half-close: send FIN while still reading the echo.
    flow.shutdown().await.expect("shutdown write");
    let mut got = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        match flow.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => panic!("read after half-close: {e}"),
        }
    }
    assert_eq!(got, payload);
    s.close().await.expect("close");
    server.shutdown().await;
}

#[tokio::test]
async fn tcp_large_single_and_parallel() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok(&server).await;
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());

    // Single 1 MiB flow: exercises buffers and backpressure in both
    // directions through the client stack, server NAT, and echo server.
    let big = vec![0x5au8; 1024 * 1024];
    let mut flow = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open big flow");
    let echoed = echo_roundtrip(&mut flow, &big).await;
    assert_eq!(echoed, big);
    drop(flow);

    // Eight concurrent 256 KiB flows on one session (no re-auth).
    let payloads: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 256 * 1024]).collect();
    let mut flows = Vec::new();
    for _ in 0..8 {
        flows.push(
            s.connect_flow(target, Duration::from_secs(5))
                .await
                .expect("open parallel flow"),
        );
    }
    let mut handles = Vec::new();
    for (i, flow) in flows.into_iter().enumerate() {
        let payload = payloads[i].clone();
        handles.push(tokio::spawn(async move {
            let mut f = flow;
            let out = echo_roundtrip(&mut f, &payload).await;
            (i, out)
        }));
    }
    for h in handles {
        let (i, out) = h.await.expect("task");
        assert_eq!(out, payloads[i], "parallel flow {i} mismatch");
    }

    s.close().await.expect("close");
    server.shutdown().await;
}

#[tokio::test]
async fn tcp_close_aborts_flows_and_reconnect() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok(&server).await;
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());

    let mut flow = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open flow");
    flow.write_all(b"before-close")
        .await
        .expect("write before close");
    tokio::time::sleep(Duration::from_millis(200)).await;

    s.close().await.expect("close");

    // The active flow must end when the session/stack is torn down; it must
    // not remain open or deliver stale data into a later session.
    let mut buf = [0u8; 64];
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match flow.read(&mut buf).await {
                Ok(0) => return true,
                Ok(_) => continue,
                Err(_) => return true,
            }
        }
    })
    .await
    .is_ok();
    assert!(ended, "old flow did not end after session close");

    // Reconnect: one session per user, new flow, no stale data.
    let s2 = connect_ok(&server).await;
    let mut flow2 = s2
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("open flow after reconnect");
    let payload = b"after-reconnect";
    assert_eq!(echo_roundtrip(&mut flow2, payload).await, payload);
    s2.close().await.expect("close2");
    server.shutdown().await;
}

#[tokio::test]
async fn tcp_flow_limit_enforced() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok_max(&server, 2).await;
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());

    let mut f1 = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("flow1");
    let mut f2 = s
        .connect_flow(target, Duration::from_secs(5))
        .await
        .expect("flow2");
    let err = match s.connect_flow(target, Duration::from_secs(5)).await {
        Ok(_) => panic!("third flow unexpectedly succeeded"),
        Err(e) => e,
    };
    assert!(err.contains("too many flows"), "unexpected error: {err}");
    assert_eq!(echo_roundtrip(&mut f1, b"one").await, b"one");
    assert_eq!(echo_roundtrip(&mut f2, b"two").await, b"two");

    s.close().await.expect("close");
    server.shutdown().await;
}

// Heavy in-process stress diagnostic (ignored by default). The default 16x1 MiB
// passes reliably. The known remaining constraint is 8x10 MiB / 16x10 MiB,
// which stall at the 120 s per-flow bound in the combined client +
// root-server-library path; reproduce with STRESS_N=8 STRESS_SIZE=10485760 or
// STRESS_N=16 STRESS_SIZE=10485760 (documented in
// docs/U_CLIENT_R1_R9_REPORT.md). This test is ignored so the default suite
// stays green; it is not evidence that the heavy config passes.
#[tokio::test]
#[ignore]
async fn tcp_par16_large_stress() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.port()).await;
    let s = connect_ok(&server).await;
    let target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.port());
    let n: usize = std::env::var("STRESS_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16);
    let size: usize = std::env::var("STRESS_SIZE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1024 * 1024);

    let mut flows = Vec::new();
    for _ in 0..n {
        flows.push(
            s.connect_flow(target, Duration::from_secs(10))
                .await
                .expect("open stress flow"),
        );
    }
    let mut handles = Vec::new();
    for (i, mut flow) in flows.into_iter().enumerate() {
        let payload = vec![i as u8; size];
        handles.push(tokio::spawn(async move {
            let out = tokio::time::timeout(
                Duration::from_secs(120),
                echo_roundtrip(&mut flow, &payload),
            )
            .await
            .unwrap_or_else(|_| panic!("stress roundtrip timeout flow {i}"));
            assert_eq!(out, vec![i as u8; size], "stress flow {i} mismatch");
            eprintln!("STRESS ok flow {i} size={size}");
        }));
    }
    for h in handles {
        h.await.expect("task");
    }
    s.close().await.expect("close");
    server.shutdown().await;
}
