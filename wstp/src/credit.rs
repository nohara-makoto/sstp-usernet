//! R29 P5 — isolated, default-off credit echo over Engine.IO + inner TLS/RPK.
//!
//! EXPERIMENTAL ONLY. Not enabled by default; not the production relay wire.
//! The production relay/CONNECT paths and the raw echo are untouched.
//! engineioxide's `on_binary` is synchronous and cannot pause, so a compliant
//! sender stays within the advertised window; the receiver buffers at most its
//! capacity and fail-closes on a true over-window DATA frame. Credit control is
//! an additive framed channel on the inner TLS stream (control is exempt from
//! the data window), so the production CONNECT/STATUS opcodes are unchanged.
//!
//! Framing (big-endian):
//!   EC ver u8 rx_capacity u64 tx_max_frame u32 tx_max_frames u32 tx_max_total u64
//!   01 len u32 payload                                     DATA
//!   ED dir u8 cumulative u64                               CREDIT
//!   EE reason u32                                          RESET
//!   EF total u64 hash32                                    FINAL (sender finished sending)
//!   F0 total u64 hash32                                    DONE (receiver finished echoing)
//!
//! Direction semantics: a CREDIT frame's `dir` names the TX direction whose
//! sender is being credited; the receiver grants cumulative bytes in that
//! direction. Data flows C2S (client payload) and S2C (server echo). Credits
//! flow opposite to data: the receiver of C2S grants C2S to the client; the
//! receiver of S2C grants S2C to the server. The client speaks first.
//!
//! A side's TX window is the peer's advertised rx_capacity (per direction);
//! its TX limits (max frame/frames/total) come from its own config, while its
//! RX limits are the peer's advertised TX limits.

use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const OP_HANDSHAKE: u8 = 0xEC;
pub const OP_DATA: u8 = 0x01;
pub const OP_CREDIT: u8 = 0xED;
pub const OP_RESET: u8 = 0xEE;
pub const OP_FINAL: u8 = 0xEF;
pub const OP_DONE: u8 = 0xF0;
pub const CRED_VERSION: u8 = 1;
pub const DIR_C2S: u8 = 0;
pub const DIR_S2C: u8 = 1;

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
        }
    }
}

impl std::error::Error for CreditError {}

#[derive(Debug, Clone, Copy)]
struct Limits {
    rx_capacity: u64,
    tx_max_frame: u32,
    tx_max_frames: u32,
    tx_max_total: u64,
}

#[derive(Debug, Clone)]
enum Frame {
    Data(Vec<u8>),
    Credit { dir: u8, cumulative: u64 },
    Reset,
    Final { total: u64, hash: [u8; 32] },
    Done { total: u64, hash: [u8; 32] },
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
    fin: bool,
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
            fin: false,
        }
    }

    fn available(&self) -> u64 {
        self.window.saturating_sub(self.sent - self.acked)
    }

    /// Ok(true) = sent, Ok(false) = normal exhaustion (caller must read/wait),
    /// Err = protocol violation or hard limit.
    fn try_send(&mut self, n: u64) -> Result<bool, CreditError> {
        if self.fin {
            return Err(CreditError::Violation("send after FIN"));
        }
        if n == 0 {
            return Ok(true);
        }
        if n > self.max_frame as u64 {
            return Err(CreditError::FrameTooLarge);
        }
        if self.frames + 1 > self.max_frames as u64 {
            return Err(CreditError::FrameBudget);
        }
        if self.sent > self.max_total || n > self.max_total - self.sent {
            return Err(CreditError::Overflow);
        }
        if n > self.available() {
            return Ok(false);
        }
        self.sent += n;
        self.frames += 1;
        Ok(true)
    }

    fn grant(&mut self, cumulative: u64) -> Result<bool, CreditError> {
        if cumulative < self.acked {
            return Ok(false); // duplicate/stale
        }
        // An over-sent grant (e.g. an initial window larger than what has been
        // sent so far) is clamped. It can never widen the window beyond the
        // advertised rx_capacity, which `available()` enforces anyway.
        let effective = cumulative.min(self.sent);
        if effective < self.acked {
            return Ok(false);
        }
        self.acked = effective;
        Ok(true)
    }

    fn finish(&mut self) {
        self.fin = true;
    }
}

