#![cfg(feature = "engineio-client")]
//! WebSocket transport: normal termination contract test and server task
//! collection test.
//!
//! Contract (mirrors the relay path unit test contract, at the actual
//! Engine.IO WebSocket transport level): normal data exchange (client sends
//! "ping", the echo handler returns "ping"), then half-close of the client
//! write side. After the echoed data is consumed, the client stream must
//! not return further data.
//!
//! The test observes each boundary separately: the normal data exchange,
//! the absence of further data, the client stream clean EOF (Ok(0)),
//! and the server-side echo handler task join Ok with a clean EOF
//! (Ok(0)). The normal termination contract passes only if both clean
//! EOFs are observed; a connection-error observation fails the test.
//!
//! The axum test server task is spawned with axum's standard graceful
//! shutdown mechanism (`with_graceful_shutdown`). Its task collection
//! (join Ok within a finite deadline after the shutdown trigger) is
//! verified by a separate test (`websocket_transport_server_task_collection`)
//! that does not involve the normal data exchange.
//!
//! Since review 8121834982, the awaited `axum::serve` future's
//! `io::Result<()>` is propagated through the task join handle and
//! asserted at every join site, so a task join Ok now also proves the
//! serve future itself succeeded. Previously the `io::Result` was
//! discarded inside the spawned task (`let _ = ... .await;`), so the
//! join only proved the task did not panic — the serve result was
//! unobserved (test-only oversight; the product side already propagates
//! the serve result, see wstp/src/server.rs and wstp/src/cli.rs).
//!
//! Test-only harness; no product runtime change.
//!
//! Observed (test-only): the data exchange and the no-further-data
//! check hold; the server-side echo task joined Ok with CleanEof (and,
//! since the review 8119555882 fixture correction, the handler sends
//! the server-side close_notify on the clean-EOF path, verified
//! emitted via the drain-completed shutdown); the client stream still
//! observed a connection error instead of a clean EOF, localized to
//! the client adapter's write-shutdown semantics (the client inbound
//! pump exits on the same shutdown notification as Drop, so the
//! receive path ends before the server close_notify can arrive;
//! recorded in the evidence document).
//!
//! A third test (`websocket_transport_normal_data_then_server_initiated_termination`)
//! covers the reverse, previously unmeasured direction (the
//! review 8121574591 work item, mirroring the polling-side
//! review 8121269381 result at 8eb1efc): after the normal data
//! exchange the SERVER side terminates with the standard procedure
//! (sends the server close_notify) while the client keeps its write
//! side open. It records each contract item separately within finite
//! deadlines: (1) echo data integrity, (2) the client stream clean EOF
//! (Ok(0)) on the server-initiated close, (3) the client's standard
//! close of its still-open write side after the EOF, (4) the
//! server-side per-connection echo task join Ok with a clean exit, and
//! (5) the axum server task join Ok via the standard graceful shutdown
//! AFTER the connection phase.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::engine_client::{connect_default, ClientTransport};
use wstp_experimental::engine_server::{router, WstpHandler};
use wstp_experimental::keys::{generate_identity, IdentityKey};
use wstp_experimental::rpk::{client_config, server_config, server_name};

/// Exit reason of the server-side echo handler task.
#[derive(Debug)]
enum ServerEchoExit {
    /// The server side observed a clean TLS EOF (read returned Ok(0)).
    CleanEof,
    /// The server side lost the connection (read returned an error).
    ConnectionLost,
}

/// Exit reason observed on the client side after the half-close.
#[derive(Debug)]
enum ClientExit {
    /// The client stream observed a clean EOF (read returned Ok(0)).
    CleanEof,
    /// The client stream lost the connection (read returned an error).
    ConnectionLost,
}

