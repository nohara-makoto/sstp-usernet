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
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

use crate::adapter::{PipeStream, DEFAULT_MAX_MESSAGE, DEFAULT_QUEUE_CAPACITY};

/// Inbound sender from the Engine.IO pump to `PipeStream`.
///
/// With `y2-bounded-receive` the queue is byte-bounded (Y2); the pump then
/// parks on the budget instead of running a 256-entry queue full, which is
/// the backpressure that reaches the Engine.IO read stream and the peer.
enum InTx {
    Mpsc(mpsc::Sender<Bytes>),
    #[cfg(feature = "y2-bounded-receive")]
    Y2(crate::y2_buffer::Tx),
}

impl InTx {
    async fn send(&mut self, data: Bytes) -> Result<(), ()> {
        match self {
            InTx::Mpsc(tx) => tx.send(data).await.map_err(|_| ()).map(|_| ()),
            #[cfg(feature = "y2-bounded-receive")]
            InTx::Y2(tx) => tx.send(data).await.map_err(|_| ()).map(|_| ()),
        }
    }
}

impl From<mpsc::Sender<Bytes>> for InTx {
    fn from(tx: mpsc::Sender<Bytes>) -> Self {
        InTx::Mpsc(tx)
    }
}

#[cfg(feature = "y2-bounded-receive")]
impl From<crate::y2_buffer::Tx> for InTx {
    fn from(tx: crate::y2_buffer::Tx) -> Self {
        InTx::Y2(tx)
    }
}

/// Bounded grace for draining queued outbound frames after the stream is
/// dropped (W7). Without it, a biased shutdown branch would drop them; with
/// it, the drain is bounded and cannot stall pump/FD reclamation.
const OUTBOUND_DRAIN_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientTransport {
    WebSocket,
    Polling,
}

/// Outcome of a bounded outbound drain (R17).
#[derive(Debug, PartialEq)]
enum DrainOutcome {
    /// Channel closed and every frame was emitted before the deadline.
    Drained,
    /// Absolute deadline reached with frames still queued/in flight.
    Deadline,
    /// Emit returned Err (or the per-frame emit hit the deadline). The frame
    /// is ambiguous: the dependency may have delivered it before Err (e.g.
    /// polling HTTP non-200) or the emit was canceled. Never retried.
    EmitError,
}

/// Drain `rx` until the sender closes (Drained) or the absolute `deadline`,
/// emitting each frame with a per-frame timeout bounded by the same deadline.
///
/// R17: an emit Err or a deadline-hit is treated as ambiguous and NOT retried
/// (unconditional resend is prohibited when unsent cannot be guaranteed). A
/// permanently Pending emit therefore terminates at the deadline with
/// `EmitError`/`Deadline`; a slow receiver that keeps up within the deadline
/// drains normally. The caller distinguishes Drained (normal) from the
/// abnormal outcomes and discards the rest without retry.
async fn drain_emit_bounded<F, Fut, E>(
    mut rx: mpsc::Receiver<Bytes>,
    mut emit: F,
    deadline: Instant,
) -> (DrainOutcome, usize)
where
    F: FnMut(Bytes) -> Fut,
    Fut: std::future::Future<Output = Result<(), E>>,
    E: std::fmt::Debug,
{
    let mut emitted = 0usize;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return (DrainOutcome::Deadline, emitted);
        }
        let msg = match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(m)) => m,
            Ok(None) => return (DrainOutcome::Drained, emitted),
            Err(_) => return (DrainOutcome::Deadline, emitted),
        };
        let fut = emit(msg);
        tokio::pin!(fut);
        match tokio::time::timeout(remaining, fut).await {
            Ok(Ok(())) => emitted += 1,
            // Err or per-frame deadline: ambiguous, no retry.
            Ok(Err(_)) | Err(_) => return (DrainOutcome::EmitError, emitted),
        }
    }
}

