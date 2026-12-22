//! R39 Y2: byte-bounded receive buffer (default-off experimental).
//!
//! Replaces the entry-count-only mpsc channel on the WSTP client/server
//! receive path with a buffer bounded by BYTES and entries.  No custom
//! ACK/credit/window/retransmit: the budget permits travel WITH the queued
//! item, so a byte stays charged until the consumer has consumed it, and a
//! full budget blocks (async send) or is counted (sync try_send) -- never
//! silently dropped.
//!
//! Accounting (exact, not sampled):
//!   * every queued message holds one byte permit for its length and one
//!     entry permit for its slot;
//!   * both permits are released by `QueuedBytes::drop`, i.e. when the
//!     consumer has taken the message OUT of the queue and finished with it
//!     -- not when it copied part of it into the reader's output buffer.
//!     adapter::PipeStream keeps the final partially-consumed message in a
//!     pending slot for exactly that reason, so bytes sitting in the
//!     reader's buffer are still charged;
//!   * `used_bytes()` is `budget - available` and equals the bytes still
//!     queued or partially consumed: a true unconsumed-byte gauge.
//!
//! The sender never aggregates into an unflushed pending buffer.  Such an
//! accumulator would either stall the stream (nothing reaches the consumer)
//! or need a flush hook on every shutdown/EOF path; the pass-through keeps
//! one visible message per queue slot and exact accounting.  Small messages
//! are bounded by the entry guard and the byte budget, not by a hidden copy.
//!
//! Sizing (see `budget_for`): the byte budget is at least the legacy worst
//! case (queue_capacity * max_message) and at least 16 MiB, so Y2 never
//! holds more than the old configuration could, while the entry guard is
//! at least 8192 (32x the legacy 256).  The legacy 256-entry limit is
//! therefore not the binding constraint: for messages >= 2 KiB the byte
//! budget binds first, and for smaller messages the entry guard (8192)
//! binds first.  `MIN_RECEIVE_BYTES / MIN_RECEIVE_ENTRIES` is the 2 KiB
//! breakpoint.
//!
//! No silent drop, no unbounded allocation: a message larger than the byte
//! budget is rejected (`TooLarge`) instead of blocking forever, and the
//! async sender parks on the semaphore when full, which is the backpressure
//! that propagates to the Engine.IO read stream / the peer.

use bytes::Bytes;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::Poll;

use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

/// Minimum byte budget.  16 MiB is 4x the Yamux 4 MiB receive window, so
/// the buffer is not the limiter before the transport window drains, and it
/// equals the legacy worst case (256 x 64 KiB) for the default CLI limits.
pub const MIN_RECEIVE_BYTES: usize = 16 << 20;
/// Minimum entry guard.  8192 > 256 (legacy) so the legacy entry limit
/// cannot fire first; the byte budget remains the binding bound for any
/// message >= MIN_RECEIVE_BYTES / MIN_RECEIVE_ENTRIES (2 KiB).
pub const MIN_RECEIVE_ENTRIES: usize = 8192;

#[derive(Debug)]
pub enum SendError {
    /// The receiver side was dropped.
    Closed,
    /// A single message is larger than the byte budget.  Refused up front:
    /// blocking would never make room, so this fails closed instead of
    /// parking a task forever.
    TooLarge,
}

#[derive(Debug)]
pub enum TrySendError {
    /// Byte budget or entry guard full.
    Full,
    /// The receiver side was dropped.
    Closed,
    /// A single message is larger than the byte budget.
    TooLarge,
}

pub struct Budget {
    budget_bytes: usize,
    max_entries: usize,
    bytes: Arc<Semaphore>,
    entries: Arc<Semaphore>,
    max_used_bytes: AtomicUsize,
    over_budget_bytes: AtomicU64,
    over_budget_entries: AtomicU64,
}

impl Budget {
    pub fn new(budget_bytes: usize, max_entries: usize) -> Arc<Self> {
        Arc::new(Self {
            budget_bytes: budget_bytes.max(1),
            max_entries: max_entries.max(1),
            bytes: Arc::new(Semaphore::new(budget_bytes.max(1))),
            entries: Arc::new(Semaphore::new(max_entries.max(1))),
            max_used_bytes: AtomicUsize::new(0),
            over_budget_bytes: AtomicU64::new(0),
            over_budget_entries: AtomicU64::new(0),
        })
    }

