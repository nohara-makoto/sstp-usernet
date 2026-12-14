//! Engine.IO v4 client side bridged to the ordered byte-stream adapter.
//! Transport is explicitly selected (WebSocket-only or Polling-only);
//! no automatic upgrade/fallback is used.
//!
//! Client library: upstream `socketio-next` raw `engineio` module
//! (rustls-based). The first candidate `rust_engineio` 0.6 was evaluated
//! and rejected for E0: its async WebSocket receive path applies polling
//! payload splitting (0x1e) to binary frames, corrupting arbitrary TLS
//! bytes (`Invalid packet id`), and it pulls native-tls/OpenSSL which
//! breaks fully-static musl linking. See docs/wstp-e0/E0_REPORT.md.

use bytes::Bytes;
use futures_util::StreamExt;
use socketio_next::engineio::{ClientBuilder, Packet, PacketId};
use tokio::sync::mpsc;

use crate::adapter::{PipeStream, DEFAULT_MAX_MESSAGE, DEFAULT_QUEUE_CAPACITY};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientTransport {
    WebSocket,
    Polling,
}

pub async fn connect(
    url_str: &str,
    transport: ClientTransport,
    queue_capacity: usize,
    max_message: usize,
) -> Result<(socketio_next::engineio::Client, PipeStream), String> {
    let url = url::Url::parse(url_str).map_err(|e| format!("url: {e}"))?;
    let builder = ClientBuilder::new(url);
    let client = match transport {
        ClientTransport::WebSocket => builder
            .build_websocket()
            .await
            .map_err(|e| format!("build_websocket: {e}"))?,
        ClientTransport::Polling => builder
            .build_polling()
            .await
            .map_err(|e| format!("build_polling: {e}"))?,
    };
    client
        .connect()
        .await
        .map_err(|e| format!("connect: {e}"))?;

    let (in_tx, in_rx) = mpsc::channel::<Bytes>(queue_capacity);
    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(queue_capacity);

    let mut pump_client = client.clone();
    tokio::spawn(async move {
        while let Some(item) = pump_client.next().await {
            match item {
                Ok(pkt) => {
                    if pkt.packet_id == PacketId::MessageBinary
                        || pkt.packet_id == PacketId::Message
                    {
                        // Size-checked before queueing; oversized input
                        // terminates the inbound pump (fail-closed EOF).
                        if pkt.data.len() > max_message {
                            return;
                        }
                        if in_tx.send(pkt.data).await.is_err() {
                            return;
                        }
                    }
                }
                Err(_) => return,
            }
        }
    });

    let emit_client = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let pkt = Packet::new(PacketId::MessageBinary, msg);
            if emit_client.emit(pkt).await.is_err() {
                return;
            }
        }
    });

    let stream = PipeStream::new(in_rx, out_tx, max_message);
    Ok((client, stream))
}

pub async fn connect_default(
    url_str: &str,
    transport: ClientTransport,
) -> Result<(socketio_next::engineio::Client, PipeStream), String> {
    connect(
        url_str,
        transport,
        DEFAULT_QUEUE_CAPACITY,
        DEFAULT_MAX_MESSAGE,
    )
    .await
}
