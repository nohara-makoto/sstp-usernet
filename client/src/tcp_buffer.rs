//! smoltcp device and bounded flow buffers for C1.3.
//!
//! The device moves raw IPv4 packets between the TLS data path and the smoltcp
//! runner. Both queues are bounded and never block the smoltcp poll.

use std::collections::VecDeque;
use std::pin::Pin;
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
/// `try_push` is used by the non-blocking runner. `push_waiting` is used by an
/// async writer and stores wakers when the queue is full; the runner wakes them
/// after it has drained an item.
pub(crate) struct BoundedQueue {
    queue: Mutex<VecDeque<Vec<u8>>>,
    cap: usize,
    writers: Mutex<Vec<std::task::Waker>>,
}

impl BoundedQueue {
    fn new(cap_items: usize) -> Self {
        Self {
            queue: Mutex::new(VecDeque::with_capacity(cap_items.min(FLOW_BUF_ITEMS))),
            cap: cap_items,
            writers: Mutex::new(Vec::new()),
        }
    }

    fn try_push(&self, data: Vec<u8>) -> Result<(), ()> {
        if data.len() > FLOW_BUF_ITEM {
            return Err(());
        }
        let mut q = self.queue.lock().map_err(|_| ())?;
        if q.len() >= self.cap {
            return Err(());
        }
        q.push_back(data);
        Ok(())
    }

    fn pop(&self) -> Option<Vec<u8>> {
        let mut q = self.queue.lock().ok()?;
        q.pop_front()
    }

    fn push_waiting(&self, cx: &std::task::Context<'_>) -> Result<(), ()> {
        {
            let q = self.queue.lock().map_err(|_| ())?;
            if q.len() < self.cap {
                return Ok(());
            }
        }
        let mut wakers = self.writers.lock().map_err(|_| ())?;
        if !wakers.iter().any(|w| w.will_wake(cx.waker())) {
            wakers.push(cx.waker().clone());
            if wakers.len() > 16 {
                // Multiple concurrent writers are not expected in the fronts;
                // bound the list to avoid unbounded growth under misuse.
                wakers.remove(0);
            }
        }
        Err(())
    }

    fn len(&self) -> usize {
        self.queue.lock().map(|q| q.len()).unwrap_or(0)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn pop_and_wake(&self) -> Option<Vec<u8>> {
        let data = self.pop();
        if data.is_some() {
            self.wake_writers();
        }
        data
    }

    pub(crate) fn requeue_front(&self, data: Vec<u8>) -> bool {
        if data.len() > FLOW_BUF_ITEM {
            return false;
        }
        let mut q = match self.queue.lock() {
            Ok(q) => q,
            Err(_) => return false,
        };
        if q.len() >= self.cap {
            return false;
        }
        q.push_front(data);
        true
    }

    fn wake_writers(&self) {
        if let Ok(wakers) = self.writers.lock() {
            for w in wakers.iter() {
                w.wake_by_ref();
            }
        }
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
        }
    }

    pub(crate) fn last_activity(&self) -> tokio::time::Instant {
        *self.last_activity.lock().unwrap()
    }

    pub(crate) fn set_last_activity(&self, now: tokio::time::Instant) {
        *self.last_activity.lock().unwrap() = now;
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
                this.shared
                    .read_closed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                buf.clear();
                std::task::Poll::Ready(Ok(()))
            }
            std::task::Poll::Pending => {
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
                *this.shared.read_waker.lock().unwrap() = Some(cx.waker().clone());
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

    /// Half-close the application write side: the runner sends a TCP FIN while
    /// continuing to receive. This is the only path that emits FIN; dropping
    /// the whole flow aborts it instead.
    pub(crate) fn shutdown_write(&self) {
        self.shared
            .send_closed
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.shared.notify.notify_one();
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
        // them. If the queue is full, consume nothing and wait for space.
        let n = buf.len().min(FLOW_BUF_ITEM);
        match this.shared.from_app.try_push(buf[..n].to_vec()) {
            Ok(()) => std::task::Poll::Ready(Ok(n)),
            Err(()) => {
                let _ = this.shared.from_app.push_waiting(cx);
                std::task::Poll::Pending
            }
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        self.shutdown_write();
        std::task::Poll::Ready(Ok(()))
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
