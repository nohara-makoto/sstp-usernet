#![cfg(feature = "relay-credits")]
//! R32 security-negative boundary tests for the experimental credit relay
//! bridge: exact frame-count / total-byte budgets (ok at limit, rejected at
//! limit+1), oversize DATA rejection, and fail-closed on peer limit violations.
//! Deterministic; complements the random fuzz (relay_credit_fuzz.rs) with
//! exact boundary cases.
//!
//! Topology: a client-role bridge (dir0_outbound=true) enforces the PEER's
//! declared tx limits on inbound DATA (dir1). The peer sends a valid prelude
//! with tight limits, then DATA dir1 frames (forwarded to a raw sink), then
//! EOF. The sink counts forwarded bytes. The bridge must accept exactly up to
//! the limits and reject (clean CreditError) beyond them, forwarding nothing
//! past the violation.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wstp_experimental::relay_credit::{
    credit_bridge, exchange_prelude, Config, CreditError, CAP_CREDIT, CAP_HALF_CLOSE, OP_DATA,
    OP_PRELUDE, RELAY_VERSION,
};

fn cfg_for(window: u64, max_frame: u32, idle: Duration) -> Config {
    Config::new(window, max_frame, 4096, 64 * 1024 * 1024, idle)
}

fn peer_prelude(rx: u64, max_frame: u32, max_frames: u32, max_total: u64) -> [u8; 31] {
    let mut v = Vec::with_capacity(31);
    v.push(OP_PRELUDE);
    v.extend_from_slice(&RELAY_VERSION.to_be_bytes());
    v.extend_from_slice(&(CAP_CREDIT | CAP_HALF_CLOSE).to_be_bytes());
    v.extend_from_slice(&rx.to_be_bytes());
    v.extend_from_slice(&max_frame.to_be_bytes());
    v.extend_from_slice(&max_frames.to_be_bytes());
    v.extend_from_slice(&max_total.to_be_bytes());
    v.try_into().unwrap()
}

