//! R32 — experimental, default-off credit-enabled relay over the real
//! Engine.IO + inner TLS/RPK stack.
//!
//! This is NOT the production wire. The production CONNECT/STATUS bytes and
//! the production relay/UDP paths are untouched. The experimental mode adds a
//! versioned prelude, then frames the post-CONNECT data with independent
//! directional byte/frame credits. Credits are granted by the receiver only
//! after the data has been forwarded to the local raw stream (actual bounded
//! buffer release); the downstream TCP provides backpressure. Control frames
//! (CREDIT/FIN/RESET) are processed during DATA credit exhaustion.
//!
//! Direction mapping (wire-global): dir0 = client→server (upload), dir1 =
//! server→client (download). The client bridge is dir0 = raw→credit,
//! dir1 = credit→raw. The server bridge receives dir0 on credit and sends it
//! raw to the target, and sends dir1 to credit from raw target, so its
//! `dir0_outbound` is false. Credits are end-to-end between the two bridges;
//! the raw target/app is not credit-aware and provides backpressure via TCP.
//!
//! Framing (big-endian), on the inner TLS stream after the prelude:
//!   E9 ver u16 caps u32 rx_capacity u64 tx_max_frame u32
//!     tx_max_frames u32 tx_max_total u64        PRELUDE (client first)
//!   01 dir u8 len u32 payload                   DATA
//!   ED dir u8 cumulative u64                    CREDIT
//!   F1 dir u8                                   FIN
//!   EE reason u32                               RESET

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const OP_PRELUDE: u8 = 0xE9;
pub const OP_DATA: u8 = 0x01;
pub const OP_CREDIT: u8 = 0xED;
pub const OP_FIN: u8 = 0xF1;
pub const OP_RESET: u8 = 0xEE;
pub const RELAY_VERSION: u16 = 1;
pub const CAP_CREDIT: u32 = 1;
pub const CAP_HALF_CLOSE: u32 = 2;
pub const DIR0: u8 = 0; // client→server
pub const DIR1: u8 = 1; // server→client

#[derive(Debug)]
pub enum CreditError {
    Io(io::Error),
    Eof,
    Protocol(&'static str),
    Violation(&'static str),
    FrameTooLarge,
    FrameBudget,
    Overflow,
    Timeout,
    Unsupported(&'static str),
}

impl From<io::Error> for CreditError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            CreditError::Eof
        } else {
            CreditError::Io(e)
        }
    }
}

impl std::fmt::Display for CreditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CreditError::Io(e) => write!(f, "io error: {e}"),
            CreditError::Eof => write!(f, "unexpected EOF"),
            CreditError::Protocol(r) => write!(f, "protocol error: {r}"),
            CreditError::Violation(r) => write!(f, "credit violation: {r}"),
            CreditError::FrameTooLarge => write!(f, "frame too large"),
            CreditError::FrameBudget => write!(f, "frame budget exceeded"),
            CreditError::Overflow => write!(f, "total overflow"),
            CreditError::Timeout => write!(f, "timeout"),
            CreditError::Unsupported(r) => write!(f, "unsupported: {r}"),
        }
    }
}
impl std::error::Error for CreditError {}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub rx_capacity: u64,
    pub tx_max_frame: u32,
    pub tx_max_frames: u32,
    pub tx_max_total: u64,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub rx_capacity: u64,
    pub max_frame: u32,
    pub max_frames: u32,
    pub max_total: u64,
    pub idle_timeout: Duration,
}

impl Config {
    pub fn new(
        rx_capacity: u64,
        max_frame: u32,
        max_frames: u32,
        max_total: u64,
        idle_timeout: Duration,
    ) -> Self {
        Self {
            rx_capacity,
            max_frame,
            max_frames,
            max_total,
            idle_timeout,
        }
    }
}

