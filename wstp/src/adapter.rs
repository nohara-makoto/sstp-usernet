//! Ordered byte-stream adapter over a message transport.
//!
//! Engine.IO is message-oriented; rustls needs a reliable ordered byte
//! stream. `PipeStream` adapts an mpsc channel of binary messages to
//! `AsyncRead`/`AsyncWrite`:
//! - message boundaries are not preserved on read (coalescing allowed),
//!   and write chunks become messages (splitting allowed) - TLS record
//!   boundaries are never tied to message boundaries;
//! - an **empty message is skipped, never treated as EOF** (a zero-byte
//!   `poll_read` result would be misread as EOF by callers);
//! - the channel is bounded: `poll_write` applies backpressure by
//!   returning `Pending` when full, never silently dropping bytes;
//! - a write larger than `max_message` is a hard error (fail-closed),
//!   checked before the message enters the queue;
//! - `poll_flush` completes any pending reserved write before reporting
//!   success; `poll_shutdown` drops the sender so the peer observes EOF
//!   after all queued messages (this is what lets tokio-rustls deliver
//!   close_notify through the adapter);
//! - channel close = EOF on read / BrokenPipe on write. Abrupt transport
//!   loss surfaces as channel close too; distinguishing transport-error
//!   from clean EOF is the pump layer's job (it closes the channel only
//!   on transport end, and TLS close_notify verification remains
//!   rustls's responsibility above this adapter).
//! - With the `y2-bounded-receive` feature the read source can be a
//!   `y2_buffer::Rx` whose queue is bounded by BYTES (not just entries).
//!   The reader keeps the last partially-consumed message alive in a
//!   pending slot, so the budget is released only when the LAST byte of a
//!   message has been copied out; unconsumed bytes remain charged.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, oneshot};

// Bounded Engine.IO message-channel capacity. Candidate default: 256.
// 512 is a high-load comparison and 4096 is experimental only; neither is
// claimed to fix the root cause (see P1: the inbound callback cannot apply
// async backpressure in the pinned upstream API, so a larger queue only
// postpones the full-channel close to a larger transfer). External capacity
// limits (clients, flows, ICMP/UDP) are unchanged.
//
// With the `y2-bounded-receive` feature this constant is only the entry
// floor used to size the byte budget (y2_buffer::budget_for); the binding
// bound becomes the byte budget, and the entry guard is raised to
// MIN_RECEIVE_ENTRIES (8192), so the legacy 256-entry cap never fires
// first.
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;
pub const DEFAULT_MAX_MESSAGE: usize = 64 * 1024;

/// Completion receiver filled by the outbound pump when its queue has
/// drained. Factored out to keep the nested pinned-oneshot type out of
/// the `PipeStream` field and `new_with_drained` signatures.
type DrainReceiver = Pin<Box<oneshot::Receiver<Result<(), String>>>>;

/// One queued message on the read side.
///
/// `Bounded` carries the Y2 budget permits; it must stay alive (not be
/// copied into a scratch buffer) until the reader has consumed every byte,
/// otherwise the byte budget would be released early.
#[derive(Debug)]
enum Receive {
    Plain(Bytes),
    #[cfg(feature = "y2-bounded-receive")]
    Bounded(crate::y2_buffer::QueuedBytes),
}

