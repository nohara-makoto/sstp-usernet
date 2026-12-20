#![cfg(feature = "relay-credits")]
//! R32 coexistence/latency harness: interactive (120 Hz ping/pong) multiplexed
//! with bulk upload over the credit relay, measuring interactive RTT
//! percentiles/jitter and bridge credit-wait/control-frame metrics.
//!
//! Design: the client sends bulk upload (DIR0) + 120 Hz PINGs (DIR0). The
//! target DISCARDS bulk and echoes PING as PONG (DIR1), so the download
//! direction carries only small PONGs (clean RTT, no bulk-echo head-of-line)
//! while the upload direction carries the bulk + interactive load. App-level
//! framing sits above the transparent credit bridge:
//!   [u32 payload_len][u8 type][payload]
//!   PING=0x01 payload=[u64 id][u64 send_ns]  PONG=0x02 same
//!   BULK=0x03 payload=chunk                   (discarded by the target)

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wstp_experimental::relay_credit::{self, Config, Metrics};

const PING: u8 = 0x01;
const PONG: u8 = 0x02;
const BULK: u8 = 0x03;

const CHUNK: usize = 8 * 1024;

fn msg(t: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.push(t);
    v.extend_from_slice(payload);
    v
}

async fn read_msg<S: AsyncReadExt + Unpin>(r: &mut S) -> Option<(u8, Vec<u8>)> {
    let mut lenb = [0u8; 4];
    if r.read_exact(&mut lenb).await.is_err() {
        return None;
    }
    let len = u32::from_be_bytes(lenb) as usize;
    let mut t = [0u8; 1];
    if r.read_exact(&mut t).await.is_err() {
        return None;
    }
    let mut payload = vec![0u8; len];
    if r.read_exact(&mut payload).await.is_err() {
        return None;
    }
    Some((t[0], payload))
}

struct Shared {
    pending: Mutex<HashMap<u64, u64>>, // id -> send_ns
    rtts: Mutex<Vec<u64>>,
    pings: AtomicU64,
    pongs: AtomicU64,
    bulk_sent: AtomicU64,
}

async fn target_handler(sock: TcpStream) {
    let (mut r, mut w) = tokio::io::split(sock);
    loop {
        match read_msg(&mut r).await {
            Some((PING, p)) if p.len() >= 16 => {
                let id = u64::from_be_bytes(p[0..8].try_into().unwrap());
                let send_ns = u64::from_be_bytes(p[8..16].try_into().unwrap());
                let mut resp = Vec::with_capacity(16);
                resp.extend_from_slice(&id.to_be_bytes());
                resp.extend_from_slice(&send_ns.to_be_bytes());
                if w.write_all(&msg(PONG, &resp)).await.is_err() {
                    break;
                }
            }
            Some((BULK, _)) => {
                // discard bulk upload (download carries only PONGs)
            }
            _ => break,
        }
    }
}

struct Setup {
    app: TcpStream,
    metrics_client: Arc<Metrics>,
    metrics_server: Arc<Metrics>,
    client_bridge: tokio::task::JoinHandle<Result<(), relay_credit::CreditError>>,
    server_bridge: tokio::task::JoinHandle<Result<(), relay_credit::CreditError>>,
}

