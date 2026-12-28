//! Engine.IO v4 server side (upstream engineioxide, unmodified) bridged to
//! the ordered byte-stream adapter of `adapter.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use engineioxide::handler::EngineIoHandler;
use engineioxide::socket::DisconnectReason;
use engineioxide::{Socket, Str};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

use crate::adapter::{PipeStream, DEFAULT_MAX_MESSAGE, DEFAULT_QUEUE_CAPACITY};

/// Bounded grace for draining queued outbound frames after the stream is
/// dropped (W8), before the socket is closed. Keeps a normal stream end
/// from losing queued frames while still bounding pump reclamation.
const OUTBOUND_DRAIN_GRACE: Duration = Duration::from_secs(5);

/// RAII session permit: dropping it decrements the handler's active
/// session counter exactly once. Rejected sessions never acquire a
/// permit; accepted sessions release it from `SessionData` when the
/// socket disconnects (or when the data is dropped), so the counter
/// can neither underflow nor leak.
#[derive(Debug)]
pub struct SessionPermit {
    counter: Arc<AtomicUsize>,
}

impl Drop for SessionPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Per-socket state: sender feeding the adapter's read side.
#[derive(Debug)]
pub struct SessionData {
    pub inbound: Mutex<Option<InTx>>,
    pub permit: Mutex<Option<SessionPermit>>,
    /// Session cancellation token.  Set when the connection's app stream is
    /// created and cancelled on disconnect/parent abort; the relay/yamux
    /// driver/relay select on the same token so every session task stops.
    pub token: Mutex<tokio_util::sync::CancellationToken>,
}

impl Default for SessionData {
    fn default() -> Self {
        Self {
            inbound: Mutex::new(None),
            permit: Mutex::new(None),
            token: Mutex::new(tokio_util::sync::CancellationToken::new()),
        }
    }
}

/// Inbound sender from the Engine.IO handler to `PipeStream`.
///
/// Default: the legacy entry-count-only mpsc.  With
/// `y2-bounded-receive`: a byte- and entry-bounded Y2 queue whose budget is
/// derived from the same queue_capacity/max_message limits (never smaller
/// than the legacy worst case, never entry-limited at 256).
#[derive(Debug)]
pub enum InTx {
    Mpsc(mpsc::Sender<Bytes>),
    #[cfg(feature = "y2-bounded-receive")]
    Y2(crate::y2_buffer::Tx),
}

#[derive(Debug)]
enum InboundError {
    Full,
    Closed,
    /// Larger than the Y2 byte budget; the handler must fail closed.
    #[cfg(feature = "y2-bounded-receive")]
    TooLarge,
}

impl InTx {
    fn try_send(&self, data: Bytes) -> Result<(), InboundError> {
        match self {
            InTx::Mpsc(tx) => match tx.try_send(data) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => Err(InboundError::Full),
                Err(mpsc::error::TrySendError::Closed(_)) => Err(InboundError::Closed),
            },
            #[cfg(feature = "y2-bounded-receive")]
            InTx::Y2(tx) => match tx.try_send(data) {
                Ok(()) => Ok(()),
                Err(crate::y2_buffer::TrySendError::Full) => Err(InboundError::Full),
                Err(crate::y2_buffer::TrySendError::Closed) => Err(InboundError::Closed),
                Err(crate::y2_buffer::TrySendError::TooLarge) => Err(InboundError::TooLarge),
            },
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

pub type StreamHandler = Arc<dyn Fn(PipeStream) + Send + Sync>;

#[cfg(feature = "wstp-diagnostics")]
static DIAG_BYTES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
pub struct WstpHandler {
    on_stream: StreamHandler,
    queue_capacity: usize,
    max_message: usize,
    max_sessions: usize,
    active_sessions: Arc<AtomicUsize>,
}

impl std::fmt::Debug for WstpHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WstpHandler").finish_non_exhaustive()
    }
}

