//! Phase 3 serve integration: non-privileged TCP + TLS + HTTP + SSTP
//! Call Connect Ack, driven by an independent client using the generated
//! test CA (normal certificate verification).

use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve;
use sstp_usernet::sstp::{
    build_control, parse_frame, Attribute, Frame, MessageType, ATTR_CRYPTO_BINDING_REQ,
    ATTR_ENCAPSULATED_PROTOCOL_ID, ENCAPSULATED_PROTOCOL_PPP, STANDARD_SSTP_URI,
};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

#[tokio::test]
async fn serve_tls_http_call_connect_ack() {
    // Generate a test config set.
    let dir = std::env::temp_dir().join(format!("sstp-serve-{}", std::process::id()));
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

    // Bind the listener ourselves to learn the port.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg2 = cfg.clone();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg2).await;
    });

    // Independent client trusting the test CA (normal verification).
    let ca_der = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca_der)).unwrap();
    let client_cfg = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));

    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .expect("normal TLS verification to serve succeeds");

    // Send HTTP head + Call Connect Request.
    let head = format!(
        "SSTP_DUPLEX_POST {STANDARD_SSTP_URI} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n"
    );
    tls.write_all(head.as_bytes()).await.unwrap();
    let req = build_control(
        MessageType::CallConnectRequest,
        &[Attribute {
            id: ATTR_ENCAPSULATED_PROTOCOL_ID,
            value: ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
        }],
    )
    .unwrap();
    tls.write_all(&req).await.unwrap();
    tls.flush().await.unwrap();

    // Read the Call Connect Ack.
    let mut buf = Vec::new();
    let frame = loop {
        match parse_frame(&buf) {
            Ok((f, _)) => break f,
            Err(sstp_usernet::sstp::ParseError::Incomplete) => {
                let mut tmp = [0u8; 4096];
                let r = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut tmp))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(r > 0, "EOF waiting for ack");
                buf.extend_from_slice(&tmp[..r]);
            }
            Err(e) => panic!("bad frame: {e:?}"),
        }
    };
    match frame {
        Frame::Control(c) => {
            assert_eq!(c.msg_type, MessageType::CallConnectAck);
            let cb = c
                .attributes
                .iter()
                .find(|a| a.id == ATTR_CRYPTO_BINDING_REQ)
                .expect("crypto binding req");
            assert_eq!(cb.value.len(), 36); // 4-byte bitmask + 32-byte nonce
            assert_eq!(&cb.value[0..4], &2u32.to_be_bytes()); // SHA256
        }
        _ => panic!("expected control"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