    pub fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Bytes currently charged (queued + partially consumed).
    pub fn used_bytes(&self) -> usize {
        self.budget_bytes.saturating_sub(self.bytes.available_permits())
    }
    /// Entry slots currently held.
    pub fn used_entries(&self) -> usize {
        self.max_entries.saturating_sub(self.entries.available_permits())
    }
    pub fn max_used_bytes(&self) -> usize {
        self.max_used_bytes.load(Ordering::Relaxed)
    }
    pub fn over_budget_bytes(&self) -> u64 {
        self.over_budget_bytes.load(Ordering::Relaxed)
    }
    pub fn over_budget_entries(&self) -> u64 {
        self.over_budget_entries.load(Ordering::Relaxed)
    }

    fn note_used(&self) {
        let used = self.used_bytes();
        let mut cur = self.max_used_bytes.load(Ordering::Relaxed);
        while used > cur {
            match self.max_used_bytes.compare_exchange_weak(
                cur,
                used,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    fn note_over_bytes(&self) {
        self.over_budget_bytes.fetch_add(1, Ordering::Relaxed);
    }

    fn note_over_entries(&self) {
        self.over_budget_entries.fetch_add(1, Ordering::Relaxed);
    }

    async fn acquire_bytes(&self, n: usize) -> Result<OwnedSemaphorePermit, ()> {
        match self.bytes.clone().acquire_many_owned(n as u32).await {
            Ok(p) => {
                self.note_used();
                Ok(p)
            }
            Err(_) => Err(()),
        }
    }

    fn try_acquire_bytes(&self, n: usize) -> Option<OwnedSemaphorePermit> {
        match self.bytes.clone().try_acquire_many_owned(n as u32) {
            Ok(p) => {
                self.note_used();
                Some(p)
            }
            Err(_) => {
                self.note_over_bytes();
                None
            }
        }
    }

    async fn acquire_entry(&self) -> Result<OwnedSemaphorePermit, ()> {
        self.entries.clone().acquire_many_owned(1).await.map_err(|_| ())
    }

    fn try_acquire_entry(&self) -> Option<OwnedSemaphorePermit> {
        match self.entries.clone().try_acquire_many_owned(1) {
            Ok(p) => Some(p),
            Err(_) => {
                self.note_over_entries();
                None
            }
        }
    }
}

/// A queued message that holds its byte and entry permits until dropped.
///
/// Dropping this value (not merely copying it out) returns budget, so the
/// consumer must take ownership and exhaust it before dropping; the adapter
/// keeps the final partial message in its pending slot for exactly that
/// reason.
pub struct QueuedBytes {
    inner: Bytes,
    bytes_permit: Option<OwnedSemaphorePermit>,
    entry_permit: Option<OwnedSemaphorePermit>,
}

impl QueuedBytes {
    pub fn bytes(&self) -> &Bytes {
        &self.inner
    }
    pub fn len(&self) -> usize {
        self.inner.len()
    }
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl Drop for QueuedBytes {
    fn drop(&mut self) {
        // Order does not matter: both permits belong to this queue item.
        drop(self.bytes_permit.take());
        drop(self.entry_permit.take());
    }
}

impl std::fmt::Debug for QueuedBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueuedBytes").field("len", &self.inner.len()).finish()
    }
}

impl std::fmt::Debug for Tx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("budget_bytes", &self.budget.budget_bytes())
            .field("max_entries", &self.budget.max_entries())
            .finish()
    }
}

impl std::fmt::Debug for Rx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rx")
            .field("budget_bytes", &self.budget.budget_bytes())
            .field("max_entries", &self.budget.max_entries())
            .finish()
    }
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Budget")
            .field("budget_bytes", &self.budget_bytes)
            .field("max_entries", &self.max_entries)
            .field("used_bytes", &self.used_bytes())
            .field("used_entries", &self.used_entries())
            .finish()
    }
}