impl WstpHandler {
    pub fn new(on_stream: StreamHandler) -> Self {
        Self {
            on_stream,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            max_message: DEFAULT_MAX_MESSAGE,
            max_sessions: 64,
            active_sessions: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_limits(mut self, queue_capacity: usize, max_message: usize) -> Self {
        self.queue_capacity = queue_capacity;
        self.max_message = max_message;
        self
    }

    /// Cap simultaneous Engine.IO sessions (applied at on_connect, the
    /// earliest server-side point). Excess sessions are closed at once.
    ///
    /// Bound resource notes (W4): the inbound adapter queue is bounded by
    /// `queue_capacity`; `on_binary` uses `try_send` and closes the socket with
    /// `DisconnectReason::TransportError` on Full/closed rather than dropping
    /// bytes or growing without bound. The outbound pump retries a full
    /// engineioxide internal queue while the socket is open (2 ms cadence,
    /// bounded by socket lifetime) and exits promptly on close, so memory is
    /// bounded and cleanup does not linger on dead transports.
    pub fn with_max_sessions(mut self, max_sessions: usize) -> Self {
        self.max_sessions = max_sessions.max(1);
        self
    }

    pub fn active_sessions(&self) -> usize {
        self.active_sessions.load(Ordering::SeqCst)
    }
}

impl EngineIoHandler for WstpHandler {
    type Data = SessionData;

    fn on_connect(self: Arc<Self>, socket: Arc<Socket<SessionData>>) {
        let active = self.active_sessions.fetch_add(1, Ordering::SeqCst) + 1;
        if active > self.max_sessions {
            // Rejected: no permit is issued, counter balanced here and
            // on_disconnect will find no permit to drop (no double
            // decrement).
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            socket.close(DisconnectReason::TransportError);
            return;
        }
        *socket.data.permit.lock().unwrap_or_else(|p| p.into_inner()) = Some(SessionPermit {
            counter: self.active_sessions.clone(),
        });
        #[cfg(feature = "y2-bounded-receive")]
        let (in_tx, in_rx, _y2_budget) =
            crate::y2_buffer::pair(self.queue_capacity, self.max_message);
        #[cfg(not(feature = "y2-bounded-receive"))]
        let (in_tx, in_rx) = mpsc::channel::<Bytes>(self.queue_capacity);
        let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(self.queue_capacity);
        *socket
            .data
            .inbound
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(InTx::from(in_tx));

        // Create the stream before the pump so the pump can observe the
        // stream's shutdown notification and drain the outbound queue
        // before closing (W8: the old separate task closed the socket on
        // notify, dropping queued frames).
        let (drained_tx, drained_rx) = oneshot::channel::<Result<(), String>>();
        // Session token: abnormal disconnect/parent abort cancels it; the
        // relay/yamux driver/relay select on it and stop their tasks.  The
        // same token is stored on the stream the app handler receives, so the
        // WSTP relay/yamux path cancels with the Engine.IO disconnect.
        let session_token = tokio_util::sync::CancellationToken::new();
        let mut stream = PipeStream::new_with_drained(
            in_rx,
            out_tx,
            self.max_message,
            Some(Box::pin(drained_rx)),
        );
        stream.set_session_token(session_token.clone());
        {
            let mut token_guard = socket
                .data
                .token
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            *token_guard = session_token.clone();
        }
        #[cfg(feature = "wstp-diagnostics")]
        {
            let (y2_bytes, y2_entries) =
                crate::y2_buffer::budget_for(self.queue_capacity, self.max_message);
            eprintln!("[DIAG] session queue_capacity={} max_message={} y2_budget_bytes={} y2_entries={} (engine buffers set at router: max_buffer_size=128, max_payload=1MiB)",
                     self.queue_capacity, self.max_message, y2_bytes, y2_entries);
        }
        let shutdown = stream.shutdown_notify();

        // Outbound pump: adapter writes -> engineioxide binary emit.
        // engineioxide only exposes try-reserve for its internal queue;
        // on Full we retry the same message after a short delay rather
        // than dropping it (documented E0 limitation, see docs/wstp-e0).
        // On stream drop, drain with a bounded grace; close the socket
        // only after the queue drains or the deadline expires (W8).
        let sock = socket.clone();
        #[cfg(feature = "engineio-fork")]
        let gc_secs = {
            let secs = std::env::var("WSTP_GC_DEADLINE_SEC")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|v| (1..=600).contains(v))
                .unwrap_or(10);
            sock.gc_trace(&format!("GC_SESSION deadline_s={secs}"));
            secs
        };
        tokio::spawn(async move {
            let drained_tx = drained_tx;
            let notified = shutdown.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            let mut draining = false;
            let mut drain_deadline = std::time::Instant::now();
            let mut pending: Option<Bytes> = None;
            loop {
                if draining && std::time::Instant::now() >= drain_deadline {
                    tracing::debug!(
                        target = "wstp-engine",
                        "outbound drain deadline; closing socket with queued frames"
                    );
                    #[cfg(feature = "engineio-fork")]
                    sock.gc_trace("GC_OUTBOUND_TIMEOUT");
                    sock.close(DisconnectReason::TransportClose);
                    return;
                }
                let msg = match pending.take() {
                    Some(m) => m,
                    None => {
                        if draining {
                            let remaining =
                                drain_deadline.saturating_duration_since(std::time::Instant::now());
                            match tokio::time::timeout(remaining, out_rx.recv()).await {
                                Ok(Some(m)) => m,
                                Ok(None) => {
                                    // Queue drained: every frame was emitted
                                    // to engineioxide.  Report completion so
                                    // PipeStream::poll_shutdown does not
                                    // return early; the cleanup wait below
                                    // is only for the peer/transport close.
                                    let _ = drained_tx.send(Ok(()));
                                    // Queue drained. This bounded cleanup
                                    // deadline is NOT proof of delivery:
                                    // delivery is proven end-to-end by
                                    // final-data/hash tests and by the peer
                                    // closing after receiving the drained
                                    // frames. The deadline only bounds
                                    // cleanup when the peer never closes.
                                    #[cfg(feature = "engineio-fork")]
                                    {
                                        let start = std::time::Instant::now();
                                        let result = sock
                                            .close_with_outcome(
                                                DisconnectReason::TransportClose,
                                                Duration::from_secs(gc_secs),
                                            )
                                            .await;
                                        let us = start.elapsed().as_micros();
                                        sock.gc_trace(&format!(
                                            "GC_OUTCOME value={result:?} tasks={}",
                                            tokio::runtime::Handle::current()
                                                .metrics()
                                                .num_alive_tasks()
                                        ));
                                        match result.legacy() {
                                            Ok(()) => sock
                                                .gc_trace(&format!("GC_RESULT_OK elapsed_us={us}")),
                                            Err(err) => sock.gc_trace(&format!(
                                                "GC_RESULT_ERR reason={err:?} elapsed_us={us}"
                                            )),
                                        }
                                        return;
                                    }
                                    #[cfg(not(feature = "engineio-fork"))]
                                    {
                                        let cleanup_deadline = tokio::time::Instant::now()
                                            + std::time::Duration::from_secs(10);
                                        let wait = tokio::time::sleep_until(cleanup_deadline);
                                        tokio::pin!(wait);
                                        tokio::select! {
                                            _ = sock.closed() => return,
                                            _ = wait => {
                                                sock.close(DisconnectReason::TransportClose);
                                                return;
                                            }
                                        }
                                    }
                                }
                                Err(_) => {
                                    #[cfg(feature = "engineio-fork")]
                                    sock.gc_trace("GC_OUTBOUND_TIMEOUT");
                                    sock.close(DisconnectReason::TransportClose);
                                    return;
                                }
                            }
                        } else {
                            tokio::select! {
                                biased;
                                _ = sock.closed() => {
                                    #[cfg(feature = "engineio-fork")]
                                    sock.gc_trace("GC_PUMP_SOCKET_CLOSED");
                                    return;
                                }
                                _ = &mut notified => {
                                    #[cfg(feature = "engineio-fork")]
                                    sock.gc_trace("GC_OUTBOUND_START");
                                    draining = true;
                                    drain_deadline =
                                        std::time::Instant::now() + OUTBOUND_DRAIN_GRACE;
                                    continue;
                                }
                                m = out_rx.recv() => match m {
                                    Some(m) => m,
                                    None => {
                                        // Channel closed without the drain
                                        // notification: drain (should be empty)
                                        // then wait for the peer close as above.
                                        #[cfg(feature = "engineio-fork")]
                                        sock.gc_trace("GC_OUTBOUND_START");
                                        draining = true;
                                        drain_deadline =
                                            std::time::Instant::now() + std::time::Duration::from_secs(10);
                                        continue;
                                    }
                                },
                            }
                        }
                    }
                };
                match sock.emit_binary(msg.clone()) {
                    Ok(()) => continue,
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        // Retain the frame and retry; when not draining,
                        // also observe shutdown so a queued frame does not
                        // delay the drain transition. The loop-top deadline
                        // bounds draining (including this retry).
                        pending = Some(msg);
                        if draining {
                            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                        } else {
                            tokio::select! {
                                biased;
                                _ = sock.closed() => {
                                    #[cfg(feature = "engineio-fork")]
                                    sock.gc_trace("GC_PUMP_SOCKET_CLOSED");
                                    return;
                                }
                                _ = &mut notified => {
                                    #[cfg(feature = "engineio-fork")]
                                    sock.gc_trace("GC_OUTBOUND_START");
                                    draining = true;
                                    drain_deadline =
                                        std::time::Instant::now() + OUTBOUND_DRAIN_GRACE;
                                }
                                _ = tokio::time::sleep(std::time::Duration::from_millis(2)) => {}
                            }
                        }
                    }
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        #[cfg(feature = "engineio-fork")]
                        sock.gc_trace("GC_PUMP_EMIT_CLOSED");
                        return;
                    }
                }
            }
        });

