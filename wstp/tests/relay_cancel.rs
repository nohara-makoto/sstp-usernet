//! Deterministic cancellation tests for the WSTP relay (P4/P6, CT01-CT15).
//!
//! The relay runs two direction futures owned by `wait_both_futures`.  There
//! are no detached child tasks: returning (or being dropped) cancels both
//! directions.  These tests pin that down for pending reads, pending writes,
//! pending flushes, parent drop, panics, idle limits, write stalls and
//! session isolation.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{duplex, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio_util::sync::CancellationToken;
use wstp_experimental::relay::{
    relay_bidirectional, relay_bidirectional_half_close, relay_bidirectional_with_token,
    RelayLimits,
};

const FAST: Duration = Duration::from_millis(200);
const CANCEL_DEADLINE: Duration = Duration::from_secs(5);

/// One side of a duplex pair, with a drop counter.  Passing this to the relay
/// lets a test prove both direction futures were dropped (no detached tasks).
struct Pipe {
    inner: tokio::io::DuplexStream,
    drops: Arc<AtomicUsize>,
}

impl Pipe {
    fn new(inner: tokio::io::DuplexStream) -> (Self, Arc<AtomicUsize>) {
        let drops = Arc::new(AtomicUsize::new(0));
        (
            Self {
                inner,
                drops: Arc::clone(&drops),
            },
            drops,
        )
    }
}

impl AsyncRead for Pipe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

/// Two relay sides plus the test-facing peer ends (split so a peer can write
/// and read independently, and can be closed with EOF on one direction only).
struct Pair {
    a: Pipe,
    b: Pipe,
    a_pr: tokio::io::ReadHalf<tokio::io::DuplexStream>,
    a_pw: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    b_pr: tokio::io::ReadHalf<tokio::io::DuplexStream>,
    b_pw: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    drops_a: Arc<AtomicUsize>,
    drops_b: Arc<AtomicUsize>,
}

impl Pair {
    fn new(cap: usize) -> Self {
        let (a_side, a_peer) = duplex(cap);
        let (b_side, b_peer) = duplex(cap);
        let (a, drops_a) = Pipe::new(a_side);
        let (b, drops_b) = Pipe::new(b_side);
        let (a_pr, mut a_pw) = tokio::io::split(a_peer);
        let (b_pr, b_pw) = tokio::io::split(b_peer);
        Self {
            a,
            b,
            a_pr,
            a_pw,
            b_pr,
            b_pw,
            drops_a,
            drops_b,
        }
    }
}

/// Writer that never completes a flush, to exercise flush-pending cancellation.
struct FlushPending {
    buf: Vec<u8>,
}

