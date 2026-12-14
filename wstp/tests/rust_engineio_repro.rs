#![cfg(feature = "rust-engineio-repro")]
//! Minimal, TLS-independent reproduction of the rust_engineio 0.6 async
//! WebSocket binary-frame defect found during WSTP E0 evaluation.
//!
//! The client applies polling `Payload` splitting (separator 0x1e) to
//! WebSocket binary frames. Arbitrary binary payloads containing 0x1e
//! (normal TLS ciphertext does) are split at the separator and the
//! following byte is parsed as a packet id, producing e.g.
//! `Invalid packet id: 216`. This test asserts the defect is PRESENT
//! (echo does not round-trip); if upstream fixes it, this test will
//! start failing, signalling the repro is resolved.
//!
//! Requires a system OpenSSL development environment to build
//! (rust_engineio pulls native-tls). Run with:
//!   OPENSSL_DIR=... cargo test --features rust-engineio-repro --test rust_engineio_repro
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use rust_engineio::asynchronous::ClientBuilder;
use rust_engineio::{Packet, PacketId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::engine_server::{router, WstpHandler};

#[tokio::test]
async fn rust_engineio_ws_binary_containing_0x1e_is_corrupted() {
    // Echo server over PipeStream (engineioxide handler).
    let on_stream = Arc::new(move |mut stream: PipeStream| {
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stream.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }) as wstp_experimental::engine_server::StreamHandler;
    let handler = Arc::new(WstpHandler::new(on_stream));
    let app = router(handler, vec![engineioxide::TransportType::Websocket], 128);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = url::Url::parse(&format!("http://{addr}")).unwrap();
    let client = ClientBuilder::new(url)
        .build_websocket()
        .await
        .expect("rust_engineio ws build");
    client.connect().await.expect("rust_engineio connect");

    // Payload deliberately containing the 0x1e payload separator.
    let payload: Vec<u8> = vec![0x16, 0x03, 0x03, 0x1e, 0xd8, 0x00, 0x1e, 0x42, 0x99];
    client
        .emit(Packet::new(
            PacketId::MessageBinary,
            Bytes::from(payload.clone()),
        ))
        .await
        .expect("rust_engineio emit");

    // Collect echo data from the packet stream, bounded.
    let mut client = client;
    let mut received: Vec<u8> = Vec::new();
    let mut stream_error = false;
    let collect = async {
        while let Some(item) = client.next().await {
            match item {
                Ok(pkt) => {
                    if pkt.packet_id == PacketId::MessageBinary
                        || pkt.packet_id == PacketId::Message
                    {
                        received.extend_from_slice(&pkt.data);
                        if received.len() >= payload.len() {
                            break;
                        }
                    }
                }
                Err(_) => {
                    stream_error = true;
                    break;
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(10), collect).await;

    assert!(
        stream_error || received != payload,
        "expected rust_engineio WS binary corruption (0x1e splitting), \
         but payload round-tripped intact: upstream may have fixed the bug"
    );
}
