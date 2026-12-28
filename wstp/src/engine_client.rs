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

#[cfg(all(test, feature = "engineio-fork"))]
static HALF_DONE: std::sync::Mutex<Option<oneshot::Sender<bool>>> = std::sync::Mutex::new(None);

fn disconnect_event(client: &socketio_next::engineio::Client, event: &str) {
    use std::io::Write;
    let sid = &client.handshake().sid;
    if std::env::var("WSTP_GC_CLIENT_TRACE").as_deref() == Ok("1")
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        let _ = writeln!(
            std::io::stderr().lock(),
            "WD sid={sid} event={event} revision=R40.9 tasks={}",
            tokio::runtime::Handle::current()
                .metrics()
                .num_alive_tasks()
        );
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
    let (in_tx, in_rx, _y2_budget) = crate::y2_buffer::pair(queue_capacity, max_message);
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
    let inbound = tokio::spawn(async move {
        // Register the shutdown waiter once and keep it registered across
        // loop iterations. Notify::notify_waiters (PipeStream::drop) stores
        // no permit, so recreating the future each iteration could lose a
        // Drop landing between iterations and leave the pump parked (W9).
        let legacy = shutdown_in.notified();
        tokio::pin!(legacy);
        let _ = legacy.as_mut().enable();
        let notified = async {
            match inbound_close.as_mut() {
                Some(rx) => {
                    let _ = rx.changed().await;
                }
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
                    // Single owner of the split stream during close. The normal
                    // reader has also been notified by full PipeStream Drop.
                    disconnect_event(&closing, "START");
                    let closer = closing.clone();
                    let status = match tokio::time::timeout(Duration::from_secs(2), async move {
                        if inbound.await.is_err() {
                            return Err(());
                        }
                        closer.disconnect().await.map_err(|_| ())
                    })
                    .await
                    {
                        Ok(Ok(())) => "OK",
                        Ok(Err(_)) => "ERR",
                        Err(_) => "TIMEOUT",
                    };
                    disconnect_event(&closing, status);
                    #[cfg(all(test, feature = "engineio-fork"))]
                    if closing.handshake().sid == "r408half" {
                        if let Some(done) = HALF_DONE.lock().unwrap().take() {
                            let _ = done.send(status == "OK");
                        }
                    }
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
    /// Run in the X3 experiment with the R40.8 client patch. No reverse
    /// bytes are released until AsyncWrite::shutdown has returned.
    #[cfg(feature = "engineio-fork")]
    #[tokio::test]
    #[ignore = "requires the experimental WS client and R40.8 environment"]
    async fn r408_ws_half_close() {
        use futures_util::SinkExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_tungstenite::{accept_async, tungstenite::Message};
        for key in ["WSTP_EXPLICIT_WS_DISCONNECT", "WSTP_WS_REPLY_WAIT"] {
            assert_eq!(std::env::var(key).unwrap(), "1");
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let eio_first = std::env::var("R408_EIO_FIRST").as_deref() == Ok("1");
            let (release, gate) = oneshot::channel::<()>();
            let peer = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_async(tcp).await.unwrap();
                ws.send(Message::Text(r#"0{"sid":"r408half","upgrades":[],"pingInterval":25000,"pingTimeout":20000,"maxPayload":1000000}"#.into())).await.unwrap();
                let first = ws.next().await.unwrap().unwrap();
                assert_eq!(first, Message::Binary(Bytes::from_static(b"request")));
                gate.await.unwrap();
                for i in 0..64u8 {
                    ws.send(Message::Binary(Bytes::from(vec![i; 4096]))).await.unwrap();
                }
                if eio_first {
                    ws.send(Message::Text("1".into())).await.unwrap();
                }
                assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
                ws.flush().await.unwrap();
            });
            let (client, mut pipe) = connect(&url, ClientTransport::WebSocket, 4, 8192)
                .await.unwrap();
            drop(client);
            pipe.write_all(b"request").await.unwrap();
            pipe.shutdown().await.unwrap();
            assert!(pipe.write_all(b"late").await.is_err());
            release.send(()).unwrap();
            let mut buf = [0u8; 4096];
            for i in 0..64u8 {
                pipe.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, [i; 4096]);
            }
            if eio_first {
                assert_eq!(pipe.read(&mut buf).await.unwrap(), 0);
            }
            let (done, finished) = oneshot::channel();
            *HALF_DONE.lock().unwrap() = Some(done);
            drop(pipe);
            peer.await.unwrap();
            assert!(finished.await.unwrap());
            eprintln!("R408_HALF_CLOSE reverse_bytes=262144 match=true peer_close=true");
        }).await.expect("half-close stalled");
    }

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

    /// R42 (review 8120654597): unit-level model of the default client-side
    /// normal-termination lifecycle, built only from existing mechanisms
    /// (`PipeStream` write shutdown, the drop watch, the bounded `drained`
    /// handshake, and the inbound/outbound pump shapes of
    /// `connect_with_outer_ca`). The modeled inbound pump selects the drop
    /// watch — the candidate default selection (ADAPTER_TERMINATION_CONTRACT
    /// §4), the same mechanism the R40.6/R40.8 fork experiment arms — so the
    /// receive path survives our own write completion.
    ///
    /// Two SEPARATE observations, each under a finite deadline:
    /// (1) received-data consumption: after our write shutdown, the peer's
    ///     reverse data is fully consumed through the still-alive pump;
    /// (2) final release: after the application drops the stream (normal
    ///     termination), the pump exits within a bounded time — the resource
    ///     retention extension of the candidate selection ends at Drop and is
    ///     finite, not a leak.
    #[tokio::test]
    async fn client_pump_lifecycle_normal_release_after_write_shutdown() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const REVERSE_A: &[u8] = b"reverse-a-payload";
        const REVERSE_B: &[u8] = b"reverse-b-payload";
        let release_deadline = Duration::from_secs(2);

        tokio::time::timeout(Duration::from_secs(10), async {
            // Transport stand-ins at the same points the real pumps attach:
            // peer -> inbound pump, outbound pump -> peer.
            let (transport_tx, transport_rx) = mpsc::channel::<Bytes>(4);
            let (peer_tx, mut peer_rx) = mpsc::channel::<Bytes>(4);
            let (in_tx, in_rx) = mpsc::channel::<Bytes>(4);
            let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(4);
            let (drained_tx, drained_rx) = oneshot::channel::<Result<(), String>>();
            let mut stream = PipeStream::new_with_drained(
                in_rx,
                out_tx,
                DEFAULT_MAX_MESSAGE,
                Some(Box::pin(drained_rx)),
            );

            // Existing adapter mechanism: the only signal that separates a
            // write shutdown from a full close (R40.6/R40.8 design note).
            // The watch close is latched, so a Drop landing between loop
            // iterations cannot be lost.
            let dropped = stream.subscribe_drop();

            // Inbound pump model (shape of `connect_with_outer_ca`'s inbound
            // task): forward transport frames into the stream's inbound
            // channel until the FULL close (drop watch) or transport end.
            let mut pump_transport = transport_rx;
            let mut pump_drop = dropped;
            let mut pump_in = in_tx;
            let pump = tokio::spawn(async move {
                loop {
                    let data = tokio::select! {
                        biased;
                        _ = pump_drop.changed() => return,
                        d = pump_transport.recv() => match d {
                            Some(d) => d,
                            None => return, // transport end
                        },
                    };
                    // Consumer gone (stream dropped): full release, not a hang.
                    if pump_in.send(data).await.is_err() {
                        return;
                    }
                }
            });

            // Outbound pump model: emit each frame to the modeled peer, then
            // report drain completion through the drained handshake.
            let out_pump = tokio::spawn(async move {
                while let Some(m) = out_rx.recv().await {
                    if peer_tx.send(m).await.is_err() {
                        let _ = drained_tx.send(Err("peer gone".to_string()));
                        return;
                    }
                }
                let _ = drained_tx.send(Ok(()));
            });

            // (1) Write completion: flush + bounded drain handshake Ok, and
            // the frame is fully delivered to the peer.
            stream.write_all(b"request").await.unwrap();
            stream.shutdown().await.unwrap();
            assert_eq!(peer_rx.recv().await, Some(Bytes::from_static(b"request")));

            // (2) Received-data consumption: the peer's reverse data still
            // flows through the pump after OUR write shutdown (the conflated
            // shutdown_notify selection would have cut this path) and is
            // fully consumed by the application.
            transport_tx
                .send(Bytes::from_static(REVERSE_A))
                .await
                .unwrap();
            transport_tx
                .send(Bytes::from_static(REVERSE_B))
                .await
                .unwrap();
            let mut got = vec![0u8; REVERSE_A.len()];
            stream.read_exact(&mut got).await.unwrap();
            assert_eq!(got, REVERSE_A);
            let mut got = vec![0u8; REVERSE_B.len()];
            stream.read_exact(&mut got).await.unwrap();
            assert_eq!(got, REVERSE_B);
            assert!(
                !pump.is_finished(),
                "inbound pump must still be alive after our write shutdown"
            );

            // (3) Final release, recorded separately: dropping the stream
            // (the normal application end) releases the pump within a
            // bounded time.
            let t0 = Instant::now();
            drop(stream);
            tokio::time::timeout(release_deadline, pump)
                .await
                .expect("inbound pump must exit within the finite deadline after Drop")
                .unwrap();
            let release_elapsed = t0.elapsed();
            assert!(release_elapsed < release_deadline);
            tokio::time::timeout(release_deadline, out_pump)
                .await
                .expect("outbound pump must finish within the finite deadline")
                .unwrap();
            eprintln!(
                "R42_LIFECYCLE reverse_bytes={} pump_release_after_drop_ms={}",
                REVERSE_A.len() + REVERSE_B.len(),
                release_elapsed.as_millis()
            );
        })
        .await
        .expect("lifecycle model stalled");
    }
}