        (self.on_stream)(stream);
    }

    fn on_disconnect(&self, socket: Arc<Socket<SessionData>>, _reason: DisconnectReason) {
        // Permit drop performs the single decrement (RAII). Rejected
        // sessions have no permit here, so no double decrement.
        let _permit = socket
            .data
            .permit
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        drop(_permit);
        // Abnormal/engine.IO disconnect: cancel the session token so the
        // relay/yamux driver/relay and their tasks stop promptly.  Normal
        // stream EOF does not call on_disconnect (the Engine.IO socket stays
        // open), so a half-close does not cancel the session.
        socket
            .data
            .token
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancel();
        if let Some(tx) = socket
            .data
            .inbound
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            drop(tx);
        }
    }

    fn on_message(self: &Arc<Self>, _msg: Str, socket: Arc<Socket<SessionData>>) {
        // Plaintext (non-binary) messages are not part of the byte stream.
        socket.close(DisconnectReason::PacketParsingError);
    }

    fn on_binary(self: &Arc<Self>, data: Bytes, socket: Arc<Socket<SessionData>>) {
        if data.len() > self.max_message {
            // Oversized message rejected before queueing (fail-closed).
            socket.close(DisconnectReason::PacketParsingError);
            return;
        }
        #[cfg(feature = "wstp-diagnostics")]
        let _ = DIAG_BYTES.fetch_add(data.len(), Ordering::Relaxed);
        let guard = socket
            .data
            .inbound
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => match tx.try_send(data) {
                Ok(()) => {}
                Err(InboundError::Full) => {
                    #[cfg(feature = "wstp-diagnostics")]
                    eprintln!(
                        "[DIAG on_binary] FULL queue_capacity={} cum_bytes={}",
                        self.queue_capacity,
                        DIAG_BYTES.load(Ordering::Relaxed)
                    );
                    drop(guard);
                    socket.close(DisconnectReason::TransportError);
                }
                Err(InboundError::Closed) => {
                    #[cfg(feature = "wstp-diagnostics")]
                    eprintln!(
                        "[DIAG on_binary] CLOSED queue_capacity={} cum_bytes={}",
                        self.queue_capacity,
                        DIAG_BYTES.load(Ordering::Relaxed)
                    );
                    drop(guard);
                    socket.close(DisconnectReason::TransportError);
                }
                #[cfg(feature = "y2-bounded-receive")]
                Err(InboundError::TooLarge) => {
                    // Fail closed: a single frame larger than the byte budget
                    // can never be buffered; drop the session instead of
                    // growing without bound.
                    drop(guard);
                    socket.close(DisconnectReason::PacketParsingError);
                }
            },
            None => {
                drop(guard);
                socket.close(DisconnectReason::TransportError);
            }
        }
    }
}

