//! smoltcp device and bounded flow buffers for C1.3.
//!
//! The device moves raw IPv4 packets between the TLS data path and the smoltcp
//! runner. Both queues are bounded and never block the smoltcp poll.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use tokio::sync::mpsc::{self, Permit};

/// Maximum size of one buffer item. Kept small so a slow application cannot
/// force a large allocation or an unbounded queue.
pub const FLOW_BUF_ITEM: usize = 8192;
/// Maximum number of queued items per direction per flow.
pub const FLOW_BUF_ITEMS: usize = 8;

/// A bounded queue of byte vectors with explicit backpressure.
///
/// The queue and the writer wakers share one mutex, so the full/space check and
/// waker registration are atomic with the runner's pop+wake. This removes the
/// lost-wakeup window of checking capacity under one lock and registering under
/// another. `reserve_push` either pushes (Ready) or registers the current waker
/// and returns Pending; it never returns Pending without a registered waker,
/// and the runner wakes wakers while holding the same lock.
pub(crate) struct BoundedQueue {
    inner: Mutex<BoundedInner>,
    cap: usize,
}

struct BoundedInner {
    queue: VecDeque<Vec<u8>>,
    writers: Vec<std::task::Waker>,
}

impl BoundedQueue {
    fn new(cap_items: usize) -> Self {
        Self {
            inner: Mutex::new(BoundedInner {
                queue: VecDeque::with_capacity(cap_items.min(FLOW_BUF_ITEMS)),
                writers: Vec::new(),
            }),
            cap: cap_items,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BoundedInner> {
        // Our code does not panic while holding this lock. Recover from poison
        // rather than lose the queue or panic in an I/O path.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Push if space, otherwise register `cx.waker()` under the same lock and
    /// return Pending. The data is dropped on Pending: the AsyncWrite caller
    /// retries with its original buffer, so accepted data is not discarded.
    /// Returning Pending without a registered waker is impossible.
    fn reserve_push(
        &self,
        data: Vec<u8>,
        cx: &std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), ()>> {
        let mut inner = self.lock();
        if inner.queue.len() < self.cap {
            inner.queue.push_back(data);
            return std::task::Poll::Ready(Ok(()));
        }
        if !inner.writers.iter().any(|w| w.will_wake(cx.waker())) {
            inner.writers.push(cx.waker().clone());
            if inner.writers.len() > 16 {
                // Multiple concurrent writers are not expected in the fronts;
                // bound the list to avoid unbounded growth under misuse.
                inner.writers.remove(0);
            }
        }
        drop(data);
        std::task::Poll::Pending
    }

    /// Pop the oldest item and wake all registered writers while holding the
    /// lock. A writer registered before this call is woken; a writer that
    /// arrives after the pop observes space in `reserve_push` and pushes
    /// without needing a wakeup.
    pub(crate) fn pop_and_wake(&self) -> Option<Vec<u8>> {
        let mut inner = self.lock();
        let data = inner.queue.pop_front();
        if data.is_some() {
            for w in &inner.writers {
                w.wake_by_ref();
            }
        }
        data
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.lock().queue.is_empty()
    }
}

/// Device that moves IPv4 packets between the TLS data path and smoltcp.
pub(crate) struct IpDevice {
    rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
    mtu: usize,
}

pub(crate) struct IpRxToken {
    pkt: Vec<u8>,
}

pub(crate) struct IpTxToken<'a> {
    permit: Permit<'a, Vec<u8>>,
}

impl IpDevice {
    pub(crate) fn new(rx: mpsc::Receiver<Vec<u8>>, tx: mpsc::Sender<Vec<u8>>, mtu: usize) -> Self {
        Self { rx, tx, mtu }
    }
}

impl Device for IpDevice {
    type RxToken<'a> = IpRxToken;
    type TxToken<'a> = IpTxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        // Reserve an outbound slot first so a full outbound queue cannot cause
        // an inbound packet to be silently discarded. If there is no inbound
        // packet, the permit is dropped and the capacity is released.
        let permit = self.tx.try_reserve().ok()?;
        let pkt = self.rx.try_recv().ok()?;
        Some((IpRxToken { pkt }, IpTxToken { permit }))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        let permit = self.tx.try_reserve().ok()?;
        Some(IpTxToken { permit })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

impl RxToken for IpRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.pkt)
    }
}