/// Optional bridge metrics for coexistence/latency instrumentation. Cheap
/// atomics; the default-off production path passes `None` (no overhead).
#[derive(Default)]
pub struct Metrics {
    pub data_frames: AtomicU64,
    pub data_bytes: AtomicU64,
    pub credit_frames: AtomicU64,
    pub fin_frames: AtomicU64,
    /// Cumulative time the bridge had a non-empty outbound buffer with no
    /// credits available (blocked waiting for credit), in nanoseconds.
    pub credit_wait_ns: AtomicU64,
    pub max_credit_wait_ns: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }
    fn note_data(&self, n: u64) {
        self.data_frames.fetch_add(1, Ordering::Relaxed);
        self.data_bytes.fetch_add(n, Ordering::Relaxed);
    }
    fn note_credit(&self) {
        self.credit_frames.fetch_add(1, Ordering::Relaxed);
    }
    fn note_fin(&self) {
        self.fin_frames.fetch_add(1, Ordering::Relaxed);
    }
    fn note_credit_wait(&self, d: Duration) {
        let ns = d.as_nanos() as u64;
        self.credit_wait_ns.fetch_add(ns, Ordering::Relaxed);
        let mut prev = self.max_credit_wait_ns.load(Ordering::Relaxed);
        while ns > prev {
            match self.max_credit_wait_ns.compare_exchange_weak(
                prev,
                ns,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(c) => prev = c,
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Prelim {
    pub our: Limits,
    pub peer: Limits,
    pub caps: u32,
}

fn encode_prelude(l: Limits, caps: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(31);
    v.push(OP_PRELUDE);
    v.extend_from_slice(&RELAY_VERSION.to_be_bytes());
    v.extend_from_slice(&caps.to_be_bytes());
    v.extend_from_slice(&l.rx_capacity.to_be_bytes());
    v.extend_from_slice(&l.tx_max_frame.to_be_bytes());
    v.extend_from_slice(&l.tx_max_frames.to_be_bytes());
    v.extend_from_slice(&l.tx_max_total.to_be_bytes());
    v
}

async fn read_prelude<S>(s: &mut S) -> Result<(Limits, u32), CreditError>
where
    S: AsyncRead + Unpin,
{
    let mut b = [0u8; 31];
    s.read_exact(&mut b).await?;
    if b[0] != OP_PRELUDE {
        return Err(CreditError::Protocol("expected PRELUDE"));
    }
    let version = u16::from_be_bytes([b[1], b[2]]);
    if version != RELAY_VERSION {
        return Err(CreditError::Unsupported("relay prelude version"));
    }
    let caps = u32::from_be_bytes(b[3..7].try_into().expect("slice"));
    if caps & CAP_CREDIT == 0 {
        return Err(CreditError::Unsupported("peer lacks credit capability"));
    }
    let rx_capacity = u64::from_be_bytes(b[7..15].try_into().expect("slice"));
    let tx_max_frame = u32::from_be_bytes(b[15..19].try_into().expect("slice"));
    let tx_max_frames = u32::from_be_bytes(b[19..23].try_into().expect("slice"));
    let tx_max_total = u64::from_be_bytes(b[23..31].try_into().expect("slice"));
    if rx_capacity == 0 || tx_max_frame == 0 || tx_max_frames == 0 || tx_max_total == 0 {
        return Err(CreditError::Protocol("zero prelude limit"));
    }
    Ok((
        Limits {
            rx_capacity,
            tx_max_frame,
            tx_max_frames,
            tx_max_total,
        },
        caps,
    ))
}

async fn write_frame<S>(s: &mut S, frame: &[u8]) -> Result<(), CreditError>
where
    S: AsyncWrite + Unpin,
{
    s.write_all(frame).await?;
    s.flush().await?;
    Ok(())
}

fn encode_data(dir: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.push(OP_DATA);
    v.push(dir);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

fn encode_credit(dir: u8, cumulative: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(11);
    v.push(OP_CREDIT);
    v.push(dir);
    v.extend_from_slice(&cumulative.to_be_bytes());
    v
}

fn encode_fin(dir: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity(3);
    v.push(OP_FIN);
    v.push(dir);
    v
}

enum Frame {
    Data { dir: u8, payload: Vec<u8> },
    Credit { dir: u8, cumulative: u64 },
    Fin { dir: u8 },
    Reset { reason: u32 },
}

/// Parse ONE complete frame from the front of `buf`. Returns Ok(None) if a
/// full frame is not yet available (caller must read more). Advances `buf` by
/// the frame length on success. Frame state (partial bytes) lives in the
/// caller's persistent buffer, so it survives across select! iterations and a
/// read future dropped mid-frame cannot lose it (cancellation-safe).
fn parse_frame_from_buf(
    buf: &mut BytesMut,
    peer_tx: &Limits,
    rx_state: &mut RxState,
) -> Result<Option<Frame>, CreditError> {
    if buf.is_empty() {
        return Ok(None);
    }
    match buf[0] {
        OP_DATA => {
            if buf.len() < 6 {
                return Ok(None);
            }
            let dir = buf[1];
            let len = u32::from_be_bytes(buf[2..6].try_into().expect("slice")) as u64;
            if len > peer_tx.tx_max_frame as u64 {
                return Err(CreditError::Violation("DATA exceeds peer max_frame"));
            }
            // Finite admin cumulative cap terminates; u32::MAX/u64::MAX = unlimited (default).
            // Saturating arithmetic: no overflow/underflow (P2).
            if peer_tx.tx_max_frames != u32::MAX
                && rx_state.frames.saturating_add(1) > peer_tx.tx_max_frames as u64
            {
                return Err(CreditError::FrameBudget);
            }
            if peer_tx.tx_max_total != u64::MAX {
                let remaining = peer_tx.tx_max_total.saturating_sub(rx_state.total);
                if rx_state.total >= peer_tx.tx_max_total || len > remaining {
                    return Err(CreditError::Overflow);
                }
            }
            if buf.len() < 6 + len as usize {
                return Ok(None); // incomplete payload; wait for more bytes
            }
            let payload = buf[6..6 + len as usize].to_vec();
            buf.advance(6 + len as usize);
            rx_state.total += len;
            rx_state.frames += 1;
            Ok(Some(Frame::Data { dir, payload }))
        }
        OP_CREDIT => {
            if buf.len() < 10 {
                return Ok(None);
            }
            let dir = buf[1];
            let cumulative = u64::from_be_bytes(buf[2..10].try_into().expect("slice"));
            buf.advance(10);
            Ok(Some(Frame::Credit { dir, cumulative }))
        }
        OP_FIN => {
            if buf.len() < 2 {
                return Ok(None);
            }
            let dir = buf[1];
            buf.advance(2);
            Ok(Some(Frame::Fin { dir }))
        }
        OP_RESET => {
            if buf.len() < 6 {
                return Ok(None);
            }
            let reason = u32::from_be_bytes(buf[1..5].try_into().expect("slice"));
            buf.advance(6);
            Ok(Some(Frame::Reset { reason }))
        }
        _ => Err(CreditError::Protocol("unknown frame opcode (fail closed)")),
    }
}

/// Process one decoded frame: apply direction checks and update state.
/// Extracted so it runs outside any cancellable read future (fixes the
/// mid-frame drop that lost partial frame state in the old read_frame).
#[allow(clippy::too_many_arguments)] // bundles the bridge's mutable state by design
fn process_frame(
    frame: Frame,
    tx: &mut Tx,
    rx_received: &mut u64,
    rx_granted: &mut u64,
    fin_in_seen: &mut bool,
    buf_in: &mut Vec<u8>,
    rx_cap: u64,
    outbound: u8,
    inbound: u8,
    m: Option<&Metrics>,
) -> Result<(), CreditError> {
    match frame {
        Frame::Credit { dir, cumulative } if dir == outbound => {
            tx.grant(cumulative)?;
            if let Some(mm) = m {
                mm.note_credit();
            }
        }
        Frame::Credit { .. } => return Err(CreditError::Protocol("unexpected credit direction")),
        Frame::Data { dir, payload } if dir == inbound => {
            if *fin_in_seen {
                return Err(CreditError::Violation("data after FIN"));
            }
            let n = payload.len() as u64;
            if *rx_received - *rx_granted + n > rx_cap {
                return Err(CreditError::Violation("inbound capacity exceeded"));
            }
            *rx_received += n;
            buf_in.extend_from_slice(&payload);
            if let Some(mm) = m {
                mm.note_data(n);
            }
        }
        Frame::Data { .. } => return Err(CreditError::Protocol("unexpected data direction")),
        Frame::Fin { dir } if dir == inbound => {
            *fin_in_seen = true;
            if let Some(mm) = m {
                mm.note_fin();
            }
        }
        Frame::Fin { .. } => return Err(CreditError::Protocol("unexpected FIN direction")),
        Frame::Reset { reason } => {
            // Fail closed on peer reset; log the non-secret code.
            eprintln!("wstp relay-credit: peer reset reason={reason}");
            return Err(CreditError::Violation("peer reset"));
        }
    }
    Ok(())
}

/// Flush any still-buffered inbound data to the raw target, honoring the
/// offset-retained `rw_inflight` so a partially-written chunk is resumed
/// (never re-sent -> no duplication). Used on teardown (credit-stream EOF)
/// so a frame already handed to the bridge is not dropped before the bridge
/// returns. Bounded by the caller's timeout so a backpressured/dead raw target
/// cannot hang teardown.
async fn flush_buf_in_to_raw<W: AsyncWrite + Unpin>(
    rw: &mut W,
    buf_in: &mut Vec<u8>,
    rw_inflight: &mut Option<(usize, usize)>,
    rx_granted: &mut u64,
    tmp_len: usize,
) -> Result<(), CreditError> {
    loop {
        if rw_inflight.is_none() && !buf_in.is_empty() {
            *rw_inflight = Some((buf_in.len().min(tmp_len), 0));
        }
        match *rw_inflight {
            None => break,
            Some((end, pos)) if pos >= end => {
                buf_in.drain(..end);
                *rx_granted += end as u64;
                *rw_inflight = None;
            }
            Some((end, pos)) => {
                let k = rw.write(&buf_in[pos..end]).await.map_err(CreditError::Io)?;
                if k == 0 {
                    return Err(CreditError::Io(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "raw write side closed before flush",
                    )));
                }
                *rw_inflight = Some((end, pos + k));
            }
        }
    }
    Ok(())
}

struct RxState {
    total: u64,
    frames: u64,
}

impl RxState {
    fn new() -> Self {
        Self {
            total: 0,
            frames: 0,
        }
    }
}

struct Tx {
    window: u64,
    max_frame: u32,
    max_frames: u32,
    max_total: u64,
    sent: u64,
    acked: u64,
    frames: u64,
}

impl Tx {
    fn new(window: u64, max_frame: u32, max_frames: u32, max_total: u64) -> Self {
        Self {
            window,
            max_frame,
            max_frames,
            max_total,
            sent: 0,
            acked: 0,
            frames: 0,
        }
    }
    fn available(&self) -> u64 {
        self.window.saturating_sub(self.sent - self.acked)
    }
    fn try_send(&mut self, n: u64) -> Result<bool, CreditError> {
        if n == 0 {
            return Ok(true);
        }
        if n > self.max_frame as u64 {
            return Err(CreditError::FrameTooLarge);
        }
        // Finite admin cumulative caps terminate the session; u32::MAX/u64::MAX
        // mean "unlimited" (the default) so normal long sessions never end on
        // a cumulative frame/byte count (P2). Saturating arithmetic: no
        // overflow/underflow (overflow-checks on in release).
        if self.max_frames != u32::MAX && self.frames.saturating_add(1) > self.max_frames as u64 {
            return Err(CreditError::FrameBudget);
        }
        if self.max_total != u64::MAX {
            let remaining = self.max_total.saturating_sub(self.sent);
            if self.sent >= self.max_total || n > remaining {
                return Err(CreditError::Overflow);
            }
        }
        if n > self.available() {
            return Ok(false);
        }
        self.sent = self.sent.saturating_add(n);
        self.frames = self.frames.saturating_add(1);
        Ok(true)
    }
    fn grant(&mut self, cumulative: u64) -> Result<bool, CreditError> {
        if cumulative < self.acked {
            return Ok(false);
        }
        let effective = cumulative.min(self.sent);
        if effective < self.acked {
            return Ok(false);
        }
        self.acked = effective;
        Ok(true)
    }
}

/// Run the experimental credit bridge between a credit-framed stream and a
/// raw stream. `dir0_outbound` selects the role:
///   true  (client): dir0 = raw→credit, dir1 = credit→raw.
///   false (server): dir0 = credit→raw, dir1 = raw→credit.
/// Credits are granted to the peer for the inbound direction only after the
/// data is written to the raw stream (actual buffer release); the peer grants
/// credits for the outbound direction. FIN is sent for the outbound direction
/// when the raw stream EOFs, and FIN for the inbound direction is received
/// from the peer and half-closes the raw write side. The idle deadline is
/// refreshed on progress; outbound reads stop at a high-water mark so the raw
/// stream applies backpressure instead of growing an unbounded buffer.
pub async fn credit_inner<C, R>(
    credit: C,
    raw: R,
    dir0_outbound: bool,
    cfg: &Config,
    pre: &Prelim,
    metrics: Option<Arc<Metrics>>,
) -> Result<(), CreditError>
where
    C: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    let m = metrics.as_deref();
    let outbound = if dir0_outbound { DIR0 } else { DIR1 };
    let inbound = if dir0_outbound { DIR1 } else { DIR0 };

    let (mut cr, mut cw) = tokio::io::split(credit);
    let (mut rr, mut rw) = tokio::io::split(raw);

    let mut tx = Tx::new(
        pre.peer.rx_capacity,
        cfg.max_frame,
        cfg.max_frames,
        cfg.max_total,
    );
    let rx_cap = pre.our.rx_capacity;
    let mut rx_received = 0u64;
    let mut rx_granted = 0u64;
    let mut buf_in: Vec<u8> = Vec::new();
    let mut buf_out: Vec<u8> = Vec::new();
    let mut fin_out_sent = false;
    let mut fin_in_seen = false;
    let mut out_eof = false;
    let mut rw_write_shutdown = false;
    let mut last_progress = tokio::time::Instant::now();
    let mut credit_wait_mark: Option<tokio::time::Instant> = None;
    let mut tmp = [0u8; 64 * 1024];
    let mut rx_state = RxState::new();
    // Bound outbound buffering: stop reading raw past the credit window plus
    // one max frame so the app/target sees TCP backpressure instead of an
    // unbounded local queue.
    let out_high_water = tx.window.saturating_add(tx.max_frame as u64);
    // Persistent reassembly buffer for the credit stream. Frame state lives
    // here so it survives across select! iterations; reads into it are
    // cancellation-safe (read_buf retains bytes in the BytesMut), so a read
    // future dropped mid-frame by another branch cannot lose partial frames.
    let mut rx_buf: BytesMut = BytesMut::new();
    let tmp_len = tmp.len();
    // rw-drain inflight: (chunk_end, pos) into buf_in. The rw drain runs as a
    // select branch (see loop): it writes buf_in->rw with this offset, commits
    // a chunk (drain buf_in + rx_granted) when fully written, and blocks (Pending,
    // waker-registered) only on target backpressure so the select can still service
    // cr/rr (full-duplex) or wake and commit/grant when the target reads
    // (slow-receiver). Offset retained across branch drops -> no partial-write dup.
    let mut rw_inflight: Option<(usize, usize)> = None;
    let mut last_sent_grant: u64 = 0;

    loop {
        let drain_had_work = !buf_in.is_empty() || !buf_out.is_empty();

        // rw drain as a select branch: forward buf_in to the target, committing
        // chunks (drain buf_in + rx_granted) when fully written. It blocks on rw
        // only under target backpressure but stays waker-registered so the select
        // wakes and commits/grants when the target reads (slow-receiver progress)
        // while still servicing cr/rr (full-duplex). This replaces the old
        // blocking rw.write_all-before-select that deadlocked full-duplex
        // (circular wait) and the non-blocking pump that regressed slow-receiver.
        // Drain pending outbound (dir0/dir1 -> credit) before the select: client
        // reads cw so these blocking writes do not deadlock, and sending pending
        // outbound first prevents an idle-close with buf_out pending. The
        // cumulative DIR0 grant is emitted AFTER the select (below) so it
        // reflects rw commits made this iteration (no one-iteration lag).
        while !buf_out.is_empty() {
            let n = (buf_out.len() as u64)
                .min(tx.available())
                .min(tx.max_frame as u64) as usize;
            if n == 0 {
                break;
            }
            let chunk: Vec<u8> = buf_out.drain(..n).collect();
            if !tx.try_send(n as u64)? {
                buf_out.splice(0..0, chunk.iter().copied());
                break;
            }
            write_frame(&mut cw, &encode_data(outbound, &chunk)).await?;
            if let Some(mm) = m {
                mm.note_data(n as u64);
            }
        }

        // rw drain as a select branch: forward buf_in to the target, committing
        // chunks (drain buf_in + rx_granted) when fully written. It blocks on rw
        // only under target backpressure but stays waker-registered so the select
        // wakes and commits/grants when the target reads (slow-receiver progress)
        // while still servicing cr/rr (full-duplex). When there is no rw work and
        // nothing in flight it is Pending (never spuriously Ready) so the select
        // relies on cr/rr + the idle timeout (a truly idle session still closes).
        let rw_drain = async {
            if buf_in.is_empty() && rw_inflight.is_none() {
                std::future::pending::<Result<(), CreditError>>().await;
            }
            loop {
                if rw_inflight.is_none() && !buf_in.is_empty() {
                    rw_inflight = Some((buf_in.len().min(tmp_len), 0));
                }
                match rw_inflight {
                    None => return Ok::<(), CreditError>(()),
                    Some((end, pos)) if pos >= end => {
                        buf_in.drain(..end);
                        rx_granted += end as u64;
                        rw_inflight = None;
                    }
                    Some((end, pos)) => {
                        let k = rw.write(&buf_in[pos..end]).await.map_err(CreditError::Io)?;
                        if k == 0 {
                            return Ok::<(), CreditError>(());
                        }
                        rw_inflight = Some((end, pos + k));
                    }
                }
            }
        };

        let deadline = last_progress + cfg.idle_timeout;
        let sleep = tokio::time::sleep_until(deadline);
        tokio::pin!(sleep);
        // Read raw only while not EOF and outbound buffering is below the
        // high-water mark; otherwise apply backpressure (pending future).
        let read_raw = async {
            if !out_eof && (buf_out.len() as u64) < out_high_water {
                rr.read(&mut tmp).await
            } else {
                std::future::pending::<io::Result<usize>>().await
            }
        };
        let progressed = tokio::select! {
            _ = &mut sleep => return Err(CreditError::Timeout),
            // Read MORE credit bytes into the persistent buffer. read_buf is
            // cancellation-safe: bytes read so far remain in rx_buf even if
            // this future is dropped mid-read by another branch, so a partial
            // frame can never be lost here.
            n = cr.read_buf(&mut rx_buf) => {
                match n {
                    Ok(0) => {
                        // Credit stream EOF (peer closed the read side): fail
                        // closed, but first flush any inbound data still buffered
                        // to the raw target so a frame already handed to the
                        // bridge is not dropped by teardown. Honors the
                        // offset-retained rw_inflight (resumable, no dup) and is
                        // bounded so a backpressured/dead raw target cannot hang
                        // shutdown. (The pre-select blocking rw_drain used to
                        // guarantee this implicitly; rw-in-select can reach EOF
                        // with dirty buf_in.)
                        let _ = tokio::time::timeout(
                            cfg.idle_timeout,
                            flush_buf_in_to_raw(
                                &mut rw,
                                &mut buf_in,
                                &mut rw_inflight,
                                &mut rx_granted,
                                tmp_len,
                            ),
                        )
                        .await;
                        return Err(CreditError::Io(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "credit stream EOF",
                        )));
                    }
                    Ok(_) => {}
                    Err(e) => return Err(CreditError::Io(e)),
                }
                true
            }
            read = read_raw => {
                match read {
                    Ok(0) => {
                        // Outbound raw EOF: remember it, but send FIN only
                        // after buf_out is drained (see above).
                        out_eof = true;
                    }
                    Ok(n) => {
                        buf_out.extend_from_slice(&tmp[..n]);
                    }
                    Err(e) => return Err(CreditError::Io(e)),
                }
                true
            }
            r = rw_drain => {
                r?;
                true
            }
        };
        if progressed {
            last_progress = tokio::time::Instant::now();
        }

        // Parse and process all complete frames from the persistent buffer.
        // Partial frames stay in rx_buf across iterations; processing is not
        // inside a cancellable read future, so it cannot be dropped mid-frame.
        loop {
            match parse_frame_from_buf(&mut rx_buf, &pre.peer, &mut rx_state) {
                Ok(Some(frame)) => {
                    process_frame(
                        frame,
                        &mut tx,
                        &mut rx_received,
                        &mut rx_granted,
                        &mut fin_in_seen,
                        &mut buf_in,
                        rx_cap,
                        outbound,
                        inbound,
                        m,
                    )?;
                }
                Ok(None) => break,
                Err(e) => return Err(e),
            }
        }

        // Cumulative DIR0 grant after the select/rw-drain committed this
        // iteration, so the grant reflects commits made this pass (no lag).
        if rx_granted > last_sent_grant {
            write_frame(&mut cw, &encode_credit(inbound, rx_granted)).await?;
            last_sent_grant = rx_granted;
        }

        if fin_in_seen && buf_in.is_empty() && rw_inflight.is_none() && !rw_write_shutdown {
            rw.shutdown().await.map_err(CreditError::Io)?;
            rw_write_shutdown = true;
        }
        if out_eof && buf_out.is_empty() && !fin_out_sent {
            write_frame(&mut cw, &encode_fin(outbound)).await?;
            fin_out_sent = true;
        }
        if out_eof
            && fin_out_sent
            && fin_in_seen
            && buf_in.is_empty()
            && buf_out.is_empty()
            && rw_inflight.is_none()
            && tx.acked == tx.sent
        {
            return Ok(());
        }
        if !buf_out.is_empty() && tx.available() == 0 {
            if credit_wait_mark.is_none() {
                credit_wait_mark = Some(tokio::time::Instant::now());
            }
        } else if let Some(mark) = credit_wait_mark.take() {
            if let Some(mm) = m {
                mm.note_credit_wait(tokio::time::Instant::now() - mark);
            }
        }
        if drain_had_work {
            last_progress = tokio::time::Instant::now();
        }
    }
}

/// Run the credit bridge without metrics (default-off production path).
pub async fn credit_bridge<C, R>(
    credit: C,
    raw: R,
    dir0_outbound: bool,
    cfg: &Config,
    pre: &Prelim,
) -> Result<(), CreditError>
where
    C: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    credit_inner(credit, raw, dir0_outbound, cfg, pre, None).await
}

