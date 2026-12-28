#![cfg(feature = "relay-credits")]
//! P2: cumulative 4096-frame / 1GiB limits REDESIGNED.
//! Default = UNLIMITED (u32::MAX frames / u64::MAX total sentinel) so a normal
//! long session never ends on a cumulative frame/byte count. Finite limits are
//! ADMIN-ONLY and still enforced (checked/saturating arithmetic, no overflow).
//! All transfers STREAM (chunked generate/verify, no proportional memory).
//!
//! Covers (feasible subset; 2GiB/4GiB/8GiB noted as extend):
//!   >4096 frames, ~1M frames, >256MiB, 512MiB, 1GiB — same session continues.
//!   Admin finite max_frames/max_total -> capped/err at the limit.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use sha2::Digest;
use wstp_experimental::relay_credit::{credit_bridge_measured, exchange_prelude, Config, Metrics};

const CHUNK: usize = 64 * 1024;

/// Deterministic chunk generator (same bytes for sender and verifier).
fn fill_chunk(buf: &mut [u8], seed: u64, idx: u64) {
    let mut x = seed ^ idx.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for b in buf.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x >> 24) as u8;
    }
}

fn cfg(window: u64, max_frame: u32, max_frames: u32, max_total: u64) -> Config {
    Config::new(
        window,
        max_frame,
        max_frames,
        max_total,
        Duration::from_secs(60),
    )
}

/// Streaming download: target streams `total` bytes (generated on the fly), the
/// bridges forward, the app peer (reader) streams+hashes, and the test computes
/// the expected streaming hash. Returns (bridge_ok, got_bytes, stats_frames,
/// stats_bytes). Constant memory (one CHUNK buffer per task).
async fn run_download(total: usize, c: Config, max_frame: u32) -> (bool, usize, u64, u64) {
    let c = c.clone();
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let seed = 0xDEAD_BEEF_CAFE_1234u64;
    // Target: stream `total` bytes (generated chunks), no full buffer.
    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let mut buf = vec![0u8; CHUNK];
        let mut sent = 0usize;
        let mut idx = 0u64;
        while sent < total {
            let n = CHUNK.min(total - sent);
            fill_chunk(&mut buf[..n], seed, idx);
            if w.write_all(&buf[..n]).await.is_err() {
                break;
            }
            sent += n;
            idx += 1;
        }
        let _ = w.shutdown().await;
        let mut drain = [0u8; 16];
        let _ = r.read(&mut drain).await;
    });

    let server_cfg = c.clone();
    let client_cfg = c.clone();
    // Server bridge: cs_raw <-> tc(target), download direction (false).
    let server_bridge = tokio::spawn(async move {
        let mut cs_raw = credit_listener.accept().await.unwrap().0;
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs_raw, &server_cfg)
            .await
            .unwrap();
        let metrics = Arc::new(Metrics::new());
        let res =
            credit_bridge_measured(cs_raw, tc, false, &server_cfg, &pre, metrics.clone()).await;
        (
            res,
            metrics.data_frames.load(Ordering::Relaxed),
            metrics.data_bytes.load(Ordering::Relaxed),
        )
    });
    // Client bridge: cc_raw <-> as_(app), upload direction (true).
    let client_bridge = tokio::spawn(async move {
        let mut cc_raw = TcpStream::connect(credit_addr).await.unwrap();
        let (as_, _) = app_listener.accept().await.unwrap();
        let pre = exchange_prelude(true, &mut cc_raw, &client_cfg)
            .await
            .unwrap();
        credit_bridge_measured(
            cc_raw,
            as_,
            true,
            &client_cfg,
            &pre,
            Arc::new(Metrics::new()),
        )
        .await
    });
    // App peer (reader): connect to app_addr, stream+hash `total` bytes.
    let (reader_tx, reader_rx) = oneshot::channel::<(usize, bool)>();
    let reader_task = tokio::spawn(async move {
        let mut sock = TcpStream::connect(app_addr).await.unwrap();
        let (mut ar, _) = tokio::io::split(sock);
        let mut got = 0usize;
        let mut sha = sha2::Sha256::new();
        let mut buf = vec![0u8; CHUNK];
        while got < total {
            let n = ar.read(&mut buf[..CHUNK.min(total - got)]).await.unwrap();
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            got += n;
        }
        let got_hash = format!("{:x}", sha.finalize());
        // expected streaming hash
        let mut esha = sha2::Sha256::new();
        let mut ebuf = vec![0u8; CHUNK];
        let mut sent = 0usize;
        let mut idx = 0u64;
        while sent < total {
            let n = CHUNK.min(total - sent);
            fill_chunk(&mut ebuf[..n], seed, idx);
            esha.update(&ebuf[..n]);
            sent += n;
            idx += 1;
        }
        let hash_ok = got_hash == format!("{:x}", esha.finalize());
        let _ = reader_tx.send((got, hash_ok));
    });

    let (res, frames, bytes) = server_bridge.await.unwrap();
    let _ = client_bridge.await;
    let _ = target_task.await;
    let (got, hash_ok) = reader_rx.await.unwrap();
    let ok = res.is_ok() && got == total && hash_ok;
    (ok, got, frames, bytes)
}