impl TxToken for IpTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buffer = vec![0u8; len];
        let r = f(&mut buffer);
        self.permit.send(buffer);
        r
    }
}

/// Shared per-flow state.
///
/// The runner owns the smoltcp socket and the `to_app` sender; the flow
/// handle owns the `to_app` receiver and the app->stack queue. Flags and
/// wakers are shared so a dropped/half-closed flow is observed without
/// pushing synchronization across the runner's synchronous processing loop.
pub(crate) struct FlowShared {
    pub to_app_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pub from_app: BoundedQueue,
    pub notify: Arc<tokio::sync::Notify>,
    pub read_closed: std::sync::atomic::AtomicBool,
    pub write_closed: std::sync::atomic::AtomicBool,
    pub send_closed: std::sync::atomic::AtomicBool,
    pub read_eof: std::sync::atomic::AtomicBool,
    pub abort: std::sync::atomic::AtomicBool,
    pub read_waker: Mutex<Option<std::task::Waker>>,
    pub last_activity: Mutex<tokio::time::Instant>,
    /// Application -> socket data has been handed to the TCP stack (queue and
    /// any runner-owned pending chunk are empty). Drives poll_flush.
    pub send_drained: AtomicBool,
    /// The runner has sent the FIN after an orderly shutdown.
    pub fin_sent: AtomicBool,
    /// The flow was aborted/errored before a clean shutdown completion.
    pub shutdown_error: AtomicBool,
    /// The peer FIN was observed (or TIME_WAIT/CLOSE was reached after a local
    /// FIN), so a later InvalidState/Closed is a clean completion, not a reset.
    pub peer_fin_seen: AtomicBool,
    /// The runner removed this flow; new writes must fail, reads see EOF/error.
    pub closed: AtomicBool,
    pub flush_waker: Mutex<Option<std::task::Waker>>,
    pub shutdown_waker: Mutex<Option<std::task::Waker>>,
}

impl FlowShared {
    pub(crate) fn new(notify: Arc<tokio::sync::Notify>, from_app_cap: usize) -> Self {
        Self {
            to_app_tx: Mutex::new(None),
            from_app: BoundedQueue::new(from_app_cap),
            notify,
            read_closed: std::sync::atomic::AtomicBool::new(false),
            write_closed: std::sync::atomic::AtomicBool::new(false),
            send_closed: std::sync::atomic::AtomicBool::new(false),
            read_eof: std::sync::atomic::AtomicBool::new(false),
            abort: std::sync::atomic::AtomicBool::new(false),
            read_waker: Mutex::new(None),
            last_activity: Mutex::new(tokio::time::Instant::now()),
            send_drained: AtomicBool::new(true),
            fin_sent: AtomicBool::new(false),
            shutdown_error: AtomicBool::new(false),
            peer_fin_seen: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            flush_waker: Mutex::new(None),
            shutdown_waker: Mutex::new(None),
        }
    }

    pub(crate) fn last_activity(&self) -> tokio::time::Instant {
        *self.last_activity.lock().unwrap()
    }

    pub(crate) fn set_last_activity(&self, now: tokio::time::Instant) {
        *self.last_activity.lock().unwrap() = now;
    }

    pub(crate) fn wake_read(&self) {
        if let Ok(guard) = self.read_waker.lock() {
            if let Some(w) = guard.as_ref() {
                w.wake_by_ref();
            }
        }
    }

    pub(crate) fn wake_flush(&self) {
        if let Ok(mut guard) = self.flush_waker.lock() {
            if let Some(w) = guard.take() {
                w.wake_by_ref();
            }
        }
    }