/// Run the credit bridge with optional metrics (coexistence/latency tests).
pub async fn credit_bridge_measured<C, R>(
    credit: C,
    raw: R,
    dir0_outbound: bool,
    cfg: &Config,
    pre: &Prelim,
    metrics: Arc<Metrics>,
) -> Result<(), CreditError>
where
    C: AsyncRead + AsyncWrite + Unpin,
    R: AsyncRead + AsyncWrite + Unpin,
{
    credit_inner(credit, raw, dir0_outbound, cfg, pre, Some(metrics)).await
}

/// Client-side prelude + CONNECT + STATUS_OK. Returns the stream and the
/// prelude; the caller then runs `credit_bridge(stream, raw, true, cfg, &pre)`.
pub async fn prelude_connect<S>(
    s: &mut S,
    cfg: &Config,
    addr: &str,
    port: u16,
) -> Result<Prelim, CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let pre = exchange_prelude(true, s, cfg).await?;
    write_frame(s, &crate::relay::encode_connect(addr, port)).await?;
    let mut st = [0u8; 1];
    s.read_exact(&mut st).await?;
    if st[0] != crate::relay::STATUS_OK {
        return Err(CreditError::Violation("CONNECT not ok"));
    }
    Ok(pre)
}

/// Server-side experimental session: prelude, then CONNECT (credit relay) or
/// UDP (existing raw UDP handler, preserved after the prelude).
pub async fn serve_session<S>(
    mut tls: S,
    policy: crate::relay::EgressPolicy,
    gateway: Option<crate::relay::GatewayConfig>,
    connect_timeout: Duration,
    cfg: &Config,
) -> Result<(), CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let pre = exchange_prelude(false, &mut tls, cfg).await?;
    let opcode =
        match tokio::time::timeout(connect_timeout, crate::relay::read_opcode(&mut tls)).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return Err(CreditError::Io(e)),
            Err(_) => return Err(CreditError::Timeout),
        };
    if opcode == crate::relay::CONTROL_UDP {
        tls.write_all(&[crate::relay::STATUS_OK])
            .await
            .map_err(CreditError::Io)?;
        tls.flush().await.map_err(CreditError::Io)?;
        crate::relay::handle_udp_stream_with_gateway(tls, policy, gateway.unwrap_or_default())
            .await;
        return Ok(());
    }
    let (addr, port) = match tokio::time::timeout(
        connect_timeout,
        crate::relay::read_connect_rest(&mut tls, opcode, 255),
    )
    .await
    {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Err(CreditError::Io(e)),
        Err(_) => return Err(CreditError::Timeout),
    };
    let upstream = match crate::relay::connect_egress_with_gateway(
        &addr,
        port,
        &policy,
        gateway.as_ref(),
        connect_timeout,
    )
    .await
    {
        Ok(u) => u,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = tls.write_all(&[crate::relay::STATUS_DENIED]).await;
            let _ = tls.flush().await;
            return Err(CreditError::Io(e));
        }
        Err(e) => {
            let _ = tls.write_all(&[crate::relay::STATUS_FAILED]).await;
            let _ = tls.flush().await;
            return Err(CreditError::Io(e));
        }
    };
    tls.write_all(&[crate::relay::STATUS_OK])
        .await
        .map_err(CreditError::Io)?;
    tls.flush().await.map_err(CreditError::Io)?;
    // Server: dir0 is inbound (client→server→target), dir1 is outbound
    // (target→server→client), so dir0_outbound = false.
    credit_bridge(tls, upstream, false, cfg, &pre).await
}

