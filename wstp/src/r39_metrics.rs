// R39 P2 layer metrics (test-only, default-off feature `r39-layer-metrics`).
//
// Emits JSONL lines with a monotonic timestamp, session/connection id, direction
// and byte counts for the relay/Yamux data path.  Used to locate the first loss
// or abnormal layer on a truncated/rejected transfer.  No product behavior
// change; disabled unless the feature and R39_METRICS_PATH are present.
#![cfg(feature = "r39-layer-metrics")]

use std::cell::Cell;
use std::fs::File;
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;
use tokio::task_local;

task_local! {
    pub static CONN: u64;
}

thread_local! {
    static TX_BYTES: Cell<u64> = const { Cell::new(0) };
    static RX_BYTES: Cell<u64> = const { Cell::new(0) };
}

static START: Mutex<Option<Instant>> = Mutex::new(None);
static OUT: Mutex<Option<File>> = Mutex::new(None);

fn init() {
    let mut start = START.lock().unwrap();
    if start.is_none() {
        *start = Some(Instant::now());
    }
    let mut out = OUT.lock().unwrap();
    if out.is_none() {
        if let Ok(path) = std::env::var("R39_METRICS_PATH") {
            if let Ok(f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                *out = Some(f);
            }
        }
    }
}

pub fn conn() -> u64 {
    CONN.try_with(|c| *c).unwrap_or(0)
}

fn emit(dir: u8, event: &str, bytes: u64, note: &str) {
    init();
    let start = START.lock().unwrap();
    let Some(t0) = *start else { return };
    let ts = t0.elapsed().as_millis() as u64;
    let line = format!(
        "{{\"ts_ms\":{},\"conn\":{},\"dir\":{},\"event\":\"{}\",\"bytes\":{},\"note\":\"{}\"}}\n",
        ts,
        conn(),
        dir,
        event,
        bytes,
        note.replace('"', "'")
    );
    let mut out = OUT.lock().unwrap();
    if let Some(f) = out.as_mut() {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

pub fn tx_bytes() -> u64 {
    TX_BYTES.with(|c| c.get())
}

pub fn rx_bytes() -> u64 {
    RX_BYTES.with(|c| c.get())
}

pub fn add_tx(n: u64) {
    TX_BYTES.with(|c| c.set(c.get().wrapping_add(n)));
}

pub fn add_rx(n: u64) {
    RX_BYTES.with(|c| c.set(c.get().wrapping_add(n)));
}

/// Direction tags: 0 = client->server (upload), 1 = server->client (download).
pub const UP: u8 = 0;
pub const DOWN: u8 = 1;

pub fn relay_read(dir: u8, n: u64) {
    add_rx(n); // provisional; the caller may correct with the write side
    emit(dir, "read", n, "");
}

pub fn relay_written(dir: u8, n: u64) {
    add_tx(n);
    emit(dir, "written", n, "");
}

pub fn relay_flush(dir: u8, ok: bool) {
    emit(dir, if ok { "flush_ok" } else { "flush_err" }, 0, "");
}

pub fn relay_shutdown(dir: u8, ok: bool) {
    emit(dir, if ok { "shutdown_ok" } else { "shutdown_err" }, 0, "");
}

pub fn relay_eof(dir: u8) {
    emit(
        dir,
        "eof",
        0,
        &format!("tx={} rx={}", tx_bytes(), rx_bytes()),
    );
}

pub fn relay_error(dir: u8, kind: &str) {
    emit(dir, "error", 0, kind);
}

pub fn driver_event(event: &str, bytes: u64) {
    emit(255, event, bytes, "");
}

/// Yamux stream layer (dir=2) and relay end reason (R39 P3 layer tracing).
/// One event per read/write chunk; use only on small repro runs, not for
/// multi-GiB transfers (the volume is intentionally per-chunk).
pub fn stream_read(n: u64) {
    emit(2, "stream_read", n, "");
}

pub fn stream_write(n: u64) {
    emit(2, "stream_write", n, "");
}

pub fn stream_eof() {
    emit(2, "stream_eof", 0, "");
}

pub fn stream_shutdown() {
    emit(2, "stream_shutdown", 0, "");
}

pub fn stream_flush(ok: bool) {
    emit(
        2,
        if ok {
            "stream_flush_ok"
        } else {
            "stream_flush_err"
        },
        0,
        "",
    );
}

pub fn stream_error(kind: &str) {
    emit(2, "stream_error", 0, kind);
}

pub fn driver_event_note(event: &str, bytes: u64, note: &str) {
    emit(255, event, bytes, note);
}