    pub(crate) fn wake_shutdown(&self) {
        if let Ok(mut guard) = self.shutdown_waker.lock() {
            if let Some(w) = guard.take() {
                w.wake_by_ref();
            }
        }
    }

    pub(crate) fn set_send_drained(&self, drained: bool) {
        self.send_drained.store(drained, Ordering::Relaxed);
        if drained {
            self.wake_flush();
        }
    }

    pub(crate) fn complete_shutdown(&self) {
        self.fin_sent.store(true, Ordering::Relaxed);
        self.wake_shutdown();
    }

    pub(crate) fn fail_shutdown(&self) {
        self.shutdown_error.store(true, Ordering::Relaxed);
        self.wake_shutdown();
    }
}

/// Application-side reader half.
pub struct FlowRead {
    rx: mpsc::Receiver<Vec<u8>>,
    shared: Arc<FlowShared>,
    pending: Option<Vec<u8>>,
    pending_off: usize,
}

impl FlowRead {
    pub(crate) fn new(rx: mpsc::Receiver<Vec<u8>>, shared: Arc<FlowShared>) -> Self {
        Self {
            rx,
            shared,
            pending: None,
            pending_off: 0,
        }
    }
}

impl tokio::io::AsyncRead for FlowRead {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this
            .shared
            .read_closed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            buf.clear();
            return std::task::Poll::Ready(Ok(()));
        }
        if this.pending_off < this.pending.as_ref().map_or(0, Vec::len) {
            let data = this.pending.as_ref().unwrap();
            let n = (buf.remaining()).min(data.len() - this.pending_off);
            buf.put_slice(&data[this.pending_off..this.pending_off + n]);
            this.pending_off += n;
            if this.pending_off == data.len() {
                this.pending = None;
                this.pending_off = 0;
            }
            this.shared.notify.notify_one();
            return std::task::Poll::Ready(Ok(()));
        }
        match this.rx.poll_recv(cx) {
            std::task::Poll::Ready(Some(data)) => {
                if data.len() > buf.remaining() {
                    let n = buf.remaining();
                    buf.put_slice(&data[..n]);
                    this.pending = Some(data);
                    this.pending_off = n;
                } else {
                    buf.put_slice(&data);
                }
                this.shared.notify.notify_one();
                std::task::Poll::Ready(Ok(()))
            }
            std::task::Poll::Ready(None) => {
                if this.shared.abort.load(std::sync::atomic::Ordering::Relaxed) {
                    return std::task::Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "flow aborted",
                    )));
                }
                this.shared
                    .read_closed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                buf.clear();
                std::task::Poll::Ready(Ok(()))
            }
            std::task::Poll::Pending => {
                if this.shared.abort.load(std::sync::atomic::Ordering::Relaxed) {
                    return std::task::Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "flow aborted",
                    )));
                }
                if this
                    .shared
                    .read_eof
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    // The runner dropped the sender after the peer FIN; the
                    // channel is empty, so this is a clean EOF.
                    buf.clear();
                    return std::task::Poll::Ready(Ok(()));
                }
                *this
                    .shared
                    .read_waker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        }
    }
}

impl Drop for FlowRead {
    fn drop(&mut self) {
        self.shared
            .read_closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.shared.notify.notify_one();
    }
}

/// Application-side writer half with bounded backpressure.
pub struct FlowWrite {
    shared: Arc<FlowShared>,
}

impl FlowWrite {
    pub(crate) fn new(shared: Arc<FlowShared>) -> Self {
        Self { shared }
    }
}

