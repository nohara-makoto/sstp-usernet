//! R37b P2/P4 — Engine.IO standalone binary-message stress (feature
//! `engineio-client`, test-only).
//!
//! Sends *independent* Engine.IO binary messages of a fixed size repeatedly in
//! one Engine.IO session (no WSTP/TLS, no session switching) up to a large
//! cumulative total, with optional send/read pacing. It verifies every received
//! byte against the position-dependent pattern and records the first event
//! (emit error, receive error/close, timeout, data mismatch, sender stop
//! early) together with cumulative bytes/message count/elapsed time and the
//! observable queue-saturation counters.
//!
//! Purpose: separate the candidate causes — cumulative bytes, message count,
//! elapsed time, single-message size, queue saturation — instead of treating a
//! failure as one opaque "limit". This test does not exercise the WSTP adapter,
//! inner TLS, or any session update; those are separate paths.
//!
//! Harness note: the echo handler uses a bounded channel plus a single pump
//! task. On Full it spawns a delivery task (the read callback is sync), which
//! can reorder only if the backlog overflows concurrently; the matrix uses
//! pacing so the bounded channel does not overflow in normal operation. The
//! counter `overflow` reports any such event. Product paths use a single
//! retry pump, which preserves order. The unbounded-queue variant was tried
//! but showed a harness-side heartbeat/emit stall under sustained backpressure
//! (see docs/R37b_SOURCE_AUDIT_AND_OBSERVATION.md); it is not used for the
//! pass/fail matrix.
//!
//! Observability note: engineioxide's outbound queue is its internal `mpsc`
//! (capacity `max_buffer_size`, default 128 packets) and tungstenite's write
//! buffer (default 128KiB). The test observes the former indirectly: the echo
//! pump retries `Socket::emit_binary` on `Full` and counts it. The latter is
//! not directly observable without modifying the dependency, so it is inferred
//! from pump retries/emit latency. This does not assert "no limit"; it records
//! what happened.

#![cfg(feature = "engineio-client")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use engineioxide::config::EngineIoConfig;
use engineioxide::handler::EngineIoHandler;
use engineioxide::Socket;
use futures_util::StreamExt;
use socketio_next::engineio::{ClientBuilder, Packet, PacketId};
use tokio::sync::mpsc;
use url::Url;

const QUIET: Duration = Duration::from_millis(0);

#[derive(Clone, Debug, Default)]
struct Echo {
    tx: Arc<Mutex<Option<mpsc::Sender<Bytes>>>>,
    /// Engineioxide internal channel (capacity max_buffer_size) was Full.
    pump_full: Arc<AtomicU64>,
    /// Handler -> pump channel was Full (delivery task spawned).
    overflow: Arc<AtomicU64>,
    /// Delivery tasks in flight (high-water).
    backlog_inflight: Arc<AtomicU64>,
    /// Delivery tasks in-flight high-water.
    backlog_high: Arc<AtomicU64>,
}

impl Echo {
    fn reset(&self) {
        self.pump_full.store(0, Ordering::Relaxed);
        self.overflow.store(0, Ordering::Relaxed);
        self.backlog_high.store(0, Ordering::Relaxed);
    }
}

impl EngineIoHandler for Echo {
    type Data = ();