fn encode_handshake(l: Limits) -> Vec<u8> {
    let mut v = Vec::with_capacity(26);
    v.push(OP_HANDSHAKE);
    v.push(CRED_VERSION);
    v.extend_from_slice(&l.rx_capacity.to_be_bytes());
    v.extend_from_slice(&l.tx_max_frame.to_be_bytes());
    v.extend_from_slice(&l.tx_max_frames.to_be_bytes());
    v.extend_from_slice(&l.tx_max_total.to_be_bytes());
    v
}

fn encode_data(payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.push(OP_DATA);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

fn encode_credit(dir: u8, cumulative: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(10);
    v.push(OP_CREDIT);
    v.push(dir);
    v.extend_from_slice(&cumulative.to_be_bytes());
    v
}

fn encode_final_or_done(op: u8, total: u64, hash: &[u8; 32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(49);
    v.push(op);
    v.extend_from_slice(&total.to_be_bytes());
    v.extend_from_slice(hash);
    v
}

async fn write_frame<S>(stream: &mut S, frame: &[u8]) -> Result<(), CreditError>
where
    S: AsyncWriteExt + Unpin,
{
    stream.write_all(frame).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_handshake<S>(stream: &mut S) -> Result<Limits, CreditError>
where
    S: AsyncRead + Unpin,
{
    let mut b = [0u8; 26];
    stream.read_exact(&mut b).await?;
    if b[0] != OP_HANDSHAKE {
        return Err(CreditError::Protocol("expected HANDSHAKE"));
    }
    if b[1] != CRED_VERSION {
        return Err(CreditError::Protocol("unsupported credit version"));
    }
    let rx_capacity = u64::from_be_bytes(b[2..10].try_into().expect("slice"));
    let tx_max_frame = u32::from_be_bytes(b[10..14].try_into().expect("slice"));
    let tx_max_frames = u32::from_be_bytes(b[14..18].try_into().expect("slice"));
    let tx_max_total = u64::from_be_bytes(b[18..26].try_into().expect("slice"));
    if rx_capacity == 0 || tx_max_frame == 0 || tx_max_frames == 0 || tx_max_total == 0 {
        return Err(CreditError::Protocol("zero handshake limit"));
    }
    Ok(Limits {
        rx_capacity,
        tx_max_frame,
        tx_max_frames,
        tx_max_total,
    })
}

async fn read_frame<S>(
    stream: &mut S,
    limits: &Limits,
    rx: &mut RxState,
) -> Result<Frame, CreditError>
where
    S: AsyncRead + Unpin,
{
    let mut op = [0u8; 1];
    stream.read_exact(&mut op).await?;
    let op = op[0];
    match op {
        OP_DATA => {
            let mut hb = [0u8; 4];
            stream.read_exact(&mut hb).await?;
            let len = u32::from_be_bytes(hb) as u64;
            if len > limits.tx_max_frame as u64 {
                return Err(CreditError::Violation("DATA exceeds peer max_frame"));
            }
            if rx.frames + 1 > limits.tx_max_frames as u64 {
                return Err(CreditError::FrameBudget);
            }
            if rx.total > limits.tx_max_total || len > limits.tx_max_total - rx.total {
                return Err(CreditError::Overflow);
            }
            let mut payload = vec![0u8; len as usize];
            stream.read_exact(&mut payload).await?;
            rx.total += len;
            rx.frames += 1;
            Ok(Frame::Data(payload))
        }
        OP_CREDIT => {
            let mut b = [0u8; 9];
            stream.read_exact(&mut b).await?;
            let dir = b[0];
            let cumulative = u64::from_be_bytes(b[1..9].try_into().expect("slice"));
            Ok(Frame::Credit { dir, cumulative })
        }
        OP_RESET => {
            let mut b = [0u8; 4];
            stream.read_exact(&mut b).await?;
            let _ = b;
            Ok(Frame::Reset)
        }
        OP_FINAL | OP_DONE => {
            let mut b = [0u8; 40];
            stream.read_exact(&mut b).await?;
            let total = u64::from_be_bytes(b[0..8].try_into().expect("slice"));
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&b[8..40]);
            if op == OP_FINAL {
                Ok(Frame::Final { total, hash })
            } else {
                Ok(Frame::Done { total, hash })
            }
        }
        _other => Err(CreditError::Protocol("unknown frame opcode (fail closed)")),
    }
}

#[derive(Clone)]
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

fn me_limits(cfg: &Config) -> Limits {
    Limits {
        rx_capacity: cfg.rx_capacity,
        tx_max_frame: cfg.max_frame,
        tx_max_frames: cfg.max_frames,
        tx_max_total: cfg.max_total,
    }
}

/// Server-side credit echo: buffer C2S DATA up to the configured receive
/// capacity, echo as S2C TX credits permit, grant C2S credits as data is
/// echoed (with an initial window credit), apply S2C grants, and fail closed
/// on violations or FINAL mismatch.
pub async fn run_server<S>(stream: &mut S, cfg: &Config) -> Result<(), CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match tokio::time::timeout(cfg.idle_timeout, run_server_inner(stream, cfg)).await {
        Ok(r) => r,
        Err(_) => Err(CreditError::Timeout),
    }
}

async fn run_server_inner<S>(stream: &mut S, cfg: &Config) -> Result<(), CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let me = me_limits(cfg);
    let peer = read_handshake(stream).await?;
    let mut tx = Tx::new(
        peer.rx_capacity,
        cfg.max_frame,
        cfg.max_frames,
        cfg.max_total,
    );
    write_frame(stream, &encode_handshake(me)).await?;
    // Initial C2S window: lets the sender fill the receive buffer once before
    // the first echo. Credits are then cumulative (initial window + echoed).
    let mut granted_c2s = cfg.rx_capacity;
    write_frame(stream, &encode_credit(DIR_C2S, granted_c2s)).await?;

    let mut rx = RxState::new();
    let mut buffered: VecDeque<Vec<u8>> = VecDeque::new();
    let mut buf_total: u64 = 0;
    let mut rx_total: u64 = 0;
    let mut hasher = Sha256::new();

    loop {
        // Echo buffered data while TX credits allow, releasing C2S credit
        // exactly as buffer space is freed so the buffer stays bounded.
        while let Some(d) = buffered.front() {
            if tx.available() < d.len() as u64 {
                break;
            }
            let d = d.clone();
            match tx.try_send(d.len() as u64) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => return Err(e),
            }
            write_frame(stream, &encode_data(&d)).await?;
            buffered.pop_front();
            buf_total -= d.len() as u64;
            granted_c2s += d.len() as u64;
            write_frame(stream, &encode_credit(DIR_C2S, granted_c2s)).await?;
        }

        match read_frame(stream, &peer, &mut rx).await? {
            Frame::Data(payload) => {
                let n = payload.len() as u64;
                if n > cfg.max_frame as u64 {
                    // Must be echoable in one frame; do not buffer unechoable data.
                    return Err(CreditError::Violation("DATA exceeds server echo max_frame"));
                }
                if buf_total + n > me.rx_capacity {
                    return Err(CreditError::Violation("C2S receive capacity exceeded"));
                }
                buf_total += n;
                rx_total += n;
                hasher.update(&payload);
                buffered.push_back(payload);
            }
            Frame::Credit {
                dir: DIR_S2C,
                cumulative,
            } => {
                tx.grant(cumulative)?;
            }
            Frame::Credit { dir: DIR_C2S, .. } => {
                return Err(CreditError::Protocol("unexpected C2S credit on server"));
            }
            Frame::Credit { .. } => {
                return Err(CreditError::Protocol("unexpected credit direction"))
            }
            Frame::Final { total, hash } => {
                let digest: [u8; 32] = hasher.finalize().into();
                if total != rx_total || hash != digest {
                    return Err(CreditError::Violation("FINAL total/hash mismatch"));
                }
                // Drain the remaining buffer, reading S2C grants.
                loop {
                    while let Some(d) = buffered.front() {
                        if tx.available() < d.len() as u64 {
                            break;
                        }
                        let d = d.clone();
                        match tx.try_send(d.len() as u64) {
                            Ok(true) => {}
                            Ok(false) => break,
                            Err(e) => return Err(e),
                        }
                        write_frame(stream, &encode_data(&d)).await?;
                        buffered.pop_front();
                        granted_c2s += d.len() as u64;
                        write_frame(stream, &encode_credit(DIR_C2S, granted_c2s)).await?;
                    }
                    if buffered.is_empty() {
                        break;
                    }
                    match read_frame(stream, &peer, &mut rx).await? {
                        Frame::Credit {
                            dir: DIR_S2C,
                            cumulative,
                        } => {
                            let _ = tx.grant(cumulative)?;
                        }
                        Frame::Credit { .. } => {
                            return Err(CreditError::Protocol("unexpected credit after FINAL"));
                        }
                        Frame::Data(_) => return Err(CreditError::Violation("DATA after FINAL")),
                        Frame::Reset => return Err(CreditError::Violation("peer reset")),
                        Frame::Final { .. } => {
                            return Err(CreditError::Protocol("duplicate FINAL"))
                        }
                        Frame::Done { .. } => return Err(CreditError::Protocol("unexpected DONE")),
                    }
                }
                write_frame(stream, &encode_final_or_done(OP_DONE, rx_total, &digest)).await?;
                return Ok(());
            }
            Frame::Reset => return Err(CreditError::Violation("peer reset")),
            Frame::Done { .. } => return Err(CreditError::Protocol("unexpected DONE")),
        }
    }
}

