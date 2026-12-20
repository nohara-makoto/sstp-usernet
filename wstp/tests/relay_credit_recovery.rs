#![cfg(feature = "relay-credits")]
//! R32 resource-recovery / session-isolation-under-load tests for the
//! experimental credit relay bridge. Each session is an independent client/server
//! bridge pair over its own TCP streams; these tests verify:
//! - many concurrent sessions transfer distinct large payloads with NO
//!   cross-contamination (isolation under load),
//! - abrupt mass disconnect mid-transfer leaves survivor sessions correct and
//!   fresh sessions afterwards correct (recovery, no stale-state leakage),
//! - repeated connect/disconnect cycles all succeed (resource recycling).
//!
//! Deterministic, bounded, no wall-clock entropy. Each session owns its app
//! socket and bridges in one task (read/write driven concurrently via join!);
//! aborting that task (dropping the socket + bridges) simulates a client
//! disconnect. tokio TcpStream has no try_clone in 1.54, so the app is moved
//! into the task rather than shared.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wstp_experimental::relay_credit::{credit_bridge, exchange_prelude, Config};

fn test_cfg(window: u64, max_frame: u32, idle: Duration) -> Config {
    Config::new(window, max_frame, 4096, 64 * 1024 * 1024, idle)
}

/// Spawns one full session: app socket + client/server credit bridges + echo
/// target. The task runs a full-duplex echo (upload `payload`, half-close,
/// read to EOF == payload), reaps the bridges on completion, and returns the
/// echoed bytes. Aborting the handle drops the app socket and bridges
/// (simulating a client disconnect) and cleans up.
async fn start_session(cfg: Config, payload: Vec<u8>) -> JoinHandle<Vec<u8>> {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let server_cfg = cfg.clone();
    let server_bridge = tokio::spawn(async move {
        let (mut cs, _) = credit_listener.accept().await.unwrap();
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs, &server_cfg)
            .await
            .expect("prelude");
        credit_bridge(cs, tc, false, &server_cfg, &pre).await
    });
    let client_cfg = cfg.clone();
    let client_bridge = tokio::spawn(async move {
        let mut cc = TcpStream::connect(credit_addr).await.unwrap();
        let (as_, _) = app_listener.accept().await.unwrap();
        let pre = exchange_prelude(true, &mut cc, &client_cfg)
            .await
            .expect("prelude");
        credit_bridge(cc, as_, true, &client_cfg, &pre).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    drop(target_task);
    tokio::spawn(async move {
        let (r, w) = tokio::io::split(app);
        let writer = async move {
            let mut w = w;
            let ok = w.write_all(&payload).await.is_ok() && w.shutdown().await.is_ok();
            ok
        };
        let reader = async move {
            let mut r = r;
            let mut v = Vec::new();
            let _ = r.read_to_end(&mut v).await;
            v
        };
        let (wr, got) = tokio::join!(writer, reader);
        assert!(wr, "writer failed");
        // Reap bridges on clean completion (abort drops them instead).
        let _ = tokio::time::timeout(Duration::from_secs(10), client_bridge).await;
        let _ = tokio::time::timeout(Duration::from_secs(10), server_bridge).await;
        got
    })
}

fn payload_for(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_mul(31).wrapping_add(i as u8) ^ (i as u8).wrapping_mul(7))
        .collect()
}

#[tokio::test]
async fn isolation_under_load_no_cross_contamination() {
    let cfg = test_cfg(4096, 1024, Duration::from_secs(30));
    const N: usize = 24;
    let len = 256 * 1024;
    let mut handles: Vec<(usize, JoinHandle<Vec<u8>>)> = Vec::new();
    for i in 0..N {
        let p = payload_for(i as u8, len);
        let h = start_session(cfg.clone(), p).await;
        handles.push((i, h));
    }
    for (i, h) in handles {
        let got = h.await.unwrap();
        let want = payload_for(i as u8, len);
        assert_eq!(
            got, want,
            "cross-contamination or corruption in session {i}"
        );
    }
    eprintln!("isolation_under_load: {N} concurrent x {len}B all correct, no cross-contamination");
}

#[tokio::test]
async fn mass_disconnect_recovery_no_stale_state() {
    let cfg = test_cfg(2048, 512, Duration::from_secs(30));
    const N: usize = 16;
    const DROP: usize = 8;
    let len = 1024 * 1024;
    let mut handles: Vec<(usize, JoinHandle<Vec<u8>>)> = Vec::new();
    let mut payloads: Vec<Vec<u8>> = Vec::new();
    for i in 0..N {
        let p = payload_for(i as u8, len);
        let h = start_session(cfg.clone(), p.clone()).await;
        handles.push((i, h));
        payloads.push(p);
    }
    tokio::time::sleep(Duration::from_millis(400)).await; // ensure in-flight
                                                          // Abruptly drop DROP sessions (abort the task -> drops app socket +
                                                          // bridges, simulating a client reset). abort() takes &self (no move).
    for (_, h) in handles.iter().take(DROP) {
        h.abort();
    }
    // Survivors must complete correctly (unaffected by the mass disconnect).
    // Dropped sessions' handles were aborted; ignore their results.
    for (i, h) in handles {
        if i < DROP {
            let _ = h.await; // aborted/cancelled — expected
        } else {
            let got = h.await.unwrap();
            assert_eq!(
                got, payloads[i],
                "survivor {i} corrupted after mass disconnect"
            );
        }
    }
    // Fresh sessions afterwards must work (recovery, no stale state).
    for i in 0..8 {
        let p = payload_for(0xA0u8.wrapping_add(i as u8), 256 * 1024);
        let h = start_session(cfg.clone(), p.clone()).await;
        let got = h.await.unwrap();
        assert_eq!(got, p, "fresh session {i} wrong after recovery");
    }
    eprintln!("mass_disconnect_recovery: {N} sessions, {DROP} dropped mid-transfer, survivors + 8 fresh correct");
}

#[tokio::test]
async fn repeated_connect_disconnect_cycles_recycle() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(30));
    const CYCLES: usize = 40;
    for i in 0..CYCLES {
        let p = payload_for(i as u8, 64 * 1024);
        let h = start_session(cfg.clone(), p.clone()).await;
        let got = h.await.unwrap();
        assert_eq!(got, p, "cycle {i} wrong");
    }
    // One more session after all the churn.
    let h = start_session(cfg.clone(), b"after-40-cycles".to_vec()).await;
    assert_eq!(h.await.unwrap(), b"after-40-cycles");
    eprintln!("repeated_cycles: {CYCLES} connect/disconnect cycles all correct");
}
