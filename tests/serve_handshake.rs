//! Phase 3 serve integration with an INDEPENDENT client (R03-03).
//!
//! Does NOT use the server's sstp module to build/parse SSTP: HTTP and the
//! SSTP Request/Ack bytes are handled manually, and the Call Connect Request is
//! the fixed byte string from MS-SSTP §4.1. Uses real TCP + normal TLS
//! certificate verification against the generated test CA.

use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve;
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

const HTTP_HEAD: &[u8] = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
// MS-SSTP §4.1 Call Connect Request (Encapsulated Protocol ID = PPP).
const CALL_CONNECT_REQUEST: [u8; 14] = [
    0x10, 0x01, 0x00, 0x0E, 0x00, 0x01, 0x00, 0x01, 0x00, 0x01, 0x00, 0x06, 0x00, 0x01,
];

async fn setup() -> (
    sstp_usernet::config::ResolvedConfig,
    std::path::PathBuf,
    std::net::SocketAddr,
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-serve3-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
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
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg2 = cfg.clone();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg2).await;
    });
    (cfg, info.test_ca_path.unwrap(), addr)
}

async fn connect(
    addr: std::net::SocketAddr,
    ca: &std::path::Path,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let ca_der = std::fs::read(ca).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca_der)).unwrap();
    let cfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(cfg));
    let tcp = TcpStream::connect(addr).await.unwrap();
    connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .expect("normal TLS verification")
}

/// Read until the HTTP head terminator; return the header bytes.
async fn read_http_head(tls: &mut tokio_rustls::client::TlsStream<TcpStream>) -> String {
    let mut buf = Vec::new();
    loop {
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            return String::from_utf8(buf[..pos + 4].to_vec()).unwrap();
        }
        let mut tmp = [0u8; 1024];
        let r = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut tmp))
            .await
            .unwrap()
            .unwrap();
        assert!(r > 0, "EOF waiting for HTTP head");
        buf.extend_from_slice(&tmp[..r]);
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Read one full SSTP frame (manual 4-byte header + 12-bit length).
async fn read_frame_bytes(tls: &mut tokio_rustls::client::TlsStream<TcpStream>) -> Vec<u8> {
    let mut hdr = [0u8; 4];
    tls.read_exact(&mut hdr).await.unwrap();
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    assert!((4..=4095).contains(&len), "bad frame len {len}");
    let mut rest = vec![0u8; len - 4];
    tls.read_exact(&mut rest).await.unwrap();
    let mut out = hdr.to_vec();
    out.extend_from_slice(&rest);
    out
}

#[tokio::test]
async fn independent_http200_then_call_connect_ack() {
    let (_cfg, ca, addr) = setup().await;
    let mut tls = connect(addr, &ca).await;

    // 1. Send HTTP request.
    tls.write_all(HTTP_HEAD).await.unwrap();
    tls.flush().await.unwrap();

    // 2. Receive and verify HTTP 200 BEFORE sending the SSTP request.
    let resp = read_http_head(&mut tls).await;
    assert!(resp.starts_with("HTTP/1.1 200"), "got: {resp:?}");
    assert!(resp.contains("Content-Length: 18446744073709551615"));

    // 3. Now send the fixed Call Connect Request.
    tls.write_all(&CALL_CONNECT_REQUEST).await.unwrap();
    tls.flush().await.unwrap();

    // 4. Read and independently verify the Ack bytes.
    let ack = read_frame_bytes(&mut tls).await;
    assert_eq!(ack[0], 0x10, "version");
    assert_eq!(ack[1] & 0x01, 0x01, "control bit");
    let len = (u16::from_be_bytes([ack[2], ack[3]]) & 0x0FFF) as usize;
    assert_eq!(len, ack.len());
    let msg_type = u16::from_be_bytes([ack[4], ack[5]]);
    assert_eq!(msg_type, 0x0002, "Call Connect Ack");
    let num_attr = u16::from_be_bytes([ack[6], ack[7]]);
    assert_eq!(num_attr, 1);
    // Attribute: reserved(1) id(1) len(2) value...
    assert_eq!(ack[9], 0x04, "Crypto Binding Request id");
    let alen = (u16::from_be_bytes([ack[10], ack[11]]) & 0x0FFF) as usize;
    assert_eq!(alen, 40);
    let value = &ack[12..12 + alen - 4];
    assert_eq!(value.len(), 36);
    assert_eq!(&value[0..4], &2u32.to_be_bytes(), "SHA256 bitmask");
    let _ = std::fs::remove_dir_all(&_cfg.base_dir);
}

#[tokio::test]
async fn no_ack_before_call_connect_request() {
    let (_cfg, ca, addr) = setup().await;
    let mut tls = connect(addr, &ca).await;
    tls.write_all(HTTP_HEAD).await.unwrap();
    tls.flush().await.unwrap();
    let _ = read_http_head(&mut tls).await;
    // Do NOT send a request; an Ack must not arrive.
    let mut tmp = [0u8; 16];
    let r = tokio::time::timeout(Duration::from_millis(500), tls.read(&mut tmp)).await;
    assert!(
        r.is_err(),
        "server sent data without a Call Connect Request"
    );
    let _ = std::fs::remove_dir_all(&_cfg.base_dir);
}

#[tokio::test]
async fn call_connected_before_request_is_rejected() {
    let (_cfg, ca, addr) = setup().await;
    let mut tls = connect(addr, &ca).await;
    tls.write_all(HTTP_HEAD).await.unwrap();
    tls.flush().await.unwrap();
    let _ = read_http_head(&mut tls).await;
    // Send Call Connected (type 0x0004) out of order.
    let bad = [0x10u8, 0x01, 0x00, 0x08, 0x00, 0x04, 0x00, 0x00];
    tls.write_all(&bad).await.unwrap();
    tls.flush().await.unwrap();
    // Expect an Abort (0x0005) or EOF, not an Ack.
    let mut tmp = [0u8; 32];
    let r = tokio::time::timeout(Duration::from_secs(2), tls.read(&mut tmp)).await;
    match r {
        Ok(Ok(n)) if n >= 6 => {
            let t = u16::from_be_bytes([tmp[4], tmp[5]]);
            assert_eq!(t, 0x0005, "expected Abort, got type {t:#06x}");
        }
        Ok(Ok(_)) => {} // EOF
        _ => {}         // timeout/err also acceptable (connection dropped)
    }
    let _ = std::fs::remove_dir_all(&_cfg.base_dir);
}