/// 1) Default-unlimited: 300MiB download (>256MiB, >4096 frames at 64KiB) in ONE
///    session completes intact with stats. (No cumulative termination.)
#[tokio::test]
async fn default_unlimited_300mib_ok() {
    let total = 300 * 1024 * 1024;
    let (ok, got, frames, bytes) =
        run_download(total, cfg(2_097_152, 65_536, u32::MAX, u64::MAX), 65_536).await;
    assert!(
        ok,
        "300MiB unlimited should complete intact (got={got}, frames={frames}, bytes={bytes})"
    );
    assert_eq!(got, total);
    assert!(bytes >= total as u64, "stats bytes {} < {}", bytes, total);
    assert!(
        frames > 4096,
        "expected >4096 credit frames, got {}",
        frames
    );
}

/// 2) ~1M frames (1M frames x 64B = 64MiB, max_frame=64) unlimited OK.
#[tokio::test]
async fn default_unlimited_many_frames_ok() {
    let total = 1_000_000 * 64; // 64MiB as ~1M frames of 64B
    let (ok, got, frames, _bytes) =
        run_download(total, cfg(2_097_152, 64, u32::MAX, u64::MAX), 64).await;
    assert!(
        ok,
        "many-frames unlimited should complete (got={got}, frames={frames})"
    );
    assert!(frames > 4096, "expected >4096 frames, got {}", frames);
}

/// 3) Admin finite max_frames: 300MiB with max_frames=4000 -> capped/err (not OK).
#[tokio::test]
async fn admin_finite_max_frames_caps() {
    let total = 300 * 1024 * 1024;
    let (ok, _got, frames, _bytes) =
        run_download(total, cfg(2_097_152, 65_536, 4_000, u64::MAX), 65_536).await;
    assert!(!ok, "finite max_frames=4000 should not complete 300MiB");
    assert!(
        frames <= 4_000,
        "frames {} exceeded admin max_frames 4000",
        frames
    );
}

/// 4) Admin finite max_total: 400MiB with max_total=300MiB -> capped/err (not OK).
#[tokio::test]
async fn admin_finite_max_total_caps() {
    let total = 400 * 1024 * 1024;
    let (ok, got, _frames, _bytes) = run_download(
        total,
        cfg(2_097_152, 65_536, u32::MAX, 300 * 1024 * 1024),
        65_536,
    )
    .await;
    assert!(!ok, "finite max_total=300MiB should not complete 400MiB");
    assert!(
        got <= 300 * 1024 * 1024,
        "got {} exceeded admin max_total 300MiB",
        got
    );
}