impl tokio::io::AsyncWrite for FlowWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        if this
            .shared
            .closed
            .load(std::sync::atomic::Ordering::Relaxed)
            || this
                .shared
                .write_closed
                .load(std::sync::atomic::Ordering::Relaxed)
            || this
                .shared
                .send_closed
                .load(std::sync::atomic::Ordering::Relaxed)
            || this.shared.abort.load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "flow closed",
            )));
        }
        // Write as much as fits one queue item and return the count so
        // AsyncWrite::write_all can pump large payloads without us rejecting
        // them. If the queue is full, register the current waker under the same
        // lock the runner uses to pop/wake, then return Pending. The caller
        // retries with its original buffer, so nothing accepted is discarded.
        let n = buf.len().min(FLOW_BUF_ITEM);
        match this.shared.from_app.reserve_push(buf[..n].to_vec(), cx) {
            std::task::Poll::Ready(Ok(())) => {
                // The app queue now has data; flush must not report drained
                // until the runner has consumed it.
                this.shared.set_send_drained(false);
                std::task::Poll::Ready(Ok(n))
            }
            std::task::Poll::Ready(Err(())) => std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "queue full",
            ))),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this
            .shared
            .closed
            .load(std::sync::atomic::Ordering::Relaxed)
            || this.shared.abort.load(std::sync::atomic::Ordering::Relaxed)
            || this
                .shared
                .shutdown_error
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "flow closed",
            )));
        }
        if this
            .shared
            .send_drained
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Ok(()));
        }
        *this
            .shared
            .flush_waker
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cx.waker().clone());
        std::task::Poll::Pending
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this
            .shared
            .closed
            .load(std::sync::atomic::Ordering::Relaxed)
            || this.shared.abort.load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "flow closed",
            )));
        }
        this.shared
            .send_closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        this.shared.notify.notify_one();
        if this
            .shared
            .fin_sent
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Ok(()));
        }
        if this
            .shared
            .shutdown_error
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "flow aborted before FIN",
            )));
        }
        *this
            .shared
            .shutdown_waker
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cx.waker().clone());
        std::task::Poll::Pending
    }
}

impl Drop for FlowWrite {
    fn drop(&mut self) {
        self.shared
            .write_closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.shared.notify.notify_one();
    }
}

/// A combined bidirectional flow handle.
pub struct Flow {
    pub read: FlowRead,
    pub write: FlowWrite,
    shared: Arc<FlowShared>,
    pub id: u64,
    pub epoch: u64,
}

impl Flow {
    pub(crate) fn new(
        read: FlowRead,
        write: FlowWrite,
        shared: Arc<FlowShared>,
        id: u64,
        epoch: u64,
    ) -> Self {
        Self {
            read,
            write,
            shared,
            id,
            epoch,
        }
    }

    /// Abort the flow immediately (RST/cleanup) regardless of half-close state.
    pub fn abort(&self) {
        self.shared
            .abort
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.shared.notify.notify_one();
    }
}

