#![cfg(feature = "engineio-client")]
//! E0: inner TLS 1.3 RPK over real Engine.IO v4 (engineioxide server +
//! rust_engineio client), for WebSocket and HTTP Polling transports.
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::engine_client::{connect_default, ClientTransport};
use wstp_experimental::engine_server::{router, WstpHandler};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

async fn run_transport(transport: ClientTransport, label: &str) {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();

    let acceptor = TlsAcceptor::from(scfg);
    let on_stream = {
        let acceptor = acceptor.clone();
        let label_owned = label.to_string();
        Arc::new(move |stream| {
            let acceptor = acceptor.clone();
            let label = label_owned.clone();
            tokio::spawn(async move {
                match acceptor.accept(stream).await {
                    Ok(mut tls) => {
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
                    Err(e) => {
                        eprintln!("wstp-e0 server tls accept failed [{label}]: {e}");
                    }
                }
            });
        }) as wstp_experimental::engine_server::StreamHandler
    };
    let handler = Arc::new(WstpHandler::new(on_stream).with_limits(64, 64 * 1024));
    let transports = match transport {
        ClientTransport::WebSocket => vec![engineioxide::TransportType::Websocket],
        ClientTransport::Polling => vec![engineioxide::TransportType::Polling],
    };
    let app = router(handler, transports, 128);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}");
    let (_client, client_stream) = connect_default(&url, transport).await.unwrap();
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        connector.connect(server_name(), client_stream),
    )
    .await
    .unwrap_or_else(|_| panic!("[{label}] tls connect timeout"))
    .unwrap_or_else(|e| panic!("[{label}] tls connect failed: {e}"));
    let v = format!("{:?}", tls.get_ref().1.protocol_version());
    assert!(v.contains("TLSv1_3"), "[{label}] version {v}");

    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    tls.write_all(&payload).await.unwrap();
    tls.flush().await.unwrap();
    let mut got = vec![0u8; payload.len()];
    tokio::time::timeout(std::time::Duration::from_secs(15), tls.read_exact(&mut got))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, payload, "[{label}] echo payload mismatch");
}

#[tokio::test]
async fn engineio_websocket_transport_rpk_echo() {
    run_transport(ClientTransport::WebSocket, "websocket").await;
}

#[tokio::test]
async fn engineio_polling_transport_rpk_echo() {
    run_transport(ClientTransport::Polling, "polling").await;
}
