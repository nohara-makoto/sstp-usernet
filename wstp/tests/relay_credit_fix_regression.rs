//! R33 P1 regression: the credit_bridge truncation at max_frame (65536).
//!
//! Root cause (fixed): `credit_inner` drove a multi-step `read_frame` future
//! inside a `tokio::select!`. That future was re-created each iteration and
//! dropped mid-frame when another branch (`read_raw`/EOF or `sleep`) completed
//! first, consuming partial frame bytes (header + payload) and losing the frame
//! state. The next frame parse then read a payload byte as an opcode, and the
//! stream desynced (e.g. truncating a large download at 65536 when an early
//! upload FIN made `read_raw`/EOF ready while a large window was in flight).
//!
//! The fix replaces the stream `read_frame` with a persistent `BytesMut`
//! reassembly buffer plus cancellation-safe `read_buf`, and parses/processes
//! frames outside any cancellable read future, so partial frame state survives.
//!
//! These tests drive the real `credit_bridge` over an in-process loopback pair
//! (no Tee, no proxies). The download-only case with an early upload FIN and a
//! large window / max_frame is the exact trigger; content (not just length) is
//! verified. Many iterations, all must pass: the old code failed ~40% per
//! iteration here, the fixed code passes every iteration.

#![cfg(feature = "relay-credits")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use wstp_experimental::relay_credit::{credit_bridge, exchange_prelude, Config};

fn cfg_for(window: u64, max_frame: u32) -> Config {
    Config::new(
        window,
        max_frame,
        4096,
        64 * 1024 * 1024,
        Duration::from_secs(10),
    )
}

/// Deterministic pseudo-random payload so reordering/duplication/truncation is
/// detectable by content, not just length.
fn make_payload(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push((x >> 24) as u8);
    }
    out
}

struct Outcome {
    app_len: usize,
    app_ok: bool, // content matches what the target sent
    target_sent: u64,
    target_recv_upload: u64,
    server: String,
    client: String,
}

/// One in-process credit_bridge pair. The target sends `payload_len` bytes and
/// optionally echoes uploads; the app downloads the payload while optionally
/// uploading. `early_fin` half-closes the app's write immediately (bug trigger)
/// or holds it open until the download completes.
#[allow(clippy::too_many_arguments)] // independent test-fixture params, not a production API
async fn run_case(
    payload_len: usize,
    upload_bytes: Option<usize>,
    early_fin: bool,
    echo_uploads: bool,
    mf: u32,
    window: u64,
) -> Outcome {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let payload = make_payload(payload_len);
    let target_payload = payload.clone();
    let target_sent = Arc::new(AtomicU64::new(0));
    let target_recv_upload = Arc::new(AtomicU64::new(0));
    let ts = target_sent.clone();
    let tr = target_recv_upload.clone();
    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        w.write_all(&target_payload).await.unwrap();
        ts.fetch_add(payload_len as u64, Ordering::Relaxed);
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tr.fetch_add(n as u64, Ordering::Relaxed);
                    if echo_uploads && w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = w.shutdown().await;
    });

    let server_cfg = cfg_for(window, mf);
    let server_bridge = tokio::spawn(async move {
        let mut cs_raw = credit_listener.accept().await.unwrap().0;
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs_raw, &server_cfg)
            .await
            .expect("prelude");
        credit_bridge(cs_raw, tc, false, &server_cfg, &pre).await
    });
    let client_cfg = cfg_for(window, mf);
    let client_bridge = tokio::spawn(async move {
        let mut cc_raw = TcpStream::connect(credit_addr).await.unwrap();
        let (as_, _) = app_listener.accept().await.unwrap();
        let pre = exchange_prelude(true, &mut cc_raw, &client_cfg)
            .await
            .expect("prelude");
        credit_bridge(cc_raw, as_, true, &client_cfg, &pre).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    let (mut r, w) = tokio::io::split(app);
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let reader = tokio::spawn(async move {
        let mut got = Vec::with_capacity(payload_len);
        let _ = r.read_to_end(&mut got).await;
        let _ = done_tx.send(());
        got
    });
    let writer = tokio::spawn(async move {
        let mut w = w;
        if let Some(ul) = upload_bytes {
            let up = vec![0xABu8; ul];
            let _ = w.write_all(&up).await;
        }
        if early_fin {
            // Half-close the write immediately while the download is in flight.
            let _ = w.shutdown().await;
        } else {
            // Hold the write open until the reader finishes, then close.
            let _ = done_rx.await;
            let _ = w.shutdown().await;
        }
    });
    writer.await.unwrap();
    let got = reader.await.unwrap();
    let app_ok = got == payload;
    let app_len = got.len();

    let sres = tokio::time::timeout(Duration::from_secs(10), server_bridge).await;
    let cres = tokio::time::timeout(Duration::from_secs(10), client_bridge).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), target_task).await;
    let tsent = target_sent.load(Ordering::Relaxed);
    let trupt = target_recv_upload.load(Ordering::Relaxed);
    let sdesc = match sres {
        Ok(Ok(Ok(()))) => "OK".into(),
        Ok(Ok(Err(e))) => format!("ERR {e:?}"),
        Ok(Err(_)) => "PANIC".into(),
        Err(_) => "TIMEOUT".into(),
    };
    let cdesc = match cres {
        Ok(Ok(Ok(()))) => "OK".into(),
        Ok(Ok(Err(e))) => format!("ERR {e:?}"),
        Ok(Err(_)) => "PANIC".into(),
        Err(_) => "TIMEOUT".into(),
    };
    Outcome {
        app_len,
        app_ok,
        target_sent: tsent,
        target_recv_upload: trupt,
        server: sdesc,
        client: cdesc,
    }
}