impl tokio::io::AsyncRead for Flow {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.read).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for Flow {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut this.write).poll_write(cx, buf)
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.write).poll_flush(cx)
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.write).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use tokio::io::AsyncWrite;
    use tokio::sync::Notify;

    struct NoopWake;
    impl Wake for NoopWake {
        fn wake(self: Arc<Self>) {}
    }

    struct FlagWaker(Arc<AtomicBool>);
    impl Wake for FlagWaker {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn noop_waker() -> Waker {
        Waker::from(Arc::new(NoopWake))
    }

    fn flag_waker(woke: &Arc<AtomicBool>) -> Waker {
        Waker::from(Arc::new(FlagWaker(Arc::clone(woke))))
    }

    #[test]
    fn reserve_push_and_pop_wake_are_lock_atomic() {
        let q = BoundedQueue::new(1);
        let noop = noop_waker();
        let ctx = Context::from_waker(&noop);

        assert!(matches!(q.reserve_push(vec![1], &ctx), Poll::Ready(Ok(()))));

        // Full: register the current waker and return Pending. The waker must
        // be registered before any pop can wake it.
        let woke = Arc::new(AtomicBool::new(false));
        let waker2 = flag_waker(&woke);
        let ctx2 = Context::from_waker(&waker2);
        assert!(matches!(q.reserve_push(vec![2], &ctx2), Poll::Pending));
        assert!(!woke.load(Ordering::SeqCst));

        // Pop under the same lock wakes the registered writer.
        assert_eq!(q.pop_and_wake(), Some(vec![1]));
        assert!(woke.load(Ordering::SeqCst));

        // The writer that got Pending retries with its original buffer.
        assert!(matches!(
            q.reserve_push(vec![2], &ctx2),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(q.pop_and_wake(), Some(vec![2]));

        // A fresh push then completes, and the queue drains in order.
        assert!(matches!(q.reserve_push(vec![3], &ctx), Poll::Ready(Ok(()))));
        assert_eq!(q.pop_and_wake(), Some(vec![3]));
        assert!(q.is_empty());
    }

    #[test]
    fn pop_then_push_observes_space_without_pending() {
        let q = BoundedQueue::new(1);
        let noop = noop_waker();
        let ctx = Context::from_waker(&noop);
        assert!(matches!(q.reserve_push(vec![1], &ctx), Poll::Ready(Ok(()))));
        assert_eq!(q.pop_and_wake(), Some(vec![1]));
        // If this regresses to Pending without a wake, a writer could stall.
        assert!(matches!(q.reserve_push(vec![2], &ctx), Poll::Ready(Ok(()))));
        assert_eq!(q.pop_and_wake(), Some(vec![2]));
    }

    #[test]
    fn flowwrite_flush_and_shutdown_require_completion() {
        let shared = Arc::new(FlowShared::new(Arc::new(Notify::new()), 8));
        let mut w = FlowWrite::new(Arc::clone(&shared));
        let noop = noop_waker();
        let mut ctx = Context::from_waker(&noop);

        shared.set_send_drained(false);
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Pending
        ));
        shared.set_send_drained(true);
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Ready(Ok(()))
        ));

        // Shutdown waits for the runner's FIN, then completes.
        assert!(matches!(
            Pin::new(&mut w).poll_shutdown(&mut ctx),
            Poll::Pending
        ));
        assert!(!shared.fin_sent.load(Ordering::SeqCst));
        shared.complete_shutdown();
        assert!(matches!(
            Pin::new(&mut w).poll_shutdown(&mut ctx),
            Poll::Ready(Ok(()))
        ));

        // After removal/close, writes fail instead of being accepted.
        shared.closed.store(true, Ordering::SeqCst);
        assert!(matches!(
            Pin::new(&mut w).poll_write(&mut ctx, b"x"),
            Poll::Ready(Err(_))
        ));
    }

    #[test]
    fn flowwrite_full_queue_pending_then_pop_wakes_and_retry_succeeds() {
        let shared = Arc::new(FlowShared::new(Arc::new(Notify::new()), 2));
        let mut w = FlowWrite::new(Arc::clone(&shared));
        let noop = noop_waker();
        let mut ctx = Context::from_waker(&noop);

        for i in 0..2 {
            assert!(matches!(
                Pin::new(&mut w).poll_write(&mut ctx, &[i]),
                Poll::Ready(Ok(1))
            ));
        }

        let woke = Arc::new(AtomicBool::new(false));
        let waker2 = flag_waker(&woke);
        let mut ctx2 = Context::from_waker(&waker2);
        assert!(matches!(
            Pin::new(&mut w).poll_write(&mut ctx2, &[9]),
            Poll::Pending
        ));
        assert!(!woke.load(Ordering::SeqCst));

        // The runner pops, which must wake the writer.
        assert_eq!(shared.from_app.pop_and_wake(), Some(vec![0]));
        assert!(woke.load(Ordering::SeqCst));

        // Retry with the same buffer; space is available.
        assert!(matches!(
            Pin::new(&mut w).poll_write(&mut ctx2, &[9]),
            Poll::Ready(Ok(1))
        ));
        assert_eq!(shared.from_app.pop_and_wake(), Some(vec![1]));
        assert_eq!(shared.from_app.pop_and_wake(), Some(vec![9]));
    }
}
