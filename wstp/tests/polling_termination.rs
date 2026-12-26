#![cfg(feature = "engineio-client")]
//! Polling transport: one small normal termination test.
//!
//! Contract (mirrors the relay path unit test contract, at the actual
//! Engine.IO polling transport level): normal data exchange (client sends
//! "ping", the echo handler returns "ping"), then half-close of the client
//! write side. After the echoed data is consumed, the client stream must
//! not return further data; the observed close is either a clean EOF
//! (Ok(0)) or a connection error (the server side dropped the connection).
//! The server-side per-connection task must join Ok within a bounded
//! deadline (clean resource release).
//!
//! Fixture result (observed, test-only): after the half-close, the client
//! stream observed a connection error (ConnectionLost) and the server-side
//! echo handler task exit was CleanEof; a clean client-facing EOF (Ok(0))
//! was not observed.
//!
//! Test-only harness; no product runtime change.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::engine_client::{connect_default, ClientTransport};
use wstp_experimental::engine_server::{router, WstpHandler};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

/// Exit reason of the server-side echo handler task.
enum ServerEchoExit {
    /// The server side observed a clean TLS EOF (read returned Ok(0)).
    CleanEof,
    /// The server side lost the connection (read returned an error).
    ConnectionLost,
}

/// Exit reason observed on the client side after the half-close.
enum ClientExit {
    /// The client stream observed a clean EOF (read returned Ok(0)).
    CleanEof,
    /// The client stream lost the connection (read returned an error).
    ConnectionLost,
}

async fn run_polling_normal_termination() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();

    let acceptor = TlsAcceptor::from(scfg);
    let task_handles: Arc<Mutex<Vec<tokio::task::JoinHandle<ServerEchoExit>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let handles = task_handles.clone();
    let on_stream = {
        let acceptor = acceptor.clone();
        let handles = handles.clone();
        Arc::new(move |stream| {
            let acceptor = acceptor.clone();
            let handles = handles.clone();
            let join = tokio::spawn(async move {
                match acceptor.accept(stream).await {
                    Ok(mut tls) => {
                        let mut buf = [0u8; 8192];
                        let exit = loop {
                            match tls.read(&mut buf).await {
                                Ok(0) => break ServerEchoExit::CleanEof,
                                Ok(n) => {
                                    tls.write_all(&buf[..n])
                                        .await
                                        .expect("echo handler write failed");
                                    tls.flush().await.expect("echo handler flush failed");
                                }
                                Err(_) => break ServerEchoExit::ConnectionLost,
                            }
                        };
                        exit
                    }
                    Err(e) => panic!("server tls accept failed: {e}"),
                }
            });
            handles.lock().unwrap().push(join);
        }) as wstp_experimental::engine_server::StreamHandler
    };
    let handler = Arc::new(WstpHandler::new(on_stream).with_limits(64, 64 * 1024));
    let app = router(handler, vec![engineioxide::TransportType::Polling], 128);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = format!("http://{addr}");
    let (_client, client_stream) = connect_default(&url, ClientTransport::Polling)
        .await
        .unwrap();
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        Duration::from_secs(15),
        connector.connect(server_name(), client_stream),
    )
    .await
    .unwrap_or_else(|_| panic!("polling transport tls connect timeout"))
    .unwrap_or_else(|e| panic!("polling transport tls connect failed: {e}"));

    // Normal data exchange: client sends b"ping", the echo handler returns b"ping".
    tls.write_all(b"ping").await.unwrap();
    tls.flush().await.unwrap();
    let mut got = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut got))
        .await
        .unwrap_or_else(|_| panic!("echo read timed out"))
        .unwrap();
    assert_eq!(&got, b"ping", "echo payload mismatch");

    // Half-close the client write side.
    tokio::time::timeout(Duration::from_secs(5), tls.shutdown())
        .await
        .unwrap_or_else(|_| panic!("shutdown timed out"))
        .unwrap();

    // The client stream must not return further data after the echoed
    // data was consumed; the observed close is either a clean EOF
    // (Ok(0)) or a connection error (the server side dropped the connection).
    let mut eof_buf = [0u8; 1];
    let read_out = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut eof_buf))
        .await
        .unwrap_or_else(|_| panic!("eof read timed out"));
    let client_exit = match read_out {
        Ok(0) => ClientExit::CleanEof,
        Ok(_) => panic!("client stream must not return further data"),
        Err(_) => ClientExit::ConnectionLost,
    };

    // The server-side per-connection task joins Ok within a bounded deadline.
    let handle = task_handles
        .lock()
        .unwrap()
        .pop()
        .expect("no server connection task captured");
    let server_exit = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .unwrap_or_else(|_| panic!("server task join timed out"))
        .expect("server task join failed");
    // The task must join Ok; the observed close reasons are:
    // the client stream observed a connection error (ConnectionLost)
    // and the server-side echo handler task exit was CleanEof.
    if !matches!(
        (client_exit, server_exit),
        (ClientExit::ConnectionLost, ServerEchoExit::CleanEof)
    ) {
        panic!("unexpected close observation");
    }
}

#[tokio::test]
async fn polling_transport_normal_data_then_termination() {
    run_polling_normal_termination().await;
}
