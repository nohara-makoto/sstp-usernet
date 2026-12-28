//! smoltcp device and bounded flow buffers for C1.3.
//!
//! The device moves raw IPv4 packets between the TLS data path and the smoltcp
//! runner. Both queues are bounded and never block the smoltcp poll.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use netstack_smoltcp::smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use netstack_smoltcp::smoltcp::time::Instant;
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
    /// True when the app->socket queue and any runner-owned chunk are empty.
    /// Kept under the same mutex as the queue/flush waker so a push, a pop,
    /// a mark-drained transition, and a flush check/register cannot interleave
    /// and lose a wakeup or report drained while data is queued.
    send_drained: bool,
    flush_waker: Option<std::task::Waker>,
}

impl BoundedQueue {
    fn new(cap_items: usize) -> Self {
        Self {
            inner: Mutex::new(BoundedInner {
                queue: VecDeque::with_capacity(cap_items.min(FLOW_BUF_ITEMS)),
                writers: Vec::new(),
                send_drained: true,
                flush_waker: None,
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
            // The queue now owns data: drained must be false under this same
            // lock, so a concurrent mark_drained cannot publish a stale true.
            inner.send_drained = false;
            inner.queue.push_back(data);
            return std::task::Poll::Ready(Ok(()));
        }
        inner.send_drained = false;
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
    /// without needing a wakeup. Popping data also clears the drained flag
    /// (the runner owns the in-progress chunk) under the same lock.
    pub(crate) fn pop_and_wake(&self) -> Option<Vec<u8>> {
        let mut inner = self.lock();
        let data = inner.queue.pop_front();
        if data.is_some() {
            inner.send_drained = false;
            for w in &inner.writers {
                w.wake_by_ref();
            }
        }
        data
    }

    /// Publish the drained transition under the queue lock. When transitioning
    /// to drained, wake a flush waiter registered earlier; because the check,
    /// flag update, and waker wake are atomic, a flush that registered after
    /// seeing not-drained cannot miss the transition, and a flush that saw
    /// drained=true cannot miss data queued by a concurrent push.
    pub(crate) fn mark_drained(&self, runner_pending: bool) -> bool {
        let mut inner = self.lock();
        let drained = !runner_pending && inner.queue.is_empty();
        if drained != inner.send_drained {
            inner.send_drained = drained;
            if drained {
                if let Some(w) = inner.flush_waker.take() {
                    w.wake_by_ref();
                }
            }
        }
        drained
    }

    /// Flush check + flush-waker registration under the queue lock. Returns
    /// Ready when drained, otherwise registers the current waker and Pending;
    /// the runner's mark_drained transition to drained wakes this exact
    /// registration.
    pub(crate) fn poll_flush(&self, cx: &std::task::Context<'_>) -> std::task::Poll<()> {
        let mut inner = self.lock();
        if inner.send_drained {
            std::task::Poll::Ready(())
        } else {
            inner.flush_waker = Some(cx.waker().clone());
            std::task::Poll::Pending
        }
    }

    /// Take the registered flush waker without changing the drained flag
    /// (used when aborting/failing a flow so a pending flush is woken).
    pub(crate) fn take_flush_waker(&self) -> Option<std::task::Waker> {
        self.lock().flush_waker.take()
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
/// Shutdown FIN/error/waker, published under one mutex so poll_shutdown's
/// check+register and complete/fail's update+wake cannot interleave.
pub(crate) struct ShutdownState {
    fin_sent: bool,
    error: bool,
    waker: Option<std::task::Waker>,
}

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
    /// The peer FIN was observed (or TIME_WAIT/CLOSE was reached after a local
    /// FIN), so a later InvalidState/Closed is a clean completion, not a reset.
    pub peer_fin_seen: AtomicBool,
    /// The runner removed this flow; new writes must fail, reads see EOF/error.
    pub closed: AtomicBool,
    /// FIN/error/waker state (see ShutdownState); the drained/flush waker is
    /// owned by `from_app` under the queue mutex.
    pub shutdown: Mutex<ShutdownState>,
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
            peer_fin_seen: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            shutdown: Mutex::new(ShutdownState {
                fin_sent: false,
                error: false,
                waker: None,
            }),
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

    pub(crate) fn poll_shutdown(
        &self,
        cx: &std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let mut guard = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        if guard.error {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "flow aborted before FIN",
            )));
        }
        if guard.fin_sent {
            return std::task::Poll::Ready(Ok(()));
        }
        guard.waker = Some(cx.waker().clone());
        std::task::Poll::Pending
    }

    pub(crate) fn shutdown_failed(&self) -> bool {
        self.shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error
    }

    pub(crate) fn complete_shutdown(&self) {
        // Queue lock first (take the flush waker), then the shutdown state;
        // this order is consistent with fail_shutdown and avoids holding both.
        if let Some(w) = self.from_app.take_flush_waker() {
            w.wake_by_ref();
        }
        let mut guard = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        guard.fin_sent = true;
        if let Some(w) = guard.waker.take() {
            w.wake_by_ref();
        }
    }

    pub(crate) fn fail_shutdown(&self) {
        if let Some(w) = self.from_app.take_flush_waker() {
            w.wake_by_ref();
        }
        let mut guard = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        guard.error = true;
        if let Some(w) = guard.waker.take() {
            w.wake_by_ref();
        }
    }

    pub(crate) fn wake_shutdown(&self) {
        let mut guard = self.shutdown.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = guard.waker.take() {
            w.wake_by_ref();
        }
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
                // Wake the runner immediately: the queue now owns data and the
                // runner must pop/transmit it. Without this, the runner could
                // sleep until its 100 ms fallback tick, making enqueue latency
                // dependent on the timer even though this is not a timer event.
                this.shared.notify.notify_one();
                // The queue marked the flow not-drained under its mutex, so a
                // concurrent mark_drained cannot publish a stale true.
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
        {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "flow closed",
            )));
        }
        if this.shared.shutdown_failed() {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "flow aborted before flush",
            )));
        }
        match this.shared.from_app.poll_flush(cx) {
            std::task::Poll::Ready(()) => {
                if this.shared.shutdown_failed() {
                    return std::task::Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "flow aborted before flush",
                    )));
                }
                std::task::Poll::Ready(Ok(()))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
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
        match this.shared.poll_shutdown(cx) {
            std::task::Poll::Ready(Ok(())) => std::task::Poll::Ready(Ok(())),
            std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::task::{Context, Poll, Wake, Waker};
    use tokio::io::AsyncWrite;
    use tokio::sync::Notify;

    struct FlagWaker(Arc<AtomicBool>);
    impl Wake for FlagWaker {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn flag_waker(woke: &Arc<AtomicBool>) -> Waker {
        Waker::from(Arc::new(FlagWaker(Arc::clone(woke))))
    }

    #[test]
    fn reserve_push_and_pop_wake_are_lock_atomic() {
        let q = BoundedQueue::new(1);
        let noop = Waker::noop();
        let ctx = Context::from_waker(noop);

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
        let noop = Waker::noop();
        let ctx = Context::from_waker(noop);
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
        let noop = Waker::noop();
        let mut ctx = Context::from_waker(noop);

        shared.from_app.mark_drained(true); // runner owns a chunk -> not drained
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Pending
        ));
        shared.from_app.mark_drained(false); // queue empty -> drained, wakes flush
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Ready(Ok(()))
        ));

        // Shutdown waits for the runner's FIN, then completes.
        assert!(matches!(
            Pin::new(&mut w).poll_shutdown(&mut ctx),
            Poll::Pending
        ));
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
        let noop = Waker::noop();
        let mut ctx = Context::from_waker(noop);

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

    struct CountWaker(Arc<AtomicUsize>);
    impl Wake for CountWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ChannelWaker(mpsc::Sender<()>);
    impl Wake for ChannelWaker {
        fn wake(self: Arc<Self>) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn fail_shutdown_wakes_flush_and_shutdown_waiters() {
        let shared = Arc::new(FlowShared::new(Arc::new(Notify::new()), 4));
        let mut w = FlowWrite::new(Arc::clone(&shared));
        let woke = Arc::new(AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountWaker(Arc::clone(&woke))));
        let mut ctx = Context::from_waker(&waker);

        // Queue data so flush is Pending and registers the waker; shutdown
        // registers its own waker. Both must be woken by the failure.
        assert!(matches!(
            shared.from_app.reserve_push(vec![1], &ctx),
            Poll::Ready(Ok(()))
        ));
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Pending
        ));
        assert!(matches!(
            Pin::new(&mut w).poll_shutdown(&mut ctx),
            Poll::Pending
        ));
        assert_eq!(woke.load(Ordering::SeqCst), 0);

        shared.fail_shutdown();

        // Both waiters were registered under their respective locks and must
        // be woken; polling must surface the abort instead of hanging.
        assert!(woke.load(Ordering::SeqCst) >= 2);
        assert!(matches!(
            Pin::new(&mut w).poll_flush(&mut ctx),
            Poll::Ready(Err(_))
        ));
        assert!(matches!(
            Pin::new(&mut w).poll_shutdown(&mut ctx),
            Poll::Ready(Err(_))
        ));
    }

    #[test]
    fn concurrent_flush_and_drain_wake_is_not_lost() {
        use std::sync::mpsc;
        use std::time::Duration;

        const ITERATIONS: usize = 200;
        let q = Arc::new(BoundedQueue::new(4));
        let (pending_tx, pending_rx) = mpsc::channel::<()>();
        let (wake_tx, wake_rx) = mpsc::channel::<()>();

        let drainer_q = Arc::clone(&q);
        let drainer = std::thread::spawn(move || {
            for _ in 0..ITERATIONS {
                pending_rx.recv().expect("flusher pending");
                assert!(drainer_q.pop_and_wake().is_some());
                assert!(drainer_q.is_empty());
                // Queue empty and the runner owns no chunk: drained, which
                // must wake a flush waiter registered before the transition.
                assert!(drainer_q.mark_drained(false));
            }
        });

        for i in 0..ITERATIONS {
            let noop = Waker::noop();
            let noop_ctx = Context::from_waker(noop);
            assert!(matches!(
                q.reserve_push(vec![i as u8], &noop_ctx),
                Poll::Ready(Ok(()))
            ));

            let waker = Waker::from(Arc::new(ChannelWaker(wake_tx.clone())));
            let ctx = Context::from_waker(&waker);
            assert!(matches!(q.poll_flush(&ctx), Poll::Pending));

            // The flusher is registered; only then may the runner drain.
            pending_tx.send(()).unwrap();
            wake_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("flush wakeup lost between registration and drain");
            assert!(matches!(q.poll_flush(&ctx), Poll::Ready(())));
        }

        drop(pending_tx);
        drainer.join().expect("drainer panicked");
    }

    #[tokio::test]
    async fn app_push_wakes_runner() {
        let shared = Arc::new(FlowShared::new(Arc::new(Notify::new()), 4));
        let notify = Arc::clone(&shared.notify);
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            notify.notified().await;
            let _ = tx.send(());
        });

        let mut w = FlowWrite::new(Arc::clone(&shared));
        let noop = Waker::noop();
        let mut ctx = Context::from_waker(noop);
        assert!(matches!(
            Pin::new(&mut w).poll_write(&mut ctx, b"x"),
            Poll::Ready(Ok(1))
        ));

        tokio::time::timeout(std::time::Duration::from_secs(1), rx)
            .await
            .expect("runner was not woken by the app enqueue")
            .unwrap();
    }
}