async fn setup(cfg: Config) -> Setup {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let _ = sock.set_nodelay(true);
        target_handler(sock).await;
    });

    let metrics_client = Arc::new(Metrics::new());
    let metrics_server = Arc::new(Metrics::new());
    let mc = metrics_client.clone();
    let ms = metrics_server.clone();
    let cfg_server = cfg.clone();

    let server_bridge = tokio::spawn(async move {
        let (mut credit_server, _) = credit_listener.accept().await.unwrap();
        let _ = credit_server.set_nodelay(true);
        let target_client = TcpStream::connect(target_addr).await.unwrap();
        let _ = target_client.set_nodelay(true);
        let pre = relay_credit::exchange_prelude(false, &mut credit_server, &cfg_server)
            .await
            .expect("server prelude");
        relay_credit::credit_bridge_measured(
            credit_server,
            target_client,
            false,
            &cfg_server,
            &pre,
            ms,
        )
        .await
    });

    let client_bridge = tokio::spawn(async move {
        let mut credit_client = TcpStream::connect(credit_addr).await.unwrap();
        let _ = credit_client.set_nodelay(true);
        let (app_server, _) = app_listener.accept().await.unwrap();
        let _ = app_server.set_nodelay(true);
        let pre = relay_credit::exchange_prelude(true, &mut credit_client, &cfg)
            .await
            .expect("client prelude");
        relay_credit::credit_bridge_measured(credit_client, app_server, true, &cfg, &pre, mc).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    let _ = app.set_nodelay(true);
    drop(target_task);
    Setup {
        app,
        metrics_client,
        metrics_server,
        client_bridge,
        server_bridge,
    }
}

struct Stats {
    rtts: Vec<u64>,
    pings: u64,
    pongs: u64,
    bulk_sent: u64,
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

async fn run_coexistence(app: TcpStream, duration: Duration, rps: u64, bulk_total: usize) -> Stats {
    let (r, w) = tokio::io::split(app);
    let shared = Arc::new(Shared {
        pending: Mutex::new(HashMap::new()),
        rtts: Mutex::new(Vec::new()),
        pings: AtomicU64::new(0),
        pongs: AtomicU64::new(0),
        bulk_sent: AtomicU64::new(0),
    });

    let base = Instant::now();
    let stop = Arc::new(AtomicU64::new(0));

    // Writer: 120 Hz PINGs + bulk upload until duration/bulk_total/stop.
    let shared_w = shared.clone();
    let stop_w = stop.clone();
    let writer_task = tokio::spawn(async move {
        let mut w = w;
        let interval = Duration::from_micros(1_000_000 / rps);
        let mut fifo = tokio::time::interval(interval);
        fifo.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
        let start = Instant::now();
        let mut id = 0u64;
        let mut bulk_sent = 0usize;
        let mut chunk = vec![0u8; CHUNK];
        while stop_w.load(Ordering::Relaxed) == 0 {
            fifo.tick().await;
            if start.elapsed() > duration {
                stop_w.store(1, Ordering::Relaxed);
                break;
            }
            let send_ns = base.elapsed().as_nanos() as u64;
            let mut p = Vec::with_capacity(16);
            p.extend_from_slice(&id.to_be_bytes());
            p.extend_from_slice(&send_ns.to_be_bytes());
            if shared_w
                .pending
                .lock()
                .unwrap()
                .insert(id, send_ns)
                .is_none()
            {
                shared_w.pings.fetch_add(1, Ordering::Relaxed);
            }
            if w.write_all(&msg(PING, &p)).await.is_err() {
                break;
            }
            id += 1;
            if bulk_sent < bulk_total {
                let want = CHUNK.min(bulk_total - bulk_sent);
                for (i, b) in chunk.iter_mut().take(want).enumerate() {
                    *b = ((i + bulk_sent) % 251) as u8;
                }
                if w.write_all(&msg(BULK, &chunk[..want])).await.is_err() {
                    break;
                }
                bulk_sent += want;
                shared_w.bulk_sent.fetch_add(want as u64, Ordering::Relaxed);
            }
        }
        let _ = w.shutdown().await;
    });

    // Reader: PONG -> RTT; drains until EOF.
    let r2 = r;
    let shared_r = shared.clone();
    let reader_task = tokio::spawn(async move {
        let mut r = r2;
        while let Some((t, p)) = read_msg(&mut r).await {
            if t == PONG && p.len() >= 16 {
                let id = u64::from_be_bytes(p[0..8].try_into().unwrap());
                let send_ns = u64::from_be_bytes(p[8..16].try_into().unwrap());
                if shared_r.pending.lock().unwrap().remove(&id).is_some() {
                    let rtt = (base.elapsed().as_nanos() as u64).saturating_sub(send_ns);
                    shared_r.rtts.lock().unwrap().push(rtt);
                    shared_r.pongs.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    });

    tokio::time::sleep(duration).await;
    stop.store(1, Ordering::Relaxed);
    let _ = tokio::time::timeout(Duration::from_secs(10), writer_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(20), reader_task).await;

    let rtts = shared.rtts.lock().unwrap().clone();
    Stats {
        rtts,
        pings: shared.pings.load(Ordering::Relaxed),
        pongs: shared.pongs.load(Ordering::Relaxed),
        bulk_sent: shared.bulk_sent.load(Ordering::Relaxed),
    }
}

fn report(name: &str, s: &Stats, mc: &Metrics, ms: &Metrics) {
    let mut sorted = s.rtts.clone();
    sorted.sort_unstable();
    let mean: f64 = if sorted.is_empty() {
        0.0
    } else {
        sorted.iter().sum::<u64>() as f64 / sorted.len() as f64
    };
    let jitter: f64 = if sorted.len() > 1 {
        sorted
            .windows(2)
            .map(|w| (w[1] as f64 - w[0] as f64).abs())
            .sum::<f64>()
            / (sorted.len() - 1) as f64
    } else {
        0.0
    };
    println!(
        "{name}: pings={} pongs={} bulk_sent={}",
        s.pings, s.pongs, s.bulk_sent
    );
    println!(
        "{name}: RTT us p50={} p95={} p99={} max={} mean={:.1} jitter={:.1}",
        percentile(&sorted, 0.50) / 1000,
        percentile(&sorted, 0.95) / 1000,
        percentile(&sorted, 0.99) / 1000,
        sorted.last().copied().unwrap_or(0) / 1000,
        mean / 1000.0,
        jitter / 1000.0,
    );
    println!(
        "{name}: credit_wait client={}us server={}us max_client={}us | credit_frames client={} server={} data_bytes client={} server={}",
        mc.credit_wait_ns.load(Ordering::Relaxed) / 1000,
        ms.credit_wait_ns.load(Ordering::Relaxed) / 1000,
        mc.max_credit_wait_ns.load(Ordering::Relaxed) / 1000,
        mc.credit_frames.load(Ordering::Relaxed),
        ms.credit_frames.load(Ordering::Relaxed),
        mc.data_bytes.load(Ordering::Relaxed),
        ms.data_bytes.load(Ordering::Relaxed),
    );
    assert_eq!(s.pings, s.pongs, "not all pongs received");
    assert!(s.bulk_sent > 0, "no bulk upload sent");
}

#[tokio::test]
async fn coexistence_large_window() {
    let cfg = Config::new(
        65536,
        65536,
        4096,
        64 * 1024 * 1024,
        Duration::from_secs(30),
    );
    let s = setup(cfg).await;
    let stats = run_coexistence(s.app, Duration::from_secs(2), 120, 256 * 1024).await;
    report("large-window", &stats, &s.metrics_client, &s.metrics_server);
    let mut sorted = stats.rtts.clone();
    sorted.sort_unstable();
    let p99 = percentile(&sorted, 0.99);
    assert!(
        p99 < 100_000_000,
        "large-window p99 RTT too high: {}us",
        p99 / 1000
    );
    let _ = tokio::time::timeout(Duration::from_secs(10), s.client_bridge)
        .await
        .expect("client bridge timeout")
        .expect("client bridge ok");
    let _ = tokio::time::timeout(Duration::from_secs(10), s.server_bridge)
        .await
        .expect("server bridge timeout")
        .expect("server bridge ok");
}

#[tokio::test]
async fn coexistence_small_window_credit_wait() {
    let cfg = Config::new(1024, 256, 4096, 64 * 1024 * 1024, Duration::from_secs(30));
    let s = setup(cfg).await;
    let stats = run_coexistence(s.app, Duration::from_secs(2), 120, 256 * 1024).await;
    report("small-window", &stats, &s.metrics_client, &s.metrics_server);
    // A small window under bulk upload load must exhibit credit waits
    // (instrumentation live and meaningful), while still completing with
    // correct interactive delivery and bounded latency.
    assert!(
        s.metrics_client.credit_wait_ns.load(Ordering::Relaxed) > 0
            || s.metrics_server.credit_wait_ns.load(Ordering::Relaxed) > 0,
        "expected credit waits with a 1 KiB window under bulk upload load"
    );
    let mut sorted = stats.rtts.clone();
    sorted.sort_unstable();
    let p99 = percentile(&sorted, 0.99);
    assert!(
        p99 < 100_000_000,
        "small-window p99 RTT too high: {}us",
        p99 / 1000
    );
    let _ = tokio::time::timeout(Duration::from_secs(10), s.client_bridge)
        .await
        .expect("client bridge timeout")
        .expect("client bridge ok");
    let _ = tokio::time::timeout(Duration::from_secs(10), s.server_bridge)
        .await
        .expect("server bridge timeout")
        .expect("server bridge ok");
}