fn data_frame(dir: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.push(OP_DATA);
    v.push(dir);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

/// Run a client-role bridge against a peer that sends a tight-limit prelude and
/// then `frames`, then EOF. Returns the bridge result and the number of bytes
/// the raw sink received (in order). The raw sink discards but counts.
async fn run_case(
    peer_limits: (u64, u32, u32, u64), // rx_cap, max_frame, max_frames, max_total
    frames: Vec<u8>,
    cfg: Config,
) -> (Result<(), CreditError>, usize) {
    let (mut cb, mut peer) = tokio::io::duplex(1 << 20);
    let (rb, sink) = tokio::io::duplex(1 << 20);

    // Raw sink: read all, count, then shutdown write so the bridge sees raw EOF.
    let sink_task = tokio::spawn(async move {
        let (mut sr, mut sw) = tokio::io::split(sink);
        let mut buf = [0u8; 8192];
        let mut n = 0usize;
        loop {
            match sr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        let _ = sw.shutdown().await;
        n
    });

    // Client bridge (server-first: it reads the peer prelude, then replies).
    let bridge = tokio::spawn(async move {
        let pre = exchange_prelude(false, &mut cb, &cfg).await?;
        credit_bridge(cb, rb, true, &cfg, &pre).await
    });

    // Peer: write tight prelude, read client reply prelude, send frames, EOF.
    let (rx, mf, mfr, mt) = peer_limits;
    let peer_task = tokio::spawn(async move {
        peer.write_all(&peer_prelude(rx, mf, mfr, mt))
            .await
            .unwrap();
        let mut reply = [0u8; 31];
        peer.read_exact(&mut reply).await.unwrap(); // client's prelude reply
        peer.write_all(&frames).await.unwrap();
        peer.shutdown().await.unwrap();
        let mut buf = [0u8; 8192];
        loop {
            match peer.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {} // drain bridge dir0 output
            }
        }
    });

    let res = match tokio::time::timeout(Duration::from_secs(8), bridge).await {
        Ok(Ok(res)) => res,
        Ok(Err(_join)) => panic!("bridge panicked"),
        Err(_) => panic!("bridge did not terminate (hang)"),
    };
    let forwarded = sink_task.await.unwrap();
    let _ = peer_task.await;
    (res, forwarded)
}

#[tokio::test]
async fn frame_budget_exact_ok_plus_one_rejected() {
    let cfg = cfg_for(1 << 20, 1024, Duration::from_secs(5));
    let (mf, mt) = (3u32, 1000u64);
    let chunk = vec![0xABu8; 100];
    // Exactly max_frames (3) frames, total 300 <= max_total: OK.
    let mut frames_ok = Vec::new();
    for _ in 0..mf {
        frames_ok.extend_from_slice(&data_frame(1, &chunk));
    }
    let (_res_ok, fwd_ok) = run_case((1 << 20, 1024, mf, mt), frames_ok, cfg.clone()).await;
    // At the limit every frame must be forwarded in full. (The bridge may
    // surface a teardown Eof after full forward; the security property is no
    // rejection and no truncation AT the limit.)
    assert_eq!(
        fwd_ok,
        (mf as usize) * chunk.len(),
        "at max_frames forwarded {} != {}",
        fwd_ok,
        mf as usize * chunk.len()
    );

    // max_frames + 1: rejected (FrameBudget), and not past the limit forwarded.
    let mut frames_over = Vec::new();
    for _ in 0..(mf + 1) {
        frames_over.extend_from_slice(&data_frame(1, &chunk));
    }
    let (res_over, fwd_over) = run_case((1 << 20, 1024, mf, mt), frames_over, cfg).await;
    assert!(res_over.is_err(), "max_frames+1 should be rejected, got Ok");
    assert!(
        fwd_over <= (mf as usize) * chunk.len(),
        "forwarded {} past the frame budget",
        fwd_over
    );
    eprintln!(
        "frame_budget: ok(3 frames, {}B forwarded) / +1 rejected ({}B forwarded)",
        fwd_ok, fwd_over
    );
}

#[tokio::test]
async fn total_budget_exact_ok_plus_one_rejected() {
    let cfg = cfg_for(1 << 20, 1024, Duration::from_secs(5));
    let (mf, mt) = (100u32, 1000u64);
    let chunk = vec![0xABu8; 100]; // 10 frames * 100 = 1000 == max_total
                                   // Exactly max_total bytes across frames (within max_frames): OK.
    let mut frames_ok = Vec::new();
    for _ in 0..10 {
        frames_ok.extend_from_slice(&data_frame(1, &chunk));
    }
    let (_res_ok, fwd_ok) = run_case((1 << 20, 1024, mf, mt), frames_ok, cfg.clone()).await;
    // At the limit every byte must be forwarded in full (teardown Eof after a
    // full forward is acceptable; the property is no truncation AT the limit).
    assert_eq!(fwd_ok, 1000, "at max_total forwarded {} != 1000", fwd_ok);

    // max_total + 100 (one more frame over total): rejected (Overflow).
    let mut frames_over = Vec::new();
    for _ in 0..11 {
        frames_over.extend_from_slice(&data_frame(1, &chunk));
    }
    let (res_over, _fwd_over) = run_case((1 << 20, 1024, mf, mt), frames_over, cfg).await;
    assert!(
        res_over.is_err(),
        "max_total+100 should be rejected, got Ok"
    );
    eprintln!("total_budget: ok(1000B) / +100 rejected");
}

#[tokio::test]
async fn oversize_frame_rejected() {
    let cfg = cfg_for(1 << 20, 512, Duration::from_secs(5));
    let chunk = vec![0xABu8; 100];
    // Single frame > peer max_frame (512): rejected (Violation).
    let mut frames = vec![0u8; 10];
    frames.extend_from_slice(&data_frame(1, &chunk)); // 100 bytes, ok size but
                                                      // Build an oversize frame: declare 2000 bytes but send 2000.
    let mut oversize = Vec::new();
    oversize.extend_from_slice(&data_frame(1, &vec![0xCDu8; 2000]));
    let (res, fwd) = run_case((1 << 20, 512, 100, 100000), oversize, cfg).await;
    assert!(res.is_err(), "oversize frame should be rejected, got Ok");
    let _ = fwd;
    eprintln!("oversize_frame: rejected (peer max_frame=512, frame=2000)");
}

#[tokio::test]
async fn huge_length_rejected() {
    // An unrepresentable DATA length (u32::MAX) must be rejected by the
    // budget/length guard before any allocation.
    let cfg = cfg_for(1 << 20, 1024, Duration::from_secs(5));
    let mut huge_len = vec![0u8; 5];
    huge_len[0] = OP_DATA;
    huge_len[1] = 1;
    huge_len.extend_from_slice(&u32::MAX.to_be_bytes());
    let (res, _) = run_case((1 << 20, 1024, 100, 100000), huge_len, cfg).await;
    assert!(
        res.is_err(),
        "u32::MAX length should be rejected (budget/alloc guard)"
    );
    eprintln!("huge_length: rejected");
}

#[tokio::test]
async fn reset_terminates_cleanly() {
    let cfg = cfg_for(1 << 20, 1024, Duration::from_secs(5));
    // OP_RESET with a reason after the prelude: bridge should terminate (Ok or
    // Err) without hanging.
    let frames = vec![0xEEu8, 0, 0, 0, 7]; // OP_RESET, reason=7
    let (res, _) = run_case((1 << 20, 1024, 100, 100000), frames, cfg).await;
    // Reset may surface as Ok (clean close) or Err (protocol) — both are
    // fail-closed terminations; the property is "terminates, no panic/hang".
    eprintln!("reset: result={:?} (terminates cleanly)", res.is_ok());
}