/// Send side.  One instance per Engine.IO session (per direction).
pub struct Tx {
    tx: mpsc::Sender<QueuedBytes>,
    budget: Arc<Budget>,
}

impl Tx {
    pub fn new(budget: Arc<Budget>, tx: mpsc::Sender<QueuedBytes>) -> Self {
        Self { tx, budget }
    }

    pub fn budget(&self) -> Arc<Budget> {
        self.budget.clone()
    }

    async fn enqueue(
        &self,
        data: Bytes,
        bytes_permit: OwnedSemaphorePermit,
        entry_permit: OwnedSemaphorePermit,
    ) -> Result<(), SendError> {
        let item = QueuedBytes {
            inner: data,
            bytes_permit: Some(bytes_permit),
            entry_permit: Some(entry_permit),
        };
        // The entry permit guarantees the channel has room, so this cannot
        // block on capacity; only a closed receiver is possible.
        match self.tx.send(item).await {
            Ok(()) => Ok(()),
            Err(_) => Err(SendError::Closed),
        }
    }

    /// Queue one message, blocking the sender (backpressure) while the byte
    /// budget or the entry guard is full.  Never drops and never
    /// aggregates: the message becomes visible to the consumer as soon as
    /// it is queued.
    pub async fn send(&mut self, data: Bytes) -> Result<(), SendError> {
        if data.is_empty() {
            // Zero bytes carry no data; the reader skips empties (they are
            // not EOF).  Not queueing avoids burning an entry slot.
            return Ok(());
        }
        if data.len() > self.budget.budget_bytes() {
            return Err(SendError::TooLarge);
        }
        let bytes_permit = self
            .budget
            .acquire_bytes(data.len())
            .await
            .map_err(|_| SendError::Closed)?;
        let entry_permit = self
            .budget
            .acquire_entry()
            .await
            .map_err(|_| SendError::Closed)?;
        self.enqueue(data, bytes_permit, entry_permit)
            .await
    }

    /// Non-blocking send for sync engineioxide handlers.
    /// On `Full`/`TooLarge` nothing is enqueued and no permit leaks; the
    /// caller must apply backpressure/close (the server handler does).
    pub fn try_send(&self, data: Bytes) -> Result<(), TrySendError> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > self.budget.budget_bytes() {
            self.budget.note_over_bytes();
            return Err(TrySendError::TooLarge);
        }
        let bytes_permit = match self.budget.try_acquire_bytes(data.len()) {
            Some(p) => p,
            None => return Err(TrySendError::Full),
        };
        let entry_permit = match self.budget.try_acquire_entry() {
            Some(p) => p,
            None => {
                drop(bytes_permit);
                return Err(TrySendError::Full);
            }
        };
        let item = QueuedBytes {
            inner: data,
            bytes_permit: Some(bytes_permit),
            entry_permit: Some(entry_permit),
        };
        match self.tx.try_send(item) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(item)) => {
                // Unreachable when the channel capacity equals the entry
                // guard; the item holds the permits, so dropping it
                // returns them instead of leaking or dropping the payload
                // silently.
                drop(item);
                Err(TrySendError::Full)
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(TrySendError::Closed),
        }
    }
}

/// Receive side.  The budget Arc keeps the accounting valid even if the
/// sender is gone; `used_bytes()` is observable for diagnostics.
pub struct Rx {
    rx: mpsc::Receiver<QueuedBytes>,
    budget: Arc<Budget>,
}

impl Rx {
    pub fn new(budget: Arc<Budget>, rx: mpsc::Receiver<QueuedBytes>) -> Self {
        Self { rx, budget }
    }

    pub fn budget(&self) -> Arc<Budget> {
        self.budget.clone()
    }

    pub async fn recv(&mut self) -> Option<QueuedBytes> {
        self.rx.recv().await
    }

    /// Poll for one queued item (delegates to the tokio receiver).
    pub fn poll_recv(&mut self, cx: &mut std::task::Context<'_>) -> Poll<Option<QueuedBytes>> {
        self.rx.poll_recv(cx)
    }

