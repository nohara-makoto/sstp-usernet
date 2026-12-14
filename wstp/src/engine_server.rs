//! Engine.IO v4 server side (upstream engineioxide, unmodified) bridged to
//! the ordered byte-stream adapter of `adapter.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use engineioxide::handler::EngineIoHandler;
use engineioxide::socket::DisconnectReason;
use engineioxide::{Socket, Str};
use tokio::sync::mpsc;

use crate::adapter::{PipeStream, DEFAULT_MAX_MESSAGE, DEFAULT_QUEUE_CAPACITY};

/// Per-socket state: sender feeding the adapter's read side.
#[derive(Debug, Default)]
pub struct SessionData {
    pub inbound: Mutex<Option<mpsc::Sender<Bytes>>>,
}

pub type StreamHandler = Arc<dyn Fn(PipeStream) + Send + Sync>;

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
            self.active_sessions.fetch_sub(1, Ordering::SeqCst);
            socket.close(DisconnectReason::TransportError);
            return;
        }
        let (in_tx, in_rx) = mpsc::channel::<Bytes>(self.queue_capacity);
        let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(self.queue_capacity);
        *socket
            .data
            .inbound
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(in_tx);

        // Outbound pump: adapter writes -> engineioxide binary emit.
        // engineioxide only exposes try-reserve for its internal queue;
        // on Full we retry the same message after a short delay rather
        // than dropping it (documented E0 limitation, see docs/wstp-e0).
        let sock = socket.clone();
        tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let data = msg;
                loop {
                    match sock.emit_binary(data.clone()) {
                        Ok(()) => break,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
            }
        });

        let stream = PipeStream::new(in_rx, out_tx, self.max_message);
        (self.on_stream)(stream);
    }

    fn on_disconnect(&self, socket: Arc<Socket<SessionData>>, _reason: DisconnectReason) {
        self.active_sessions.fetch_sub(1, Ordering::SeqCst);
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
        let guard = socket
            .data
            .inbound
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => match tx.try_send(data) {
                Ok(()) => {}
                Err(_) => {
                    // Backpressure cannot be applied from this sync
                    // callback: fail closed instead of dropping bytes.
                    drop(guard);
                    socket.close(DisconnectReason::TransportError);
                }
            },
            None => {
                drop(guard);
                socket.close(DisconnectReason::TransportError);
            }
        }
    }
}

/// Build an axum router serving Engine.IO at `path` (default /engine.io)
/// with explicit transport selection.
pub fn router(
    handler: Arc<WstpHandler>,
    transports: Vec<engineioxide::TransportType>,
    max_buffer_size: usize,
) -> axum::Router {
    let mut cfg = engineioxide::config::EngineIoConfig::builder()
        .max_buffer_size(max_buffer_size)
        .max_payload(1024 * 1024);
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