/// Client-side credit echo: send the payload within TX credits, process echoes
/// (granting S2C credits), send FINAL, and require a matching DONE before
/// reporting success.
pub async fn run_client<S>(stream: &mut S, payload: &[u8], cfg: &Config) -> Result<(), CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match tokio::time::timeout(cfg.idle_timeout, run_client_inner(stream, payload, cfg)).await {
        Ok(r) => r,
        Err(_) => Err(CreditError::Timeout),
    }
}

async fn run_client_inner<S>(
    stream: &mut S,
    payload: &[u8],
    cfg: &Config,
) -> Result<(), CreditError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let me = me_limits(cfg);
    write_frame(stream, &encode_handshake(me)).await?;
    let peer = read_handshake(stream).await?;
    if payload.len() as u64 > peer.tx_max_total {
        return Err(CreditError::Violation("payload exceeds peer max_total"));
    }
    let mut tx = Tx::new(
        peer.rx_capacity,
        cfg.max_frame,
        cfg.max_frames,
        cfg.max_total.min(peer.tx_max_total),
    );
    let mut rx = RxState::new();
    let mut echo_total: u64 = 0;
    let mut echo_granted: u64 = 0;
    let mut echo_hasher = Sha256::new();
    let mut sent_total: u64 = 0;
    let mut sent_hasher = Sha256::new();
    let mut offset = 0usize;
    let mut fin_sent = false;

    loop {
        if !fin_sent {
            while offset < payload.len() {
                let n = (cfg.max_frame as u64)
                    .min(peer.tx_max_frame as u64)
                    .min(peer.rx_capacity)
                    .min(cfg.rx_capacity)
                    .min((payload.len() - offset) as u64);
                match tx.try_send(n) {
                    Ok(true) => {
                        let chunk = &payload[offset..offset + n as usize];
                        write_frame(stream, &encode_data(chunk)).await?;
                        sent_hasher.update(chunk);
                        sent_total += n;
                        offset += n as usize;
                    }
                    Ok(false) => break,
                    Err(e) => return Err(e),
                }
            }
            if offset == payload.len() {
                tx.finish();
                let digest: [u8; 32] = sent_hasher.clone().finalize().into();
                write_frame(stream, &encode_final_or_done(OP_FINAL, sent_total, &digest)).await?;
                fin_sent = true;
            }
        }

        match read_frame(stream, &peer, &mut rx).await? {
            Frame::Data(payload) => {
                let n = payload.len() as u64;
                if echo_total - echo_granted + n > me.rx_capacity {
                    return Err(CreditError::Violation("S2C receive capacity exceeded"));
                }
                echo_hasher.update(&payload);
                echo_total += n;
                echo_granted = echo_total;
                write_frame(stream, &encode_credit(DIR_S2C, echo_total)).await?;
            }
            Frame::Credit {
                dir: DIR_C2S,
                cumulative,
            } => {
                if !fin_sent {
                    tx.grant(cumulative)?;
                }
            }
            Frame::Credit { dir: DIR_S2C, .. } => {
                return Err(CreditError::Protocol("unexpected S2C credit on client"));
            }
            Frame::Credit { .. } => {
                return Err(CreditError::Protocol("unexpected credit direction"))
            }
            Frame::Done { total, hash } => {
                let expected: [u8; 32] = sent_hasher.clone().finalize().into();
                if total != sent_total || hash != expected {
                    return Err(CreditError::Violation("DONE total/hash mismatch"));
                }
                return Ok(());
            }
            Frame::Reset => return Err(CreditError::Violation("peer reset")),
            Frame::Final { .. } => return Err(CreditError::Protocol("unexpected FINAL")),
        }
    }
}
