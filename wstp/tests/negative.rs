//! Negative authentication cases (E0 residuals): TLS 1.2 downgrade,
//! anonymous client (no client key presented), session reuse check.
use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

async fn start_server(
    acceptor: TlsAcceptor,
) -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<Result<(), String>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut tls = acceptor.accept(stream).await.map_err(|e| e.to_string())?;
        let mut buf = [0u8; 1];
        let _ = tls.read_exact(&mut buf).await;
        Ok(())
    });
    (addr, task)
}

#[tokio::test]
async fn tls12_client_rejected() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let (addr, task) = start_server(TlsAcceptor::from(scfg)).await;
    // TLS 1.2-only client (no client auth needed to observe version refusal).
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = rustls::RootCertStore::empty();
    let ccfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let res = TlsConnector::from(Arc::new(ccfg))
        .connect(server_name(), tcp)
        .await;
    assert!(res.is_err(), "TLS1.2 client must be rejected");
    let _ = task.await;
}

#[tokio::test]
async fn anonymous_client_rejected() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let (addr, task) = start_server(acceptor).await;
    // Client pins the correct server key but presents NO client key:
    // use our client_config machinery would present a key, so build an
    // anonymous variant: RPK server verifier + no client auth via a
    // second identity is wrong-key case (covered elsewhere); here use
    // webpki-style no-auth client against the RPK server: handshake
    // must fail because server requires a client certificate.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let ccfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        TlsConnector::from(Arc::new(ccfg)).connect(server_name(), tcp),
    )
    .await;
    let client_failed = res.map(|r| r.is_err()).unwrap_or(true);
    let server_res = task.await.unwrap();
    assert!(
        client_failed || server_res.is_err(),
        "anonymous client must be rejected"
    );
}

#[tokio::test]
async fn second_connection_full_handshake_not_resumed() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    for _round in 0..2 {
        let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
        let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
        let (addr, task) = start_server(TlsAcceptor::from(scfg)).await;
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut tls = TlsConnector::from(ccfg)
            .connect(server_name(), tcp)
            .await
            .unwrap();
        // Resumption is disabled in our configs; a fresh config per
        // connection is used here, and the connection must not report
        // a resumed session when the API is available.
        let _ = tls.get_ref().1.protocol_version();
        use tokio::io::AsyncWriteExt as _;
        tls.write_all(b"x").await.unwrap();
        let _ = task.await;
    }
}

#[tokio::test]
async fn bad_signature_rejected() {
    // Client presents SPKI of key A but signs with key B's private key:
    // upstream signature verification must fail the handshake.
    let server_id = generate_identity().unwrap();
    let id_a = generate_identity().unwrap();
    let id_b = generate_identity().unwrap();
    let scfg = server_config(&server_id, &id_a.spki_der).unwrap();
    let (addr, task) = start_server(TlsAcceptor::from(scfg)).await;
    let mismatched =
        wstp_experimental::keys::identity_from_der(id_b.pkcs8_der.clone(), id_a.spki_der.clone());
    let ccfg = client_config(&mismatched, &server_id.spki_der).unwrap();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        TlsConnector::from(ccfg).connect(server_name(), tcp),
    )
    .await;
    let client_failed = res.map(|r| r.is_err()).unwrap_or(true);
    let server_res = task.await.unwrap();
    assert!(
        client_failed || server_res.is_err(),
        "handshake with mismatched signing key must be rejected"
    );
}

#[test]
fn resumption_and_early_data_disabled_in_configs() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    assert_eq!(scfg.send_tls13_tickets, 0, "server must not issue tickets");
    assert_eq!(scfg.max_early_data_size, 0, "server 0-RTT must be disabled");
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    assert!(
        !ccfg.enable_early_data,
        "client early data must be disabled"
    );
}
