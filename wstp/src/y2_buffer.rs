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
        self.budget_bytes
            .saturating_sub(self.bytes.available_permits())
    }
    /// Entry slots currently held.
    pub fn used_entries(&self) -> usize {
        self.max_entries
            .saturating_sub(self.entries.available_permits())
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
        self.entries
            .clone()
            .acquire_many_owned(1)
            .await
            .map_err(|_| ())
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
        f.debug_struct("QueuedBytes")
            .field("len", &self.inner.len())
            .finish()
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
        self.enqueue(data, bytes_permit, entry_permit).await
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
    (
        Tx::new(budget.clone(), tx),
        Rx::new(budget.clone(), rx),
        budget,
    )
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
        assert!(
            res.is_ok(),
            "final send blocked: used={} entries={} max={}",
            budget.used_bytes(),
            budget.used_entries(),
            budget.max_used_bytes()
        );
        let _ = res.expect("send completes after drain");
        assert_eq!(
            budget.used_bytes(),
            4096 - 512 + 7,
            "new item charged, old released"
        );
        assert_eq!(
            budget.used_entries(),
            8,
            "one slot freed and one re-acquired; the cancelled parked send held no entry permit"
        );
        assert_eq!(budget.max_used_bytes(), 4096);
        // Release order is bytes-then-entries: the queued 512-byte message
        // held both permits; dropping it released both, and the 7-byte send
        // reacquired 7 bytes + 1 entry with no leftovers.
    }

    /// Drain with a hard deadline and diagnostic accounting on timeout.
    async fn drain_with_deadline(
        rx: &mut mpsc::Receiver<QueuedBytes>,
        budget: &Budget,
        stage: &str,
    ) -> Vec<u8> {
        let mut got = Vec::new();
        let res = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(item) = rx.recv().await {
                got.extend_from_slice(item.bytes());
            }
        })
        .await;
        match res {
            Ok(()) => got,
            Err(_) => panic!(
                "{stage}: drain deadline exceeded (used_bytes={} used_entries={} max_used_bytes={} budget={} max_entries={} over_bytes={} over_entries={})",
                budget.used_bytes(),
                budget.used_entries(),
                budget.max_used_bytes(),
                budget.budget_bytes(),
                budget.max_entries(),
                budget.over_budget_bytes(),
                budget.over_budget_entries()
            ),
        }
    }

    #[tokio::test]
    async fn try_send_full_is_not_a_loss_and_retry_preserves_order() {
        // 200-byte messages: ten fill 2000/2048, so the eleventh
        // deterministically hits Full (2200 > 2048).  Full must be observable,
        // must not enqueue or charge, and retry after one consumer slot is
        // freed must preserve FIFO order, absence of loss/duplication, and
        // exact accounting.
        let budget = Budget::new(2048, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let tx = Tx::new(budget.clone(), tx);

        let mut sent = Vec::new();
        for i in 0..10usize {
            let data = Bytes::from(vec![i as u8; 200]);
            tx.try_send(data.clone()).expect("first ten fit");
            sent.extend_from_slice(&data);
        }
        assert_eq!(budget.used_bytes(), 2000);
        assert_eq!(budget.used_entries(), 10);

        let blocked = Bytes::from(vec![0xA5u8; 200]);
        let mut full_count = 0u32;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tx.try_send(blocked.clone()) {
                Ok(()) => panic!("11th message unexpectedly fit"),
                Err(TrySendError::Full) => {
                    full_count += 1;
                    if tokio::time::Instant::now() >= deadline {
                        panic!(
                            "Full retry deadline: full_count={full_count} used={} entries={} max={}",
                            budget.used_bytes(),
                            budget.used_entries(),
                            budget.max_used_bytes()
                        );
                    }
                    // The buffer is deterministically full and there is no
                    // consumer yet, so one Full observation is sufficient;
                    // the loop only guards against an unexpected transition.
                    break;
                }
                Err(e) => panic!("unexpected {e:?}"),
            }
        }
        assert!(full_count >= 1, "Full must occur at least once");
        assert_eq!(budget.used_bytes(), 2000, "Full must not enqueue or charge");
        assert_eq!(budget.used_entries(), 10);

        // Consumer frees exactly one message (200 bytes + 1 entry).
        let first = rx.recv().await.expect("first item");
        assert_eq!(first.len(), 200);
        assert_eq!(
            first.bytes().as_ref(),
            &sent[..200],
            "first consumed item must be the first sent message (FIFO proof)"
        );
        drop(first);
        assert_eq!(budget.used_bytes(), 1800);
        assert_eq!(budget.used_entries(), 9);

        // try_send is non-blocking and deterministic after the free.
        let retried = tx.try_send(blocked.clone());
        retried.expect("retry after drain must succeed");
        sent.extend_from_slice(&blocked);
        assert_eq!(budget.used_bytes(), 2000);
        assert_eq!(budget.used_entries(), 10);

        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "full retry drain").await;
        assert_eq!(
            got,
            sent[200..],
            "FIFO/no loss/duplicate across Full+retry (one item consumed)"
        );
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
        assert!(budget.max_used_bytes() <= 2048);
    }

    #[tokio::test]
    async fn byte_limit_reaches_before_entry_limit() {
        // Plenty of entries, tight bytes: the 6th 200-byte message exceeds
        // 1024 bytes while entries are still far below the cap.
        let budget = Budget::new(1024, 1024);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(1024);
        let tx = Tx::new(budget.clone(), tx);
        for i in 0..5usize {
            tx.try_send(Bytes::from(vec![i as u8; 200]))
                .expect("first five fit");
        }
        assert_eq!(budget.used_bytes(), 1000);
        assert_eq!(budget.used_entries(), 5);
        assert!(
            tx.try_send(Bytes::from(vec![9u8; 200])).is_err(),
            "byte Full expected"
        );
        assert_eq!(
            budget.used_entries(),
            5,
            "entry cap must not be the binding limit"
        );
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "byte limit drain").await;
        assert_eq!(got.len(), 1000);
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn entry_limit_reaches_before_byte_limit() {
        // Plenty of bytes, tight entries: the 5th small message hits the
        // 4-entry cap while bytes are far below the budget.
        let budget = Budget::new(100_000, 4);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(4);
        let tx = Tx::new(budget.clone(), tx);
        for i in 0..4usize {
            tx.try_send(Bytes::from(vec![i as u8; 100]))
                .expect("first four fit");
        }
        assert_eq!(budget.used_bytes(), 400);
        assert_eq!(budget.used_entries(), 4);
        assert!(
            tx.try_send(Bytes::from(vec![9u8; 100])).is_err(),
            "entry Full expected"
        );
        assert_eq!(
            budget.used_bytes(),
            400,
            "byte budget must not be the binding limit"
        );
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "entry limit drain").await;
        assert_eq!(got.len(), 400);
        assert_eq!(budget.used_entries(), 0);
    }

    #[tokio::test]
    async fn both_limits_reject_together() {
        let budget = Budget::new(500, 2);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(2);
        let tx = Tx::new(budget.clone(), tx);
        tx.try_send(Bytes::from(vec![1u8; 200]))
            .expect("first fits");
        tx.try_send(Bytes::from(vec![2u8; 200]))
            .expect("second fits");
        assert_eq!(budget.used_bytes(), 400);
        assert_eq!(budget.used_entries(), 2);
        // Third exceeds both bytes (600 > 500) and entries (3 > 2).
        assert!(tx.try_send(Bytes::from(vec![3u8; 200])).is_err());
        assert_eq!(budget.used_bytes(), 400);
        assert_eq!(budget.used_entries(), 2);
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "both limits drain").await;
        assert_eq!(got.len(), 400);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
    }

    #[tokio::test]
    async fn held_message_keeps_budget_and_drop_releases_it() {
        let budget = Budget::new(4096, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let tx = Tx::new(budget.clone(), tx);
        tx.try_send(Bytes::from(vec![7u8; 1000])).expect("enqueue");
        assert_eq!(budget.used_bytes(), 1000);
        assert_eq!(budget.used_entries(), 1);
        let item = rx.recv().await.expect("item");
        assert_eq!(
            budget.used_bytes(),
            1000,
            "queued-but-held bytes remain charged"
        );
        drop(item);
        assert_eq!(budget.used_bytes(), 0, "last byte drop releases the budget");
        assert_eq!(budget.used_entries(), 0);
        drop(tx);
    }

    #[tokio::test]
    async fn receiver_drop_unblocks_sender_and_sender_drop_yields_eof() {
        // Receiver gone: a queued sender must fail closed promptly, not hang.
        let budget = Budget::new(4096, 64);
        let (tx, rx) = mpsc::channel::<QueuedBytes>(4);
        let mut tx = Tx::new(budget.clone(), tx);
        tx.try_send(Bytes::from_static(b"a")).expect("enqueue");
        drop(rx);
        let res = tokio::time::timeout(Duration::from_secs(2), tx.send(Bytes::from_static(b"b")))
            .await
            .expect("sender must not hang after receiver drop");
        assert!(res.is_err(), "expected closed-channel error, got {res:?}");

        // Sender gone: receiver sees EOF.
        let budget2 = Budget::new(4096, 64);
        let (tx2, mut rx2) = mpsc::channel::<QueuedBytes>(4);
        let tx2 = Tx::new(budget2.clone(), tx2);
        drop(tx2);
        let eof = tokio::time::timeout(Duration::from_secs(2), async {
            matches!(rx2.recv().await, None)
        })
        .await
        .expect("EOF deadline");
        assert!(eof, "receiver must see EOF after sender drop");
        assert_eq!(budget2.used_bytes(), 0);
    }

    #[tokio::test]
    async fn cancellation_during_permit_wait_does_not_leak_permits() {
        let budget = Budget::new(1024, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let mut tx = Tx::new(budget.clone(), tx);
        tx.try_send(Bytes::from(vec![1u8; 1024]))
            .expect("fill budget");
        assert_eq!(budget.used_bytes(), 1024);

        // Parked on the byte budget; cancel it while waiting.
        let parked = tokio::time::timeout(
            Duration::from_millis(100),
            tx.send(Bytes::from_static(b"x")),
        )
        .await;
        assert!(parked.is_err(), "send should be parked");
        assert_eq!(budget.used_bytes(), 1024, "cancelled wait must not enqueue");

        // Drain the queued message, then reuse the same budget/channel: a
        // fresh 1024-byte send must succeed, proving the cancelled wait
        // held no permits and nothing leaked.
        let item = rx.recv().await.expect("item");
        assert_eq!(item.len(), 1024);
        drop(item);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
        tx.try_send(Bytes::from(vec![2u8; 1024]))
            .expect("fresh send after cancellation");
        assert_eq!(budget.used_bytes(), 1024);
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "cancel drain").await;
        assert_eq!(got.len(), 1024);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
    }

    #[tokio::test]
    async fn too_large_is_finite_and_does_not_consume_budget() {
        let budget = Budget::new(1024, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let tx = Tx::new(budget.clone(), tx);
        // try_send is synchronous and must return TooLarge immediately
        // (no allocation, no wait).
        let err = tx.try_send(Bytes::from(vec![0u8; 2048]));
        assert!(matches!(err, Err(TrySendError::TooLarge)), "got {err:?}");
        assert_eq!(budget.used_bytes(), 0, "TooLarge must not charge");
        assert_eq!(budget.used_entries(), 0);
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "toolarge drain").await;
        assert!(got.is_empty());
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn repeated_fill_drain_reinject_keeps_accounting_exact() {
        let budget = Budget::new(1000, 64);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
        let tx = Tx::new(budget.clone(), tx);
        for round in 0..5u32 {
            for _ in 0..4usize {
                tx.try_send(Bytes::from(vec![round as u8; 200]))
                    .expect("fill round");
            }
            assert_eq!(budget.used_bytes(), 800);
            assert_eq!(budget.used_entries(), 4);
            let item = rx.recv().await.expect("item");
            drop(item);
            assert_eq!(budget.used_bytes(), 600);
            assert_eq!(budget.used_entries(), 3);
            // Re-inject the same size after the free.
            tx.try_send(Bytes::from(vec![0xEE; 200])).expect("reinject");
            assert_eq!(budget.used_bytes(), 800);
            assert_eq!(budget.used_entries(), 4);
            // Drain exactly the four queued items and reset before the
            // next round (the sender is still alive, so no EOF yet).
            for _ in 0..4 {
                let item = rx.recv().await.expect("round item");
                drop(item);
            }
            assert_eq!(budget.used_bytes(), 0);
            assert_eq!(budget.used_entries(), 0);
        }
        drop(tx);
        let eof = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("EOF deadline after sender drop")
            .is_none();
        assert!(eof, "receiver must see EOF after the final sender drop");
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.used_entries(), 0);
    }

    #[tokio::test]
    async fn many_small_messages_hit_entry_limit_not_byte_limit() {
        let budget = Budget::new(1024 * 1024, 8);
        let (tx, mut rx) = mpsc::channel::<QueuedBytes>(8);
        let tx = Tx::new(budget.clone(), tx);
        for i in 0..8usize {
            tx.try_send(Bytes::from(vec![i as u8; 100]))
                .expect("first eight fit");
        }
        assert_eq!(budget.used_bytes(), 800);
        assert_eq!(budget.used_entries(), 8);
        assert!(
            tx.try_send(Bytes::from(vec![9u8; 100])).is_err(),
            "entry Full expected"
        );
        assert_eq!(budget.used_bytes(), 800, "byte budget must not bind");
        // Free one entry, retry, then drain all.
        let item = rx.recv().await.expect("item");
        drop(item);
        tx.try_send(Bytes::from(vec![8u8; 100]))
            .expect("retry after entry release");
        drop(tx);
        let got = drain_with_deadline(&mut rx, &budget, "many small drain").await;
        assert_eq!(got.len(), 8 * 100);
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
        tx.try_send(Bytes::from_static(b"y"))
            .expect("retry after slot free");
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
