//! R37b follow-up — engineioxide 0.18.1 heartbeat starvation experiments.
//! Feature `engineio-client` (test-only). No upstream fork, no timeout extension
//! as a "fix", no heartbeat disable. The goal is to separate, with public APIs:
//!
//! (a) heartbeat Ping insert failure because the *same* bounded internal channel
//!     is Full of normal data (try_send -> immediate HeartbeatTimeout), vs
//! (b) Ping enqueued but transmission/reception or Pong handling delayed (no
//!     pong within the timeout).
//!
//! The server heartbeat sends Packet::Ping on `internal_tx` (shared with normal
//! data) and waits for a Pong on `heartbeat_rx`; on any try_send error it maps
//! to HeartbeatTimeout immediately (source: engineioxide-0.18.1/src/socket.rs
//! heartbeat_job_v4, and transport/ws.rs:222-224 signaling Pong/Ping to
//! heartbeat_tx). `Socket::reserve`/Permit uses the same channel and does not
//! reserve a dedicated control slot.
//!
//! Scenarios:
//! 1. small internal capacity + fast echo load + fast-reading client: if the
//!    client is reading/processing pings but the server->client channel is Full
//!    at a heartbeat tick, a HeartbeatTimeout with pump_full>0 implicates
//!    insert-Full (not client no-pong).
//! 2. same load with large capacity: control (channel rarely Full).
//! 3. small capacity + client send pacing / server echo pump pacing: whether
//!    rate-limiting normal data leaves headroom (public-API mitigation), not
//!    timeout extension.
//! 4. small capacity + interval-only change (timeout fixed): whether interval
//!    alone prevents/delays; it is diagnostic, not a fix.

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
    pump_full: Arc<AtomicU64>,
    overflow: Arc<AtomicU64>,
    pump_pacing_us: Arc<AtomicU64>,
    reason: Arc<Mutex<String>>,
    disconnects: Arc<AtomicU64>,
    sid: Arc<Mutex<String>>,
}

impl Echo {
    fn reset(&self) {
        self.pump_full.store(0, Ordering::Relaxed);
        self.overflow.store(0, Ordering::Relaxed);
        *self.reason.lock().unwrap_or_else(|p| p.into_inner()) = String::new();
        *self.sid.lock().unwrap_or_else(|p| p.into_inner()) = String::new();
        self.disconnects.store(0, Ordering::Relaxed);
    }
}

impl EngineIoHandler for Echo {
    type Data = ();