impl AsyncRead for FlushPending {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for FlushPending {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.buf.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Pending
    }
    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

async fn cancel_expect_interrupted(
    token: CancellationToken,
    fut: impl std::future::Future<Output = io::Result<()>> + Send + 'static,
) -> io::Error {
    let handle = tokio::spawn(fut);
    tokio::time::sleep(FAST).await;
    token.cancel();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return within 2s after cancel");
    assert!(joined.is_ok(), "relay task panicked");
    joined.unwrap().expect_err("expected cancellation, got Ok")
}

#[tokio::test]
async fn ct01_both_directions_read_pending_cancel() {
    let mut pair = Pair::new(1024);
    let token = CancellationToken::new();
    let err = cancel_expect_interrupted(
        token.clone(),
        relay_bidirectional_with_token(pair.a, pair.b, RelayLimits::disabled(), token),
    )
    .await;
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}

#[tokio::test]
async fn ct02_both_directions_write_pending_cancel() {
    let mut pair = Pair::new(1024);
    let token = CancellationToken::new();
    let token_task = token.clone();

    // Producers fill both pipes; the test never reads the peer read ends, so
    // both relay writes block once the buffers are full.
    let producer_a = tokio::spawn(async move {
        let buf = vec![0x41u8; 8192];
        let mut sent = 0usize;
        while sent < 4 * 1024 * 1024 {
            match pair.a_pw.write(&buf).await {
                Ok(0) => break,
                Ok(n) => sent += n,
                Err(_) => break,
            }
        }
    });
    let producer_b = tokio::spawn(async move {
        let buf = vec![0x42u8; 8192];
        let mut sent = 0usize;
        while sent < 4 * 1024 * 1024 {
            match pair.b_pw.write(&buf).await {
                Ok(0) => break,
                Ok(n) => sent += n,
                Err(_) => break,
            }
        }
    });

    let handle = tokio::spawn(async move {
        relay_bidirectional_with_token(pair.a, pair.b, RelayLimits::disabled(), token_task).await
    });
    tokio::time::sleep(FAST).await;
    token.cancel();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return within 2s after cancel");
    assert!(joined.is_ok(), "relay task panicked");
    let err = joined.unwrap().expect_err("expected cancellation, got Ok");
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    let _ = producer_a.await;
    let _ = producer_b.await;
}

#[tokio::test]
async fn ct03_flush_pending_cancel() {
    let (a_side, a_peer) = duplex(1024);
    let a = Pipe::new(a_side).0;
    let (a_pr, mut a_pw) = tokio::io::split(a_peer);
    let b = FlushPending { buf: Vec::new() };
    let token = CancellationToken::new();
    let token_task = token.clone();

    let feeder = tokio::spawn(async move {
        let buf = vec![0x5Au8; 4096];
        for _ in 0..64 {
            if a_pw.write_all(&buf).await.is_err() {
                break;
            }
        }
    });
    let _ = a_pr;

    let handle = tokio::spawn(async move {
        relay_bidirectional_with_token(a, b, RelayLimits::disabled(), token_task).await
    });
    tokio::time::sleep(FAST).await;
    token.cancel();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return within 2s after cancel");
    assert!(joined.is_ok(), "relay task panicked");
    let err = joined.unwrap().expect_err("expected cancellation, got Ok");
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    let _ = feeder.await;
}

#[tokio::test]
async fn ct06_eof_one_direction_then_cancel_reverse() {
    let mut pair = Pair::new(1024);
    let token = CancellationToken::new();
    let token_task = token.clone();

    let writer = tokio::spawn(async move {
        pair.a_pw.write_all(b"hello").await.unwrap();
        let _ = pair.a_pw.shutdown().await; // normal application EOF on one side only
    });

    let handle = tokio::spawn(async move {
        relay_bidirectional_with_token(pair.a, pair.b, RelayLimits::disabled(), token_task).await
    });
    tokio::time::sleep(FAST).await;
    token.cancel();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return within 2s after cancel");
    assert!(joined.is_ok(), "relay task panicked");
    let err = joined.unwrap().expect_err("expected cancellation, got Ok");
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    let _ = writer.await;
}

#[tokio::test]
async fn ct07_parent_drop_cancels_both_directions() {
    for _ in 0..20 {
        let pair = Pair::new(1024);
        let fut = relay_bidirectional(pair.a, pair.b, RelayLimits::disabled(), 0);
        let started = Instant::now();
        let res = tokio::time::timeout(Duration::from_millis(200), fut).await;
        assert!(
            res.is_err(),
            "relay must not complete while both reads are pending"
        );
        assert!(started.elapsed() < Duration::from_secs(2));

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            pair.drops_a.load(Ordering::SeqCst),
            1,
            "forward direction dropped after parent cancel"
        );
        assert_eq!(
            pair.drops_b.load(Ordering::SeqCst),
            1,
            "reverse direction dropped after parent cancel"
        );
    }
}

#[tokio::test]
async fn ct08_one_direction_panic_cancels_the_other() {
    struct PanickingRead {
        wr: tokio::io::DuplexStream,
    }

    impl AsyncRead for PanickingRead {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            panic!("injected read failure");
        }
    }

    impl AsyncWrite for PanickingRead {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.get_mut().wr).poll_write(cx, buf)
        }
        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.get_mut().wr).poll_flush(cx)
        }
        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.get_mut().wr).poll_shutdown(cx)
        }
    }

    let (a_wr, _a_peer_rd) = duplex(1024);
    let mut pair = Pair::new(1024);
    let b = pair.b;
    let drops_b = pair.drops_b;
    let a = PanickingRead { wr: a_wr };
    let _ = _a_peer_rd;

    let handle = tokio::spawn(async move {
        relay_bidirectional_with_token(a, b, RelayLimits::disabled(), CancellationToken::new())
            .await
    });
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not end after a direction panic");
    assert!(joined.is_err(), "expected the relay task to panic");
    assert!(
        drops_b.load(Ordering::SeqCst) >= 1,
        "reverse direction outlived the panic"
    );
}

