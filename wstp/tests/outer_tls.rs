#![cfg(feature = "engineio-client")]
//! B3: outer TLS (wss) with standard certificate verification, carrying
//! inner TLS 1.3 RPK over Engine.IO. The outer layer is a normal
//! rustls server (axum-server) with an rcgen self-signed certificate
//! pinned as the client's outer CA; without that pin the handshake
//! must fail (default public roots do not trust it).
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::engine_client::{connect_with_outer_ca, ClientTransport};
use wstp_experimental::engine_server::{router, WstpHandler};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

#[tokio::test]
async fn wss_outer_tls_with_pinned_ca_and_inner_rpk_echo() {
    // Outer self-signed certificate for 127.0.0.1 (rcgen, upstream).
    let cert =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), "localhost".to_string()])
            .expect("rcgen self-signed");
    let cert_pem = cert.cert.pem();
    let key_pem = cert.signing_key.serialize_pem();

    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let on_stream = Arc::new(move |stream: wstp_experimental::adapter::PipeStream| {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            if let Ok(mut tls) = acceptor.accept(stream).await {
                let mut buf = [0u8; 8192];
                loop {
                    match tls.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tls.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                            let _ = tls.flush().await;
                        }
                    }
                }
            }
        });
    }) as wstp_experimental::engine_server::StreamHandler;
    let handler = Arc::new(WstpHandler::new(on_stream));
    let app = router(handler, vec![engineioxide::TransportType::Websocket], 128);

    // Free-port probe.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert_pem.clone().into_bytes(),
        key_pem.into_bytes(),
    )
    .await
    .expect("outer tls config");
    tokio::spawn(async move {
        let _ = axum_server::bind_rustls::<std::net::SocketAddr>(addr, tls_config)
            .serve(app.into_make_service())
            .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Negative: wss without pinning the outer CA must fail (default roots).
    let neg = connect_with_outer_ca(
        &format!("wss://127.0.0.1:{port}"),
        ClientTransport::WebSocket,
        64,
        64 * 1024,
        None,
    )
    .await;
    assert!(neg.is_err(), "unpinned outer CA must be rejected");

    // Positive: pinned outer CA + inner RPK mutual auth + echo.
    let (_client, stream) = connect_with_outer_ca(
        &format!("wss://127.0.0.1:{port}"),
        ClientTransport::WebSocket,
        64,
        64 * 1024,
        Some(cert_pem.as_bytes()),
    )
    .await
    .expect("wss connect with pinned outer CA");
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        connector.connect(server_name(), stream),
    )
    .await
    .expect("inner connect within timeout")
    .expect("inner RPK handshake over wss");
    let payload = b"outer-wss-inner-rpk";
    tls.write_all(payload).await.unwrap();
    tls.flush().await.unwrap();
    let mut got = vec![0u8; payload.len()];
    tls.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, payload);
}