/// Exchange the prelude (client sends first) and return the limits/caps.
pub async fn exchange_prelude<S>(
    client_first: bool,
    s: &mut S,
    cfg: &Config,
) -> Result<Prelim, CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let our = Limits {
        rx_capacity: cfg.rx_capacity,
        tx_max_frame: cfg.max_frame,
        tx_max_frames: cfg.max_frames,
        tx_max_total: cfg.max_total,
    };
    let caps = CAP_CREDIT | CAP_HALF_CLOSE;
    // Connection-setup only: bound the prelude exchange so a peer that never
    // completes the prelude cannot hang the session forever (P4). The ongoing
    // data path (credit_inner) is NOT absolutely timed - it uses progress-based
    // idle (last_progress + idle_timeout) so continuous traffic never ends.
    let setup = async {
        if client_first {
            write_frame(s, &encode_prelude(our, caps)).await?;
            let (peer, caps) = read_prelude(s).await?;
            Ok(Prelim { our, peer, caps })
        } else {
            let (peer, caps) = read_prelude(s).await?;
            write_frame(s, &encode_prelude(our, caps)).await?;
            Ok(Prelim { our, peer, caps })
        }
    };
    match tokio::time::timeout(cfg.idle_timeout, setup).await {
        Ok(r) => r,
        Err(_) => Err(CreditError::Timeout),
    }
}

