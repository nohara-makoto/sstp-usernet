//! C1.4 integration: loopback SOCKS5 CONNECT + HTTP CONNECT fronts sharing one
//! authenticated SSTP/DataPath, explicit CIDR authorization, error replies,
//! UDP ASSOCIATE refusal, and teardown on session close.
//!
//! The server is the real in-process SSTP server with its virtual-gateway TCP
//! relay to a local echo server. The fronts are the C1.4 production code paths
//! (not a mock), and the client flows use the C1.3 active stack.

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_client::policy::AllowList;
use sstp_client::proxy::{serve_http_connect, serve_socks5, FrontDeps};
use sstp_client::wire::{connect, WireConfig, WireSession};
use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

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
        let dir = std::env::temp_dir().join(format!("sstp-c14-{}-{}", std::process::id(), id));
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

async fn connect_ok(server: &TestServer) -> WireSession {
    let mut last = None;
    for _ in 0..30 {
        match connect(server.config()).await {
            Ok(s) => return s,
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    panic!("connect failed after retries: {last:?}");
}

async fn socks5_greet(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.write_all(&[5, 1, 0]).await?;
    let mut resp = [0u8; 2];
    stream.read_exact(&mut resp).await?;
    assert_eq!(resp, [5, 0], "SOCKS5 no-auth method not selected");
    Ok(())
}

async fn socks5_request(
    stream: &mut TcpStream,
    cmd: u8,
    target: SocketAddr,
) -> std::io::Result<u8> {
    let IpAddr::V4(ip) = target.ip() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "non-IPv4 target",
        ));
    };
    let mut req = vec![5, cmd, 0, 1];
    req.extend_from_slice(&ip.octets());
    req.extend_from_slice(&target.port().to_be_bytes());
    stream.write_all(&req).await?;
    let mut reply = [0u8; 10];
    stream.read_exact(&mut reply).await?;
    assert_eq!(reply[0], 5, "bad SOCKS5 version");
    Ok(reply[1])
}

async fn socks5_connect(addr: SocketAddr, target: SocketAddr) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect(addr).await?;
    socks5_greet(&mut s).await?;
    let rep = socks5_request(&mut s, 0x01, target).await?;
    assert_eq!(rep, 0x00, "SOCKS5 CONNECT failed: rep={rep:#04x}");
    Ok(s)
}

async fn socks5_code(addr: SocketAddr, cmd: u8, target: SocketAddr) -> std::io::Result<u8> {
    let mut s = TcpStream::connect(addr).await?;
    socks5_greet(&mut s).await?;
    socks5_request(&mut s, cmd, target).await
}

async fn http_head(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut b).await?;
        buf.push(b[0]);
    }
    Ok(buf)
}

async fn http_connect(addr: SocketAddr, target: SocketAddr) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect(addr).await?;
    let req = format!(
        "CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\n\r\n",
        target.ip(),
        target.port(),
        target.ip(),
        target.port()
    );
    s.write_all(req.as_bytes()).await?;
    let head = http_head(&mut s).await?;
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "HTTP CONNECT failed: {head:?}"
    );
    Ok(s)
}

async fn http_status(addr: SocketAddr, target: SocketAddr) -> std::io::Result<u16> {
    let mut s = TcpStream::connect(addr).await?;
    let req = format!(
        "CONNECT {}:{} HTTP/1.1\r\nHost: {}:{}\r\n\r\n",
        target.ip(),
        target.port(),
        target.ip(),
        target.port()
    );
    s.write_all(req.as_bytes()).await?;
    let head = http_head(&mut s).await?;
    let line = String::from_utf8_lossy(&head);
    let code = line
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse::<u16>().ok())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "no status"))?;
    Ok(code)
}

async fn echo_via(mut stream: TcpStream, payload: &[u8]) {
    stream.write_all(payload).await.expect("front write");
    let mut got = vec![0u8; payload.len()];
    let mut read = 0;
    while read < payload.len() {
        let n = stream.read(&mut got[read..]).await.expect("front read");
        assert!(n > 0, "unexpected EOF through front");
        read += n;
    }
    assert_eq!(got, payload);
}

fn target(echo: &EchoServer) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), echo.addr.port())
}