/// Validate an operator-supplied Engine.IO HTTP path. Returns the
/// canonical form (trailing slash stripped). Rejects relative paths,
/// queries/fragments, backslashes, whitespace/control characters,
/// empty segments and dot segments — paths are routing configuration,
/// never a place to smuggle authority changes.
pub fn validate_engine_path(path: &str) -> Result<String, String> {
    if path.is_empty() || !path.starts_with('/') {
        return Err(format!("engine path must start with '/': {path:?}"));
    }
    if path.len() < 2 {
        return Err("engine path must not be '/'".into());
    }
    if path.contains(['?', '#', '\\']) || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "engine path contains forbidden characters: {path:?}"
        ));
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("engine path must not be '/'".into());
    }
    for seg in trimmed.strip_prefix('/').unwrap_or(trimmed).split('/') {
        if seg.is_empty() {
            return Err(format!("engine path contains empty segment: {path:?}"));
        }
        if seg == "." || seg == ".." {
            return Err(format!("engine path contains dot segment: {path:?}"));
        }
    }
    Ok(trimmed.to_string())
}

/// Build an axum router serving Engine.IO at `path` (default /engine.io)
/// with explicit transport selection.
pub fn router(
    handler: Arc<WstpHandler>,
    transports: Vec<engineioxide::TransportType>,
    max_buffer_size: usize,
) -> axum::Router {
    router_with_path(handler, transports, max_buffer_size, None)
}

