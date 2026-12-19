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
use std::time::{Duration, Instant};

use crate::adapter::{PipeStream, DEFAULT_MAX_MESSAGE, DEFAULT_QUEUE_CAPACITY};

/// Bounded grace for draining queued outbound frames after the stream is
/// dropped (W7). Without it, a biased shutdown branch would drop them; with
/// it, the drain is bounded and cannot stall pump/FD reclamation.
const OUTBOUND_DRAIN_GRACE: Duration = Duration::from_secs(5);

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
    connect_with_outer_ca(url_str, transport, queue_capacity, max_message, None).await
}

/// Like `connect`, optionally pinning outer-TLS (wss/https) roots to a
/// PEM CA bundle instead of the default public roots. The inner TLS
/// RPK layer is unaffected either way.
pub async fn connect_with_outer_ca(
    url_str: &str,
    transport: ClientTransport,
    queue_capacity: usize,
    max_message: usize,
    outer_ca_pem: Option<&[u8]>,
) -> Result<(socketio_next::engineio::Client, PipeStream), String> {
    let url = url::Url::parse(url_str).map_err(|e| format!("url: {e}"))?;
    let builder = ClientBuilder::new(url);
    let builder = match outer_ca_pem {
        Some(pem) => {
            let tls = socketio_next::engineio::TlsConfig::with_root_certificates_pem(pem)
                .map_err(|e| format!("outer CA: {e}"))?;
            builder.tls_config(tls)
        }
        None => builder,
    };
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
    let stream = PipeStream::new(in_rx, out_tx, max_message);
    // Pumps exit promptly when the PipeStream is dropped (session
    // end), instead of lingering on a dead client/transport. Without
    // this, the inbound pump (blocked on the packet stream) and the
    // underlying Engine.IO transport leak FDs per session.
    let shutdown = stream.shutdown_notify();

    let mut pump_client = client.clone();
    let shutdown_in = shutdown.clone();
    tokio::spawn(async move {
        // Register the shutdown waiter once and keep it registered across
        // loop iterations. Notify::notify_waiters (PipeStream::drop) stores
        // no permit, so recreating the future each iteration could lose a
        // Drop landing between iterations and leave the pump parked (W9).
        let notified = shutdown_in.notified();
        tokio::pin!(notified);
        let _ = notified.as_mut().enable();
        loop {
            let item = tokio::select! {
                biased;
                _ = &mut notified => return,
                i = pump_client.next() => match i {
                    Some(i) => i,
                    None => return,
                },
            };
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
        // Keep one registered shutdown waiter for the same reason as the
        // inbound pump (W9): re-creating Notified each iteration can miss
        // a Drop that lands between iterations.
        let notified = shutdown.notified();
        tokio::pin!(notified);
        let _ = notified.as_mut().enable();
        // W7: on shutdown, drain the bounded outbound queue (the PipeStream
        // sender is dropped, so recv ends after the queue) with a bounded
        // grace instead of dropping queued frames. The deadline bounds the
        // drain and pump reclamation even if the transport stalls.
        let mut draining = false;
        let mut drain_deadline = Instant::now();
        let mut pending: Option<Bytes> = None;
        loop {
            if draining && Instant::now() >= drain_deadline {
                return;
            }
            let msg = match pending.take() {
                Some(m) => m,
                None => {
                    if draining {
                        let remaining = drain_deadline.saturating_duration_since(Instant::now());
                        match tokio::time::timeout(remaining, out_rx.recv()).await {
                            Ok(Some(m)) => m,
                            Ok(None) => return, // sender dropped; queue drained
                            Err(_) => return,   // drain deadline
                        }
                    } else {
                        tokio::select! {
                            biased;
                            _ = &mut notified => {
                                draining = true;
                                drain_deadline = Instant::now() + OUTBOUND_DRAIN_GRACE;
                                continue;
                            }
                            m = out_rx.recv() => match m {
                                Some(m) => m,
                                None => return,
                            },
                        }
                    }
                }
            };
            let pkt = Packet::new(PacketId::MessageBinary, msg.clone());
            if emit_client.emit(pkt).await.is_ok() {
                continue;
            }
            if draining {
                // Retry the same frame until the drain deadline, with a
                // short delay so a persistently failing transport cannot
                // hot-loop until the deadline.
                pending = Some(msg);
                tokio::time::sleep(Duration::from_millis(1)).await;
            } else {
                return;
            }
        }
    });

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

/// Proxy-required gate (E3): when the operator mandates proxy use,
/// refuse to start if no proxy is configured in the environment or if
/// the target would bypass the proxy via NO_PROXY. This prevents
/// silent direct connections; the upstream transport itself remains
/// env-configured (reqwest matcher) as evaluated in E0_ADDENDUM.
pub fn check_proxy_required(url_str: &str) -> Result<(), String> {
    let url = url::Url::parse(url_str).map_err(|e| format!("url: {e}"))?;
    let scheme = url.scheme();
    let env_key = if scheme == "https" || scheme == "wss" {
        ["HTTPS_PROXY", "https_proxy"]
    } else {
        ["HTTP_PROXY", "http_proxy"]
    };
    let proxy = env_key
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    let Some(_proxy) = proxy else {
        return Err("proxy-required: no proxy configured in environment".into());
    };
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    for key in ["NO_PROXY", "no_proxy"] {
        if let Ok(list) = std::env::var(key) {
            for entry in list.split(',') {
                let e = entry.trim().to_ascii_lowercase();
                let e = e.strip_prefix('.').unwrap_or(&e);
                if e == "*" || (!e.is_empty() && (host == e || host.ends_with(&format!(".{e}")))) {
                    return Err(format!(
                        "proxy-required: target {host} matches NO_PROXY entry {e} (would bypass proxy)"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Apply an explicit Engine.IO path to a base URL (scheme/host/port
/// preserved). The path is validated with the same rules the server
/// uses; anything else is an error (never silently rewritten).
pub fn apply_path(url_str: &str, path: &str) -> Result<String, String> {
    let canonical = crate::engine_server::validate_engine_path(path)?;
    let mut url = url::Url::parse(url_str).map_err(|e| format!("url: {e}"))?;
    url.set_path(&canonical);
    url.set_query(None);
    Ok(url.to_string())
}