/// A started WebSocket test server (Engine.IO WebSocket over loopback TCP).
///
/// The axum server task is spawned with axum's standard graceful
/// shutdown mechanism (`with_graceful_shutdown`); `shutdown_tx`
/// triggers the shutdown.
struct WebSocketTestServer {
    /// Address the test client connects to.
    addr: std::net::SocketAddr,
    /// Join handles of the server-side echo handler tasks.
    task_handles: Arc<Mutex<Vec<tokio::task::JoinHandle<ServerEchoExit>>>>,
    /// Join handle of the axum server task. Its output is the awaited
    /// `axum::serve(...).with_graceful_shutdown(...)` `io::Result<()>`,
    /// so the serve result (not just the task join) is observable by
    /// the tests (review 8121834982).
    server_task: tokio::task::JoinHandle<std::io::Result<()>>,
    /// Sender to trigger the axum server graceful shutdown.
    shutdown_tx: tokio::sync::oneshot::Sender<()>,
    /// Server identity (for client TLS config construction in tests).
    server_id: IdentityKey,
    /// Client identity (pinned in the server config).
    client_id: IdentityKey,
}

/// Echo behavior of the test server's TLS echo handler.
#[derive(Clone, Copy)]
enum EchoMode {
    /// Echo data until the client ends the connection (existing tests).
    EchoUntilClientEof,
    /// Echo the first payload, then the server side terminates with
    /// the standard procedure: send the server close_notify (write-side
    /// half-close) immediately after the echoed data, without waiting
    /// for the client to end the connection, then drain the read side
    /// until the peer ends.
    EchoOnceThenServerStandardClose,
}