/// Like `router`, with an explicit Engine.IO HTTP path (validated).
/// `None` keeps the upstream default `/engine.io`.
pub fn router_with_path(
    handler: Arc<WstpHandler>,
    transports: Vec<engineioxide::TransportType>,
    max_buffer_size: usize,
    req_path: Option<&str>,
) -> axum::Router {
    let mut cfg = engineioxide::config::EngineIoConfig::builder()
        .max_buffer_size(max_buffer_size)
        .max_payload(1024 * 1024);
    if let Some(p) = req_path {
        let canonical = validate_engine_path(p).expect("validated engine path");
        cfg = cfg.req_path(canonical);
    }
    cfg = cfg.transports_array(transports);
    let layer = engineioxide::layer::EngineIoLayer::from_config(handler, cfg.build());
    axum::Router::new()
        .route("/", axum::routing::get(|| async { "wstp-e0" }))
        .layer(layer)
}

trait TransportsArray {
    fn transports_array(self, t: Vec<engineioxide::TransportType>) -> Self;
}
impl TransportsArray for engineioxide::config::EngineIoConfigBuilder {
    fn transports_array(self, t: Vec<engineioxide::TransportType>) -> Self {
        let mut bits: u8 = 0;
        for x in &t {
            bits |= *x as u8;
        }
        // EngineIoConfigBuilder::transports takes an array; use field via clone trick:
        // builder.transports() requires const N, so handle the two E0 cases.
        match bits {
            x if x == engineioxide::TransportType::Websocket as u8 => {
                self.transports([engineioxide::TransportType::Websocket])
            }
            x if x == engineioxide::TransportType::Polling as u8 => {
                self.transports([engineioxide::TransportType::Polling])
            }
            _ => self.transports([
                engineioxide::TransportType::Polling,
                engineioxide::TransportType::Websocket,
            ]),
        }
    }
}