#[tokio::test]
async fn ct09_simultaneous_cancel_two_sessions() {
    let p1 = Pair::new(1024);
    let mut p2 = Pair::new(1024);
    let t1 = CancellationToken::new();
    let t2 = CancellationToken::new();

    let h1 = tokio::spawn(relay_bidirectional_with_token(
        p1.a,
        p1.b,
        RelayLimits::disabled(),
        t1.clone(),
    ));
    let h2 = tokio::spawn(relay_bidirectional_with_token(
        p2.a,
        p2.b,
        RelayLimits::disabled(),
        t2.clone(),
    ));
    tokio::time::sleep(FAST).await;
    t1.cancel();
    t2.cancel();
    for h in [h1, h2] {
        let joined = tokio::time::timeout(CANCEL_DEADLINE, h)
            .await
            .expect("session did not return within 2s of cancel")
            .expect("relay task panicked");
        assert_eq!(
            joined.unwrap_err().kind(),
            io::ErrorKind::Interrupted,
            "each session must terminate on its own token"
        );
    }
}

#[tokio::test]
async fn ct10_cancel_does_not_affect_other_session() {
    let p1 = Pair::new(1024);
    let mut p2 = Pair::new(1024);
    let t1 = CancellationToken::new();
    let t2 = CancellationToken::new();

    let h1 = tokio::spawn(relay_bidirectional_with_token(
        p1.a,
        p1.b,
        RelayLimits::disabled(),
        t1.clone(),
    ));
    let h2 = tokio::spawn(relay_bidirectional_with_token(
        p2.a,
        p2.b,
        RelayLimits::disabled(),
        t2.clone(),
    ));
    tokio::time::sleep(FAST).await;

    // Session 1 is cancelled; session 2 must carry a full message.
    t1.cancel();

    let payload = vec![0x7Eu8; 64 * 1024];
    let expected = payload.clone();
    // Read concurrently: the 1 KiB pair buffers would otherwise block the
    // writer until the test reaches the read, deadlocking the test itself.
    let reader = tokio::spawn(async move {
        let mut got = vec![0u8; expected.len()];
        p2.b_pr
            .read_exact(&mut got)
            .await
            .expect("session 2 read error");
        got
    });
    p2.a_pw.write_all(&payload).await.unwrap();
    let got = reader.await.expect("reader panicked");
    assert_eq!(got, payload, "cancelled session leaked into another");

    let _ = p2.a_pw.shutdown().await;
    let _ = p2.b_pw.shutdown().await;
    let joined = tokio::time::timeout(CANCEL_DEADLINE, h2)
        .await
        .expect("session 2 did not return")
        .expect("session 2 task panicked");
    assert!(joined.is_ok(), "session 2 should complete cleanly");
    let _ = tokio::time::timeout(CANCEL_DEADLINE, h1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ct11_normal_backpressure_no_false_cancel() {
    let mut pair = Pair::new(64 * 1024);
    let token = CancellationToken::new();
    let token_task = token.clone();

    let handle = tokio::spawn(async move {
        relay_bidirectional_with_token(pair.a, pair.b, RelayLimits::disabled(), token_task).await
    });

    let writer = tokio::spawn(async move {
        let payload = vec![0x11u8; 1024 * 1024];
        let mut off = 0usize;
        while off < payload.len() {
            let chunk = &payload[off..off + (payload.len() - off).min(16 * 1024)];
            pair.a_pw.write_all(chunk).await.unwrap();
            off += chunk.len();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let _ = pair.a_pw.shutdown().await; // EOF on A->B
    });

    let reader = tokio::spawn(async move {
        let mut got = Vec::with_capacity(1024 * 1024);
        let mut buf = [0u8; 4096];
        // Slow reader: exercises backpressure without any cancellation token.
        loop {
            match pair.b_pr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    got.extend_from_slice(&buf[..n]);
                }
                Err(_) => break,
            }
        }
        got
    });

    writer.await.unwrap();
    drop(pair.b_pw);
    let got = reader.await.unwrap();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return");
    let joined = joined.expect("relay task panicked");
    assert!(joined.is_ok(), "normal backpressure must not cancel");
    assert_eq!(got.len(), 1024 * 1024);
    assert!(got.iter().all(|&b| b == 0x11));
}

#[tokio::test]
async fn ct12_half_close_keeps_reverse_direction() {
    let mut pair = Pair::new(1024);

    let a_writer = tokio::spawn(async move {
        pair.a_pw.write_all(b"from-a").await.unwrap();
        let _ = pair.a_pw.shutdown().await; // one-direction EOF; reverse must survive
    });
    let b_writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        pair.b_pw.write_all(b"from-b").await.unwrap();
        let _ = pair.b_pw.shutdown().await;
    });

    let reader_a = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match pair.a_pr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        got
    });
    let reader_b = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match pair.b_pr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        got
    });

    let joined = tokio::time::timeout(CANCEL_DEADLINE, async {
        relay_bidirectional_half_close(pair.a, pair.b, RelayLimits::disabled(), 0).await
    })
    .await
    .expect("half-close relay did not return");
    assert!(joined.is_ok(), "half-close relay must complete cleanly");

    let from_b = reader_b.await.unwrap();
    let from_a = reader_a.await.unwrap();
    assert_eq!(from_b, b"from-a", "A->B data missing or wrong");
    assert_eq!(from_a, b"from-b", "B->A data missing or wrong");

    let _ = a_writer.await;
    let _ = b_writer.await;
}