#[tokio::test]
async fn fronts_share_session_authorize_and_refuse() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.addr.port()).await;
    let session = Arc::new(connect_ok(&server).await);
    let allow = Arc::new(AllowList::parse(&["10.100.0.1/32".into()]).unwrap());
    let deps = FrontDeps::new(
        Arc::clone(&session),
        Arc::clone(&allow),
        Duration::from_secs(5),
    );

    let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_addr = socks_listener.local_addr().unwrap();
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();

    let (shutdown, _) = watch::channel(false);
    let mut socks_task = tokio::spawn(serve_socks5(
        socks_listener,
        deps.clone(),
        shutdown.subscribe(),
    ));
    let mut http_task = tokio::spawn(serve_http_connect(
        http_listener,
        deps,
        shutdown.subscribe(),
    ));

    let tgt = target(&echo);
    let payload = b"C1.4 SOCKS5 and HTTP through one session";

    // Both fronts concurrent, one session, no re-auth.
    let socks_payload = payload.to_vec();
    let socks = tokio::spawn(async move {
        let s = socks5_connect(socks_addr, tgt)
            .await
            .expect("socks5 connect");
        echo_via(s, &socks_payload).await;
    });
    let http_payload = b"C1.4 HTTP CONNECT concurrent";
    let http = tokio::spawn(async move {
        let s = http_connect(http_addr, tgt).await.expect("http connect");
        echo_via(s, http_payload).await;
    });
    socks.await.expect("socks task");
    http.await.expect("http task");

    // Explicit authorization: unlisted destination refused, not connected.
    let denied = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 2)), 1234);
    assert_eq!(socks5_code(socks_addr, 0x01, denied).await.unwrap(), 0x02);
    assert_eq!(http_status(http_addr, denied).await.unwrap(), 403);

    // UDP ASSOCIATE/BIND are refused with an error, never success.
    assert_eq!(socks5_code(socks_addr, 0x03, tgt).await.unwrap(), 0x07);
    assert_eq!(socks5_code(socks_addr, 0x02, tgt).await.unwrap(), 0x07);

    // HTTP CONNECT proxy credentials are rejected.
    {
        let mut s = TcpStream::connect(http_addr).await.unwrap();
        s.write_all(
            b"CONNECT 10.100.0.1:1234 HTTP/1.1\r\nHost: 10.100.0.1:1234\r\nProxy-Authorization: Basic x\r\n\r\n",
        )
        .await
        .unwrap();
        let head = http_head(&mut s).await.unwrap();
        assert!(
            head.starts_with(b"HTTP/1.1 407"),
            "expected 407, got {head:?}"
        );
    }

    // Teardown: existing communication ends and new connections are refused.
    let mut existing = socks5_connect(socks_addr, tgt).await.unwrap();
    let ping = b"still-open";
    existing.write_all(ping).await.unwrap();
    let mut got = vec![0u8; ping.len()];
    existing.read_exact(&mut got).await.unwrap();
    assert_eq!(got, ping);

    let _ = session.close().await;
    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = (&mut socks_task).await;
        let _ = (&mut http_task).await;
    })
    .await;

    // After shutdown the listeners are gone: new connections are refused.
    assert!(
        TcpStream::connect(socks_addr).await.is_err(),
        "SOCKS5 listener should be closed after teardown"
    );
    assert!(
        TcpStream::connect(http_addr).await.is_err(),
        "HTTP listener should be closed after teardown"
    );
    let mut buf = [0u8; 16];
    match tokio::time::timeout(Duration::from_secs(3), existing.read(&mut buf)).await {
        Ok(Ok(0)) | Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("existing connection should end on teardown"),
        Err(_) => panic!("existing connection did not end on teardown"),
    }

    server.shutdown().await;
}

#[tokio::test]
async fn http_bad_requests_are_errors() {
    let echo = EchoServer::start().await;
    let server = TestServer::start(echo.addr.port()).await;
    let session = Arc::new(connect_ok(&server).await);
    let allow = Arc::new(AllowList::parse(&["10.100.0.1/32".into()]).unwrap());
    let deps = FrontDeps::new(Arc::clone(&session), allow, Duration::from_secs(5));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, _) = watch::channel(false);
    let mut task = tokio::spawn(serve_http_connect(listener, deps, shutdown.subscribe()));

    // Non-CONNECT method.
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let head = http_head(&mut s).await.unwrap();
    assert!(head.starts_with(b"HTTP/1.1 400"), "got {head:?}");

    // Unresolvable/unauthorized host -> 502/403 (not success).
    let mut s2 = TcpStream::connect(addr).await.unwrap();
    s2.write_all(
        b"CONNECT no-such-host.invalid:443 HTTP/1.1\r\nHost: no-such-host.invalid:443\r\n\r\n",
    )
    .await
    .unwrap();
    let head2 = http_head(&mut s2).await.unwrap();
    assert!(
        head2.starts_with(b"HTTP/1.1 502") || head2.starts_with(b"HTTP/1.1 403"),
        "expected failure, got {head2:?}"
    );

    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = (&mut task).await;
    })
    .await;
    let _ = session.close().await;
    server.shutdown().await;
}