    /// Non-blocking receive, for diagnostics/tests only.
    pub fn try_recv(&mut self) -> Result<Option<QueuedBytes>, TrySendError> {
        match self.rx.try_recv() {
            Ok(item) => Ok(Some(item)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(mpsc::error::TryRecvError::Disconnected) => Ok(None),
        }
    }
}

/// Create a bounded pair with the Y2 sizing rules.
///
/// The channel capacity equals the entry guard so that holding an entry
/// permit always means the channel has room (the sender never blocks on
/// capacity after acquiring permits).
pub fn pair(queue_capacity: usize, max_message: usize) -> (Tx, Rx, Arc<Budget>) {
    let (bytes, entries) = budget_for(queue_capacity, max_message);
    let budget = Budget::new(bytes, entries);
    let (tx, rx) = mpsc::channel::<QueuedBytes>(entries);
    (Tx::new(budget.clone(), tx), Rx::new(budget.clone(), rx), budget)
}

/// Sizing from the existing CLI queue capacity / max message.
///
/// Bytes: max(16 MiB, queue_capacity * max_message) -- never less than the
/// legacy worst case, so Y2 cannot hold less memory than the old setting.
/// Entries: max(8192, queue_capacity) -- never the legacy 256.
///
/// The product saturates instead of wrapping; saturation can only exceed
/// the real worst case, never hide a smaller one.
pub fn budget_for(queue_capacity: usize, max_message: usize) -> (usize, usize) {
    let qc = queue_capacity.max(1);
    let mm = max_message.max(1);
    let legacy = qc.saturating_mul(mm);
    let bytes = legacy.max(MIN_RECEIVE_BYTES);
    let entries = qc.max(MIN_RECEIVE_ENTRIES);
    (bytes, entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn budget_for_preserves_legacy_worst_case_and_raises_entry_guard() {
        // Default CLI limits: 256 entries x 64 KiB = 16 MiB worst case.
        assert_eq!(
            budget_for(256, 64 * 1024),
            (MIN_RECEIVE_BYTES, MIN_RECEIVE_ENTRIES)
        );
        // A larger operator queue scales the byte bound (never shrinks it).
        assert_eq!(budget_for(1024, 64 * 1024).0, 1024 * 64 * 1024);
        // The entry guard is never the legacy 256.
        assert!(budget_for(256, 64 * 1024).1 > 256);
        assert!(budget_for(5000, 1024).0 >= 5000 * 1024);
        assert_eq!(budget_for(0, 0).0, MIN_RECEIVE_BYTES);
        assert_eq!(budget_for(0, 0).1, MIN_RECEIVE_ENTRIES);
        // Saturating on huge inputs, no wrap.
        let (b, e) = budget_for(usize::MAX, usize::MAX);
        assert_eq!(b, usize::MAX);
        assert_eq!(e, usize::MAX);
    }

    #[tokio::test]
    async fn accounting_is_exact_while_queued_and_released_on_drop() {
        let budget = Budget::new(1024, 16);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(16);
        let mut tx = Tx::new(budget.clone(), tx);

        tx.send(Bytes::from_static(b"0123456789")).await.unwrap();
        assert_eq!(budget.used_bytes(), 10);
        assert_eq!(budget.used_entries(), 1);
        assert_eq!(budget.max_used_bytes(), 10);

        // Queued but already received: still charged until the LAST byte is
        // consumed by the adapter (the adapter keeps this item alive).
        let item = rx.recv().await.expect("item");
        assert_eq!(budget.used_bytes(), 10, "queued item still charged");
        drop(item);
        assert_eq!(budget.used_bytes(), 0, "drop releases bytes and entry");
        assert_eq!(budget.used_entries(), 0);
        assert_eq!(budget.max_used_bytes(), 10);
    }

    #[tokio::test]
    async fn async_send_blocks_instead_of_dropping_when_full() {
        let budget = Budget::new(4096, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let mut tx = Tx::new(budget.clone(), tx);

        // Fill to exactly the budget.
        for i in 0..8 {
            tx.send(Bytes::from(vec![i as u8; 512])).await.unwrap();
        }
        assert_eq!(budget.used_bytes(), 4096);

        // The next send must park on the budget, not drop and not allocate.
        let parked = tokio::time::timeout(Duration::from_millis(200), async {
            tx.send(Bytes::from_static(b"blocked")).await
        })
        .await;
        assert!(
            parked.is_err(),
            "send must wait for capacity (got {:?})",
            parked.map(|_| ())
        );

        // A consumer slot frees exactly one message's worth.
        let item = rx.recv().await.expect("item");
        assert_eq!(item.len(), 512);
        drop(item);
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            tx.send(Bytes::from_static(b"blocked")),
        )
        .await;
        assert!(res.is_ok(), "final send blocked: used={} entries={} max={}",
                budget.used_bytes(), budget.used_entries(), budget.max_used_bytes());
        let _ = res.expect("send completes after drain");
        assert_eq!(
            budget.used_bytes(),
            4096 - 512 + 7,
            "new item charged, old released"
        );
        assert_eq!(budget.max_used_bytes(), 4096);
    }

    #[tokio::test]
    async fn try_send_full_is_not_a_loss_and_retry_preserves_order() {
        let budget = Budget::new(2048, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let tx = Tx::new(budget.clone(), tx);

        let mut sent = Vec::new();
        for i in 0..10 {
            let data = Bytes::from(vec![i as u8; 200]);
            loop {
                match tx.try_send(data.clone()) {
                    Ok(()) => {
                        sent.extend_from_slice(&data);
                        break;
                    }
                    Err(TrySendError::Full) => {
                        tokio::time::sleep(Duration::from_millis(1)).await
                    }
                    Err(e) => panic!("unexpected {e:?}"),
                }
            }
        }
        drop(tx);
        assert_eq!(sent.len(), 2000);
        assert!(budget.used_bytes() <= 2048);
        assert!(budget.max_used_bytes() <= 2048);

        // Drain everything in order and verify exact bytes.
        let mut got = Vec::new();
        while let Some(item) = rx.recv().await {
            got.extend_from_slice(item.bytes());
        }
        assert_eq!(got, sent);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
    }

    #[tokio::test]
    async fn message_larger_than_budget_is_rejected_not_hung() {
        let budget = Budget::new(1024, 16);
        let (tx, _rx) = mpsc::channel::<QueuedBytes>(16);
        let mut tx = Tx::new(budget.clone(), tx);
        let err = tx
            .send(Bytes::from(vec![0u8; 2048]))
            .await
            .expect_err("must reject, not block");
        assert!(matches!(err, SendError::TooLarge));
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn try_send_too_large_is_rejected_without_leaking_permits() {
        let budget = Budget::new(1024, 16);
        let (tx, _rx) = mpsc::channel::<QueuedBytes>(16);
        let tx = Tx::new(budget.clone(), tx);
        assert!(matches!(
            tx.try_send(Bytes::from(vec![0u8; 4096])),
            Err(TrySendError::TooLarge)
        ));
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
        // The budget is still usable for a normal message.
        tx.try_send(Bytes::from_static(b"ok")).expect("normal send");
        assert_eq!(budget.used_bytes(), 2);
    }

    #[tokio::test]
    async fn entry_guard_is_bounded_and_released() {
        let budget = Budget::new(1 << 20, 4);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(4);
        let mut tx = Tx::new(budget.clone(), tx);
        for i in 0..4 {
            tx.send(Bytes::from(vec![i as u8; 16])).await.unwrap();
        }
        assert_eq!(budget.used_entries(), 4);
        assert!(matches!(
            tx.try_send(Bytes::from_static(b"x")),
            Err(TrySendError::Full)
        ));
        drop(rx.recv().await);
        assert_eq!(budget.used_entries(), 3);
        tx.try_send(Bytes::from_static(b"y")).expect("retry after slot free");
    }

    #[tokio::test]
    async fn empty_message_is_not_enqueued() {
        let budget = Budget::new(1024, 16);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(16);
        let mut tx = Tx::new(budget.clone(), tx);
        tx.send(Bytes::new()).await.unwrap();
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
        tx.send(Bytes::from_static(b"data")).await.unwrap();
        let item = rx.recv().await.expect("data");
        assert_eq!(&item.bytes()[..], b"data");
    }
}