    fn on_connect(self: Arc<Self>, socket: Arc<Socket<()>>) {
        *self.sid.lock().unwrap_or_else(|p| p.into_inner()) = socket.id.to_string();
        let (tx, mut rx) = mpsc::channel::<Bytes>(262_144);
        *self.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        let sock = socket.clone();
        let stats = self.clone();
        let pacing_us = stats.pump_pacing_us.load(Ordering::Relaxed);
        tokio::spawn(async move {
            while let Some(data) = rx.recv().await {
                loop {
                    match sock.emit_binary(data.clone()) {
                        Ok(()) => {
                            if pacing_us > 0 {
                                tokio::time::sleep(Duration::from_micros(pacing_us)).await;
                            }
                            break;
                        }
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
                // Test-only overflow delivery; the matrix uses pacing so this
                // should be rare. Counts separately from engineioxide Full.
                self.overflow.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let _ = tx.send(data).await;
                });
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    fn on_disconnect(&self, socket: Arc<Socket<()>>, r: engineioxide::DisconnectReason) {
        self.disconnects.fetch_add(1, Ordering::Relaxed);
        *self.reason.lock().unwrap_or_else(|p| p.into_inner()) = format!("{r:?}");
        tracing::info!(sid = %socket.id, "server disconnect reason={r:?}");
    }

    fn on_message(self: &Arc<Self>, _m: engineioxide::Str, _socket: Arc<Socket<()>>) {}
}

#[derive(Clone)]
struct Scenario {
    cap: usize,
    ping_interval: Duration,
    ping_timeout: Duration,
    msg_size: usize,
    total: usize,
    send_pacing_us: u64,
    pump_pacing_us: u64,
    deadline: Duration,
}

struct Outcome {
    completed: bool,
    early_disconnect: bool,
    client_error: String,
    sent_bytes: usize,
    rx_bytes: usize,
    elapsed_ms: u128,
    server_reason: String,
    sid: String,
    pump_full: u64,
    overflow: u64,
}

fn pattern_byte(off: usize) -> u8 {
    (off % 251) as u8
}

async fn run_scenario(sc: Scenario) -> Outcome {
    let cfg = EngineIoConfig::builder()
        .max_buffer_size(sc.cap)
        .ping_interval(sc.ping_interval)
        .ping_timeout(sc.ping_timeout)
        .build();
    let handler = Arc::new(Echo::default());
    handler
        .pump_pacing_us
        .store(sc.pump_pacing_us, Ordering::Relaxed);
    let layer = engineioxide::layer::EngineIoLayer::from_config(handler.clone(), cfg);
    let app = axum::Router::new().layer(layer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let url = Url::parse(&format!("ws://{addr}/engine.io/")).unwrap();
    let mut client = ClientBuilder::new(url).build_websocket().await.unwrap();
    client.connect().await.unwrap();

    let n_msgs = sc.total / sc.msg_size;
    let start = Instant::now();
    let client_send = client.clone();
    let sender_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sender_errored = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sd = sender_done.clone();
    let se = sender_errored.clone();
    let sender = tokio::spawn(async move {
        let mut sent = 0usize;
        let mut result: Result<(), String> = Ok(());
        for i in 0..n_msgs {
            let off = i * sc.msg_size;
            let chunk: Vec<u8> = (off..off + sc.msg_size).map(pattern_byte).collect();
            let r = client_send
                .emit(Packet::new(PacketId::MessageBinary, Bytes::from(chunk)))
                .await;
            match r {
                Ok(()) => sent += sc.msg_size,
                Err(e) => {
                    se.store(true, Ordering::SeqCst);
                    result = Err(format!("emit error at {i}: {e:?}"));
                    break;
                }
            }
            if sc.send_pacing_us > 0 {
                tokio::time::sleep(Duration::from_micros(sc.send_pacing_us)).await;
            }
        }
        sd.store(true, Ordering::SeqCst);
        (sent, result)
    });

    let mut rx_bytes = 0usize;
    let mut rx_msgs = 0u64;
    let mut recv_err = String::new();
    let recv_deadline = Instant::now() + sc.deadline;
    loop {
        if rx_bytes >= sc.total && sender_done.load(Ordering::SeqCst) {
            break;
        }
        if Instant::now() > recv_deadline {
            if rx_bytes < sc.total {
                recv_err = "receiver deadline".into();
            }
            break;
        }
        if sender_errored.load(Ordering::SeqCst) && rx_bytes < sc.total {
            recv_err = "sender errored".into();
            break;
        }
        match tokio::time::timeout(Duration::from_secs(5), client.next()).await {
            Ok(Some(Ok(pkt))) => {
                if pkt.packet_id == PacketId::MessageBinary || pkt.packet_id == PacketId::Message {
                    let off = rx_bytes;
                    let ok = pkt.data.len() <= sc.total - off
                        && pkt
                            .data
                            .iter()
                            .enumerate()
                            .all(|(j, b)| *b == pattern_byte(off + j));
                    if !ok {
                        recv_err = format!("data mismatch at {off}");
                        break;
                    }
                    rx_bytes += pkt.data.len();
                    rx_msgs += 1;
                }
            }
            Ok(Some(Err(e))) => {
                recv_err = format!("receive error/close: {e:?}");
                break;
            }
            Ok(None) => {
                if rx_bytes < sc.total {
                    recv_err = "stream ended".into();
                }
                break;
            }
            Err(_) => {
                if rx_bytes < sc.total {
                    recv_err = "receive timeout".into();
                }
                break;
            }
        }
    }

    let (sent_bytes, send_result) = sender.await.unwrap();
    let elapsed = start.elapsed().as_millis();
    let completed = recv_err.is_empty()
        && send_result.is_ok()
        && rx_bytes == sc.total
        && sent_bytes == sc.total;
    let early_disconnect = !completed && rx_bytes < sc.total;
    let server_reason = handler
        .reason
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let sid = handler
        .sid
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let pump_full = handler.pump_full.load(Ordering::Relaxed);
    let overflow = handler.overflow.load(Ordering::Relaxed);
    Outcome {
        completed,
        early_disconnect,
        client_error: if recv_err.is_empty() {
            if let Err(e) = &send_result {
                e.clone()
            } else {
                String::new()
            }
        } else {
            recv_err
        },
        sent_bytes,
        rx_bytes,
        elapsed_ms: elapsed,
        server_reason,
        sid,
        pump_full,
        overflow,
    }
}

async fn run(name: &str, sc: Scenario) {
    let o = run_scenario(sc.clone()).await;
    println!(
        "HB {name}: cap={} ping={:?}/{:?} send_pacing={}us pump_pacing={}us | completed={} early={} rx={}/{} sent={}/{} elapsed_ms={} server_reason={:?} sid={} pump_full={} overflow={} client_error={:?}",
        sc.cap,
        sc.ping_interval,
        sc.ping_timeout,
        sc.send_pacing_us,
        sc.pump_pacing_us,
        o.completed,
        o.early_disconnect,
        o.rx_bytes,
        sc.total,
        o.sent_bytes,
        sc.total,
        o.elapsed_ms,
        o.server_reason,
        o.sid,
        o.pump_full,
        o.overflow,
        o.client_error
    );
}

use std::sync::{Once, OnceLock};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;

static TRACING_START: OnceLock<Instant> = OnceLock::new();

struct MonoTimer;

impl FormatTime for MonoTimer {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let start = TRACING_START.get().cloned().unwrap_or_else(Instant::now);
        write!(w, "{:09.3}", start.elapsed().as_secs_f64())
    }
}

fn init_tracing() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = TRACING_START.set(Instant::now());
        let _ = tracing_subscriber::fmt()
            .with_timer(MonoTimer)
            .with_max_level(tracing::Level::TRACE)
            .with_target(true)
            .try_init();
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_tracing_timeline() {
    init_tracing();
    // Small capacity: the same bounded internal channel carries normal data and
    // the heartbeat Ping. A fast-reading client keeps the pong path healthy, so
    // a HeartbeatTimeout here is attributable to Ping insert-Full (no
    // "waiting for pong" after "emitting ping") rather than client no-pong.
    let small = Scenario {
        cap: 2,
        ping_interval: Duration::from_millis(200),
        ping_timeout: Duration::from_millis(500),
        msg_size: 4096,
        total: 32 * 1024 * 1024,
        send_pacing_us: 0,
        pump_pacing_us: 0,
        deadline: Duration::from_secs(30),
    };
    let o = run_scenario(small).await;
    println!(
        "TRACING_SMALL sid={} completed={} early={} rx={}/{} elapsed_ms={} server_reason={:?} pump_full={} overflow={}",
        o.sid, o.completed, o.early_disconnect, o.rx_bytes, 32 * 1024 * 1024,
        o.elapsed_ms, o.server_reason, o.pump_full, o.overflow
    );
    // Control: large capacity, same load/ping.
    let mut control = Scenario {
        cap: 1024,
        ping_interval: Duration::from_millis(200),
        ping_timeout: Duration::from_millis(500),
        msg_size: 4096,
        total: 8 * 1024 * 1024,
        send_pacing_us: 0,
        pump_pacing_us: 0,
        deadline: Duration::from_secs(30),
    };
    let o2 = run_scenario(control).await;
    println!(
        "TRACING_CONTROL sid={} completed={} early={} rx={}/{} elapsed_ms={} server_reason={:?} pump_full={} overflow={}",
        o2.sid, o2.completed, o2.early_disconnect, o2.rx_bytes, 8 * 1024 * 1024,
        o2.elapsed_ms, o2.server_reason, o2.pump_full, o2.overflow
    );
    // Classification rule from the TRACE log for the small-cap SID:
    //  - "emitting ping" then NO "waiting for pong" before "heartbeat error"/
    //    disconnect => Ping insert Full/Closed (not a Pong-wait problem).
    //  - "emitting ping" -> "waiting for pong" and NO "pong received" before
    //    "heartbeat error"/disconnect => Pong wait/transmission/reception delay.
    //  - "pong received" cycles => healthy heartbeat.
    // The DisconnectReason alone is not used to decide.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_starvation_scenarios() {
    let base = Scenario {
        cap: 2,
        ping_interval: Duration::from_millis(200),
        ping_timeout: Duration::from_millis(500),
        msg_size: 4096,
        total: 64 * 1024 * 1024,
        send_pacing_us: 0,
        pump_pacing_us: 0,
        deadline: Duration::from_secs(30),
    };

    // 1. small capacity, fast echo load, fast-reading client: insert-Full vs control.
    run("small_cap_fast_load", base.clone()).await;
    let mut control = base.clone();
    control.cap = 1024;
    run("large_cap_control", control).await;

    // 3. small capacity + client send pacing / server echo pump pacing.
    let mut client_paced = base.clone();
    client_paced.send_pacing_us = 50;
    run("small_cap_client_send_paced_50us", client_paced).await;
    let mut pump_paced = base.clone();
    pump_paced.pump_pacing_us = 50;
    run("small_cap_server_pump_paced_50us", pump_paced).await;

    // 4. interval-only change (timeout fixed), small capacity, no pacing.
    let mut interval_long = base.clone();
    interval_long.ping_interval = Duration::from_millis(2000);
    run("small_cap_interval_2s_timeout_500ms", interval_long).await;

    // 5. empty-channel send/receive delay: large capacity, fast client, but the
    //    client reception is slowed after the library has polled (separate reader
    //    is not used here; this scenario documents the coupling, see analysis).
    //    Skipped by default to avoid conflating test polling with client pong;
    //    the code analysis covers the client pong path.
}
