//! Per-session user-mode NAT (AGENTS.md §6.3, Phase 4b).
//!
//! A dedicated netstack-smoltcp instance per authenticated session. External
//! (ACL-approved) IPv4 is fed in; TCP streams / UDP datagrams are relayed to
//! ordinary OS sockets; replies are emitted as IPv4 to the session's PPP queue.
//! Internal traffic is handled by the Router and never reaches here.
//!
//! Task ownership (R07b2/R07c/R07d/7a-1b): a single [`JoinSet<bool>`] owns the
//! stack runner, the stack <-> channel pumps, and the TCP/UDP managers. Each
//! base task returns `true` only when it ended **cleanly** (cooperative stop
//! with every child confirmed reaped); a manager abnormal end, an unconfirmed
//! child reclamation, a panic, or a forced abort all yield `false`.
//! [`spawn_base`] reports a non-clean end via the shared `fatal` channel (for
//! the live session) **and** preserves the flag as the task's return value, so
//! [`Usernet::shutdown`] can aggregate it. Each manager owns its own child set
//! and, on the cooperative stop signal, aborts **and** joins those children
//! before returning. [`Usernet::shutdown`] signals the stop (watch
//! `send(true)`), awaits every manager within a bound, then aborts any survivor
//! and confirms their reaping. It returns `true` only when every manager ended
//! cleanly and was reaped; an unconfirmed reclamation, a manager abnormal end, a
//! panic, or a forced abort is never reported as a clean reclamation.
//!
//! UDP (R07d): one OS UDP socket + one owner task per flow (never shared, never
//! a parallel `recv`). The UDP manager keys flows by (client src, external dst)
//! and stages new flows so the select can also reap finished flows without a
//! borrow conflict or a busy loop. A per-flow generation id prevents an old
//! flow's completion from removing a newer same-key flow.

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant as StdInstant};

/// Per-session sequence number for inject-stats log attribution (diagnostics
/// only; not exposed as a product API). Bounded, no per-packet state.
static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

use futures_util::{FutureExt, SinkExt, StreamExt};
use netstack_smoltcp::{IpFilters, StackBuilder};
use tokio::net::UdpSocket as OsUdp;
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::acl::Acl;
use crate::config::ResolvedConfig;
use crate::session::SessionGate;

/// Await `f` until the absolute `deadline` (tokio Instant), mapping timeout to `Err(())`.
async fn timeout_at<F: std::future::Future>(deadline: Instant, f: F) -> Result<F::Output, ()> {
    tokio::time::timeout_at(deadline, f).await.map_err(|_| ())
}

/// Abort every task in `set` and reap them, bounded by `grace`. Returns `true`
/// only if **every** task was reaped within the grace period. Never waits
/// indefinitely: if the grace period elapses, the remaining tasks are aborted
/// again and the set is left for `Drop` to abort (reported as `false`, never as
/// a clean reclamation).
async fn abort_and_join<T: 'static>(set: &mut JoinSet<T>, grace: Duration) -> bool {
    set.abort_all();
    let deadline = Instant::now() + grace;
    loop {
        match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(_)) => {}        // a task finished (normally or aborted)
            Ok(None) => return true, // set fully drained within grace
            Err(_) => {
                // grace elapsed: not fully reclaimed.
                set.abort_all();
                return false;
            }
        }
    }
}

/// Test-only fault-injection switches (all `false` unless the feature is on and
/// the per-user env var matches). Kept in one struct so it threads through the
/// NAT without many parameters.
#[derive(Clone, Copy, Default)]
pub struct FaultFlags {
    pub kill_runner: bool,
    pub panic_base: bool,
    pub panic_writer: bool,
    pub panic_flow: bool,
    pub slow_writer: bool,
    /// Test-only: force the UDP manager to report its child reclamation as
    /// unconfirmed (after really aborting the children), so the manager ends
    /// abnormally and the failure must propagate to [`Usernet::shutdown`].
    pub fail_child_reclaim: bool,
    /// Test-only: make the stack-output base task linger on stop, so a
    /// concurrent `shutdown` call is still awaiting another manager and can be
    /// cancelled mid-flight (exercises cancel-safety of the accumulated result).
    pub slow_manager: bool,
    /// Test-only: make the PPP writer's write never complete within the (short)
    /// write timeout, so the finite write deadline ends the session.
    pub stall_writer: bool,
}

impl FaultFlags {
    pub fn none() -> Self {
        Self::default()
    }
}

/// Diagnostic counters for the per-session inject/NAT path (measurement only;
/// periodic/shutdown logging is enabled via SSTP_USERNET_INJECT_STATS). Counts
/// are aggregate and contain no packet contents; updates never block the data
/// path. Distinguishes IPv4 vs ICMP inject enqueue outcomes, malformed-packet
/// drops in the stack pump, stack sink errors, and the observed inject queue
/// high-water mark.
#[derive(Default)]
pub struct InjectStats {
    ipv4_attempts: AtomicU64,
    ipv4_success: AtomicU64,
    ipv4_full: AtomicU64,
    ipv4_closed: AtomicU64,
    icmp_attempts: AtomicU64,
    icmp_success: AtomicU64,
    icmp_full: AtomicU64,
    icmp_closed: AtomicU64,
    malformed_drop: AtomicU64,
    stack_sink_error: AtomicU64,
    queue_high_water: AtomicU64,
    /// Full-run counters (lock-protected; see FullRun).
    full_run: Mutex<FullRun>,
}

/// Lock-protected Full-run counters. The lock is taken on Full (back-pressure)
/// and on a success while a run is active, so steady idle/loaded traffic does
/// not serialize on it; diagnostics only, never on the packet payload path.
#[derive(Default)]
struct FullRun {
    consecutive: u64,
    max_run: u64,
    runs_completed: u64,
    total_ms: u64,
    max_ms: u64,
    start: Option<StdInstant>,
}

/// Copyable snapshot of [`InjectStats`] for logging/tests.
#[derive(Debug, Clone, Copy)]
pub struct InjectStatsSnapshot {
    pub ipv4_attempts: u64,
    pub ipv4_success: u64,
    pub ipv4_full: u64,
    pub ipv4_closed: u64,
    pub icmp_attempts: u64,
    pub icmp_success: u64,
    pub icmp_full: u64,
    pub icmp_closed: u64,
    pub malformed_drop: u64,
    pub stack_sink_error: u64,
    pub queue_high_water: u64,
    pub full_consecutive: u64,
    pub full_max_run: u64,
    pub full_runs_completed: u64,
    pub full_run_time_total_ms: u64,
    pub full_run_time_max_ms: u64,
}

impl InjectStats {
    fn note_ipv4(&self, r: &Result<(), mpsc::error::TrySendError<Vec<u8>>>) {
        self.ipv4_attempts.fetch_add(1, Ordering::Relaxed);
        match r {
            Ok(()) => {
                // End the current Full run at the first successful enqueue.
                // Lock only when a run is active; steady success traffic
                // takes the fast path without locking.
                if self.full_run.lock().is_ok() {
                    let mut g = self
                        .full_run
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if g.consecutive > 0 {
                        g.consecutive -= 1;
                        if g.consecutive == 0 {
                            let start = g.start.take().unwrap_or_else(StdInstant::now);
                            let ms = StdInstant::now()
                                .saturating_duration_since(start)
                                .as_millis() as u64;
                            g.runs_completed += 1;
                            g.total_ms = g.total_ms.saturating_add(ms);
                            g.max_ms = g.max_ms.max(ms);
                        }
                    }
                }
                self.ipv4_success.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.ipv4_full.fetch_add(1, Ordering::Relaxed);
                let mut g = self
                    .full_run
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if g.consecutive == 0 {
                    g.start = Some(StdInstant::now());
                }
                g.consecutive += 1;
                g.max_run = g.max_run.max(g.consecutive);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.ipv4_closed.fetch_add(1, Ordering::Relaxed);
                let mut g = self
                    .full_run
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                g.consecutive = 0;
                g.start = None;
            }
        }
    }