#[cfg(test)]
mod cumulative_limit_boundary_tests {
    use super::*;

    fn tx(window: u64, max_frame: u32, max_frames: u32, max_total: u64) -> Tx {
        Tx::new(window, max_frame, max_frames, max_total)
    }

    fn peer_limits(max_frames: u32, max_total: u64, max_frame: u32) -> Limits {
        Limits {
            rx_capacity: 1 << 30,
            tx_max_frame: max_frame,
            tx_max_frames: max_frames,
            tx_max_total: max_total,
        }
    }

    #[test]
    fn finite_max_frames_just_below_equal_exceed() {
        let mut t = tx(1 << 40, 65536, 3, u64::MAX);
        assert!(t.try_send(1000).unwrap());
        assert!(t.try_send(1000).unwrap());
        assert!(
            t.try_send(1000).unwrap(),
            "3rd == max_frames must be allowed"
        );
        assert!(matches!(t.try_send(1000), Err(CreditError::FrameBudget)));
    }

    #[test]
    fn finite_max_total_just_below_equal_exceed() {
        let mut t = tx(1 << 40, 65536, u32::MAX, 1000);
        assert!(t.try_send(600).unwrap());
        assert!(
            t.try_send(400).unwrap(),
            "total == max_total must be allowed"
        );
        assert!(matches!(t.try_send(1), Err(CreditError::Overflow)));

        let mut t2 = tx(1 << 40, 65536, u32::MAX, 1000);
        assert!(matches!(t2.try_send(1001), Err(CreditError::Overflow)));

        let mut t3 = tx(1 << 40, 65536, u32::MAX, 1000);
        assert!(
            t3.try_send(1000).unwrap(),
            "exactly remaining must be allowed"
        );
        assert!(matches!(t3.try_send(1), Err(CreditError::Overflow)));
    }

