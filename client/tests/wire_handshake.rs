//! C1.2 integration: a real in-process SSTP server (server library) vs. the
//! wire client in `client/src/wire.rs`.
//!
//! These are test-only negative/lifecycle tests. The server is generated in a
//! temp dir with a dedicated test CA and a single `alice/clientPass` account;
//! no external/customer/production systems are involved. The wire client's
//! test-only CB corruption hook is used only to prove fail-closed rejection.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_client::wire::{connect, CbCorruption, WireConfig, WireSession};
use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::net::TcpListener;

struct TestServer {
    handle: Option<ServerHandle>,
    dir: PathBuf,
    addr: SocketAddr,
    ca_der: Vec<u8>,
}

impl TestServer {
    async fn start() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-c1-{}-{}", std::process::id(), id));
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

    fn config(&self, password: &str, corruption: Option<CbCorruption>) -> WireConfig {
        let mut cfg = WireConfig::new(
            self.addr,
            "localhost",
            self.ca_der.clone(),
            "alice",
            password,
            Duration::from_secs(10),
        );
        cfg.cb_corruption = corruption;
        cfg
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
        // ServerHandle::drop aborts tasks best-effort; remove this test's temp dir.
        self.handle.take();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn connect_ok(
    server: &TestServer,
    password: &str,
    corruption: Option<CbCorruption>,
) -> WireSession {
    let mut last = None;
    for _ in 0..30 {
        match connect(server.config(password, corruption)).await {
            Ok(s) => return s,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    panic!("connect failed after retries: {last:?}");
}

#[tokio::test]
async fn handshake_ready_close_and_reconnect() {
    let server = TestServer::start().await;
    let mut s = connect_ok(&server, "clientPass", None).await;
    assert!(s.is_ready());
    assert_eq!(s.session().phase(), sstp_client::Phase::Ready);
    let ip = s.assigned_ip().expect("assigned IP");
    assert_eq!(&ip.octets()[..2], &[10, 100], "assigned in 10.100.0.0/24");
    assert_ne!(ip, Ipv4Addr::new(10, 100, 0, 1), "not the server IP");

    s.close().await.expect("orderly close");
    assert!(!s.is_ready());
    assert_eq!(s.session().phase(), sstp_client::Phase::Closed);

    // One session per user: after close, a new session must be accepted.
    let s2 = connect_ok(&server, "clientPass", None).await;
    assert!(s2.is_ready());
    drop(s2);
    server.shutdown().await;
}

#[tokio::test]
async fn wrong_password_rejected_then_recovers() {
    let server = TestServer::start().await;
    let err = connect(server.config("wrongPass", None)).await;
    assert!(err.is_err(), "wrong password must not reach Ready");

    let s = connect_ok(&server, "clientPass", None).await;
    assert!(s.is_ready());
    drop(s);
    server.shutdown().await;
}

#[tokio::test]
async fn wrong_server_name_fails_tls() {
    let server = TestServer::start().await;
    let cfg = WireConfig::new(
        server.addr,
        "wrong.example",
        server.ca_der.clone(),
        "alice",
        "clientPass",
        Duration::from_secs(10),
    );
    let err = connect(cfg).await;
    assert!(
        err.is_err(),
        "name mismatch must fail certificate verification"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn bad_ca_fails() {
    let server = TestServer::start().await;
    let cfg = WireConfig::new(
        server.addr,
        "localhost",
        vec![0u8; 32],
        "alice",
        "clientPass",
        Duration::from_secs(10),
    );
    let err = connect(cfg).await;
    assert!(err.is_err(), "untrusted/invalid CA must fail");
    server.shutdown().await;
}

#[tokio::test]
async fn tampered_crypto_binding_rejected_and_recovers() {
    let server = TestServer::start().await;
    for corruption in [
        CbCorruption::Mac,
        CbCorruption::Nonce,
        CbCorruption::CertHash,
    ] {
        let err = connect(server.config("clientPass", Some(corruption))).await;
        assert!(
            err.is_err(),
            "{corruption:?} Crypto Binding must be rejected"
        );
        let s = connect_ok(&server, "clientPass", None).await;
        assert!(s.is_ready(), "recovery after {corruption:?}");
        drop(s);
    }
    server.shutdown().await;
}

#[tokio::test]
async fn abrupt_drop_reclaims_and_reconnect() {
    let server = TestServer::start().await;
    let s = connect_ok(&server, "clientPass", None).await;
    assert!(s.is_ready());
    drop(s); // Drop: session gate cleared, TCP/TLS closed without Call Disconnect.
    let s2 = connect_ok(&server, "clientPass", None).await;
    assert!(s2.is_ready());
    drop(s2);
    server.shutdown().await;
}