    fn on_connect(self: Arc<Self>, socket: Arc<Socket<()>>) {
        let (tx, mut rx) = mpsc::channel::<Bytes>(65_536);
        *self.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        let sock = socket.clone();
        let stats = self.clone();
        tokio::spawn(async move {
            // Bounded retry on Full = backpressure, no drop. Mirrors the WSTP
            // outbound pump; the read loop stays free to receive pings/control.
            while let Some(data) = rx.recv().await {
                loop {
                    match sock.emit_binary(data.clone()) {
                        Ok(()) => break,
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            stats.pump_full.fetch_add(1, Ordering::Relaxed);
                            tokio::task::yield_now().await;
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            }
        });
    }

    fn on_binary(self: &Arc<Self>, data: Bytes, _socket: Arc<Socket<()>>) {
        let tx = self.tx.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let Some(tx) = tx else { return };
        match tx.try_send(data) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(data)) => {
                // Never drop on Full; the read callback is sync, so hand the
                // message to a delivery task that awaits channel capacity.
                // With the matrix pacing this should be rare/zero; the counter
                // makes any overflow (and potential reorder) visible.
                self.overflow.fetch_add(1, Ordering::Relaxed);
                self.backlog_inflight.fetch_add(1, Ordering::Relaxed);
                let inflight = self.backlog_inflight.clone();
                let high = self.backlog_high.clone();
                tokio::spawn(async move {
                    let _ = tx.send(data).await;
                    inflight.fetch_sub(1, Ordering::Relaxed);
                });
                let now = self.backlog_inflight.load(Ordering::Relaxed);
                high.fetch_max(now, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    fn on_disconnect(&self, _socket: Arc<Socket<()>>, _r: engineioxide::DisconnectReason) {}

    fn on_message(self: &Arc<Self>, _m: engineioxide::Str, _socket: Arc<Socket<()>>) {}
}

async fn start_echo_server() -> (std::net::SocketAddr, Arc<Echo>) {
    let cfg = EngineIoConfig::builder()
        .max_buffer_size(128)
        .max_payload(1024 * 1024)
        .build();
    let handler = Arc::new(Echo::default());
    let layer = engineioxide::layer::EngineIoLayer::from_config(handler.clone(), cfg);
    let app = axum::Router::new().layer(layer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handler)
}

struct Case {
    msg_size: usize,
    total: usize,
    send_delay: Duration,
    read_delay: Duration,
}

struct Outcome {
    ok: bool,
    msg_size: usize,
    total: usize,
    sent_bytes: usize,
    sent_msgs: u64,
    rx_bytes: usize,
    rx_msgs: u64,
    elapsed: u128,
    max_emit_latency: u128,
    slow_emits: u64,
    pump_full: u64,
    overflow: u64,
    backlog_high: u64,
    size_anomalies: u64,
    first_event: String,
}

fn pattern_byte(off: usize) -> u8 {
    (off % 251) as u8
}

async fn run_case(addr: std::net::SocketAddr, handler: Arc<Echo>, case: Case) -> Outcome {
    let url = Url::parse(&format!("ws://{addr}/engine.io/")).expect("url");
    let mut client = ClientBuilder::new(url)
        .build_websocket()
        .await
        .expect("build_client");
    client.connect().await.expect("connect");

    let n_msgs = case.total / case.msg_size;
    let first_event = Arc::new(Mutex::new(String::new()));
    let sender_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender_errored = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let start = Instant::now();
    let client_send = client.clone();
    let first_event_send = first_event.clone();
    let sender_done_send = sender_done.clone();
    let sender_errored_send = sender_errored.clone();
    let handle = tokio::spawn(async move {
        let mut sent_bytes = 0usize;
        let mut sent_msgs: u64 = 0;
        let mut max_latency = 0u128;
        let mut slow: u64 = 0;
        let mut result: Result<(), String> = Ok(());
        for i in 0..n_msgs {
            let off = i * case.msg_size;
            let chunk: Vec<u8> = (off..off + case.msg_size).map(pattern_byte).collect();
            let t = Instant::now();
            let r = client_send
                .emit(Packet::new(PacketId::MessageBinary, Bytes::from(chunk)))
                .await;
            let latency = t.elapsed().as_millis();
            max_latency = max_latency.max(latency);
            if latency > 100 {
                slow += 1;
            }
            match r {
                Ok(()) => {
                    sent_bytes += case.msg_size;
                    sent_msgs += 1;
                }
                Err(e) => {
                    sender_errored_send.store(true, Ordering::SeqCst);
                    result = Err(format!("emit error at msg {i}: {e:?}"));
                    *first_event_send
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = format!(
                        "emit error at msg {i} sent_bytes={sent_bytes} sent_msgs={sent_msgs} elapsed_ms={}",
                        start.elapsed().as_millis()
                    );
                    break;
                }
            }
            if case.send_delay != QUIET {
                tokio::time::sleep(case.send_delay).await;
            }
        }
        sender_done_send.store(true, Ordering::SeqCst);
        (sent_bytes, sent_msgs, max_latency, slow, result)
    });

    let mut rx_bytes = 0usize;
    let mut rx_msgs: u64 = 0;
    let mut size_anomalies: u64 = 0;
    let mut recv_result: Result<(), String> = Ok(());
    let recv_deadline = Instant::now() + Duration::from_secs(1800);
    loop {
        // Check completion before the deadline so a slow/stopped scheduler
        // cannot turn a complete transfer into a false deadline failure.
        if rx_bytes >= case.total && sender_done.load(Ordering::SeqCst) {
            break;
        }
        if Instant::now() > recv_deadline {
            recv_result = Err("receiver global deadline".into());
            *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                "receiver global deadline rx_bytes={rx_bytes}/{} elapsed_ms={}",
                case.total,
                start.elapsed().as_millis()
            );
            break;
        }
        if sender_errored.load(Ordering::SeqCst) && rx_bytes < case.total {
            recv_result = Err(format!(
                "sender stopped early rx_bytes={rx_bytes}/{}",
                case.total
            ));
            *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                "sender stopped early rx_bytes={rx_bytes}/{} elapsed_ms={}",
                case.total,
                start.elapsed().as_millis()
            );
            break;
        }
        match tokio::time::timeout(Duration::from_secs(60), client.next()).await {
            Ok(Some(Ok(pkt))) => {
                if pkt.packet_id == PacketId::MessageBinary || pkt.packet_id == PacketId::Message {
                    let expected_off = rx_bytes;
                    let data = &pkt.data;
                    let remaining = case.total - expected_off;
                    let valid = data.len() <= remaining
                        && data
                            .iter()
                            .enumerate()
                            .all(|(j, b)| *b == pattern_byte(expected_off + j));
                    if !valid {
                        recv_result = Err(format!(
                            "data mismatch at off {expected_off} len {} (remaining {remaining})",
                            data.len()
                        ));
                        *first_event
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = format!(
                            "data mismatch at off {expected_off} len {} rx_bytes={rx_bytes} rx_msgs={rx_msgs} elapsed_ms={}",
                            data.len(),
                            start.elapsed().as_millis()
                        );
                        break;
                    }
                    if data.len() != case.msg_size && expected_off + data.len() < case.total {
                        size_anomalies += 1;
                    }
                    rx_bytes += data.len();
                    rx_msgs += 1;
                    if case.read_delay != QUIET {
                        tokio::time::sleep(case.read_delay).await;
                    }
                }
            }
            Ok(Some(Err(e))) => {
                recv_result = Err(format!("receive error/close: {e:?}"));
                *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                    "receive error/close rx_bytes={rx_bytes} rx_msgs={rx_msgs} elapsed_ms={}",
                    start.elapsed().as_millis()
                );
                break;
            }
            Ok(None) => {
                recv_result = Err("stream ended (None)".into());
                *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                    "stream ended rx_bytes={rx_bytes} rx_msgs={rx_msgs} elapsed_ms={}",
                    start.elapsed().as_millis()
                );
                break;
            }
            Err(_) => {
                recv_result = Err("receive timeout".into());
                *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                    "receive timeout rx_bytes={rx_bytes} rx_msgs={rx_msgs} elapsed_ms={}",
                    start.elapsed().as_millis()
                );
                break;
            }
        }
    }

    if recv_result.is_ok() && rx_bytes == case.total && !sender_done.load(Ordering::SeqCst) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !sender_done.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    if recv_result.is_ok() && rx_bytes < case.total {
        recv_result = Err(format!(
            "receiver stopped early rx_bytes={rx_bytes}/{} sent_before_done={}",
            case.total, case.total
        ));
        if first_event
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
        {
            *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
                "incomplete rx_bytes={rx_bytes} rx_msgs={rx_msgs} elapsed_ms={}",
                start.elapsed().as_millis()
            );
        }
    }

    let (sent_bytes, sent_msgs, max_latency, slow, send_result) = handle.await.unwrap();
    if let Err(e) = &send_result {
        let mut fe = first_event.lock().unwrap_or_else(|p| p.into_inner());
        if fe.is_empty() {
            fe.clone_from(&format!("sender error: {e}"));
        }
    }
    let ok = recv_result.is_ok()
        && send_result.is_ok()
        && sent_bytes == case.total
        && rx_bytes == case.total
        && rx_msgs as usize == n_msgs;
    let elapsed = start.elapsed().as_millis();
    if ok {
        *first_event.lock().unwrap_or_else(|p| p.into_inner()) = format!(
            "complete sent={} rx={} msgs={} elapsed_ms={}",
            sent_bytes, rx_bytes, rx_msgs, elapsed
        );
    }
    let first_event_str = first_event
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    Outcome {
        ok,
        msg_size: case.msg_size,
        total: case.total,
        sent_bytes,
        sent_msgs,
        rx_bytes,
        rx_msgs,
        elapsed,
        max_emit_latency: max_latency,
        slow_emits: slow,
        pump_full: handler.pump_full.load(Ordering::Relaxed),
        overflow: handler.overflow.load(Ordering::Relaxed),
        backlog_high: handler.backlog_high.load(Ordering::Relaxed),
        size_anomalies,
        first_event: first_event_str,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engineio_message_sizes_roundtrip() {
    let quick = std::env::var_os("ENGINEIO_MSGTEST_QUICK").is_some();
    let cases: [Case; 6] = if quick {
        [
            Case {
                msg_size: 1024,
                total: 8 * 1024 * 1024,
                send_delay: Duration::from_micros(2),
                read_delay: QUIET,
            },
            Case {
                msg_size: 4096,
                total: 8 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: Duration::from_micros(2),
            },
            Case {
                msg_size: 8192,
                total: 4 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
            Case {
                msg_size: 16384,
                total: 4 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
            Case {
                msg_size: 32768,
                total: 2 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
            Case {
                msg_size: 65536,
                total: 1 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
        ]
    } else {
        [
            // 1KiB x 1GiB, slow sender (bounded backlog, order preserved)
            Case {
                msg_size: 1024,
                total: 1024 * 1024 * 1024,
                send_delay: Duration::from_micros(20),
                read_delay: QUIET,
            },
            // 4KiB x 1GiB, slow receiver (backpressure)
            Case {
                msg_size: 4096,
                total: 1024 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: Duration::from_micros(2),
            },
            // 8KiB x 512MiB, slow sender
            Case {
                msg_size: 8192,
                total: 512 * 1024 * 1024,
                send_delay: Duration::from_micros(100),
                read_delay: QUIET,
            },
            // 16KiB x 256MiB, slow receiver
            Case {
                msg_size: 16384,
                total: 256 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: Duration::from_micros(10),
            },
            // 32KiB x 128MiB
            Case {
                msg_size: 32768,
                total: 128 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
            // 64KiB x 64MiB
            Case {
                msg_size: 65536,
                total: 64 * 1024 * 1024,
                send_delay: QUIET,
                read_delay: QUIET,
            },
        ]
    };

    let (addr, handler) = start_echo_server().await;
    println!("ENGINEIO standalone (socketio-next + engineioxide + tungstenite), max_buffer_size=128, max_payload=1MiB");
    for case in cases {
        handler.reset();
        let outcome = run_case(addr, handler.clone(), case).await;
        println!(
            "ENGINEIO size={} total={} ok={} sent_bytes={} sent_msgs={} rx_bytes={} rx_msgs={} elapsed_ms={} max_emit_ms={} slow_emits={} pump_full={} overflow={} backlog_high={} size_anomalies={} first_event={:?}",
            outcome.msg_size,
            outcome.total,
            outcome.ok,
            outcome.sent_bytes,
            outcome.sent_msgs,
            outcome.rx_bytes,
            outcome.rx_msgs,
            outcome.elapsed,
            outcome.max_emit_latency,
            outcome.slow_emits,
            outcome.pump_full,
            outcome.overflow,
            outcome.backlog_high,
            outcome.size_anomalies,
            outcome.first_event
        );
        assert!(
            outcome.ok,
            "Engine.IO size {} total {} failed: {}",
            outcome.msg_size, outcome.total, outcome.first_event
        );
    }
}