/// Start the WebSocket test server: identities, TLS acceptor, echo
/// handler, Engine.IO WebSocket router, and an axum server task that is
/// managed via axum's standard graceful shutdown mechanism.
async fn start_websocket_test_server_mode(mode: EchoMode) -> WebSocketTestServer {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();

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
            let mode = mode;
            let join = tokio::spawn(async move {
                match acceptor.accept(stream).await {
                    Ok(mut tls) => {
                        let mut buf = [0u8; 8192];
                        let exit = match mode {
                            EchoMode::EchoUntilClientEof => {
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
                                // Standard TLS close on the clean-EOF path: send the
                                // server-side close_notify before the stream is
                                // dropped (rustls send_close_notify semantics). Without
                                // it the peer observes "peer closed connection without
                                // sending TLS close_notify" (UnexpectedEof), which is a
                                // connection error, not a clean EOF.
                                if matches!(exit, ServerEchoExit::CleanEof) {
                                    tls.shutdown()
                                        .await
                                        .expect("echo handler close_notify shutdown failed");
                                }
                                exit
                            }
                            EchoMode::EchoOnceThenServerStandardClose => {
                                // Normal data exchange: echo the first payload.
                                match tls.read(&mut buf).await {
                                    Ok(0) => ServerEchoExit::CleanEof,
                                    Ok(n) => {
                                        tls.write_all(&buf[..n])
                                            .await
                                            .expect("echo handler write failed");
                                        tls.flush().await.expect("echo handler flush failed");
                                        // Standard server-side termination:
                                        // send the server close_notify
                                        // (write-side half-close) immediately
                                        // after the echoed data, without
                                        // waiting for the client to end the
                                        // connection, then drain the read
                                        // side until the peer ends.
                                        tls.shutdown()
                                            .await
                                            .expect("server close_notify shutdown failed");
                                        loop {
                                            match tls.read(&mut buf).await {
                                                Ok(0) => break ServerEchoExit::CleanEof,
                                                // Discard any post-close data.
                                                Ok(_) => continue,
                                                Err(_) => break ServerEchoExit::ConnectionLost,
                                            }
                                        }
                                    }
                                    Err(_) => ServerEchoExit::ConnectionLost,
                                }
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
    let app = router(handler, vec![engineioxide::TransportType::Websocket], 128);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    // Propagate the serve future's io::Result through the join handle
    // instead of discarding it inside the task, so the tests can assert
    // that the serve future itself succeeded (review 8121834982).
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    WebSocketTestServer {
        addr,
        task_handles,
        server_task,
        shutdown_tx,
        server_id,
        client_id,
    }
}

/// Start the WebSocket test server with the existing echo-until-EOF
/// handler behavior (existing tests).
async fn start_websocket_test_server() -> WebSocketTestServer {
    start_websocket_test_server_mode(EchoMode::EchoUntilClientEof).await
}

/// Start the WebSocket test server whose handler echoes the first
/// payload and then terminates with the standard server-side close.
async fn start_websocket_server_initiated_test_server() -> WebSocketTestServer {
    start_websocket_test_server_mode(EchoMode::EchoOnceThenServerStandardClose).await
}

async fn run_websocket_normal_termination() {
    let server = start_websocket_test_server().await;
    let ccfg = client_config(&server.client_id, &server.server_id.spki_der).unwrap();

    let url = format!("http://{}", server.addr);
    let (_client, client_stream) = connect_default(&url, ClientTransport::WebSocket)
        .await
        .unwrap();
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        Duration::from_secs(15),
        connector.connect(server_name(), client_stream),
    )
    .await
    .unwrap_or_else(|_| panic!("websocket transport tls connect timeout"))
    .unwrap_or_else(|e| panic!("websocket transport tls connect failed: {e}"));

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

    // Observation: the client stream must not return further data
    // after the echoed data was consumed.
    let mut eof_buf = [0u8; 1];
    let read_out = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut eof_buf))
        .await
        .unwrap_or_else(|_| panic!("eof read timed out"));
    let client_exit = match read_out {
        Ok(0) => ClientExit::CleanEof,
        Ok(_) => panic!("client stream must not return further data"),
        Err(e) => {
            eprintln!("client stream read error: {e}");
            ClientExit::ConnectionLost
        }
    };

    // Observation: the server-side per-connection task joins Ok
    // within a bounded deadline.
    let handle = server
        .task_handles
        .lock()
        .unwrap()
        .pop()
        .expect("no server connection task captured");
    let server_exit = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .unwrap_or_else(|_| panic!("server task join timed out"))
        .expect("server task join failed");

    // Normal termination contract: only a clean EOF (Ok(0)) on both
    // the client stream and the server-side echo handler task passes;
    // any connection-error observation fails the test.
    assert!(
        matches!(client_exit, ClientExit::CleanEof)
            && matches!(server_exit, ServerEchoExit::CleanEof),
        "normal termination contract requires a clean EOF (Ok(0)) on both the client stream and the server-side echo handler task; client={client_exit:?} server={server_exit:?}"
    );
}

/// The axum server task (spawned with the standard graceful shutdown
/// mechanism) must join Ok within a finite deadline after the
/// shutdown trigger, without any client connection or data exchange.
async fn run_websocket_server_task_collection() {
    let server = start_websocket_test_server().await;
    // Trigger the standard graceful shutdown of the axum server.
    let _ = server.shutdown_tx.send(());
    // The axum server task must join Ok within a bounded deadline.
    let join = tokio::time::timeout(Duration::from_secs(5), server.server_task)
        .await
        .unwrap_or_else(|_| panic!("server task join timed out"));
    match join {
        Ok(Ok(())) => {}
        Ok(Err(e)) => panic!("axum serve returned an error: {e}"),
        Err(e) => panic!("server task join failed: {e}"),
    }
}

/// Normal data exchange, then the SERVER side terminates with the
/// standard procedure (close_notify) while the client keeps its write
/// side open (the WebSocket mirror of the polling review 8121269381
/// work item; the review 8121574591 work item). Each contract item is
/// recorded separately within a finite deadline: (1) echo data
/// integrity, (2) the client stream clean EOF (Ok(0)) on the
/// server-initiated close, (3) the client's standard close of its
/// still-open write side after the EOF, (4) the server-side
/// per-connection echo task join Ok with a clean exit, and (5) the
/// axum server task join Ok via the standard graceful shutdown AFTER
/// the connection phase.
async fn run_websocket_server_initiated_termination() {
    let server = start_websocket_server_initiated_test_server().await;
    let ccfg = client_config(&server.client_id, &server.server_id.spki_der).unwrap();

    let url = format!("http://{}", server.addr);
    let (client, client_stream) = connect_default(&url, ClientTransport::WebSocket)
        .await
        .unwrap();
    let connector = TlsConnector::from(ccfg);
    let mut tls = tokio::time::timeout(
        Duration::from_secs(15),
        connector.connect(server_name(), client_stream),
    )
    .await
    .unwrap_or_else(|_| panic!("websocket transport tls connect timeout"))
    .unwrap_or_else(|e| panic!("websocket transport tls connect failed: {e}"));

    // (1) Normal data exchange + data integrity.
    tls.write_all(b"ping").await.unwrap();
    tls.flush().await.unwrap();
    let mut got = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut got))
        .await
        .unwrap_or_else(|_| panic!("echo read timed out"))
        .unwrap();
    assert_eq!(&got, b"ping", "echo payload mismatch");

    // (2) The client does NOT shut down its write side. The server-side
    // standard close (close_notify) must arrive as a clean EOF (Ok(0))
    // on the client stream within the deadline; a connection error or
    // further data fails the contract.
    let mut eof_buf = [0u8; 1];
    let read_out = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut eof_buf))
        .await
        .unwrap_or_else(|_| panic!("client eof read timed out"));
    let client_exit = match read_out {
        Ok(0) => ClientExit::CleanEof,
        Ok(_) => panic!("client stream must not return further data"),
        Err(e) => {
            eprintln!("client stream read error: {e}");
            ClientExit::ConnectionLost
        }
    };
    assert!(
        matches!(client_exit, ClientExit::CleanEof),
        "server-initiated close: the client stream must observe a clean EOF (Ok(0)); client={client_exit:?}"
    );

    // (3) Standard close of the client's still-open write side after
    // the EOF (the client close_notify, so the server drain can end
    // cleanly).
    tokio::time::timeout(Duration::from_secs(5), tls.shutdown())
        .await
        .unwrap_or_else(|_| panic!("client close_notify shutdown timed out"))
        .unwrap();

    // Release the transport so the server drain can observe the end.
    drop(tls);
    drop(client);

    // (4) The server-side per-connection task joins Ok within a
    // bounded deadline with a clean exit.
    let handle = server
        .task_handles
        .lock()
        .unwrap()
        .pop()
        .expect("no server connection task captured");
    let server_exit = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .unwrap_or_else(|_| panic!("server task join timed out"))
        .expect("server task join failed");
    eprintln!("server echo task exit: {server_exit:?}");
    assert!(
        matches!(server_exit, ServerEchoExit::CleanEof),
        "server echo task must exit with a clean EOF after the client standard close; server={server_exit:?}"
    );

    // (5) The axum server task (standard graceful shutdown mechanism)
    // joins Ok within a bounded deadline AFTER the connection phase.
    let _ = server.shutdown_tx.send(());
    let join = tokio::time::timeout(Duration::from_secs(5), server.server_task)
        .await
        .unwrap_or_else(|_| panic!("axum server task join timed out"));
    match join {
        Ok(Ok(())) => {}
        Ok(Err(e)) => panic!("axum serve returned an error after the connection phase: {e}"),
        Err(e) => panic!("axum server task join failed: {e}"),
    }
}

#[tokio::test]
async fn websocket_transport_normal_data_then_termination() {
    tokio::time::timeout(Duration::from_secs(15), run_websocket_normal_termination())
        .await
        .unwrap_or_else(|_| panic!("websocket termination test timed out"));
}

#[tokio::test]
async fn websocket_transport_normal_data_then_server_initiated_termination() {
    tokio::time::timeout(
        Duration::from_secs(15),
        run_websocket_server_initiated_termination(),
    )
    .await
    .unwrap_or_else(|_| panic!("websocket server-initiated termination test timed out"));
}

#[tokio::test]
async fn websocket_transport_server_task_collection() {
    tokio::time::timeout(
        Duration::from_secs(15),
        run_websocket_server_task_collection(),
    )
    .await
    .unwrap_or_else(|_| panic!("websocket server task collection test timed out"));
}