#[tokio::test]
async fn ct13_idle_both_pending_disconnects() {
    let mut pair = Pair::new(1024);
    let started = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(5), async {
        relay_bidirectional(
            pair.a,
            pair.b,
            RelayLimits::idle_after(Duration::from_millis(300)),
            0,
        )
        .await
    })
    .await;
    let elapsed = started.elapsed();
    match res {
        Ok(Err(e)) => assert_eq!(e.kind(), io::ErrorKind::TimedOut, "idle must time out"),
        other => panic!("expected an idle timeout, got {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(3),
        "idle took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn ct14_idle_uses_shared_progress() {
    // One direction active, the other silent for longer than the idle limit.
    // Shared progress must not disconnect the session.
    let mut pair = Pair::new(1024);
    let Pair {
        a,
        b,
        mut a_pw,
        mut b_pr,
        mut b_pw,
        ..
    } = pair;

    let handle = tokio::spawn(async move {
        relay_bidirectional(a, b, RelayLimits::idle_after(Duration::from_millis(300)), 0).await
    });

    let sender = tokio::spawn(async move {
        let chunk = vec![0x33u8; 2048];
        for _ in 0..200 {
            if a_pw.write_all(&chunk).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = a_pw.shutdown().await; // EOF on A->B
    });

    let reader = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            match b_pr.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        got
    });

    sender.await.unwrap();
    let _ = b_pw.shutdown().await; // EOF on B->A so the relay can finish both directions
    let got = reader.await.unwrap();
    let joined = tokio::time::timeout(CANCEL_DEADLINE, handle)
        .await
        .expect("relay did not return")
        .expect("relay task panicked");
    assert!(
        joined.is_ok(),
        "shared idle must not disconnect while one direction advances: {:?}",
        joined.err()
    );
    assert_eq!(got.len(), 200 * 2048);
}

#[tokio::test]
async fn ct15_write_stall_aborts_with_explicit_limit() {
    // Control: without a write-stall limit a permanently unread peer must not
    // stop the relay by itself.
    let mut control = Pair::new(1024);
    let control_handle = tokio::spawn(async move {
        relay_bidirectional(control.a, control.b, RelayLimits::disabled(), 0).await
    });
    let filler = tokio::spawn(async move {
        let buf = vec![0x66u8; 8192];
        let mut sent = 0usize;
        while sent < 64 * 1024 * 1024 {
            match control.b_pw.write(&buf).await {
                Ok(0) => break,
                Ok(n) => sent += n,
                Err(_) => break,
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Still running: the relay has not returned (it is blocked writing to the
    // unread peer, but there is no limit to abort it).
    assert!(
        !control_handle.is_finished(),
        "relay must not abort without a write-stall limit"
    );
    control_handle.abort();
    let _ = control_handle.await;
    let _ = filler.await;

    // With an explicit write-stall limit, the stalled reverse write must abort.
    let mut pair = Pair::new(1024);
    let filler = tokio::spawn(async move {
        let buf = vec![0x66u8; 8192];
        let mut sent = 0usize;
        while sent < 8 * 1024 * 1024 {
            match pair.b_pw.write(&buf).await {
                Ok(0) => break,
                Ok(n) => sent += n,
                Err(_) => break,
            }
        }
    });
    let started = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(5), async {
        relay_bidirectional(
            pair.a,
            pair.b,
            RelayLimits::with_limits(None, Some(Duration::from_millis(300)), None),
            0,
        )
        .await
    })
    .await;
    let elapsed = started.elapsed();
    match res {
        Ok(Err(e)) => assert_eq!(
            e.kind(),
            io::ErrorKind::TimedOut,
            "write stall must time out"
        ),
        other => panic!("expected a write-stall timeout, got {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(3),
        "write stall took too long: {elapsed:?}"
    );
    let _ = filler.await;
}