fn disconnect_event(client: &socketio_next::engineio::Client, event: &str) {
    use std::io::Write;
    let sid = &client.handshake().sid;
    if std::env::var("WSTP_GC_CLIENT_TRACE").as_deref() == Ok("1")
        && sid.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        let _ = writeln!(std::io::stderr().lock(), "WD sid={sid} event={event} revision=R40.6");
    }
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

    #[cfg(feature = "y2-bounded-receive")]
    let (in_tx, in_rx, _y2_budget) =
        crate::y2_buffer::pair(queue_capacity, max_message);
    #[cfg(not(feature = "y2-bounded-receive"))]
    let (in_tx, in_rx) = mpsc::channel::<Bytes>(queue_capacity);
    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(queue_capacity);
    let (drained_tx, drained_rx) = oneshot::channel::<Result<(), String>>();
    let mut stream =
        PipeStream::new_with_drained(in_rx, out_tx, max_message, Some(Box::pin(drained_rx)));
    let mut in_tx = InTx::from(in_tx);
    // Pumps exit promptly when the PipeStream is dropped (session
    // end), instead of lingering on a dead client/transport. Without
    // this, the inbound pump (blocked on the packet stream) and the
    // underlying Engine.IO transport leak FDs per session.
    let shutdown = stream.shutdown_notify();

    // R40.6 experiment. Never infer a full close from write EOF alone.
    let full_close = (cfg!(feature = "engineio-fork")
        && transport == ClientTransport::WebSocket
        && std::env::var("WSTP_EXPLICIT_WS_DISCONNECT").as_deref() == Ok("1"))
        .then(|| stream.subscribe_drop());
    if full_close.is_some() {
        disconnect_event(&client, "ARMED");
    }
    let mut inbound_close = full_close.clone();
    let mut pump_client = client.clone();
    let shutdown_in = shutdown.clone();
    tokio::spawn(async move {
        // Register the shutdown waiter once and keep it registered across
        // loop iterations. Notify::notify_waiters (PipeStream::drop) stores
        // no permit, so recreating the future each iteration could lose a
        // Drop landing between iterations and leave the pump parked (W9).
        let legacy = shutdown_in.notified();
        tokio::pin!(legacy);
        let _ = legacy.as_mut().enable();
        let notified = async {
            match inbound_close.as_mut() {
                Some(rx) => { let _ = rx.changed().await; }
                None => legacy.await,
            }
        };
        tokio::pin!(notified);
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
    let shutdown_watch = shutdown.clone();
    let pump = tokio::spawn(async move {
        let close_client = full_close.map(|rx| (rx, emit_client.clone()));
        let finish = move |result: Result<(), String>| {
            let drained = result.is_ok();
            let _ = drained_tx.send(result);
            if let Some((mut dropped, closing)) = close_client {
                if !drained {
                    disconnect_event(&closing, "DRAIN_FAILED");
                    return;
                }
                // The pump watchdog must not abort an in-progress disconnect.
                tokio::spawn(async move {
                    let _ = dropped.changed().await;
                    disconnect_event(&closing, "START");
                    let status = match tokio::time::timeout(
                        Duration::from_secs(2), closing.disconnect()
                    ).await {
                        Ok(Ok(())) => "OK",
                        Ok(Err(_)) => "ERR",
                        Err(_) => "TIMEOUT",
                    };
                    disconnect_event(&closing, status);
                });
            }
        };
        // Keep one registered shutdown waiter (W9): re-creating Notified
        // each iteration can miss a Drop between iterations.
        let notified = shutdown.notified();
        tokio::pin!(notified);
        let _ = notified.as_mut().enable();
        let mut draining = false;
        let mut drain_deadline = Instant::now();
        loop {
            if draining {
                // R17: bounded drain with NO retry on ambiguous Err/deadline.
                let (outcome, emitted) = drain_emit_bounded(
                    out_rx,
                    |m: Bytes| {
                        let c = emit_client.clone();
                        async move { c.emit(Packet::new(PacketId::MessageBinary, m)).await }
                    },
                    drain_deadline,
                )
                .await;
                match outcome {
                    DrainOutcome::Drained => tracing::info!(
                        target = "wstp-engine-client",
                        emitted,
                        "outbound drain completed normally"
                    ),
                    DrainOutcome::Deadline | DrainOutcome::EmitError => {
                        // Abnormal: discard the rest, no duplicates (no retry).
                        tracing::warn!(
                            target = "wstp-engine-client",
                            ?outcome,
                            emitted,
                            "outbound drain abnormal discard (no retry; possible loss)"
                        );
                    }
                }
                finish(match outcome {
                    DrainOutcome::Drained => Ok(()),
                    _ => Err("outbound drain incomplete".to_string()),
                });
                return;
            }
            let msg = tokio::select! {
                biased;
                _ = &mut notified => {
                    draining = true;
                    drain_deadline = Instant::now() + OUTBOUND_DRAIN_GRACE;
                    continue;
                }
                m = out_rx.recv() => match m {
                    Some(m) => m,
                    None => {
                        // Channel closed with the queue empty: all frames
                        // were emitted.  Report drain completion.
                        finish(Ok(()));
                        return;
                    }
                },
            };
            let pkt = Packet::new(PacketId::MessageBinary, msg);
            if emit_client.emit(pkt).await.is_err() {
                return; // transport closed (not a drain; no retry)
            }
        }
    });
    // R17 termination backstop: if shutdown lands while an emit is pending,
    // abort the pump after the grace instead of awaiting forever. The pump
    // never retries an ambiguous frame, so abort cannot duplicate data.
    tokio::spawn(async move {
        let notified = shutdown_watch.notified();
        tokio::pin!(notified);
        let _ = notified.await;
        tokio::time::sleep(OUTBOUND_DRAIN_GRACE).await;
        pump.abort();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn counter() -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let c = Arc::new(AtomicUsize::new(0));
        let o = Arc::clone(&c);
        (c, o)
    }

    #[tokio::test]
    async fn drain_emit_bounded_normal_no_retry() {
        let (tx, rx) = mpsc::channel::<Bytes>(4);
        for i in 0..3 {
            tx.send(Bytes::from(vec![i as u8])).await.unwrap();
        }
        drop(tx);
        let (calls, observes) = counter();
        let (outcome, emitted) = drain_emit_bounded(
            rx,
            move |m: Bytes| {
                let c = Arc::clone(&observes);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    let _ = m;
                    Ok::<(), std::io::Error>(())
                }
            },
            Instant::now() + Duration::from_secs(1),
        )
        .await;
        assert_eq!(outcome, DrainOutcome::Drained);
        assert_eq!(emitted, 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3, "no extra retries");
    }

    #[tokio::test]
    async fn drain_emit_bounded_pending_emit_no_retry() {
        let (tx, rx) = mpsc::channel::<Bytes>(4);
        tx.send(Bytes::from_static(b"a")).await.unwrap();
        tx.send(Bytes::from_static(b"b")).await.unwrap();
        drop(tx);
        let (calls, observes) = counter();
        let (outcome, emitted) = drain_emit_bounded(
            rx,
            move |_m: Bytes| {
                let c = Arc::clone(&observes);
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Ok::<(), std::io::Error>(())
                    } else {
                        std::future::pending::<Result<(), std::io::Error>>().await
                    }
                }
            },
            Instant::now() + Duration::from_millis(200),
        )
        .await;
        assert_eq!(outcome, DrainOutcome::EmitError);
        assert_eq!(emitted, 1);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "pending emit must not be retried (no duplicate)"
        );
    }

    #[tokio::test]
    async fn drain_emit_bounded_slow_but_within_deadline() {
        let (tx, rx) = mpsc::channel::<Bytes>(4);
        for i in 0..3 {
            tx.send(Bytes::from(vec![i as u8])).await.unwrap();
        }
        drop(tx);
        let (outcome, emitted) = drain_emit_bounded(
            rx,
            move |_m: Bytes| async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok::<(), std::io::Error>(())
            },
            Instant::now() + Duration::from_secs(2),
        )
        .await;
        assert_eq!(outcome, DrainOutcome::Drained);
        assert_eq!(emitted, 3);
    }
}