fn check_download(o: &Outcome, expect: usize, tag: &str) -> Result<(), String> {
    if o.app_len != expect || !o.app_ok {
        return Err(format!(
            "{tag}: app_len={} ok={} target_sent={} srv={} cli={} (expect {expect})",
            o.app_len, o.app_ok, o.target_sent, o.server, o.client
        ));
    }
    if o.server != "OK" || o.client != "OK" {
        return Err(format!(
            "{tag}: bridge not OK srv={} cli={} (app_len={} ok={})",
            o.server, o.client, o.app_len, o.app_ok
        ));
    }
    Ok(())
}

/// The exact trigger: large download + early upload FIN + max_frame + large
/// window, clean payload (no echo). Old code truncated at 65536 (~40% per
/// iteration); fixed passes all 40.
#[tokio::test]
async fn regression_early_fin_large_download() {
    let mf = 65536u32;
    let window = 1u64 << 20; // 1 MiB, the previously failing large window
    let payload_len = 224_360usize; // > max_frame, spans multiple frames
    let iters = 40;
    let mut fails = 0;
    for i in 0..iters {
        let o = run_case(payload_len, None, true, false, mf, window).await;
        if let Err(e) = check_download(&o, payload_len, &format!("iter {i}")) {
            eprintln!("REGRESSION FAIL: {e}");
            fails += 1;
        }
    }
    assert_eq!(
        fails, 0,
        "{fails}/{iters} iterations failed (credit_bridge truncation regression)"
    );
}

/// Full-duplex: a real upload is sent and then half-closed early while a large
/// download is in flight, target drains the upload (no echo) so the download
/// stays a clean payload. Exercises both directions concurrently with the
/// early-FIN trigger and verifies the upload reached the target and the
/// download content is intact.
#[tokio::test]
async fn regression_fullduplex_early_fin() {
    let mf = 65536u32;
    let window = 2u64 << 20; // 2 MiB
    let payload_len = 300_000usize;
    let upload_len = 100_000usize;
    let iters = 20;
    let mut fails = 0;
    for i in 0..iters {
        let o = run_case(payload_len, Some(upload_len), true, false, mf, window).await;
        let mut problems: Vec<String> = Vec::new();
        if let Err(e) = check_download(&o, payload_len, &format!("fd iter {i}")) {
            problems.push(e);
        }
        if o.target_recv_upload < upload_len as u64 {
            problems.push(format!(
                "fd iter {i}: upload not fully delivered to target ({}/{upload_len})",
                o.target_recv_upload
            ));
        }
        if let Some(e) = problems.first() {
            eprintln!("REGRESSION FAIL (fd): {e}");
        }
        fails += problems.len();
    }
    assert_eq!(fails, 0, "{fails}/{iters} full-duplex iterations failed");
}
