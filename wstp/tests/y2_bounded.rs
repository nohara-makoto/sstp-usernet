//! R39 Y2 integration: byte-bounded receive buffering on the real adapter.
//!
//! Run with: cargo test --features y2-bounded-receive --test y2_bounded
//! Without the feature the file compiles a single guard test, so the default
//! build's test suite stays green and Y2 remains opt-in.

#[cfg(feature = "y2-bounded-receive")]
use bytes::Bytes;
#[cfg(feature = "y2-bounded-receive")]
use std::time::{Duration, Instant};
#[cfg(feature = "y2-bounded-receive")]
use tokio::io::AsyncReadExt;
#[cfg(feature = "y2-bounded-receive")]
use tokio::sync::mpsc;

#[cfg(feature = "y2-bounded-receive")]
use wstp_experimental::adapter::PipeStream;
#[cfg(feature = "y2-bounded-receive")]
use wstp_experimental::y2_buffer::{self, Budget, QueuedBytes, TrySendError, Tx};

#[cfg(not(feature = "y2-bounded-receive"))]
#[test]
fn y2_feature_off_by_default() {
    assert!(
        !cfg!(feature = "y2-bounded-receive"),
        "Y2 must be opt-in; the default build must not enable it"
    );
}

#[cfg(feature = "y2-bounded-receive")]
fn y2_channel(budget_bytes: usize, entries: usize) -> (Tx, PipeStream, std::sync::Arc<Budget>) {
    // Real adapter read side (PipeStream) over a Y2 queue with a custom
    // budget; the write side stays the adapter's mpsc sender.
    let budget = Budget::new(budget_bytes, entries);
    let (tx, rx) = mpsc::channel::<QueuedBytes>(entries);
    let tx = Tx::new(budget.clone(), tx);
    let rx = wstp_experimental::y2_buffer::Rx::new(budget.clone(), rx);
    let (out_tx, _out_rx) = mpsc::channel::<Bytes>(16);
    let stream = PipeStream::new(rx, out_tx, 64 * 1024);
    (tx, stream, budget)
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_blocks_on_byte_budget_not_entry_count() {
    let (mut tx, mut reader, budget) = y2_channel(4 * 1024 * 1024, 8192);

    // Consumer waits for the budget to fill, then drains: the sender must
    // block on the byte cap rather than finish early.
    let consumer_budget = budget.clone();
    let (full_tx, full_rx) = tokio::sync::oneshot::channel::<()>();
    let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
    let consumer = tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs(5);
        while consumer_budget.used_bytes() < 4 * 1024 * 1024 {
            assert!(Instant::now() < deadline, "budget never filled");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let _ = full_tx.send(());
        go_rx.await.expect("test did not release the consumer");
        let mut got = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        got
    });

    let producer = tokio::spawn(async move {
        let mut sent = 0usize;
        for i in 0..200usize {
            let data = Bytes::from(vec![i as u8; 64 * 1024]);
            tx.send(data).await.expect("send");
            sent += 64 * 1024;
        }
        sent
    });

    // While the producer is parked on the 4 MiB budget it must not finish
    // and must not drop data.
    full_rx
        .await
        .expect("consumer never observed a full budget");
    assert!(
        !producer.is_finished(),
        "producer must block on the byte budget (used={} budget={})",
        budget.used_bytes(),
        budget.budget_bytes()
    );
    assert_eq!(budget.used_bytes(), 4 * 1024 * 1024);
    assert!(budget.max_used_bytes() <= 4 * 1024 * 1024);
    let _ = go_tx.send(());

    let sent = producer.await.expect("producer");
    let got = consumer.await.expect("consumer");
    assert_eq!(sent, 200 * 64 * 1024);
    assert_eq!(got.len(), sent as usize, "all bytes delivered exactly once");
    let mut expected = Vec::with_capacity(sent as usize);
    for i in 0..200usize {
        expected.extend_from_slice(&[i as u8; 64 * 1024]);
    }
    assert_eq!(got, expected);
    assert_eq!(budget.used_bytes(), 0, "budget released after full drain");
    assert_eq!(budget.used_entries(), 0);
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_small_messages_do_not_hit_legacy_256_entry_limit() {
    let budget = Budget::new(4 * 1024 * 1024, 8192);
    let (tx, mut rx) = mpsc::channel::<QueuedBytes>(8192);
    let tx = Tx::new(budget.clone(), tx);

    // 2000 x 1 KiB = 2 MiB: far more entries than the legacy 256, well
    // under the 4 MiB byte budget.  All must be accepted without blocking.
    let mut expected = Vec::new();
    for i in 0..2000usize {
        let data = Bytes::from(vec![i as u8; 1024]);
        tx.try_send(data.clone())
            .expect("small message must fit (legacy 256-entry cap gone)");
        expected.extend_from_slice(&data);
    }
    assert_eq!(budget.used_bytes(), 2000 * 1024);
    assert_eq!(budget.used_entries(), 2000);
    assert!(budget.max_used_bytes() <= 4 * 1024 * 1024);
    assert_eq!(budget.over_budget_bytes(), 0);
    drop(tx);

    let mut got = Vec::new();
    while let Some(item) = rx.recv().await {
        got.extend_from_slice(item.bytes());
    }
    assert_eq!(got, expected);
    assert_eq!(budget.used_bytes(), 0);
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_budget_released_only_after_last_byte() {
    let (mut tx, mut reader, budget) = y2_channel(16 * 1024 * 1024, 8192);

    tx.send(Bytes::from(vec![0x5au8; 64 * 1024]))
        .await
        .expect("send");
    assert_eq!(budget.used_bytes(), 64 * 1024);

    let mut buf = [0u8; 1024];
    for i in 0..63 {
        let n = reader.read(&mut buf).await.expect("read");
        assert_eq!(n, 1024);
        assert_eq!(
            budget.used_bytes(),
            64 * 1024,
            "message must stay charged after {n} bytes (byte {i})"
        );
    }
    // Final 1 KiB completes the message: only now is the budget released.
    let n = reader.read(&mut buf).await.expect("read");
    assert_eq!(n, 1024);
    assert_eq!(budget.used_bytes(), 0, "last byte releases the budget");
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_empty_message_is_skipped_not_eof() {
    let (mut tx, mut reader, _budget) = y2_channel(16 * 1024 * 1024, 8192);
    tx.send(Bytes::new()).await.expect("empty send");
    tx.send(Bytes::from_static(b"payload"))
        .await
        .expect("data send");

    let mut buf = [0u8; 16];
    let n = reader.read(&mut buf).await.expect("read");
    assert_eq!(n, 7);
    assert_eq!(&buf[..n], b"payload");
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_try_send_full_enqueues_nothing() {
    let budget = Budget::new(4096, 64);
    let (tx, mut rx) = mpsc::channel::<QueuedBytes>(64);
    let tx = Tx::new(budget.clone(), tx);

    let mut accepted: Vec<u8> = Vec::new();
    let mut rejected = 0usize;
    for i in 0usize..1000 {
        let data = Bytes::from(vec![i as u8; 100]);
        match tx.try_send(data.clone()) {
            Ok(()) => accepted.extend_from_slice(&data),
            Err(TrySendError::Full) => rejected += 1,
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    drop(tx);
    assert!(rejected > 0, "buffer must actually fill");
    assert_eq!(budget.used_bytes(), accepted.len());
    assert!(budget.used_bytes() <= 4096);

    // The rejected message is not in the stream; accepted bytes are intact.
    let mut got = Vec::new();
    while let Some(item) = rx.recv().await {
        got.extend_from_slice(item.bytes());
    }
    assert_eq!(got, accepted);
    assert_eq!(budget.used_bytes(), 0);
}

#[cfg(feature = "y2-bounded-receive")]
#[tokio::test]
async fn y2_message_larger_than_budget_fails_closed() {
    let budget = Budget::new(1024, 16);
    let (tx, _rx) = mpsc::channel::<QueuedBytes>(16);
    let mut tx = Tx::new(budget.clone(), tx);
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        tx.send(Bytes::from(vec![0u8; 2048])),
    )
    .await
    .expect("must not block")
    .expect_err("must reject a message larger than the budget");
    assert!(matches!(
        err,
        wstp_experimental::y2_buffer::SendError::TooLarge
    ));
    assert_eq!(budget.used_bytes(), 0);
}

#[cfg(feature = "y2-bounded-receive")]
#[test]
fn y2_sizing_never_below_legacy_worst_case() {
    // Default CLI limits: 256 x 64 KiB legacy worst case = 16 MiB.
    assert_eq!(
        y2_buffer::budget_for(256, 64 * 1024),
        (y2_buffer::MIN_RECEIVE_BYTES, y2_buffer::MIN_RECEIVE_ENTRIES)
    );
    // The entry guard is never the legacy 256.
    assert!(y2_buffer::budget_for(256, 64 * 1024).1 > 256);
    // A larger operator queue scales the byte bound (never shrinks it).
    assert!(y2_buffer::budget_for(1024, 64 * 1024).0 >= 1024 * 64 * 1024);
    // No wraparound on absurd inputs.
    assert_eq!(y2_buffer::budget_for(usize::MAX, usize::MAX).0, usize::MAX);
}