    #[test]
    fn sentinel_frames_u32_max_not_terminal() {
        // 5000 frames > the old 4096 default; counters only, no real transfer.
        let mut t = tx(1 << 40, 65536, u32::MAX, u64::MAX);
        for i in 0..5000 {
            assert!(
                t.try_send(65536).unwrap(),
                "unlimited sentinel terminated at frame {i}"
            );
        }
    }

    #[test]
    fn sentinel_total_u64_max_not_terminal() {
        // ~1.25 GiB counted > the old 1 GiB default; counters only.
        let mut t = tx(u64::MAX / 2, 65536, u32::MAX, u64::MAX);
        let mut sent = 0u64;
        while sent < 20_000 * 65536 {
            assert!(t.try_send(65536).unwrap());
            sent += 65536;
        }
        assert!(sent > 1 << 30);
    }

    #[test]
    fn grant_no_rewind_and_capped_at_sent() {
        let window = 1u64 << 40;
        let mut t = tx(window, 65536, u32::MAX, u64::MAX);
        assert!(t.try_send(100).unwrap());
        assert_eq!(t.available(), window - 100);
        assert!(t.grant(50).unwrap());
        assert_eq!(t.available(), window - 50);
        assert!(t.grant(1000).unwrap(), "grant beyond sent must be capped");
        assert_eq!(t.available(), window, "fully acked restores full window");
        assert!(!t.grant(50).unwrap(), "grant must not rewind acked");
    }