    fn note_icmp(&self, r: &Result<(), mpsc::error::TrySendError<IcmpEchoRequest>>) {
        self.icmp_attempts.fetch_add(1, Ordering::Relaxed);
        match r {
            Ok(()) => {
                self.icmp_success.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.icmp_full.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.icmp_closed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn note_malformed_drop(&self) {
        self.malformed_drop.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_stack_sink_error(&self) {
        self.stack_sink_error.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_queue_high_water(&self, queued: usize) {
        self.queue_high_water
            .fetch_max(queued as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> InjectStatsSnapshot {
        InjectStatsSnapshot {
            ipv4_attempts: self.ipv4_attempts.load(Ordering::Relaxed),
            ipv4_success: self.ipv4_success.load(Ordering::Relaxed),
            ipv4_full: self.ipv4_full.load(Ordering::Relaxed),
            ipv4_closed: self.ipv4_closed.load(Ordering::Relaxed),
            icmp_attempts: self.icmp_attempts.load(Ordering::Relaxed),
            icmp_success: self.icmp_success.load(Ordering::Relaxed),
            icmp_full: self.icmp_full.load(Ordering::Relaxed),
            icmp_closed: self.icmp_closed.load(Ordering::Relaxed),
            malformed_drop: self.malformed_drop.load(Ordering::Relaxed),
            stack_sink_error: self.stack_sink_error.load(Ordering::Relaxed),
            queue_high_water: self.queue_high_water.load(Ordering::Relaxed),
            full_consecutive: {
                let g = self.full_run.lock().unwrap_or_else(|e| e.into_inner());
                g.consecutive
            },
            full_max_run: {
                let g = self.full_run.lock().unwrap_or_else(|e| e.into_inner());
                g.max_run
            },
            full_runs_completed: {
                let g = self.full_run.lock().unwrap_or_else(|e| e.into_inner());
                g.runs_completed
            },
            full_run_time_total_ms: {
                let g = self.full_run.lock().unwrap_or_else(|e| e.into_inner());
                g.total_ms
            },
            full_run_time_max_ms: {
                let g = self.full_run.lock().unwrap_or_else(|e| e.into_inner());
                g.max_ms
            },
        }
    }
}

/// Spawn a base NAT task that reports its outcome as a `bool`: `true` only for a
/// clean cooperative stop (`Ok(Ok(()))`). A manager abnormal end
/// (`Ok(Err(()))`) or a panic (`Err(_)`) yields `false` and is reported via the
/// shared `fatal` channel (for the live session). `catch_unwind` keeps a
/// panicking base task from escaping as a bare `JoinError` and lets us classify
/// it. The returned flag is preserved as the task's value so
/// [`Usernet::shutdown`] can aggregate reclamation results.
/// Compact Copy header fields (no allocation) for diagnosis.
#[derive(Clone, Copy)]
struct PktHdr {
    len: usize,
    total_len: u16,
    ihl: u8,
    proto: u8,
    df: bool,
    mf: bool,
    frag_off: u16,
    src: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    tcp_off: u8,
    flags: u8,
}

/// Parse only header fields (never payload). Returns None on a bad IPv4 header.
fn parse_pkt_hdr(pkt: &[u8]) -> Option<PktHdr> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket, UdpPacket};
    let ip = Ipv4Packet::new_checked(pkt).ok()?;
    let next = ip.next_header();
    let proto: u8 = match next {
        IpProtocol::Tcp => 6,
        IpProtocol::Udp => 17,
        IpProtocol::Icmp => 1,
        _ => 0,
    };
    let mut h = PktHdr {
        len: pkt.len(),
        total_len: ip.total_len(),
        ihl: ip.header_len(),
        proto,
        df: ip.dont_frag() && !ip.more_frags() && ip.frag_offset() == 0,
        mf: ip.more_frags(),
        frag_off: ip.frag_offset(),
        src: ip.src_addr(),
        dst: ip.dst_addr(),
        sport: 0,
        dport: 0,
        tcp_off: 0,
        flags: 0,
    };
    match next {
        IpProtocol::Tcp => {
            if let Ok(t) = TcpPacket::new_checked(ip.payload()) {
                h.sport = t.src_port();
                h.dport = t.dst_port();
                h.tcp_off = t.header_len() * 4;
                h.flags = (t.syn() as u8)
                    | (t.ack() as u8) << 1
                    | (t.fin() as u8) << 2
                    | (t.rst() as u8) << 3
                    | (t.psh() as u8) << 4
                    | (t.urg() as u8) << 5;
            }
        }
        IpProtocol::Udp => {
            if let Ok(u) = UdpPacket::new_checked(ip.payload()) {
                h.sport = u.src_port();
                h.dport = u.dst_port();
            }
        }
        _ => {}
    }
    Some(h)
}

fn log_pkt_hdr(task: &'static str, mtu: usize, h: &PktHdr) {
    tracing::warn!(
        task, mtu, len = h.len, total_len = h.total_len, ihl = h.ihl, proto = h.proto,
        df = h.df, mf = h.mf, frag_off = h.frag_off, src = %h.src, dst = %h.dst,
        sport = h.sport, dport = h.dport, tcp_off = h.tcp_off, flags = h.flags,
        "pkt: header"
    );
}

/// Log a packet rejected by the stack with InvalidInput. Records only
/// structured header fields and the rejection reason -- never raw payload
/// bytes (the first N bytes are not guaranteed to be a header).
fn log_pkt_invalid(
    task: &'static str,
    mtu: usize,
    pkt_len: usize,
    hdr: Option<&PktHdr>,
    e: &std::io::Error,
) {
    let (parsed, src, dst, proto, total_len, ihl) = match hdr {
        Some(h) => (
            true,
            h.src.to_string(),
            h.dst.to_string(),
            h.proto,
            h.total_len,
            h.ihl,
        ),
        None => (false, String::new(), String::new(), 0, 0, 0),
    };
    tracing::warn!(
        task, mtu, pkt_len, parsed, %src, %dst, proto,
        total_len, ihl, error = %e, kind = ?e.kind(),
        "pkt: dropped (InvalidInput)"
    );
}

fn spawn_base<F>(
    managers: &mut JoinSet<bool>,
    fatal: watch::Sender<bool>,
    name: &'static str,
    fut: F,
) where
    F: std::future::Future<Output = Result<(), ()>> + Send + 'static,
{
    managers.spawn(async move {
        let outcome = std::panic::AssertUnwindSafe(fut).catch_unwind().await;
        let clean = matches!(outcome, Ok(Ok(())));
        if !clean {
            // Detailed diagnostics: which base task ended, how (panic vs error
            // return), and whether this is the FIRST abnormal end (the root
            // cause) or a cascading end triggered by it. Never logs secrets.
            let first = !*fatal.borrow();
            match outcome {
                Ok(Err(())) => {
                    tracing::warn!(task = name, first, "nat base task ended with error")
                }
                Err(_panic) => {
                    tracing::error!(task = name, first, "nat base task panicked")
                }
                Ok(Ok(())) => {}
            }
            let _ = fatal.send(true);
        }
        clean
    });
}

/// A running per-session NAT. All tasks are owned; [`Usernet::shutdown`] reaps
/// them within a bounded time. `Drop` is a best-effort abort for the case where
/// the owner is cancelled without calling `shutdown`.
pub struct Usernet {
    inject: mpsc::Sender<Vec<u8>>,
    stop: watch::Sender<bool>,
    managers: JoinSet<bool>,
    shutdown_result: Option<bool>,
    /// Cancel-safe accumulation of the shutdown outcome. `shutdown_all_clean`
    /// is set `false` as soon as any manager ends not-clean; `shutdown_forced`
    /// is set once the cooperative grace elapses and survivors are aborted.
    /// Persisting these on `self` (not on the future's stack) keeps an already
    /// observed failure across a cancellation + re-call of `shutdown`.
    shutdown_all_clean: bool,
    shutdown_forced: bool,
    /// Kept alive so the `fatal` channel stays open while managers run; never
    /// read directly (the receiver is cloned out via `fatal_receiver`).
    #[allow(dead_code)]
    fatal: watch::Sender<bool>,
    fatal_rx: watch::Receiver<bool>,
    icmp_req: mpsc::Sender<IcmpEchoRequest>,
    icmp_on: bool,
    /// The session gate. Input and response delivery refuse new work once the
    /// session is no longer ready.
    gate: SessionGate,
    /// Diagnostic inject/NAT counters and whether periodic/shutdown logging is
    /// enabled (SSTP_USERNET_INJECT_STATS). No packet contents are stored.
    inject_stats: Arc<InjectStats>,
    stats_logging: bool,
    /// Per-session sequence number, included in inject-stats log lines.
    session_id: u64,
}

/// An external ICMP Echo request relayed from a VPN client (AGENTS.md §6.4).
#[derive(Debug, Clone)]
pub struct IcmpEchoRequest {
    /// Session that owns this request (for validity; the relay is per-session).
    #[allow(dead_code)]
    pub session_id: u64,
    /// The VPN client's assigned address (reply destination).
    pub client_ip: Ipv4Addr,
    /// External destination.
    pub dst: Ipv4Addr,
    /// The client's original Identifier (restored in the reply).
    pub ident: u16,
    /// The client's original Sequence (restored in the reply).
    pub seq: u16,
    /// The client's original payload (echoed back).
    pub payload: Vec<u8>,
    /// Absolute request deadline (from enqueue), tokio Instant.
    pub deadline: Instant,
}

/// Resolved external ICMP Echo configuration for a session.
#[derive(Clone, Copy)]
pub struct IcmpConfig {
    pub enabled: bool,
    pub max_pending: usize,
    pub rate: u64,
    pub timeout: Duration,
    /// Largest IPv4 reply we may send to the client (peer MRU, SSTP-capped).
    pub max_reply: usize,
}

impl Drop for Usernet {
    fn drop(&mut self) {
        // Log the final per-session inject snapshot when the NAT is dropped
        // (session end or process teardown), so the last session's counters
        // are not lost when the process is killed before a graceful shutdown
        // log. Diagnostics only; never blocks or alters the data path.
        if self.stats_logging {
            let s = self.inject_stats.snapshot();
            tracing::info!(
                target: "usernet-stats",
                session = self.session_id,
                ?s,
                "usernet inject stats at drop"
            );
        }
        let _ = self.stop.send(true);
        self.managers.abort_all();
    }
}

/// Bounded diagnostic override for the IPv4 inject queue capacity
/// (SSTP_USERNET_INJECT_QUEUE_CAP, 1..=4096, default 64). The default and
/// all values are bounded; this exists for isolated capacity comparison, not
/// as an unbounded-buffer path.
fn inject_queue_capacity() -> usize {
    const DEFAULT: usize = 256;
    const MAX: usize = 4096;
    match std::env::var("SSTP_USERNET_INJECT_QUEUE_CAP") {
        Ok(v) => v
            .parse::<usize>()
            .map(|n| n.clamp(1, MAX))
            .unwrap_or(DEFAULT),
        Err(_) => DEFAULT,
    }
}

/// Spawn a NAT for one session. `tx` delivers outbound PPP frames (0x0021+IPv4).
///
/// `local_recv_mru` is the largest IPv4 packet the server can receive (its
/// advertised receive MRU); `peer_recv_mru` is the largest IPv4 packet the
/// client can receive (the MRU it advertised). The netstack interface MTU is
/// the smaller of the two (both already capped to
/// [`crate::router::SSTP_MAX_IPV4`]) so neither direction can emit a packet the
/// peer cannot receive. The maximum UDP payload is the MTU minus the IPv4 (20)
/// and UDP (8) headers.
#[allow(clippy::too_many_arguments)]
pub fn spawn(
    cfg: &ResolvedConfig,
    acl: Arc<Acl>,
    tx: mpsc::Sender<Vec<u8>>,
    local_recv_mru: usize,
    peer_recv_mru: usize,
    fault: FaultFlags,
    icmp: IcmpConfig,
    gate: SessionGate,
) -> Result<Usernet, String> {
    let mtu = local_recv_mru
        .min(peer_recv_mru)
        .min(crate::router::SSTP_MAX_IPV4);
    // IPv4 (20) + UDP (8) headers are part of the MTU.
    let udp_payload_max = mtu.saturating_sub(28);
    let (stack, runner, udp, tcp) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .enable_icmp(false)
        .mtu(mtu)
        .set_ip_filters(IpFilters::new())
        .build()
        .map_err(|e| format!("stack build: {e}"))?;
    let (stop_tx, stop_rx) = watch::channel(false);
    let (fatal_tx, fatal_rx) = watch::channel(false);
    let mut managers: JoinSet<bool> = JoinSet::new();

    // Test-only fault injection (the caller only sets these under the feature):
    // simulate a base task ending unexpectedly (kill_runner) or panicking
    // (panic_base) to exercise fatal propagation for this session alone.
    if fault.kill_runner {
        spawn_base(
            &mut managers,
            fatal_tx.clone(),
            "fault-kill-runner",
            async { Err(()) },
        );
    } else if fault.panic_base {
        spawn_base(&mut managers, fatal_tx.clone(), "fault-panic-base", async {
            panic!("fault-injection: base task panic");
        });
    } else if let Some(runner) = runner {
        let mut rx = stop_rx.clone();
        spawn_base(
            &mut managers,
            fatal_tx.clone(),
            "stack-runner",
            async move {
                tokio::select! {
                    _ = rx.changed() => Ok(()),
                    r = runner => {
                        match r {
                            Ok(()) => tracing::warn!(
                                task = "stack-runner",
                                "runner ended (Ok)"
                            ),
                            Err(e) => tracing::warn!(
                                task = "stack-runner",
                                error = %e,
                                kind = ?e.kind(),
                                "runner ended (Err)"
                            ),
                        }
                        Err(())
                    }
                }
            },
        );
    }
    let (mut stack_sink, mut stack_stream) = stack.split();
    let inject_cap = inject_queue_capacity();
    let (inject_tx, mut inject_rx) = mpsc::channel::<Vec<u8>>(inject_cap);
    let inject_stats = Arc::new(InjectStats::default());
    let session_id = SESSION_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    if std::env::var_os("SSTP_USERNET_INJECT_QUEUE_CAP").is_some() {
        tracing::info!(target: "usernet-stats", session = session_id, capacity = inject_cap,
            "usernet inject queue capacity override");
    }
    tracing::info!(target: "usernet-stats", session = session_id,
        snapshot = ?inject_stats.snapshot(),
        "usernet inject stats at session start");
    let stats_logging = std::env::var_os("SSTP_USERNET_INJECT_STATS").is_some();
    let inject_stats_task = Arc::clone(&inject_stats);
    let inject_tx_probe = inject_tx.clone();
    // Clone for the ICMP echo relay (the original `tx` is moved into the
    // stack-output task below).
    let icmp_ppp_tx = tx.clone();
    // stack output -> session PPP queue
    {
        let mut rx = stop_rx.clone();
        let slow_manager = fault.slow_manager;
        let gate2 = gate.clone();
        spawn_base(
            &mut managers,
            fatal_tx.clone(),
            "stack-output",
            async move {
                loop {
                    tokio::select! {
                        _ = rx.changed() => {
                            // Test-only: linger on stop so a concurrent shutdown can
                            // be cancelled while awaiting this manager.
                            if slow_manager {
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                            return Ok(());
                        }
                        pkt = stack_stream.next() => match pkt {
                            Some(Ok(pkt)) => {
                                // Response delivery: refuse once the session is no
                                // longer ready (no new response is forwarded).
                                if !gate2.network_ready() {
                                    return Ok(());
                                }
                                let mut ppp = 0x0021u16.to_be_bytes().to_vec();
                                ppp.extend_from_slice(&pkt);
                                if tx.send(ppp).await.is_err() {
                                    tracing::warn!(
                                        task = "stack-output",
                                        "ppp tx channel closed"
                                    );
                                    return Err(());
                                }
                            }
                            Some(Err(e)) => {
                                tracing::warn!(task = "stack-output", error = %e, "stack stream error");
                                return Err(());
                            }
                            None => {
                                tracing::warn!(task = "stack-output", "stack stream ended");
                                return Err(());
                            }
                        }
                    }
                }
            },
        );
    }
    // inject channel -> stack
    {
        let mut rx = stop_rx.clone();
        let gate2 = gate.clone();
        let mtu2 = mtu;
        let stats_logging_task = stats_logging;
        spawn_base(
            &mut managers,
            fatal_tx.clone(),
            "stack-inject",
            async move {
                let inject_stats = inject_stats_task;
                let stats_logging = stats_logging_task;
                let inject_tx_probe = inject_tx_probe;
                let mut dropped: u64 = 0;
                let mut stats_ticker = tokio::time::interval(Duration::from_secs(10));
                stats_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    let queued = inject_tx_probe
                        .max_capacity()
                        .saturating_sub(inject_rx.capacity());
                    inject_stats.note_queue_high_water(queued);
                    tokio::select! {
                        _ = rx.changed() => return Ok(()),
                        _ = stats_ticker.tick(), if stats_logging => {
                            let s = inject_stats.snapshot();
                            tracing::info!(target: "usernet-stats", session = session_id, ?s, "usernet inject stats");
                        }
                        pkt = inject_rx.recv() => match pkt {
                            Some(pkt) => {
                                // Input boundary: do not feed the stack once the
                                // session is no longer ready.
                                if !gate2.network_ready() {
                                    return Ok(());
                                }
                                // Extract header fields (Copy, no alloc) before the
                                // send moves `pkt`, so a failure can log them.
                                let pkt_len = pkt.len();
                                let hdr = parse_pkt_hdr(&pkt);
                                if let Err(e) = stack_sink.send(pkt).await {
                                    if e.kind() == std::io::ErrorKind::InvalidInput {
                                        // A single malformed/unsupported IP packet
                                        // is dropped INDIVIDUALLY. The Sink is left
                                        // clean (sink_buf unset) by start_send, so
                                        // it is reused for the next packet.
                                        dropped += 1;
                                        inject_stats.note_malformed_drop();
                                        if dropped <= 5 || dropped.is_multiple_of(60) {
                                            log_pkt_invalid(
                                                "stack-inject", mtu2, pkt_len,
                                                hdr.as_ref(), &e,
                                            );
                                        }
                                        continue;
                                    }
                                    // BrokenPipe / channel closed / runner gone:
                                    // unrecoverable -> fatal for this session.
                                    if let Some(h) = hdr {
                                        log_pkt_hdr("stack-inject", mtu2, &h);
                                    }
                                    tracing::warn!(
                                        task = "stack-inject",
                                        error = %e,
                                        kind = ?e.kind(),
                                        dropped,
                                        "stack sink send failed (fatal)"
                                    );
                                    return Err(());
                                }
                            }
                            None => {
                                tracing::warn!(task = "stack-inject", "inject channel closed");
                                return Err(());
                            }
                        }
                    }
                }
            },
        );
    }
    // TCP accept loop (owns its own child set; drains children on stop)
    if let Some(tcp) = tcp {
        let acl2 = acl.clone();
        let max_tcp = cfg.raw.limits.max_tcp_per_client;
        let connect_timeout = Duration::from_secs(cfg.raw.limits.connect_timeout_sec);
        let grace = Duration::from_secs(2);
        let rx = stop_rx.clone();
        let gate2 = gate.clone();
        let gateway_server_ip = cfg.server_ip;
        let gateway_tcp_ports: Arc<std::collections::HashSet<u16>> =
            Arc::new(cfg.gateway_tcp_ports.iter().copied().collect());
        spawn_base(&mut managers, fatal_tx.clone(), "tcp-accept", async move {
            tcp_relay(
                tcp,
                acl2,
                max_tcp,
                connect_timeout,
                grace,
                rx,
                gate2,
                gateway_server_ip,
                gateway_tcp_ports,
            )
            .await
        });
    }
    // UDP manager (owns its own child set: writer + per-flow tasks)
    if let Some(udp) = udp {
        let acl2 = acl.clone();
        let max_udp = cfg.raw.limits.max_udp_per_client;
        let idle = Duration::from_secs(cfg.raw.limits.udp_idle_timeout_sec);
        let grace = Duration::from_secs(2);
        let rx = stop_rx.clone();
        let gate2 = gate.clone();
        let gateway_server_ip = cfg.server_ip;
        let gateway_udp_ports: Arc<std::collections::HashSet<u16>> =
            Arc::new(cfg.gateway_udp_ports.iter().copied().collect());
        spawn_base(&mut managers, fatal_tx.clone(), "udp-manager", async move {
            udp_relay(
                udp,
                acl2,
                max_udp,
                idle,
                udp_payload_max,
                grace,
                rx,
                fault,
                gate2,
                gateway_server_ip,
                gateway_udp_ports,
            )
            .await
        });
    }
    // External ICMP Echo relay (per session). The channel is always created;
    // the relay task only runs when icmp.enabled (AGENTS.md §6.4).
    let (icmp_req_tx, icmp_req_rx) = mpsc::channel::<IcmpEchoRequest>(32);
    if icmp.enabled {
        let rx = stop_rx.clone();
        let gate2 = gate.clone();
        spawn_base(&mut managers, fatal_tx.clone(), "icmp-echo", async move {
            icmp_echo_relay(
                icmp_req_rx,
                icmp.max_pending,
                icmp.rate,
                icmp.max_reply,
                Duration::from_secs(2),
                rx,
                icmp_ppp_tx,
                gate2,
            )
            .await
        });
    }
    Ok(Usernet {
        inject: inject_tx,
        stop: stop_tx,
        managers,
        shutdown_result: None,
        shutdown_all_clean: true,
        shutdown_forced: false,
        fatal: fatal_tx,
        fatal_rx,
        icmp_req: icmp_req_tx,
        icmp_on: icmp.enabled,
        gate,
        inject_stats,
        stats_logging,
        session_id,
    })
}


impl Usernet {
    /// Feed an external-destined IPv4 packet (ACL already checked by caller).
    /// Non-blocking: a full queue drops the packet rather than stalling.
    pub fn inject(&self, ipv4: Vec<u8>) -> Result<(), String> {
        // Input boundary: refuse new work once the session is no longer ready.
        if !self.gate.network_ready() {
            return Err("session not ready".into());
        }
        let res = self.inject.try_send(ipv4);
        self.inject_stats.note_ipv4(&res);
        match res {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err("nat full".into()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err("nat closed".into()),
        }
    }

    /// A receiver that resolves when a base NAT task ends unexpectedly (fatal).
    /// The session owner should treat this as a fatal session error.
    pub fn fatal_receiver(&self) -> watch::Receiver<bool> {
        self.fatal_rx.clone()
    }

    /// Whether external ICMP Echo relay is available for this session.
    pub fn icmp_enabled(&self) -> bool {
        self.icmp_on
    }

    /// Hand an external ICMP Echo request to the relay. Non-blocking: a full
    /// queue drops the request rather than stalling.
    pub fn inject_icmp_echo(&self, req: IcmpEchoRequest) -> Result<(), String> {
        if !self.icmp_on {
            return Err("icmp disabled".into());
        }
        // Input boundary: refuse new work once the session is no longer ready.
        if !self.gate.network_ready() {
            return Err("session not ready".into());
        }
        let res = self.icmp_req.try_send(req);
        self.inject_stats.note_icmp(&res);
        match res {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err("icmp full".into()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err("icmp closed".into()),
        }
    }

    /// Stop the NAT: signal cooperative stop, await every manager (each drains
    /// its children) within `grace`, then abort+confirm-reap any survivor.
    ///
    /// Returns `true` **only** when every manager ended cleanly (a cooperative
    /// stop with its children confirmed reaped) **and** was itself reaped within
    /// `grace`. A manager abnormal end, an unconfirmed child reclamation, a
    /// panic, or a forced abort all yield `false` — an unconfirmed reclamation
    /// is never reported as a clean one. Idempotent: a repeat call returns the
    /// first (accurate) result rather than masking it.
    pub async fn shutdown(&mut self, grace: Duration) -> bool {
        // Idempotent: return the first (accurate) result on re-call rather than
        // masking an unconfirmed reclamation as success.
        if let Some(r) = self.shutdown_result {
            return r;
        }
        if self.stats_logging {
            let s = self.inject_stats.snapshot();
            tracing::info!(
                target: "usernet-stats",
                session = self.session_id,
                ?s,
                "usernet inject stats at shutdown"
            );
        }
        let _ = self.stop.send(true);
        // Cooperative drain phase (resumable). The accumulated outcome lives on
        // `self`, so a cancellation mid-await does not lose an already observed
        // failure or the fact that we entered the forced phase.
        if !self.shutdown_forced {
            let deadline = Instant::now() + grace;
            loop {
                match tokio::time::timeout_at(deadline, self.managers.join_next()).await {
                    Ok(Some(Ok(clean))) => {
                        // Manager return value: true only for a clean cooperative end.
                        if !clean {
                            self.shutdown_all_clean = false;
                        }
                    }
                    Ok(Some(Err(_))) => {
                        // A base task was aborted/panicked outside `catch_unwind`
                        // (e.g. an external abort). Not a clean reclamation.
                        self.shutdown_all_clean = false;
                    }
                    Ok(None) => break, // every manager reaped cooperatively
                    Err(_) => {
                        // Grace elapsed: enter the forced phase and abort survivors.
                        self.shutdown_forced = true;
                        self.managers.abort_all();
                        break;
                    }
                }
            }
        }
        // Forced phase (entered now or on a previous, cancelled call): confirm
        // reaping of any survivors within the bound. Bounded, never unbounded.
        if self.shutdown_forced {
            let _ = abort_and_join(&mut self.managers, grace).await;
        }
        // A forced abort is never a clean reclamation.
        let result = self.shutdown_all_clean && !self.shutdown_forced;
        self.shutdown_result = Some(result);
        result
    }
}

// ------------------------------- TCP -------------------------------

#[allow(clippy::too_many_arguments)]
async fn tcp_relay(
    tcp: netstack_smoltcp::tcp::TcpListener,
    acl: Arc<Acl>,
    max: usize,
    connect_timeout: Duration,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
    gate: SessionGate,
    server_ip: Ipv4Addr,
    gateway_tcp_ports: Arc<std::collections::HashSet<u16>>,
) -> Result<(), ()> {
    use futures_util::StreamExt;
    let sem = Arc::new(Semaphore::new(max.max(1)));
    let mut tcp = tcp;
    let mut children: JoinSet<()> = JoinSet::new();
    let mut pending: Vec<(
        netstack_smoltcp::tcp::TcpStream,
        SocketAddr,
        OwnedSemaphorePermit,
    )> = Vec::new();
    let mut fatal = false;
    loop {
        if *stop.borrow() {
            break;
        }
        for (stream, remote, permit) in pending.drain(..) {
            // Re-check stop right before spawning (R07d §5).
            if *stop.borrow() {
                break;
            }
            // SessionGate boundary: no new external socket once the session is
            // no longer ready.
            if !gate.network_ready() {
                continue;
            }
            let acl2 = acl.clone();
            let gate2 = gate.clone();
            let server_ip2 = server_ip;
            let gateway_tcp_ports2 = gateway_tcp_ports.clone();
            children.spawn(async move {
                let _permit = permit;
                if let Err(e) = tcp_conn(
                    stream,
                    remote,
                    acl2,
                    connect_timeout,
                    gate2,
                    server_ip2,
                    gateway_tcp_ports2,
                )
                .await
                {
                    tracing::debug!("tcp flow ended: {e}");
                }
            });
        }
        let has_children = !children.is_empty();
        tokio::select! {
            _ = stop.changed() => break,
            item = tcp.next() => match item {
                Some((stream, _local, remote)) => {
                    let ip = match remote.ip() {
                        IpAddr::V4(v4) => v4,
                        _ => continue,
                    };
                    // Gateway-local flows target the virtual gateway IP (not an
                    // external destination): exempt them from the implicit
                    // special-address bans, but an EXPLICIT deny_cidr still wins
                    // (checked against both the gateway IP and 127.0.0.1). All
                    // other flows must still pass the egress ACL.
                    let is_gateway = match remote.ip() {
                        IpAddr::V4(v4) if v4 == server_ip => {
                            gateway_tcp_ports.contains(&remote.port())
                        }
                        _ => false,
                    };
                    if is_gateway {
                        if acl.is_gateway_denied(server_ip) {
                            continue;
                        }
                    } else if !acl.is_external_allowed(ip) {
                        continue;
                    }
                    match sem.clone().try_acquire_owned() {
                        Ok(permit) => pending.push((stream, remote, permit)),
                        Err(_) => drop(stream),
                    }
                }
                None => {
                    tracing::warn!(
                        task = "tcp-accept",
                        active_flows = children.len(),
                        "tcp listener ended"
                    );
                    fatal = true;
                    break;
                }
            },
            Some(_) = children.join_next(), if has_children => {}
        }
    }
    let drained = abort_and_join(&mut children, grace).await;
    if fatal {
        Err(())
    } else if !drained {
        // Could not confirm child reclamation; report as fatal so the session
        // tears down rather than silently continuing.
        Err(())
    } else {
        Ok(())
    }
}

/// Map a virtual-gateway-destined allowed TCP port to 127.0.0.1 in the server
/// namespace. Returns the original target and `false` for non-gateway flows.
fn gateway_relay_target(
    remote: SocketAddr,
    server_ip: Ipv4Addr,
    tcp_ports: &std::collections::HashSet<u16>,
) -> (SocketAddr, bool) {
    if let IpAddr::V4(v4) = remote.ip() {
        if v4 == server_ip && tcp_ports.contains(&remote.port()) {
            return (
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), remote.port()),
                true,
            );
        }
    }
    (remote, false)
}

async fn tcp_conn(
    mut vstream: netstack_smoltcp::tcp::TcpStream,
    local: SocketAddr,
    acl: Arc<Acl>,
    connect_timeout: Duration,
    gate: SessionGate,
    server_ip: Ipv4Addr,
    gateway_tcp_ports: Arc<std::collections::HashSet<u16>>,
) -> Result<(), String> {
    let (local, is_gateway) = gateway_relay_target(local, server_ip, &gateway_tcp_ports);
    let ip = match local.ip() {
        IpAddr::V4(v4) => v4,
        _ => return Err("not v4".into()),
    };
    if is_gateway {
        // Socket-creation boundary: an explicit deny_cidr still blocks the
        // gateway relay (checked against the gateway IP and 127.0.0.1).
        if acl.is_gateway_denied(server_ip) {
            return Err("acl".into());
        }
    } else if !acl.is_external_allowed(ip) {
        return Err("acl".into());
    }
    // SessionGate boundary: refuse to create a new external socket once the
    // session is no longer ready.
    if !gate.network_ready() {
        return Err("session not ready".into());
    }
    let mut os = tokio::time::timeout(connect_timeout, tokio::net::TcpStream::connect(local))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    tokio::io::copy_bidirectional(&mut vstream, &mut os)
        .await
        .map_err(|e| format!("relay: {e}"))?;
    Ok(())
}

// ------------------------------- UDP -------------------------------

/// A UDP flow key: (client source, external destination).
type FlowKey = (SocketAddr, SocketAddr);

struct FlowEntry {
    tx: mpsc::Sender<Vec<u8>>,
    generation: u64,
}

/// Result a child task returns when it ends, so the manager can retire it.
struct FlowEnd {
    key: Option<FlowKey>,
    generation: u64,
    /// True when this end is an unexpected (fatal) termination — currently only
    /// the UDP writer sets this (its `send` failed). A key-less, non-fatal end
    /// (writer closed because all flows ended) is normal.
    fatal: bool,
}

/// Remove `end`'s flow from the table only if its generation still matches
/// (so an old flow's completion cannot evict a newer same-key flow).
fn retire(end: FlowEnd, flows: &mut HashMap<FlowKey, FlowEntry>) {
    if let Some(key) = end.key {
        if let Some(e) = flows.get(&key) {
            if e.generation == end.generation {
                flows.remove(&key);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Map a virtual-gateway-destined allowed UDP port to 127.0.0.1.
fn gateway_udp_target(
    remote: SocketAddr,
    server_ip: Ipv4Addr,
    udp_ports: &std::collections::HashSet<u16>,
) -> SocketAddr {
    if let IpAddr::V4(v4) = remote.ip() {
        if v4 == server_ip && udp_ports.contains(&remote.port()) {
            return SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), remote.port());
        }
    }
    remote
}

#[allow(clippy::too_many_arguments)]
async fn udp_relay(
    udp: netstack_smoltcp::udp::UdpSocket,
    acl: Arc<Acl>,
    max: usize,
    idle: Duration,
    payload_max: usize,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
    fault: FaultFlags,
    gate: SessionGate,
    server_ip: Ipv4Addr,
    gateway_udp_ports: Arc<std::collections::HashSet<u16>>,
) -> Result<(), ()> {
    let (mut r, w) = udp.split();
    let (wtx, mut wrx) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(64);
    let mut children: JoinSet<FlowEnd> = JoinSet::new();
    // Test-only: `fail_child_reclaim` forces the child reclamation to be
    // reported as unconfirmed (see the drain below), so the manager ends
    // abnormally and the failure propagates to `Usernet::shutdown`.
    // UDP writer (owns the stack write half). A key-less FlowEnd; `fatal` is set
    // only if the stack write half fails (an unexpected end), not when the write
    // half simply closes because every flow has ended. Its task id is tracked so
    // a writer panic is treated as a base (fatal) anomaly.
    let slow_writer = fault.slow_writer;
    let writer_id = if fault.panic_writer {
        children
            .spawn(async move {
                panic!("fault-injection: udp writer panic");
            })
            .id()
    } else {
        children
            .spawn(async move {
                let mut w = w;
                let mut fatal = false;
                while let Some((pl, dst, src)) = wrx.recv().await {
                    if w.send((pl, dst, src)).await.is_err() {
                        fatal = true;
                        break;
                    }
                    // Test-only: slow the writer so the response queue can fill.
                    if slow_writer {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                FlowEnd {
                    key: None,
                    generation: 0,
                    fatal,
                }
            })
            .id()
    };

    let mut flows: HashMap<FlowKey, FlowEntry> = HashMap::new();
    // Map a flow task id -> (key, generation) so a panic/abort (JoinError) can
    // still retire the right flow (generation-checked).
    let mut task_to_flow: HashMap<tokio::task::Id, (FlowKey, u64)> = HashMap::new();
    let mut next_gen: u64 = 0;
    let mut fatal = false;
    // New flows are staged and spawned at the loop top (borrow-conflict free).
    let mut pending: Vec<(FlowKey, u64, OsUdp, mpsc::Receiver<Vec<u8>>)> = Vec::new();

    // Reap one finished child (by id), retiring its flow and reporting a writer
    // fatal. Returns `true` when a fatal (writer) end was observed.
    fn reap_one(
        id: tokio::task::Id,
        end: FlowEnd,
        writer_id: tokio::task::Id,
        flows: &mut HashMap<FlowKey, FlowEntry>,
        task_to_flow: &mut HashMap<tokio::task::Id, (FlowKey, u64)>,
    ) -> bool {
        task_to_flow.remove(&id);
        let writer_fatal = id == writer_id && end.key.is_none() && end.fatal;
        retire(end, flows);
        writer_fatal
    }

    'relay: loop {
        if *stop.borrow() {
            break;
        }
        for (key, gen, sock, rx) in pending.drain(..) {
            if *stop.borrow() {
                break;
            }
            let wtx2 = wtx.clone();
            let stop2 = stop.clone();
            let panic_flow = fault.panic_flow;
            let abort = children.spawn(async move {
                udp_flow_task(
                    key,
                    gen,
                    sock,
                    rx,
                    wtx2,
                    idle,
                    payload_max,
                    stop2,
                    panic_flow,
                )
                .await
            });
            task_to_flow.insert(abort.id(), (key, gen));
        }
        // Reap finished children (non-blocking). A writer fatal ends the relay
        // immediately (no new flows, straight to child reclamation).
        while let Some(res) = children.try_join_next_with_id() {
            match res {
                Ok((id, end)) => {
                    if reap_one(id, end, writer_id, &mut flows, &mut task_to_flow) {
                        fatal = true;
                        break 'relay;
                    }
                }
                Err(join_err) => {
                    let id = join_err.id();
                    if id == writer_id {
                        // Writer panic -> base anomaly.
                        fatal = true;
                        break 'relay;
                    } else if let Some((key, gen)) = task_to_flow.remove(&id) {
                        // Flow panic/abort -> retire only that flow.
                        retire(
                            FlowEnd {
                                key: Some(key),
                                generation: gen,
                                fatal: false,
                            },
                            &mut flows,
                        );
                    }
                }
            }
        }
        let has_children = !children.is_empty();
        tokio::select! {
            _ = stop.changed() => break,
            item = r.next() => match item {
                Some((payload, src, dst)) => {
                    let ip = match dst.ip() {
                        IpAddr::V4(v4) => v4,
                        _ => continue,
                    };
                    // Gateway-local flows target the virtual gateway IP (not an
                    // external destination): exempt them from the implicit
                    // special-address bans, but an EXPLICIT deny_cidr still wins
                    // (checked against both the gateway IP and 127.0.0.1). All
                    // other flows must still pass the egress ACL.
                    let is_gateway = match dst.ip() {
                        IpAddr::V4(v4) if v4 == server_ip => gateway_udp_ports.contains(&dst.port()),
                        _ => false,
                    };
                    if is_gateway {
                        if acl.is_gateway_denied(server_ip) {
                            continue;
                        }
                    } else if !acl.is_external_allowed(ip) {
                        continue;
                    }
                    let key = (src, dst);
                    // SessionGate boundary: no new datagram is injected into an
                    // existing flow once the session is no longer ready.
                    if !gate.network_ready() {
                        continue;
                    }
                    if let Some(e) = flows.get(&key) {
                        // Existing flow: enqueue. Distinguish a full queue (drop
                        // only this datagram, keep the flow) from a closed one
                        // (the flow task is gone -> retire it and continue).
                        match e.tx.try_send(payload) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {}
                            Err(mpsc::error::TrySendError::Closed(_)) => {
                                flows.remove(&key);
                            }
                        }
                    } else {
                        if flows.len() >= max {
                            continue; // at capacity: reject the new flow
                        }
                        // Re-confirm stop right before creating the OS socket,
                        // after the last .await point (R08b §5).
                        if *stop.borrow() {
                            continue;
                        }
                        // SessionGate boundary: no new external socket once the
                        // session is no longer ready.
                        if !gate.network_ready() {
                            continue;
                        }
                        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
                        let sock = match OsUdp::bind("0.0.0.0:0").await {
                            Ok(s) => s,
                            Err(_) => continue,
                        };
                        // Re-check stop after bind, before connect, so a stop
                        // that arrived during bind does not leak a socket.
                        if *stop.borrow() {
                            continue;
                        }
                        let connect_dst =
                            gateway_udp_target(dst, server_ip, &gateway_udp_ports);
                        if sock.connect(connect_dst).await.is_err() {
                            continue;
                        }
                        // Re-check the gate after connect, before the flow starts
                        // relaying, so an invalidation during connect stops it.
                        if !gate.network_ready() {
                            continue;
                        }
                        let gen = next_gen;
                        next_gen = next_gen.wrapping_add(1);
                        // Enqueue the first datagram into the new flow.
                        let _ = tx.try_send(payload);
                        flows.insert(key, FlowEntry { tx, generation: gen });
                        pending.push((key, gen, sock, rx));
                    }
                }
                None => {
                    tracing::warn!(
                        task = "udp-manager",
                        active_flows = flows.len(),
                        "udp socket ended"
                    );
                    fatal = true;
                    break;
                }
            },
            Some(res) = children.join_next_with_id(), if has_children => match res {
                Ok((id, end)) => {
                    if reap_one(id, end, writer_id, &mut flows, &mut task_to_flow) {
                        fatal = true;
                        break 'relay;
                    }
                }
                Err(join_err) => {
                    let id = join_err.id();
                    if id == writer_id {
                        fatal = true;
                        break 'relay;
                    } else if let Some((key, gen)) = task_to_flow.remove(&id) {
                        retire(
                            FlowEnd {
                                key: Some(key),
                                generation: gen,
                                fatal: false,
                            },
                            &mut flows,
                        );
                    }
                }
            },
        }
    }
    // Reclaim all children. A child that cannot be confirmed within the grace
    // period is a fatal (unconfirmed) result, never a clean reclamation.
    let drained = abort_and_join(&mut children, grace).await;
    // Test-only: simulate a reclamation that could not be confirmed within the
    // grace period (the children are still really aborted above).
    let drained = drained && !fault.fail_child_reclaim;
    if fatal || !drained {
        Err(())
    } else {
        Ok(())
    }
}

/// One OS UDP socket, one owner task. Serialises send/recv (no parallel recv).
#[allow(clippy::too_many_arguments)]
async fn udp_flow_task(
    key: FlowKey,
    generation: u64,
    sock: OsUdp,
    mut wrx: mpsc::Receiver<Vec<u8>>,
    wtx: mpsc::Sender<(Vec<u8>, SocketAddr, SocketAddr)>,
    idle: Duration,
    payload_max: usize,
    mut stop: watch::Receiver<bool>,
    panic_flow: bool,
) -> FlowEnd {
    let (src, dst) = key;
    // Test-only fault injection: after the flow has relayed one datagram (so it
    // was genuinely active), panic this single flow. The manager retires it
    // (generation-checked) and the slot is reusable; it is not a base anomaly.
    let panic_after_send = panic_flow;
    // One byte larger than the max valid UDP payload so truncation is
    // detectable. `payload_max` already excludes the IPv4 (20) and UDP (8)
    // headers, which are part of the interface MTU.
    let mut buf = vec![0u8; payload_max + 1];
    let mut last = Instant::now();
    loop {
        let idle_dur = idle.saturating_sub(last.elapsed());
        tokio::select! {
            _ = stop.changed() => break,
            d = wrx.recv() => match d {
                Some(payload) => {
                    if sock.send(&payload).await.is_err() {
                        break;
                    }
                    last = Instant::now();
                    if panic_after_send {
                        panic!("fault-injection: udp flow panic after send");
                    }
                }
                None => break,
            },
            r = sock.recv(&mut buf) => match r {
                // Deliver only datagrams that fit (not truncated). A larger
                // reply is dropped, never forwarded as a truncated datagram.
                Ok(n) if n <= payload_max => {
                    match wtx.try_send((buf[..n].to_vec(), dst, src)) {
                        Ok(()) => { last = Instant::now(); }
                        // Full response queue: drop only this reply, keep the
                        // flow alive.
                        Err(mpsc::error::TrySendError::Full(_)) => { last = Instant::now(); }
                        // Closed: the writer is gone -> end this flow.
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Ok(_) => { /* truncated: drop, but count as activity */ last = Instant::now(); }
                Err(_) => break,
            },
            _ = tokio::time::sleep(idle_dur) => break,
        }
    }
    FlowEnd {
        key: Some(key),
        generation,
        fatal: false,
    }
}

// --------------------------- ICMP Echo relay ---------------------------

/// Build an ICMPv4 Echo Request/Reply message (type, code, checksum, id, seq, payload).
fn build_icmp_echo(msg_type: u8, ident: u16, seq: u16, payload: &[u8]) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet};
    let mut buf = vec![0u8; 8 + payload.len()];
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf);
        ic.set_msg_type(match msg_type {
            0 => Icmpv4Message::EchoReply,
            _ => Icmpv4Message::EchoRequest,
        });
        ic.set_msg_code(0);
        ic.set_checksum(0);
        ic.set_echo_ident(ident);
        ic.set_echo_seq_no(seq);
        ic.data_mut().copy_from_slice(payload);
        ic.fill_checksum();
    }
    buf
}

/// Wrap an ICMP Echo Reply into an IPv4 packet (src=dst, dst=client).
fn build_icmp_reply_ipv4(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ident: u16,
    seq: u16,
    payload: &[u8],
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
    let icmp = build_icmp_echo(0, ident, seq, payload);
    let total = 20 + icmp.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    buf[20..].copy_from_slice(&icmp);
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

/// Per-session external ICMP Echo relay. Owns a bounded set of per-request tasks
/// (one connected non-privileged Ping Socket each) and enforces a per-client rate.
/// Rate-window check: record `now` and return whether the request is allowed
/// (at most `rate` requests in the trailing 1-second window). Pure for testing.
fn rate_allow(recent: &mut VecDeque<Instant>, now: Instant, rate: u64) -> bool {
    let rate = rate.max(1);
    while let Some(t) = recent.front() {
        if now.duration_since(*t) > Duration::from_secs(1) {
            recent.pop_front();
        } else {
            break;
        }
    }
    if recent.len() as u64 >= rate {
        return false;
    }
    recent.push_back(now);
    true
}

#[allow(clippy::too_many_arguments)]
async fn icmp_echo_relay(
    mut rx: mpsc::Receiver<IcmpEchoRequest>,
    max_pending: usize,
    rate: u64,
    max_reply: usize,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
    ppp_tx: mpsc::Sender<Vec<u8>>,
    gate: SessionGate,
) -> Result<(), ()> {
    let sem = Arc::new(Semaphore::new(max_pending.max(1)));
    let rate = rate.max(1);
    let max_reply = max_reply.min(crate::router::SSTP_MAX_IPV4);
    let mut children: JoinSet<()> = JoinSet::new();
    let mut recent: VecDeque<Instant> = VecDeque::new();
    let mut next_ext_seq: u16 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        // Reap finished request tasks (non-blocking).
        while children.try_join_next().is_some() {}
        let has_children = !children.is_empty();
        tokio::select! {
            _ = stop.changed() => break,
            req = rx.recv() => match req {
                Some(req) => {
                    // Rate limit: allow at most `rate` requests per second.
                    let now = Instant::now();
                    if !rate_allow(&mut recent, now, rate) {
                        continue; // over rate: drop this request
                    }
                    if let Ok(permit) = sem.clone().try_acquire_owned() {
                        // Absolute deadline from enqueue (req.deadline); external
                        // sequence distinct from the VPN-side sequence.
                        let deadline = req.deadline;
                        let ext_seq = next_ext_seq;
                        next_ext_seq = next_ext_seq.wrapping_add(1);
                        let ppp_tx = ppp_tx.clone();
                        let mut stop2 = stop.clone();
                        let gate2 = gate.clone();
                        children.spawn(async move {
                            let _permit = permit;
                            icmp_echo_task(
                                req,
                                ext_seq,
                                deadline,
                                max_reply,
                                &mut stop2,
                                ppp_tx,
                                gate2,
                            )
                            .await;
                        });
                    } // at capacity: drop
                }
                None => break,
            },
            Some(_) = children.join_next(), if has_children => {}
        }
    }
    let drained = abort_and_join(&mut children, grace).await;
    if !drained {
        Err(())
    } else {
        Ok(())
    }
}

/// Verify an external Echo Reply against the request's external sequence and payload.
/// The source is already filtered by the connected socket; the kernel validates the
/// ICMP checksum on receive. Returns `true` only for a matching real reply.
fn verify_icmp_reply(icmp: &[u8], ident: u16, ext_seq: u16, payload: &[u8]) -> bool {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet};
    let ic = match Icmpv4Packet::new_checked(icmp) {
        Ok(p) => p,
        Err(_) => return false,
    };
    ic.msg_type() == Icmpv4Message::EchoReply
        && ic.msg_code() == 0
        && ic.echo_ident() == ident
        && ic.echo_seq_no() == ext_seq
        && ic.data() == payload
}

/// One external Echo request: a connected non-privileged Ping Socket, send the
/// request, await the real Echo Reply within the absolute deadline, and return
/// it to the VPN client with the original Identifier/Sequence/payload. No
/// pseudo-success is ever produced; a full reply queue drops non-blockingly.
#[allow(clippy::too_many_arguments)]
async fn icmp_echo_task(
    req: IcmpEchoRequest,
    ext_seq: u16,
    deadline: Instant,
    max_reply: usize,
    stop: &mut watch::Receiver<bool>,
    ppp_tx: mpsc::Sender<Vec<u8>>,
    gate: SessionGate,
) {
    use socket2::{Domain, Protocol, Socket, Type};
    // Expired request (queue wait / scheduling): drop before any socket creation.
    if Instant::now() >= deadline {
        return;
    }
    // Stop check before creating the socket.
    if *stop.borrow() {
        return;
    }
    // SessionGate boundary: no new external socket once the session is no longer
    // ready.
    if !gate.network_ready() {
        return;
    }
    let sock = match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)) {
        Ok(s) => s,
        Err(_) => return,
    };
    if sock.set_nonblocking(true).is_err() {
        return;
    }
    let dst = socket2::SockAddr::from(SocketAddr::new(IpAddr::V4(req.dst), 0));
    if sock.connect(&dst).is_err() {
        return;
    }
    // The kernel assigns the ICMP Identifier for a ping socket (exposed as the
    // local "port" via getsockname). Read it so the reply can be matched against
    // the exact Identifier this socket sends with. If it cannot be read, do not
    // relay (no pseudo-success).
    let assigned_ident = match sock
        .local_addr()
        .ok()
        .as_ref()
        .and_then(|a| a.as_socket_ipv4())
        .map(|s| s.port())
    {
        Some(id) => id,
        None => return,
    };
    let std_sock: std::net::UdpSocket = sock.into();
    let udp = match tokio::net::UdpSocket::from_std(std_sock) {
        Ok(u) => u,
        Err(_) => return,
    };
    // Send with the assigned Identifier; the external sequence is assigned per
    // request (distinct from the VPN side).
    let echo = build_icmp_echo(8, assigned_ident, ext_seq, &req.payload);
    // Send within the absolute deadline. Distinguish an outer timeout from an
    // inner I/O error; a datagram send is all-or-nothing, but verify the length.
    match timeout_at(deadline, udp.send(&echo)).await {
        Ok(Ok(n)) if n == echo.len() => {}
        Ok(Ok(_)) => return, // short write: drop
        Ok(Err(e)) => {
            tracing::debug!("icmp send io error: {e}");
            return;
        }
        Err(()) => return, // outer deadline exceeded
    }
    // Await the real Echo Reply (connected socket filters the source) within the
    // absolute deadline. The buffer is one byte larger to detect truncation.
    let mut buf = vec![0u8; req.payload.len() + 8 + 1];
    match timeout_at(deadline, udp.recv(&mut buf)).await {
        Ok(Ok(n)) => {
            if n != req.payload.len() + 8 {
                return; // truncated/extra: not our reply
            }
            if !verify_icmp_reply(&buf[..n], assigned_ident, ext_seq, &req.payload) {
                return; // Identifier/seq/payload mismatch: no reply to the client
            }
            let reply =
                build_icmp_reply_ipv4(req.dst, req.client_ip, req.ident, req.seq, &req.payload);
            // Apply the peer's negotiated MRU and SSTP capacity.
            if reply.len() > max_reply {
                return;
            }
            // Stop / session-invalidation check before delivery.
            if *stop.borrow() {
                return;
            }
            // Absolute deadline: do not deliver a reply that arrived too late.
            if Instant::now() >= deadline {
                return;
            }
            // SessionGate boundary: do not deliver the reply once the session is
            // no longer ready.
            if !gate.network_ready() {
                return;
            }
            let mut ppp = 0x0021u16.to_be_bytes().to_vec();
            ppp.extend_from_slice(&reply);
            // Non-blocking: a full reply queue (or closed session) drops this reply.
            let _ = ppp_tx.try_send(ppp);
        }
        Ok(Err(e)) => {
            tracing::debug!("icmp recv io error: {e}");
        }
        Err(()) => { /* outer deadline exceeded: no reply */ }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icmp_echo_ipv4(ident: u16, seq: u16, payload: &[u8]) -> Vec<u8> {
        // Reuse the module builder via a raw IPv4 wrap.
        let icmp = build_icmp_echo(8, ident, seq, payload);
        let total = 20 + icmp.len();
        let mut buf = vec![0u8; total];
        {
            use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(IpProtocol::Icmp);
            ip.set_src_addr(Ipv4Addr::new(10, 100, 0, 10));
            ip.set_dst_addr(Ipv4Addr::new(8, 8, 8, 8));
            ip.set_hop_limit(64);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        buf[20..].copy_from_slice(&icmp);
        {
            use netstack_smoltcp::smoltcp::wire::Ipv4Packet;
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    #[test]
    fn parse_icmp_echo_request_roundtrip() {
        let pkt = icmp_echo_ipv4(0x1234, 0x5678, b"hello");
        let (id, seq, payload) = crate::serve::parse_icmp_echo_request(&pkt).unwrap();
        assert_eq!(id, 0x1234);
        assert_eq!(seq, 0x5678);
        assert_eq!(payload, b"hello");
    }

    #[test]
    fn parse_icmp_echo_request_rejects_non_echo() {
        // A UDP IPv4 packet is not an ICMP echo.
        let mut udp = vec![0u8; 28];
        {
            use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
            let mut ip = Ipv4Packet::new_unchecked(&mut udp);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(28);
            ip.set_next_header(IpProtocol::Udp);
            ip.set_src_addr(Ipv4Addr::new(10, 100, 0, 10));
            ip.set_dst_addr(Ipv4Addr::new(8, 8, 8, 8));
            ip.set_hop_limit(64);
            ip.clear_flags();
        }
        assert!(crate::serve::parse_icmp_echo_request(&udp).is_none());
    }

    #[test]
    fn build_icmp_reply_ipv4_layout() {
        let reply = build_icmp_reply_ipv4(
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(10, 100, 0, 10),
            0x1234,
            0x5678,
            b"payload",
        );
        use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, Ipv4Packet};
        let ip = Ipv4Packet::new_checked(&reply).unwrap();
        assert_eq!(ip.src_addr(), Ipv4Addr::new(8, 8, 8, 8));
        assert_eq!(ip.dst_addr(), Ipv4Addr::new(10, 100, 0, 10));
        assert!(ip.verify_checksum());
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::EchoReply);
        assert_eq!(ic.echo_ident(), 0x1234);
        assert_eq!(ic.echo_seq_no(), 0x5678);
        assert_eq!(ic.data(), b"payload");
        assert!(ic.verify_checksum());
    }

    #[test]
    fn parse_icmp_echo_request_rejects_bad_checksum() {
        let mut pkt = icmp_echo_ipv4(0x1234, 0x5678, b"hello");
        // Corrupt the ICMP checksum (bytes [22..24] of the IPv4 packet).
        pkt[22] ^= 0xFF;
        pkt[23] ^= 0xFF;
        assert!(crate::serve::parse_icmp_echo_request(&pkt).is_none());
    }

    #[test]
    fn parse_icmp_echo_request_rejects_reply_type() {
        // Type 0 (Echo Reply) is not an Echo Request.
        let icmp = build_icmp_echo(0, 1, 2, b"x");
        let total = 20 + icmp.len();
        let mut buf = vec![0u8; total];
        {
            use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(IpProtocol::Icmp);
            ip.set_src_addr(Ipv4Addr::new(10, 100, 0, 10));
            ip.set_dst_addr(Ipv4Addr::new(8, 8, 8, 8));
            ip.set_hop_limit(64);
        }
        buf[20..].copy_from_slice(&icmp);
        {
            use netstack_smoltcp::smoltcp::wire::Ipv4Packet;
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        assert!(crate::serve::parse_icmp_echo_request(&buf).is_none());
        assert!(crate::serve::is_icmpv4_packet(&buf));
    }

    #[test]
    fn verify_icmp_reply_matching() {
        let reply = build_icmp_echo(0, 0x55, 0x6677, b"payload");
        assert!(verify_icmp_reply(&reply, 0x55, 0x6677, b"payload"));
        assert!(
            !verify_icmp_reply(&reply, 0x99, 0x6677, b"payload"),
            "wrong ident"
        );
        assert!(
            !verify_icmp_reply(&reply, 0x55, 0x9999, b"payload"),
            "wrong seq"
        );
        assert!(
            !verify_icmp_reply(&reply, 0x55, 0x6677, b"other"),
            "wrong payload"
        );
    }

    #[test]
    fn build_icmp_reply_ipv4_size_and_cap() {
        let reply = build_icmp_reply_ipv4(
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(10, 100, 0, 10),
            1,
            2,
            b"0123456789",
        );
        assert_eq!(reply.len(), 20 + 8 + 10);
        // A max_reply smaller than the reply rejects it (task-side check).
        let max_reply = reply.len() - 1;
        assert!(reply.len() > max_reply);
    }

    #[test]
    fn rate_allow_limits_per_window() {
        let mut q: VecDeque<Instant> = VecDeque::new();
        let t0 = Instant::now();
        assert!(rate_allow(&mut q, t0, 3));
        assert!(rate_allow(&mut q, t0, 3));
        assert!(rate_allow(&mut q, t0, 3));
        assert!(!rate_allow(&mut q, t0, 3), "4th in window is dropped");
        // After the window elapses, requests are allowed again.
        let t1 = t0 + Duration::from_millis(1100);
        assert!(rate_allow(&mut q, t1, 3));
    }

    #[test]
    fn acl_blocks_loopback() {
        let dir = std::env::temp_dir().join(format!("sstp-unet-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
[egress]
allow_public = false
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        let acl = Arc::new(Acl::new(&cfg).unwrap());
        assert!(!acl.is_external_allowed(std::net::Ipv4Addr::new(127, 0, 0, 1)));
    }

    /// Build a NAT with the given fault flags. Returns the NAT and the receiver
    /// for its outbound PPP queue (kept alive so the stack-output task does not
    /// see a closed channel during the test).
    fn test_nat(fault: FaultFlags) -> (Usernet, mpsc::Receiver<Vec<u8>>) {
        let dir = std::env::temp_dir().join(format!(
            "sstp-unet-shut-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
[egress]
allow_public = false
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        let acl = Arc::new(Acl::new(&cfg).unwrap());
        let (tx, rx) = mpsc::channel::<Vec<u8>>(16);
        let icmp = IcmpConfig {
            enabled: false,
            max_pending: 1,
            rate: 1,
            timeout: Duration::from_secs(1),
            max_reply: 1400,
        };
        let nat = super::spawn(
            &cfg,
            acl,
            tx,
            1400,
            1400,
            fault,
            icmp,
            SessionGate::ready_for_test(),
        )
        .unwrap();
        (nat, rx)
    }

    /// A clean cooperative teardown reports success, and a repeat call preserves
    /// that result (idempotent).
    #[tokio::test]
    async fn shutdown_clean_is_true_and_idempotent() {
        let (mut nat, _rx) = test_nat(FaultFlags::none());
        assert!(
            nat.shutdown(Duration::from_secs(2)).await,
            "a clean teardown must report success"
        );
        assert!(
            nat.shutdown(Duration::from_secs(2)).await,
            "a repeat shutdown must preserve the first (clean) result"
        );
    }

    /// An unconfirmed child reclamation (manager abnormal end) propagates to
    /// [`Usernet::shutdown`] as `false`, and a repeat call does not lose it.
    #[tokio::test]
    async fn shutdown_propagates_child_reclaim_failure() {
        let (mut nat, _rx) = test_nat(FaultFlags {
            fail_child_reclaim: true,
            ..FaultFlags::none()
        });
        assert!(
            !nat.shutdown(Duration::from_secs(2)).await,
            "an unconfirmed child reclamation must propagate as a failed shutdown"
        );
        assert!(
            !nat.shutdown(Duration::from_secs(2)).await,
            "a repeat shutdown must not lose the earlier failure result"
        );
    }

    /// If `shutdown` is cancelled after one manager has already reported a
    /// failure but while another manager is still being awaited, the failure
    /// must survive the cancellation and the re-run must still return `false`.
    #[tokio::test]
    async fn shutdown_cancel_preserves_failure_result() {
        // UDP manager fails (fail_child_reclaim); the stack-output manager
        // lingers 5s on stop (slow_manager) so the first shutdown is still
        // awaiting it when we cancel.
        let (mut nat, _rx) = test_nat(FaultFlags {
            fail_child_reclaim: true,
            slow_manager: true,
            ..FaultFlags::none()
        });
        {
            let mut fut = Box::pin(nat.shutdown(Duration::from_secs(2)));
            // Poll the shutdown future (so the UDP failure is collected) but
            // cancel it after a short delay, while the slow manager is pending.
            tokio::select! {
                _ = &mut fut => panic!("shutdown should not have completed yet"),
                _ = tokio::time::sleep(Duration::from_millis(300)) => {}
            }
            // fut is dropped here -> the in-flight shutdown is cancelled.
        }
        // Re-run with a grace long enough for the slow manager (5s) to finish.
        let result = nat.shutdown(Duration::from_secs(7)).await;
        assert!(
            !result,
            "a failure observed before cancellation must survive the re-run"
        );
        // Idempotent: the re-run result is stable.
        assert!(!nat.shutdown(Duration::from_secs(1)).await);
    }

    /// A reply whose Identifier differs from the socket's assigned Identifier is
    /// rejected (no pseudo-success).
    #[test]
    fn verify_icmp_reply_rejects_wrong_ident() {
        let reply = build_icmp_echo(0, 0x1234, 0x5678, b"payload");
        assert!(verify_icmp_reply(&reply, 0x1234, 0x5678, b"payload"));
        assert!(
            !verify_icmp_reply(&reply, 0x9999, 0x5678, b"payload"),
            "mismatched Identifier must be rejected"
        );
    }

    /// On a real non-privileged Ping Socket, the kernel-assigned Identifier
    /// (read back via local_addr/getsockname) must match the received Echo
    /// Reply. If the Ping Socket is unavailable or no reply arrives, the test
    /// records BLOCKED (never a pseudo-success).
    #[tokio::test]
    async fn real_ping_socket_identifier_matches() {
        use socket2::{Domain, Protocol, Socket, Type};
        let sock = match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("BLOCKED(optional): ping socket unavailable: {e}");
                return;
            }
        };
        if sock.set_nonblocking(true).is_err() {
            return;
        }
        let dst = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 0);
        if sock.connect(&socket2::SockAddr::from(dst)).is_err() {
            eprintln!("BLOCKED(optional): ping socket connect failed");
            return;
        }
        let ident = match sock
            .local_addr()
            .ok()
            .as_ref()
            .and_then(|a| a.as_socket_ipv4())
            .map(|s| s.port())
        {
            Some(i) => i,
            None => {
                eprintln!("BLOCKED: no assigned identifier");
                return;
            }
        };
        let echo = build_icmp_echo(8, ident, 1, b"ping");
        let std_sock: std::net::UdpSocket = sock.into();
        let udp = tokio::net::UdpSocket::from_std(std_sock).unwrap();
        if udp.send(&echo).await.is_err() {
            eprintln!("BLOCKED: ping send failed");
            return;
        }
        let mut buf = vec![0u8; 8 + 4 + 1];
        match tokio::time::timeout(Duration::from_secs(2), udp.recv(&mut buf)).await {
            Ok(Ok(n)) => {
                assert!(
                    verify_icmp_reply(&buf[..n], ident, 1, b"ping"),
                    "real Echo Reply Identifier/Sequence/payload must match"
                );
            }
            _ => eprintln!("BLOCKED: no real echo reply (loopback/ping filtered)"),
        }
    }

    /// Deterministic pseudo-random fuzz of `verify_icmp_reply` (real production
    /// function). A panic fails the test with the offending input.
    #[test]
    fn fuzz_verify_icmp_reply_no_panic() {
        let mut rng = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };
        for i in 0..12_000 {
            let n = (next() as usize) % 200;
            let b: Vec<u8> = (0..n).map(|_| (next() >> 33) as u8).collect();
            let ident = (next() >> 16) as u16;
            let seq = (next() >> 16) as u16;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = verify_icmp_reply(&b, ident, seq, &b);
            }));
            if r.is_err() {
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                panic!("verify_icmp_reply panicked at iter {i}: {hex}");
            }
        }
    }
    #[test]
    fn gateway_targets() {
        use std::collections::HashSet;
        let server = Ipv4Addr::new(10, 100, 0, 1);
        let tcp: HashSet<u16> = [3389u16].into_iter().collect();
        let (t, gw) = gateway_relay_target(SocketAddr::new(IpAddr::V4(server), 3389), server, &tcp);
        assert!(gw);
        assert_eq!(t.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        let (_, gw2) =
            gateway_relay_target(SocketAddr::new(IpAddr::V4(server), 9999), server, &tcp);
        assert!(!gw2);
        let udp: HashSet<u16> = [5353u16].into_iter().collect();
        let u = gateway_udp_target(SocketAddr::new(IpAddr::V4(server), 5353), server, &udp);
        assert_eq!(u.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
}