impl Receive {
    fn len(&self) -> usize {
        match self {
            Receive::Plain(b) => b.len(),
            #[cfg(feature = "y2-bounded-receive")]
            Receive::Bounded(b) => b.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes in `[off, off+n)`; the caller must have checked `n <= len-off`.
    fn chunk(&self, off: usize, n: usize) -> &[u8] {
        match self {
            Receive::Plain(b) => &b[off..off + n],
            #[cfg(feature = "y2-bounded-receive")]
            Receive::Bounded(b) => &b.bytes()[off..off + n],
        }
    }
}

/// Read source for `PipeStream`.
pub enum Inbound {
    Mpsc(mpsc::Receiver<Bytes>),
    #[cfg(feature = "y2-bounded-receive")]
    Y2(crate::y2_buffer::Rx),
}

impl Inbound {
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<Receive>> {
        match self {
            Inbound::Mpsc(rx) => match rx.poll_recv(cx) {
                Poll::Ready(msg) => Poll::Ready(msg.map(Receive::Plain)),
                Poll::Pending => Poll::Pending,
            },
            #[cfg(feature = "y2-bounded-receive")]
            Inbound::Y2(rx) => match rx.poll_recv(cx) {
                Poll::Ready(msg) => Poll::Ready(msg.map(Receive::Bounded)),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl From<mpsc::Receiver<Bytes>> for Inbound {
    fn from(rx: mpsc::Receiver<Bytes>) -> Self {
        Inbound::Mpsc(rx)
    }
}

#[cfg(feature = "y2-bounded-receive")]
impl From<crate::y2_buffer::Rx> for Inbound {
    fn from(rx: crate::y2_buffer::Rx) -> Self {
        Inbound::Y2(rx)
    }
}

type PermitFuture = std::pin::Pin<
    Box<
        dyn std::future::Future<
                Output = Result<mpsc::OwnedPermit<Bytes>, mpsc::error::SendError<()>>,
            > + Send,
    >,
>;

pub struct PipeStream {
    drop_signal: Option<tokio::sync::watch::Sender<()>>,
    shutdown_notify: std::sync::Arc<tokio::sync::Notify>,
    rx: Inbound,
    tx: Option<std::sync::Arc<mpsc::Sender<Bytes>>>,
    pending_permit: Option<PermitFuture>,
    pending_write: Option<Bytes>,
    /// Message being consumed by the reader, plus the offset already copied
    /// out.  Kept alive (and budget-charged) until the LAST byte is read.
    pending: Option<Receive>,
    pending_off: usize,
    max_message: usize,
    write_closed: bool,
    /// Filled by the outbound pump when its queue has drained and every
    /// frame has been emitted.  `poll_shutdown` waits for this so it does
    /// not report success while the pump still holds accepted frames.
    drained: Option<DrainReceiver>,
    /// Session cancellation token (abnormal/parent drop).  Set by the server
    /// or client when the session is created; the relay/yamux driver selects
    /// on it so an abnormal Engine.IO/transport close terminates the session
    /// tasks instead of waiting for a peer close or idle timeout.
    session_token: tokio_util::sync::CancellationToken,
}

impl PipeStream {
    // Only the stream owns the sender. Its destruction wakes all subscribers,
    // including those first polled after Drop. Write shutdown leaves it alive.
    pub(crate) fn subscribe_drop(&mut self) -> tokio::sync::watch::Receiver<()> {
        self.drop_signal
            .get_or_insert_with(|| tokio::sync::watch::channel(()).0)
            .subscribe()
    }

    pub fn new(rx: impl Into<Inbound>, tx: mpsc::Sender<Bytes>, max_message: usize) -> Self {
        Self::new_with_drained(rx, tx, max_message, None)
    }

    /// Create a stream that reports drain completion to `poll_shutdown`.
    ///
    /// `drained` is filled by the outbound pump once its queue is empty and
    /// every frame has been emitted.  If it is `None`, `poll_shutdown`
    /// keeps the previous behaviour (returning after dropping the sender).
    pub fn new_with_drained(
        rx: impl Into<Inbound>,
        tx: mpsc::Sender<Bytes>,
        max_message: usize,
        drained: Option<DrainReceiver>,
    ) -> Self {
        Self {
            drop_signal: None,
            shutdown_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            rx: rx.into(),
            tx: Some(std::sync::Arc::new(tx)),
            pending_permit: None,
            pending_write: None,
            pending: None,
            pending_off: 0,
            max_message,
            write_closed: false,
            drained,
            session_token: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// Create a connected in-memory pair (each direction bounded).
    pub fn pair(capacity: usize, max_message: usize) -> (PipeStream, PipeStream) {
        let (a_tx, b_rx) = mpsc::channel(capacity);
        let (b_tx, a_rx) = mpsc::channel(capacity);
        (
            PipeStream::new(a_rx, a_tx, max_message),
            PipeStream::new(b_rx, b_tx, max_message),
        )
    }

    pub fn sender(&self) -> Option<std::sync::Arc<mpsc::Sender<Bytes>>> {
        self.tx.clone()
    }

    /// Notified when this stream is dropped (session/task end). Pump
    /// tasks select on this to exit promptly instead of lingering on
    /// dead transports (FD/task reclamation).
    pub fn shutdown_notify(&self) -> std::sync::Arc<tokio::sync::Notify> {
        self.shutdown_notify.clone()
    }

    /// Session cancellation token for this stream.  The session owner sets it
    /// before the stream is handed to the relay/driver; the pump/driver select
    /// on it so abnormal disconnect or parent cancellation is propagated to
    /// every session task.
    pub fn session_token(&self) -> tokio_util::sync::CancellationToken {
        self.session_token.clone()
    }

    pub fn set_session_token(&mut self, token: tokio_util::sync::CancellationToken) {
        self.session_token = token;
    }

    fn poll_complete_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(mut fut) = self.pending_permit.take() else {
            return Poll::Ready(Ok(()));
        };
        match fut.as_mut().poll(cx) {
            Poll::Ready(Ok(permit)) => {
                if let Some(data) = self.pending_write.take() {
                    permit.send(data);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(_)) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "message channel closed",
            ))),
            Poll::Pending => {
                self.pending_permit = Some(fut);
                Poll::Pending
            }
        }
    }
}

impl AsyncRead for PipeStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if let Some(msg) = self.pending.as_ref() {
                let avail = msg.len() - self.pending_off;
                let n = avail.min(buf.remaining());
                if n == 0 {
                    // Reader buffer full; the pending message stays charged.
                    return Poll::Ready(Ok(()));
                }
                let total = msg.len();
                buf.put_slice(msg.chunk(self.pending_off, n));
                self.pending_off += n;
                if self.pending_off == total {
                    // Last byte consumed: only now is the message (and its
                    // Y2 budget permits) released.
                    self.pending = None;
                    self.pending_off = 0;
                }
                return Poll::Ready(Ok(()));
            }
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(msg)) => {
                    if msg.is_empty() {
                        // Empty messages carry no bytes; they must NOT be
                        // surfaced as a zero-byte read (EOF). Skip them.
                        continue;
                    }
                    if msg.len() > self.max_message {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "message exceeds max_message",
                        )));
                    }
                    self.pending = Some(msg);
                    self.pending_off = 0;
                    // Loop to serve the newly queued message (also covers
                    // the read buffer being full after the chunk above).
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())), // EOF
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl AsyncWrite for PipeStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write_closed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write after shutdown",
            )));
        }
        if buf.len() > self.max_message {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "write exceeds max_message",
            )));
        }
        // Cancellation safety: if a previous poll_write went Pending
        // with a different buffer, the pending bytes belong to that
        // earlier write. Presenting a new buffer must fail loudly
        // instead of sending the old bytes and reporting success for
        // the new buffer.
        if let Some(pending) = self.pending_write.as_ref() {
            if pending.as_ref() != buf {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "poll_write buffer changed while a previous write is pending",
                )));
            }
        }
        let tx = match self.tx.as_ref() {
            Some(tx) => tx.clone(),
            None => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "message channel closed",
                )));
            }
        };
        if self.pending_permit.is_none() && self.pending_write.is_none() {
            match tx.try_send(Bytes::copy_from_slice(buf)) {
                Ok(()) => return Poll::Ready(Ok(buf.len())),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.pending_write = Some(Bytes::copy_from_slice(buf));
                    self.pending_permit = Some(Box::pin((*tx).clone().reserve_owned()));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "message channel closed",
                    )));
                }
            }
        }
        match self.poll_complete_pending(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(buf.len())),
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_closed && self.tx.is_none() && self.pending_permit.is_none() {
            return Poll::Ready(Ok(()));
        }
        self.poll_complete_pending(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Complete any pending write first, then drop the sender. Dropping
        // the sender alone makes the outbound pump's `recv()` return None,
        // and the pump used to close the transport immediately, discarding
        // queued frames (large-transfer tail loss). Notify the pump so it
        // drains the remaining queue before closing; the drain is bounded
        // and emits each frame once, with no retry of ambiguous frames.
        match self.poll_complete_pending(cx) {
            Poll::Ready(Ok(())) => {
                self.write_closed = true;
                self.tx = None;
                self.shutdown_notify.notify_waiters();
                // The sender is dropped above, so the pump can drain the
                // queue.  Wait for its completion instead of returning Ok:
                // returning early would tell the caller the accepted data
                // was sent while the pump still holds it.
                match self.drained.as_mut() {
                    None => Poll::Ready(Ok(())),
                    Some(rx) => match rx.as_mut().poll(cx) {
                        Poll::Ready(Ok(Ok(()))) => {
                            self.drained = None;
                            Poll::Ready(Ok(()))
                        }
                        Poll::Ready(Ok(Err(reason))) => {
                            self.drained = None;
                            Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                format!("outbound drain incomplete: {reason}"),
                            )))
                        }
                        Poll::Ready(Err(_)) => {
                            // Pump ended without draining (abort/transport
                            // close): fail closed rather than report success.
                            self.drained = None;
                            Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "outbound pump ended before drain completion",
                            )))
                        }
                        Poll::Pending => Poll::Pending,
                    },
                }
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        self.shutdown_notify.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;
    use tokio::io::ReadBuf;
    use tokio::sync::{mpsc, oneshot};

    fn cx() -> Context<'static> {
        Context::from_waker(Waker::noop())
    }

    #[tokio::test]
    async fn poll_shutdown_waits_for_pump_drain() {
        let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(4);
        let (_in_tx, in_rx) = mpsc::channel::<Bytes>(4);
        let (drained_tx, drained_rx) = oneshot::channel::<Result<(), String>>();
        let (gate_tx, gate_rx) = oneshot::channel::<()>();

        // Outbound pump: take the frame, wait for the gate, then report that
        // its queue is drained and every frame was emitted.
        let pump = tokio::spawn(async move {
            let _frame = out_rx.recv().await;
            let _ = gate_rx.await;
            let _ = drained_tx.send(Ok(()));
        });

        let mut stream =
            PipeStream::new_with_drained(in_rx, out_tx, 1024, Some(Box::pin(drained_rx)));
        let mut cx = cx();
        assert!(matches!(
            Pin::new(&mut stream).poll_write(&mut cx, b"hello"),
            Poll::Ready(Ok(5))
        ));

        // While the pump is gated, shutdown must not report success.
        assert!(matches!(
            Pin::new(&mut stream).poll_shutdown(&mut cx),
            Poll::Pending
        ));

        // Release the pump; drain completion lets shutdown complete.
        gate_tx.send(()).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), pump)
            .await
            .expect("pump should report drain completion");
        assert!(matches!(
            Pin::new(&mut stream).poll_shutdown(&mut cx),
            Poll::Ready(Ok(()))
        ));
    }

    #[test]
    fn pipe_queue_full_backpressure_then_retry_preserves_order() {
        let (mut a, mut b) = PipeStream::pair(2, 1024);
        let mut cx = cx();
        let mut buf = [0u8; 16];

        // Fill the bounded queue (capacity 2).
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"one"),
            Poll::Ready(Ok(3))
        ));
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"two"),
            Poll::Ready(Ok(3))
        ));
        // Full: must Pending (backpressure), not drop or allocate unboundedly.
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"three"),
            Poll::Pending
        ));

        // Drain two from the peer.
        let mut rb = ReadBuf::new(&mut buf);
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"one");
        rb.clear();
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"two");

        // The retained third write completes after space, in order.
        // The retained third write ("three", 5 bytes) completes after space.
        match Pin::new(&mut a).poll_write(&mut cx, b"three") {
            Poll::Ready(Ok(n)) => assert_eq!(n, 5),
            other => panic!("third write retry = {other:?}"),
        }
        rb.clear();
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"three");
    }

    #[test]
    fn pipe_oversized_write_fails_before_queueing() {
        let (mut a, mut b) = PipeStream::pair(4, 8);
        let mut cx = cx();
        let err = match Pin::new(&mut a).poll_write(&mut cx, &[0u8; 9]) {
            Poll::Ready(Err(e)) => e,
            _ => panic!("oversized write must fail before queueing"),
        };
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

        // The queue remains usable and ordered after the rejected write.
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"12345678"),
            Poll::Ready(Ok(8))
        ));
        let mut buf = [0u8; 16];
        let mut rb = ReadBuf::new(&mut buf);
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"12345678");
    }

    #[test]
    fn pipe_shutdown_drains_then_eof_and_write_fails() {
        let (mut a, mut b) = PipeStream::pair(4, 1024);
        let mut cx = cx();
        let mut buf = [0u8; 16];

        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"one"),
            Poll::Ready(Ok(3))
        ));
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"two"),
            Poll::Ready(Ok(3))
        ));
        assert!(matches!(
            Pin::new(&mut a).poll_shutdown(&mut cx),
            Poll::Ready(Ok(()))
        ));
        // Write-after-shutdown is a clean error, not a lost send.
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"x"),
            Poll::Ready(Err(_))
        ));

        // Peer drains queued messages, then observes a clean EOF.
        let mut got = Vec::new();
        loop {
            let mut rb = ReadBuf::new(&mut buf);
            match Pin::new(&mut b).poll_read(&mut cx, &mut rb) {
                Poll::Ready(Ok(())) => {
                    if rb.filled().is_empty() {
                        break;
                    }
                    got.extend_from_slice(rb.filled());
                }
                Poll::Ready(Err(e)) => panic!("read error: {e}"),
                Poll::Pending => panic!("unexpected pending while draining"),
            }
        }
        assert_eq!(got, b"onetwo");
    }

    #[test]
    fn pipe_shutdown_flushes_pending_write_before_eof() {
        let (mut a, mut b) = PipeStream::pair(2, 1024);
        let mut cx = cx();
        let mut buf = [0u8; 16];

        // Fill the queue, then start a write that must wait for space.
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"one"),
            Poll::Ready(Ok(3))
        ));
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"two"),
            Poll::Ready(Ok(3))
        ));
        assert!(matches!(
            Pin::new(&mut a).poll_write(&mut cx, b"three"),
            Poll::Pending
        ));

        // Shutdown must not complete/drop the sender while a write is pending.
        assert!(matches!(
            Pin::new(&mut a).poll_shutdown(&mut cx),
            Poll::Pending
        ));

        // Drain the two queued messages, then retry shutdown; the pending
        // write must be flushed before the peer observes EOF.
        let mut rb = ReadBuf::new(&mut buf);
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"one");
        rb.clear();
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"two");

        assert!(matches!(
            Pin::new(&mut a).poll_shutdown(&mut cx),
            Poll::Ready(Ok(()))
        ));
        // Pending data ("three") arrives before the clean EOF.
        rb.clear();
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"three");
        rb.clear();
        assert!(matches!(
            Pin::new(&mut b).poll_read(&mut cx, &mut rb),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(rb.filled(), b"");
    }

    #[tokio::test]
    async fn full_drop_signal_survives_write_shutdown() {
        let (mut a, _b) = PipeStream::pair(1, 100);
        let mut rx = a.subscribe_drop();
        let mut other = rx.clone();
        tokio::io::AsyncWriteExt::shutdown(&mut a).await.unwrap();
        assert_eq!(rx.has_changed().ok(), Some(false));
        drop(a);
        assert!(rx.changed().await.is_err());
        assert!(other.changed().await.is_err());
    }

    #[tokio::test]
    async fn pipe_drop_notifies_shutdown() {
        let (a, _b) = PipeStream::pair(1, 100);
        let notify = a.shutdown_notify();
        let notify2 = notify.clone();
        let task = tokio::spawn(async move { notify2.notified().await });
        // Ensure the waiter is registered before Drop calls notify_waiters
        // (notify_waiters does not store a permit for future waiters).
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(a);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("drop must notify shutdown")
            .expect("notified task");
    }

    /// R42 (review 8119989752): unit-level observation of the conflation
    /// point localized in the transport termination fixtures.  A write-side
    /// half-close (`poll_shutdown`) fires the SAME `shutdown_notify` that
    /// `Drop` uses, so a receive pump selecting on that Notify (the default
    /// client build, engine_client.rs) terminates on a local write shutdown
    /// even though the read path is still open: queued peer data and the
    /// peer's close_notify must remain readable after our write EOF.  The
    /// drop watch (`subscribe_drop`) is the only adapter signal separating
    /// write shutdown from full release (see
    /// `full_drop_signal_survives_write_shutdown`).  This records current
    /// default-build behavior only; no product change in this round.
    #[tokio::test]
    async fn write_shutdown_wakes_shutdown_notify_while_read_side_alive() {
        let (mut a, mut b) = PipeStream::pair(4, 1024);
        // Register the waiter before the shutdown, mirroring the pump's W9
        // pattern: notify_waiters stores no permit for late waiters.
        let notify = a.shutdown_notify();
        let waiter = tokio::spawn(async move {
            notify.notified().await;
            true
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        tokio::io::AsyncWriteExt::write_all(&mut a, b"one")
            .await
            .unwrap();
        tokio::io::AsyncWriteExt::shutdown(&mut a).await.unwrap();

        // Observation 1: the write-side shutdown wakes a shutdown_notify
        // waiter (the same Notify Drop fires) within the deadline.
        let woken = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("write shutdown must wake the shutdown_notify waiter")
            .expect("waiter task must join");
        assert!(woken, "waiter should observe the notify");

        // Observation 2: at that moment the peer read path is still alive:
        // queued data is delivered first and only then a clean EOF appears.
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), async {
            use tokio::io::AsyncReadExt;
            let mut buf = [0u8; 16];
            loop {
                let n = b.read(&mut buf).await.expect("peer read must not error");
                if n == 0 {
                    break; // clean EOF after all queued data
                }
                got.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("peer read path must finish within the deadline");
        assert_eq!(got, b"one");
    }

    /// R42 (review 8120358284): the boundary the previous round did NOT
    /// measure — the side that ended its WRITE side still fully receives
    /// normal data flowing in the opposite direction (its own receive
    /// path is unaffected by its local write shutdown), and the
    /// whole-pair normal release is observed separately: only after BOTH
    /// write sides shut down does the receive side see a clean EOF.
    /// Readiness is confirmed deterministically (the forward data is
    /// fully received BEFORE the shutdown, so the reverse data cannot be
    /// confused with it) and every open-ended await has a finite
    /// deadline. No sleep-based synchronization.
    #[tokio::test]
    async fn half_closed_writer_still_receives_reverse_data_then_clean_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut a, mut b) = PipeStream::pair(4, 1024);

        // Deterministic readiness: complete a normal forward exchange and
        // confirm b received it in full before any shutdown happens.
        tokio::time::timeout(Duration::from_secs(2), async {
            a.write_all(b"forward").await.expect("forward write");
            let mut pre = [0u8; 7];
            b.read_exact(&mut pre).await.expect("forward read");
            assert_eq!(&pre, b"forward");
        })
        .await
        .expect("forward exchange must complete within the deadline");

        // a ends ONLY its write side (half-close), like a client-side
        // shutdown after sending a request.
        a.shutdown().await.expect("write-side shutdown");

        // b sends normal data in the reverse direction AFTER a's write EOF.
        tokio::time::timeout(Duration::from_secs(2), b.write_all(b"reverse"))
            .await
            .expect("reverse write must complete within the deadline")
            .expect("reverse write");

        // THE boundary: a's own receive path must still be fully open after
        // its write shutdown — it receives the reverse data completely.
        let mut rev = [0u8; 7];
        tokio::time::timeout(Duration::from_secs(2), a.read_exact(&mut rev))
            .await
            .expect("a must still receive after its own write shutdown")
            .expect("reverse read");
        assert_eq!(&rev, b"reverse");

        // Whole-pair normal release, distinguished from the mid state
        // above: only after b also ends its write side does a observe a
        // clean EOF (Ok(0)), not an error and not before.
        b.shutdown().await.expect("peer write-side shutdown");
        let n = tokio::time::timeout(Duration::from_secs(2), async {
            let mut buf = [0u8; 16];
            a.read(&mut buf).await.expect("post-close read must be Ok")
        })
        .await
        .expect("clean EOF must arrive within the deadline");
        assert_eq!(n, 0, "whole-pair release is a clean EOF after all data");
    }
}
