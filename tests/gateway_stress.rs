//! Regression reproducer: bulk transfer must not tear down the SSTP session
//! when the server->client writer is temporarily blocked.
//!
//! Production evidence (2026-12-09, running server journal): every Windows
//! session ended with `reason=writer queue full` while actively transferring
//! (hundreds/thousands of received frames, `last_rx_age_ms` near zero), even
//! though SSH/RDP connect fine and only large transfers trigger it.
//!
//! Mechanism (`src/serve.rs`): outbound PPP frames are moved from `ppp_rx`
//! to the writer queue `out_tx` (capacity 64) with `try_send`; on `Full` the
//! session loop breaks with `Err("writer queue full")` and the whole SSTP
//! session is torn down. When the downstream TLS/TCP write blocks (slow
//! consumer, WAN loss/RTT, proxy buffering -- amplified because
//! `writer_loop` does `write_all` + `flush` per frame under a 10s timeout),
//! a perfectly normal burst of more than 64 queued frames kills the session
//! instead of applying backpressure or dropping the excess data frames.
//!
//! The existing 100 MiB stability test cannot see this: it sends and reads
//! promptly (stop-and-wait batches), so the writer never blocks long enough
//! for a >64-frame backlog to form, and its upload direction barely
//! traverses `out_tx` at all.
//!
//! This test reproduces the production direction (server -> client) with a
//! slow consumer: Bob pipelines a large continuous UDP burst to Alice over
//! the virtual router while a reader task drains Alice's TLS stream much
//! slower than Bob produces (the local equivalent of a blocked/slow WAN
//! downstream -- kernel socket buffers absorb the first megabytes, after
//! which the server writer blocks and frames pile up behind it). Alice's
//! client socket also gets a tiny preset SO_RCVBUF to shorten the
//! buffer-absorption phase.
//!
//! EXPECTED RESULT WITH THE BUG: Alice's session is torn down by the
//! writer-queue-full break; once the reader stops throttling and drains,
//! her TLS stream reaches EOF -> this test FAILS (RED reproducer). After a
//! fix that applies backpressure / non-fatal handling to a full writer
//! queue, Alice's stream must stay open (drain ends in silence, not EOF)
//! and this test passes.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{handshake, handshake_rcvbuf, ipv4_udp_ext_sport, ppp, send_data};
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn writer_queue_saturation_must_not_tear_down_session() {
    let (env, server) = common::setup(true, &[]).await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    // Alice: tiny receive buffer helps, but the decisive factor is the
    // throttled reader task below.
    let (alice, ip_a) = handshake_rcvbuf(&env, "alice", "clientPass", 4096).await;

    // Slow-consumer reader: owns Alice's stream, discards plaintext much
    // slower than the producer rate, reports EOF vs. still-open.
    let stop_throttle = Arc::new(AtomicBool::new(false));
    let reader = {
        let stop_throttle = stop_throttle.clone();
        tokio::spawn(async move {
            let mut alice = alice;
            let mut buf = [0u8; 16384];
            let mut drained: u64 = 0;
            loop {
                match tokio::time::timeout(Duration::from_millis(500), alice.read(&mut buf)).await {
                    Ok(Ok(0)) | Ok(Err(_)) => return (true, drained),
                    Ok(Ok(n)) => {
                        drained += n as u64;
                        if !stop_throttle.load(Ordering::Relaxed) {
                            // ~0.16 MB/s while the burst is running.
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                    Err(_) => {
                        if stop_throttle.load(Ordering::Relaxed) {
                            // 500ms of silence after draining: still open.
                            // Require a few consecutive quiet polls.
                            match tokio::time::timeout(
                                Duration::from_millis(500),
                                alice.read(&mut buf),
                            )
                            .await
                            {
                                Ok(Ok(0)) | Ok(Err(_)) => return (true, drained),
                                Ok(Ok(n)) => {
                                    drained += n as u64;
                                    continue;
                                }
                                Err(_) => return (false, drained),
                            }
                        }
                    }
                }
            }
        })
    };

    // Bob pipelines a continuous UDP burst to Alice (no stop-and-wait, no
    // application-level pacing; the router delivers each datagram to
    // Alice's session queue immediately). Volume comfortably exceeds
    // plausible kernel socket-buffer caps (tcp_rmem/tcp_wmem maxima), so
    // the server writer eventually blocks behind the slow reader.
    // 1300B payload -> 1328B IPv4 total, within the tunnel MRU (1400).
    let payload = vec![0xA5u8; 1300];
    let burst_packets = 40000u32; // ~53 MB
    for _ in 0..burst_packets {
        let pkt = ipv4_udp_ext_sport(ip_b, ip_a, 4000, 5000, 64, &payload);
        send_data(&mut bob, &ppp(0x0021, &pkt)).await;
    }

    // Let any queue-full teardown propagate, then let the reader drain at
    // full speed: a torn-down session yields EOF, a live one yields silence.
    tokio::time::sleep(Duration::from_secs(2)).await;
    stop_throttle.store(true, Ordering::Relaxed);
    let (eof, drained) = tokio::time::timeout(Duration::from_secs(20), reader)
        .await
        .expect("reader task timeout")
        .expect("reader task panicked");

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);

    assert!(
        !eof,
        "SESSION TORN DOWN by writer-queue saturation: Alice's stream hit EOF \
         after draining {drained} bytes during a server->client burst. \
         A temporarily full writer queue must not end the SSTP session \
         (production log: reason=writer queue full)"
    );
}
