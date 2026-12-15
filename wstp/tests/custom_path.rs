#![cfg(feature = "engineio-client")]
//! Custom Engine.IO HTTP path (operator-configured), both transports,
//! plus wrong-path rejection. Default /engine.io behaviour is covered
//! by engineio_rpk.rs.
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::engine_client::{apply_path, connect_default, ClientTransport};
use wstp_experimental::engine_server::{router_with_path, validate_engine_path, WstpHandler};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

#[test]
fn path_validation_rules() {
    assert_eq!(validate_engine_path("/engine.io").unwrap(), "/engine.io");
    assert_eq!(validate_engine_path("/maint/eio/").unwrap(), "/maint/eio");
    assert!(validate_engine_path("").is_err());
    assert!(validate_engine_path("/").is_err());
    assert!(validate_engine_path("relative/path").is_err());
    assert!(validate_engine_path("/a?b=1").is_err());
    assert!(validate_engine_path("/a/../b").is_err());
    assert!(validate_engine_path("/a//b").is_err());
    assert!(validate_engine_path("/a b").is_err());
    assert_eq!(
        apply_path("http://127.0.0.1:9999", "/maint/eio").unwrap(),
        "http://127.0.0.1:9999/maint/eio"
    );
    assert!(apply_path("http://127.0.0.1:9999", "no-slash").is_err());
}

async fn run(transport: ClientTransport) {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let on_stream = Arc::new(move |stream: PipeStream| {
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
    let transports = match transport {
        ClientTransport::WebSocket => vec![engineioxide::TransportType::Websocket],
        ClientTransport::Polling => vec![engineioxide::TransportType::Polling],
    };
    let app = router_with_path(handler, transports, 128, Some("/maint/eio"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Wrong path must fail (no silent fallback to /engine.io).
    let wrong = format!("http://{addr}/engine.io");
    let neg = connect_default(&wrong, transport).await;
    assert!(
        neg.is_err(),
        "default path must not be served when custom path configured"
    );

    let url = apply_path(&format!("http://{addr}"), "/maint/eio").unwrap();
    let (_client, stream) = connect_default(&url, transport)
        .await
        .expect("custom path connect");
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        connector.connect(server_name(), stream),
    )
    .await
    .expect("timeout")
    .expect("inner RPK over custom path");
    tls.write_all(b"custom-path-ok").await.unwrap();
    tls.flush().await.unwrap();
    let mut got = vec![0u8; 14];
    tls.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"custom-path-ok");
}

#[tokio::test]
async fn custom_path_websocket() {
    run(ClientTransport::WebSocket).await;
}

#[tokio::test]
async fn custom_path_polling() {
    run(ClientTransport::Polling).await;
}