    #[test]
    fn saturating_grant_huge_cumulative_no_overflow() {
        let window = 1u64 << 40;
        let mut t = tx(window, 65536, u32::MAX, u64::MAX);
        assert!(t.try_send(12345).unwrap());
        assert!(t.grant(u64::MAX).unwrap());
        assert_eq!(t.available(), window, "acked capped at sent, no overflow");
        assert_eq!(t.sent, 12345);
    }

    #[test]
    fn available_does_not_underflow() {
        let mut t = tx(100, 65536, u32::MAX, u64::MAX);
        assert!(t.try_send(100).unwrap());
        assert_eq!(t.available(), 0);
        assert!(
            matches!(t.try_send(1), Ok(false)),
            "no credit, no underflow"
        );
        assert!(t.grant(100).unwrap());
        assert_eq!(t.available(), 100);
        assert!(t.try_send(1).unwrap());
    }

    #[test]
    fn frame_budget_boundary_in_parser() {
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&encode_data(DIR0, b"aaaa"));
        buf.extend_from_slice(&encode_data(DIR0, b"bbbb"));
        buf.extend_from_slice(&encode_data(DIR0, b"cccc"));
        let peer = peer_limits(2, u64::MAX, 65536);
        let mut rx = RxState::new();
        assert!(parse_frame_from_buf(&mut buf, &peer, &mut rx)
            .unwrap()
            .is_some());
        assert!(parse_frame_from_buf(&mut buf, &peer, &mut rx)
            .unwrap()
            .is_some());
        let before = buf.len();
        assert!(matches!(
            parse_frame_from_buf(&mut buf, &peer, &mut rx),
            Err(CreditError::FrameBudget)
        ));
        assert_eq!(buf.len(), before, "rejected frame must not be consumed");
    }

    #[test]
    fn total_budget_boundary_in_parser() {
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&encode_data(DIR0, &[0u8; 60]));
        buf.extend_from_slice(&encode_data(DIR0, &[0u8; 60]));
        let peer = peer_limits(u32::MAX, 100, 65536);
        let mut rx = RxState::new();
        assert!(parse_frame_from_buf(&mut buf, &peer, &mut rx)
            .unwrap()
            .is_some());
        assert!(matches!(
            parse_frame_from_buf(&mut buf, &peer, &mut rx),
            Err(CreditError::Overflow)
        ));

        let mut buf2 = BytesMut::new();
        buf2.extend_from_slice(&encode_data(DIR0, &[0u8; 100]));
        let peer2 = peer_limits(u32::MAX, 100, 65536);
        let mut rx2 = RxState::new();
        assert!(parse_frame_from_buf(&mut buf2, &peer2, &mut rx2)
            .unwrap()
            .is_some());
        assert_eq!(rx2.total, 100, "exactly remaining must be allowed");
    }
}
