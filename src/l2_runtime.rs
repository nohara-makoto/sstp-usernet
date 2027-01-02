//! Runtime-owned L2 adapter (unit 24, review 8146796808).
//!
//! Owns the single [`L2Owner`] produced by `owner_for_run` and exposes one
//! bounded in-memory port handle per configured VNI/port. A device talks to
//! the adapter only through its handle: the VNI, port and fixed role come from
//! the explicit `[l2_lifecycle]` config, and the caller never names an
//! arbitrary VNI/port/role per frame. There is no second bridge/FDB: every
//! frame is handed to the existing `receive_ethernet`/`receive_vxlans` and
//! the resulting queue is drained with `send_ethernet`/`send_vxlans`.
//!
//! Only process memory is used: no socket, listener, NIC, TUN/TAP, VTEP,
//! external I/O, or router/NAT. Unconnected ports stay non-delivered (the
//! bridge contract). Registration is an explicit admin call
//! ([`L2Runtime::register_port`]); nothing is auto-registered and no MAC or
//! external access is inferred from the config.
//!
//! Backpressure is bounded and never blocks the driver: a full device egress
//! channel moves the frame into a finite pending buffer
//! ([`PENDING_CAP`] frames total across all egress ports); if that is also
//! full the new frame is dropped and counted (`stats().egress_dropped`).
//! A slow device therefore applies backpressure to its own path and never
//! stalls the shared owner or another VNI.
//!
//! Bounds (unit 27, corrected from the unit 25 statement): the normal frame
//! size contract is per role and is enforced at both queue entries before
//! anything is buffered.
//! - Ethernet port: a plain Ethernet frame (header included), max
//!   `FRAME_CAP` (16 KiB).
//! - VXLAN port: the RFC 7348 outer frame (`VXLAN_LEN`-byte VXLAN header +
//!   inner Ethernet), max `FRAME_CAP + VXLAN_LEN` (16392); the decapsulated
//!   inner frame is then at most `FRAME_CAP`.
//! The handle `try_send` rejects an oversized frame before it enters the
//! bounded ingress channel as a distinct `PortSendError::Oversized` (never
//! reported as `Full`/`Closed`), and the driver re-checks the ingress role
//! cap before the model queue and the egress role cap before the device
//! egress channel/shared pending. Out-of-contract frames are dropped and
//! counted, never queued.
//!
//! Queue length limits are frame counts, not bytes: one ingress channel of
//! `INGRESS_CAP`=64 per port, one egress channel of `EGRESS_CAP`=64 per
//! port, and a shared pending buffer of `PENDING_CAP`=256 frames across all
//! egress ports. Worst-case runtime-held frames are therefore
//! `sum_ports(INGRESS_CAP + EGRESS_CAP) + PENDING_CAP`, and the byte bound
//! is `sum_ports(128 * cap(role(port))) + 256 * max_cap`, where
//! `max_cap = FRAME_CAP + VXLAN_LEN`. This counts only runtime-owned
//! channels/pending; it excludes frames temporarily held inside the l2
//! bridge/inboxes, transient allocations, and any Vec capacity/allocator
//! overhead, and is not a measured RSS value.
//!
//! FDB/segment time is advanced by the driver from a monotonic clock using
//! the real elapsed integer seconds (sub-second carry kept, no double add)
//! before forwarding, so expiry follows elapsed time rather than a fixed tick
//! delta. Production uses the tokio monotonic clock; tests inject a small
//! clock seam and never wait 60s.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::{poll_fn, Future};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::l2_lifecycle::{L2LifecycleError, L2LifecycleRelease, L2Owner};
use crate::vxlan_link::{PortRole, VniLinkSpec};

/// Total frames held in pending egress buffers when a device egress channel
/// is full (finite, shared by all egress ports).
const PENDING_CAP: usize = 256;
/// Capacity of one device ingress channel (bounded backpressure).
const INGRESS_CAP: usize = 64;
/// Capacity of one device egress channel (bounded backpressure).
const EGRESS_CAP: usize = 64;
/// How often the driver flushes pending egress buffers when the device
/// egress channel was full but has since drained, so a slow device cannot
/// stall a frame indefinitely (50 ms bound).
const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Normal frame size contract for one port role, applied at both queue
/// entries. Ethernet carries a plain Ethernet frame (header included) and is
/// bounded by the l2 model's `FRAME_CAP`; the VXLAN role carries the RFC 7348
/// outer frame (`VXLAN_LEN`-byte VXLAN header + inner Ethernet), so its bound
/// is the inner bound plus the existing encapsulation header size. The
/// decapsulated inner frame is then at most `FRAME_CAP`.
fn frame_cap(role: PortRole) -> usize {
    match role {
        PortRole::Ethernet => crate::l2::FRAME_CAP,
        PortRole::Vxlans => crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN,
    }
}

/// Result of enqueueing one frame on a device port handle.
///
/// `Full` and `Closed` keep the frame unchanged and mean exactly the bounded
/// ingress channel being full or the driver being closed; an oversized frame
/// is a distinct `Oversized` error and is never enqueued or reported as
/// either.
#[derive(Debug)]
pub enum PortSendError {
    /// The frame is longer than the normal frame bound for the port's role.
    /// `len` is the actual length and `cap` the role's bound; nothing was
    /// queued.
    Oversized { len: usize, cap: usize },
    /// The bounded ingress channel is full; the frame is returned unchanged.
    Full(Vec<u8>),
    /// The driver/channel is closed; the frame is returned unchanged.
    Closed(Vec<u8>),
}

impl PortSendError {
    fn from_try_send(err: mpsc::error::TrySendError<Vec<u8>>) -> Self {
        match err {
            mpsc::error::TrySendError::Full(frame) => PortSendError::Full(frame),
            mpsc::error::TrySendError::Closed(frame) => PortSendError::Closed(frame),
        }
    }
}

/// Adapter errors. The bridge error is preserved for configuration/invariant
/// failures; a closed driver means the runtime was shut down or dropped.
#[derive(Debug)]
pub enum L2RuntimeError {
    /// The driver task is gone (closed/dropped runtime).
    Closed,
    /// The owner rejected a register/detach (bad port/role/invariant).
    Bridge(L2LifecycleError),
}

impl fmt::Display for L2RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            L2RuntimeError::Closed => f.write_str("l2 runtime: driver is closed"),
            L2RuntimeError::Bridge(e) => write!(f, "l2 runtime: {e}"),
        }
    }
}

impl std::error::Error for L2RuntimeError {}

/// Observable counters of the runtime adapter (no payload/prefix data).
#[derive(Debug, Default)]
pub struct RuntimeStats {
    frames_in: AtomicU64,
    frames_out: AtomicU64,
    /// Runtime adapter drops: bounded egress channel/pending overflow and a
    /// closed/reclaimed channel. This is distinct from Core queue/policy
    /// drops and from bridge configuration/invariant errors.
    egress_dropped: AtomicU64,
    /// Bridge-side drops: missing role, oversized frame, or a bridge error.
    bridge_dropped: AtomicU64,
    /// Copies the Core refused because a finite port queue was full.
    core_dropped_copies: AtomicU64,
    /// Frames the Core accepted no copy of (policy/no-egress/all queue-full).
    core_dropped_frames: AtomicU64,
    detaches: AtomicU64,
    fdb_expired: AtomicU64,
}

impl RuntimeStats {
    pub fn frames_in(&self) -> u64 {
        self.frames_in.load(Ordering::Relaxed)
    }
    pub fn frames_out(&self) -> u64 {
        self.frames_out.load(Ordering::Relaxed)
    }
    pub fn egress_dropped(&self) -> u64 {
        self.egress_dropped.load(Ordering::Relaxed)
    }
    /// Bridge-side drops (role/oversize/bridge error), separate from runtime
    /// channel/pending drops and Core drops.
    pub fn bridge_dropped(&self) -> u64 {
        self.bridge_dropped.load(Ordering::Relaxed)
    }
    /// Core-side queue-full copy refusals.
    pub fn core_dropped_copies(&self) -> u64 {
        self.core_dropped_copies.load(Ordering::Relaxed)
    }
    /// Frames the Core accepted no copy of.
    pub fn core_dropped_frames(&self) -> u64 {
        self.core_dropped_frames.load(Ordering::Relaxed)
    }
    pub fn detaches(&self) -> u64 {
        self.detaches.load(Ordering::Relaxed)
    }
    /// FDB entries the driver has expired through the real-elapsed clock.
    pub fn fdb_expired(&self) -> u64 {
        self.fdb_expired.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
enum Cmd {
    Register {
        vni: u32,
        port: u32,
        mac: [u8; 6],
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    AddTerminal {
        vni: u32,
        port: u32,
        mac: [u8; 6],
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    Detach {
        vni: u32,
        port: u32,
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    Attach {
        vni: u32,
        port: u32,
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    Shutdown {
        ack: oneshot::Sender<Option<L2LifecycleRelease>>,
    },
}

enum DriverEvent {
    Frame((u32, u32), Vec<u8>),
    Cmd(Cmd),
    CmdClosed,
    /// The periodic flush timer fired: drain whatever is buffered for
    /// device egress channels that were full when the frame arrived.
    Tick,
}

/// Result of a normal exclusive port release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct L2PortRelease {
    /// Egress frames already queued on the handle and reclaimed/discarded by
    /// [`L2PortHandle::release`] before the detach. The driver drains the
    /// port's queued ingress frames before detaching, so frames sent through
    /// the handle before release are processed first; after a successful
    /// release the port is detached and no further delivery occurs.
    pub egress_frames_reclaimed: usize,
}

/// Best-effort release guard for an exclusive port handle.
///
/// Dropping the handle without an awaited release best-effort asks the driver
/// to detach the port so the port does not outlive the lease. The send is
/// non-blocking: if the command queue is Full/Closed the detach is not sent,
/// no error is surfaced, and the port may remain registered until the driver
/// exits/owner drops; an explicit `L2PortHandle::release` (or runtime
/// `close`) is the awaited path that guarantees reclaim. Dropping never
/// fails or returns an error.
#[derive(Debug)]
struct ReleaseGuard {
    cmd: mpsc::Sender<Cmd>,
    vni: u32,
    port: u32,
    released: std::sync::atomic::AtomicBool,
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        if !self.released.load(std::sync::atomic::Ordering::Relaxed) {
            let (ack, _rx) = oneshot::channel();
            let _ = self.cmd.try_send(Cmd::Detach {
                vni: self.vni,
                port: self.port,
                ack,
            });
        }
    }
}

/// Device-side handle of an ordinary Ethernet port.
#[derive(Debug)]
pub struct EthPortHandle {
    vni: u32,
    port: u32,
    ingress_tx: mpsc::Sender<Vec<u8>>,
    egress_rx: mpsc::Receiver<Vec<u8>>,
    cmd: mpsc::Sender<Cmd>,
    guard: ReleaseGuard,
}

impl EthPortHandle {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Ethernet
    }
    /// Enqueue one plain Ethernet frame for this port. The role's normal size
    /// contract is enforced before enqueueing: an oversized frame is returned
    /// as [`PortSendError::Oversized`] and not queued; `Full`/`Closed` return
    /// the frame unchanged.
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), PortSendError> {
        let cap = frame_cap(PortRole::Ethernet);
        if frame.len() > cap {
            return Err(PortSendError::Oversized {
                len: frame.len(),
                cap,
            });
        }
        self.ingress_tx
            .try_send(frame)
            .map_err(PortSendError::from_try_send)
    }
    /// Take one egress frame, if already available (non-blocking).
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.try_recv().ok()
    }
    /// Take one egress frame, awaiting when none is available.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.recv().await
    }
    /// Normal release of the exclusive port lease.
    ///
    /// Reclaims and discards frames already queued on this handle (drain
    /// with `recv`/`try_recv` first if they are needed), then asks the
    /// driver to detach the port and awaits that detach, including the
    /// driver's channel/pending reclamation. The handle is consumed: after
    /// a successful release the port is detached, the runtime no longer
    /// answers for it, and this handle cannot be reused. The driver drains
    /// the port's queued ingress frames before detaching, so frames sent
    /// through this handle before release are processed first; frames queued
    /// on the handle's egress receiver are reclaimed and counted in
    /// [`L2PortRelease`].
    pub async fn release(mut self) -> Result<L2PortRelease, L2RuntimeError> {
        let mut egress_frames_reclaimed = 0usize;
        while self.egress_rx.try_recv().is_ok() {
            egress_frames_reclaimed += 1;
        }
        self.guard
            .released
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Detach {
                vni: self.vni,
                port: self.port,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        match rx.await {
            Ok(Ok(())) => Ok(L2PortRelease {
                egress_frames_reclaimed,
            }),
            Ok(Err(e)) => Err(L2RuntimeError::Bridge(e)),
            Err(_) => Err(L2RuntimeError::Closed),
        }
    }
}

/// Device-side handle of a fixed managed VXLAN underlay port.
#[derive(Debug)]
pub struct VxlansPortHandle {
    vni: u32,
    port: u32,
    ingress_tx: mpsc::Sender<Vec<u8>>,
    egress_rx: mpsc::Receiver<Vec<u8>>,
    cmd: mpsc::Sender<Cmd>,
    guard: ReleaseGuard,
}

impl VxlansPortHandle {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Vxlans
    }
    /// Enqueue one RFC 7348 outer frame for this port. The role's normal size
    /// contract (inner `FRAME_CAP` plus the existing `VXLAN_LEN`-byte header)
    /// is enforced before enqueueing: an oversized frame is returned as
    /// [`PortSendError::Oversized`] and not queued; `Full`/`Closed` return
    /// the frame unchanged.
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), PortSendError> {
        let cap = frame_cap(PortRole::Vxlans);
        if frame.len() > cap {
            return Err(PortSendError::Oversized {
                len: frame.len(),
                cap,
            });
        }
        self.ingress_tx
            .try_send(frame)
            .map_err(PortSendError::from_try_send)
    }
    /// Take one egress frame, if already available (non-blocking).
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.try_recv().ok()
    }
    /// Take one egress frame, awaiting when none is available.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.recv().await
    }
    /// Normal release of the exclusive port lease; see
    /// [`EthL2PortHandle::release`] for the queue-reclamation and detach
    /// contract. The handle is consumed and the port is detached.
    pub async fn release(mut self) -> Result<L2PortRelease, L2RuntimeError> {
        let mut egress_frames_reclaimed = 0usize;
        while self.egress_rx.try_recv().is_ok() {
            egress_frames_reclaimed += 1;
        }
        self.guard
            .released
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Detach {
                vni: self.vni,
                port: self.port,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        match rx.await {
            Ok(Ok(())) => Ok(L2PortRelease {
                egress_frames_reclaimed,
            }),
            Ok(Err(e)) => Err(L2RuntimeError::Bridge(e)),
            Err(_) => Err(L2RuntimeError::Closed),
        }
    }
}

/// Ingress half of an exclusive VXLAN port lease, for a concurrent UDP
/// driver. Owns the enqueue path and the release guard; the paired
/// [`VxlansEgress`] owns the receiver. Drain or drop the egress half before
/// calling [`VxlansIngress::release`] so queued frames are reclaimed and
/// counted rather than discarded silently.
pub struct VxlansIngress {
    vni: u32,
    port: u32,
    ingress_tx: mpsc::Sender<Vec<u8>>,
    cmd: mpsc::Sender<Cmd>,
    guard: ReleaseGuard,
}

impl VxlansIngress {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Vxlans
    }
    /// Enqueue one RFC 7348 outer frame, enforcing the VXLAN port's normal
    /// size contract (see [`VxlansPortHandle::try_send`]).
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), PortSendError> {
        let cap = frame_cap(PortRole::Vxlans);
        if frame.len() > cap {
            return Err(PortSendError::Oversized {
                len: frame.len(),
                cap,
            });
        }
        self.ingress_tx
            .try_send(frame)
            .map_err(PortSendError::from_try_send)
    }
    /// Normal release: consumes the ingress half, detaches the port through
    /// the driver, and reclaims the ingress queue. The egress half must be
    /// dropped (preferably drained) first; otherwise the driver still has a
    /// receiver and the reported reclaimed count is zero. Returns
    /// [`L2RuntimeError::Closed`] if the runtime already detached the port.
    pub async fn release(self) -> Result<L2PortRelease, L2RuntimeError> {
        self.guard
            .released
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Detach {
                vni: self.vni,
                port: self.port,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        match rx.await {
            Ok(Ok(())) => Ok(L2PortRelease {
                egress_frames_reclaimed: 0,
            }),
            Ok(Err(e)) => Err(L2RuntimeError::Bridge(e)),
            Err(_) => Err(L2RuntimeError::Closed),
        }
    }
}

/// Egress half of an exclusive VXLAN port lease, for a concurrent UDP
/// driver. Owns the receiver; dropping it (after draining, if queued frames
/// should be counted) lets the runtime reclaim the channel on detach.
pub struct VxlansEgress {
    vni: u32,
    port: u32,
    egress_rx: mpsc::Receiver<Vec<u8>>,
}

impl VxlansEgress {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Vxlans
    }
    /// Take one egress frame if already available.
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.try_recv().ok()
    }
    /// Take one egress frame, awaiting when none is available.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.recv().await
    }
    /// Drain and return the number of queued frames (discarded). Use before
    /// dropping the half when the caller needs an accurate reclamation count.
    pub fn drain(&mut self) -> usize {
        let mut n = 0;
        while self.egress_rx.try_recv().is_ok() {
            n += 1;
        }
        n
    }
}

impl VxlansPortHandle {
    /// Split the exclusive lease into concurrent ingress/egress halves for a
    /// UDP driver. The halves are disjoint: the ingress half owns enqueue and
    /// the release guard, the egress half owns the receiver.
    pub fn split(self) -> (VxlansIngress, VxlansEgress) {
        let Self {
            vni,
            port,
            ingress_tx,
            egress_rx,
            cmd,
            guard,
        } = self;
        (
            VxlansIngress {
                vni,
                port,
                ingress_tx,
                cmd,
                guard,
            },
            VxlansEgress {
                vni,
                port,
                egress_rx,
            },
        )
    }
}

/// Exclusive in-process handle for one configured L2 port.
///
/// A handle is a lease: it is the only accessor for that port until it is
/// released, and the runtime registry no longer answers for the port while
/// the handle is held. Use [`L2PortHandle::release`] for the normal
/// lifecycle (detach + queue reclamation); dropping the handle without a
/// release sends a best-effort detach (see [`ReleaseGuard`]).
#[derive(Debug)]
pub enum L2PortHandle {
    Eth(EthPortHandle),
    Vxlans(VxlansPortHandle),
}

impl L2PortHandle {
    /// The fixed role of the port behind this handle.
    pub fn role(&self) -> PortRole {
        match self {
            L2PortHandle::Eth(_) => PortRole::Ethernet,
            L2PortHandle::Vxlans(_) => PortRole::Vxlans,
        }
    }

    /// The VNI of the port behind this handle.
    pub fn vni(&self) -> u32 {
        match self {
            L2PortHandle::Eth(h) => h.vni(),
            L2PortHandle::Vxlans(h) => h.vni(),
        }
    }

    /// The port number of the port behind this handle.
    pub fn port(&self) -> u32 {
        match self {
            L2PortHandle::Eth(h) => h.port(),
            L2PortHandle::Vxlans(h) => h.port(),
        }
    }

    /// Enqueue one frame, enforcing the port role's size contract (see the
    /// variant's `try_send`).
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), PortSendError> {
        match self {
            L2PortHandle::Eth(h) => h.try_send(frame),
            L2PortHandle::Vxlans(h) => h.try_send(frame),
        }
    }

    /// Take one egress frame if already available.
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        match self {
            L2PortHandle::Eth(h) => h.try_recv(),
            L2PortHandle::Vxlans(h) => h.try_recv(),
        }
    }

    /// Take one egress frame, awaiting when none is available.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        match self {
            L2PortHandle::Eth(h) => h.recv().await,
            L2PortHandle::Vxlans(h) => h.recv().await,
        }
    }

    /// Normal release: consumes the handle, detaches the port through the
    /// driver, and reclaims the port's channels/pending. After this returns
    /// the port is detached and no stale delivery can reach it.
    pub async fn release(self) -> Result<L2PortRelease, L2RuntimeError> {
        match self {
            L2PortHandle::Eth(h) => h.release().await,
            L2PortHandle::Vxlans(h) => h.release().await,
        }
    }

    /// Split a VXLAN handle into concurrent ingress/egress halves for a UDP
    /// driver. Returns `None` for an Ethernet handle. The halves must be
    /// released/dropped in the documented order (egress drained/dropped, then
    /// ingress release) to reclaim and count the port's queues.
    pub fn split_vxlans(self) -> Option<(VxlansIngress, VxlansEgress)> {
        match self {
            L2PortHandle::Vxlans(h) => Some(h.split()),
            L2PortHandle::Eth(_) => None,
        }
    }
}

/// Result of the normal (awaited) runtime close.
#[derive(Debug)]
pub struct L2RuntimeClose {
    /// `true` when the driver task finished normally and reported the release
    /// through the existing bridge teardown paths.
    pub joined: bool,
    /// The release reported by the driver; `None` only when the task did not
    /// report (abort/panic), which is never the normal path.
    pub release: Option<L2LifecycleRelease>,
}

/// Runtime-owned adapter for one explicit L2 lifecycle.
///
/// There is exactly one owner per runtime; the driver task owns it and all
/// port channels, and every registration/detach/close goes through that task
/// so the owner is never shared by reference across tasks.
pub struct L2Runtime {
    handles: BTreeMap<(u32, u32), L2PortHandle>,
    cmd: mpsc::Sender<Cmd>,
    driver: Option<JoinHandle<Option<L2LifecycleRelease>>>,
    stats: Arc<RuntimeStats>,
}

/// Monotonic clock source for FDB expiry. Production uses the tokio
/// monotonic clock; tests inject a controllable clock so expiry is
/// deterministic without a real 60s wait.
type MonotonicClock = Arc<dyn Fn() -> tokio::time::Instant + Send + Sync>;

fn system_clock() -> MonotonicClock {
    Arc::new(tokio::time::Instant::now)
}

impl L2Runtime {
    /// Build the adapter from an enabled owner, spawning the single driver
    /// task. A disabled owner is rejected (`serve` builds no runtime at all
    /// when the spec is `None`); an invalid spec never reaches here because
    /// the owner constructor fails closed.
    pub fn new(owner: L2Owner) -> Result<Self, L2RuntimeError> {
        Self::with_clock(owner, system_clock())
    }

    /// Build the adapter with an explicit monotonic clock (test seam). The
    /// driver advances FDB time from this clock before forwarding; production
    /// callers use [`L2Runtime::new`] and the tokio clock.
    fn with_clock(owner: L2Owner, clock: MonotonicClock) -> Result<Self, L2RuntimeError> {
        if !owner.is_enabled() {
            return Err(L2RuntimeError::Closed);
        }
        let lifecycle = owner.lifecycle().ok_or(L2RuntimeError::Closed)?;
        let specs: Vec<VniLinkSpec> = lifecycle.link_specs();
        let mut roles: BTreeMap<(u32, u32), PortRole> = BTreeMap::new();
        for link in &specs {
            for port in &link.link_ports {
                let role = lifecycle
                    .role(link.vni, *port)
                    .ok_or(L2RuntimeError::Closed)?;
                roles.insert((link.vni, *port), role);
            }
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>(16);
        let mut ingress: BTreeMap<(u32, u32), mpsc::Receiver<Vec<u8>>> = BTreeMap::new();
        let mut egress: BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>> = BTreeMap::new();
        let mut handles: BTreeMap<(u32, u32), L2PortHandle> = BTreeMap::new();
        for (key, role) in &roles {
            let (ingress_tx, ingress_rx) = mpsc::channel::<Vec<u8>>(INGRESS_CAP);
            let (egress_tx, egress_rx) = mpsc::channel::<Vec<u8>>(EGRESS_CAP);
            ingress.insert(*key, ingress_rx);
            egress.insert(*key, egress_tx);
            let handle = if *role == PortRole::Ethernet {
                L2PortHandle::Eth(EthPortHandle {
                    vni: key.0,
                    port: key.1,
                    ingress_tx,
                    egress_rx,
                    cmd: cmd_tx.clone(),
                    guard: ReleaseGuard {
                        cmd: cmd_tx.clone(),
                        vni: key.0,
                        port: key.1,
                        released: std::sync::atomic::AtomicBool::new(false),
                    },
                })
            } else {
                L2PortHandle::Vxlans(VxlansPortHandle {
                    vni: key.0,
                    port: key.1,
                    ingress_tx,
                    egress_rx,
                    cmd: cmd_tx.clone(),
                    guard: ReleaseGuard {
                        cmd: cmd_tx.clone(),
                        vni: key.0,
                        port: key.1,
                        released: std::sync::atomic::AtomicBool::new(false),
                    },
                })
            };
            handles.insert(*key, handle);
        }
        let stats = Arc::new(RuntimeStats::default());
        let driver = tokio::spawn(driver_loop(
            owner,
            ingress,
            egress,
            BTreeMap::new(),
            cmd_rx,
            Arc::clone(&stats),
            clock,
        ));

        Ok(Self {
            handles,
            cmd: cmd_tx,
            driver: Some(driver),
            stats,
        })
    }

    /// The fixed role of a configured port, if it exists.
    pub fn role(&self, vni: u32, port: u32) -> Option<PortRole> {
        self.handles.get(&(vni, port)).map(L2PortHandle::role)
    }

    /// Take exclusive ownership of one configured port's handle out of the
    /// runtime registry.
    ///
    /// The port is removed from the registry, so a second `take_port` for
    /// the same key returns `None` and the runtime's `role`/handle lookups
    /// stop answering for it; there is no second receiver for the port.
    /// The returned handle is the only accessor until it is released with
    /// [`L2PortHandle::release`] (detach + queue reclamation) or dropped
    /// without a release, which sends a best-effort detach. Ports still in
    /// the registry remain available to other callers.
    pub fn take_port(&mut self, vni: u32, port: u32) -> Option<L2PortHandle> {
        self.handles.remove(&(vni, port))
    }

    /// Immutable access to an Ethernet handle.
    pub fn eth(&self, vni: u32, port: u32) -> Option<&EthPortHandle> {
        match self.handles.get(&(vni, port)) {
            Some(L2PortHandle::Eth(h)) => Some(h),
            _ => None,
        }
    }
    /// Mutable access to an Ethernet handle (for `recv`/`try_recv`).
    pub fn eth_mut(&mut self, vni: u32, port: u32) -> Option<&mut EthPortHandle> {
        match self.handles.get_mut(&(vni, port)) {
            Some(L2PortHandle::Eth(h)) => Some(h),
            _ => None,
        }
    }
    /// Immutable access to a VXLAN handle.
    pub fn vxlans(&self, vni: u32, port: u32) -> Option<&VxlansPortHandle> {
        match self.handles.get(&(vni, port)) {
            Some(L2PortHandle::Vxlans(h)) => Some(h),
            _ => None,
        }
    }
    /// Mutable access to a VXLAN handle (for `recv`/`try_recv`).
    pub fn vxlans_mut(&mut self, vni: u32, port: u32) -> Option<&mut VxlansPortHandle> {
        match self.handles.get_mut(&(vni, port)) {
            Some(L2PortHandle::Vxlans(h)) => Some(h),
            _ => None,
        }
    }

    /// Non-blocking receive on any configured port (used to check separation
    /// and draining without guessing the handle type).
    pub fn try_recv(&mut self, vni: u32, port: u32) -> Option<Vec<u8>> {
        match self.handles.get_mut(&(vni, port)) {
            Some(L2PortHandle::Eth(h)) => h.try_recv(),
            Some(L2PortHandle::Vxlans(h)) => h.try_recv(),
            None => None,
        }
    }

    /// Register the first terminal MAC behind a configured port (the existing
    /// one-MAC registration contract). Additional allowed MACs use
    /// [`L2Runtime::add_terminal`]; nothing is auto-registered and no MAC is
    /// inferred from the config.
    pub async fn register_port(
        &self,
        vni: u32,
        port: u32,
        mac: [u8; 6],
    ) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Register {
                vni,
                port,
                mac,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        rx.await
            .map_err(|_| L2RuntimeError::Closed)?
            .map_err(L2RuntimeError::Bridge)
    }

    /// Attach a port without a static terminal entry (learning-only port).
    pub async fn attach_port(&self, vni: u32, port: u32) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Attach { vni, port, ack })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        rx.await
            .map_err(|_| L2RuntimeError::Closed)?
            .map_err(L2RuntimeError::Bridge)
    }

    /// Add another allowed terminal MAC behind an already registered port,
    /// using the existing `L2Lifecycle::add_terminal`/bridge contract. The
    /// port, role, owner, VNI and bounds are unchanged; an unregistered port
    /// or duplicate/invalid MAC is rejected by the owner, never auto-allowed.
    pub async fn add_terminal(
        &self,
        vni: u32,
        port: u32,
        mac: [u8; 6],
    ) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::AddTerminal {
                vni,
                port,
                mac,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        rx.await
            .map_err(|_| L2RuntimeError::Closed)?
            .map_err(L2RuntimeError::Bridge)
    }

    /// Normal leave of one port: the bridge releases its terminals/FDB/FIFO
    /// and the runtime reclaims that port's channels/pending, so the handle
    /// is closed and no stale frame can be delivered afterwards.
    pub async fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Detach { vni, port, ack })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        match rx.await {
            Ok(inner) => inner.map_err(L2RuntimeError::Bridge)?,
            Err(_) => return Err(L2RuntimeError::Closed),
        }
        // The driver already reclaimed the port's channels/pending for
        // this key; also drop the runtime handle so the port no longer
        // answers role/handle lookups and no stale frame is delivered.
        self.handles.remove(&(vni, port));
        self.stats.detaches.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn stats(&self) -> Arc<RuntimeStats> {
        Arc::clone(&self.stats)
    }

    /// Best-effort abort of the driver task without reporting a release; only
    /// the normal path (`close`) is allowed to report completion. Used by
    /// `ServerHandle`'s drop and by callers that cancel the runtime.
    pub fn abort(&mut self) {
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }

    /// Normal shutdown: ask the driver to release the owner through the
    /// existing paths, then await the task. This is the only path that
    /// reports a completed release; `Drop` is best effort.
    pub async fn close(&mut self) -> L2RuntimeClose {
        let (ack, rx) = oneshot::channel();
        if self.cmd.send(Cmd::Shutdown { ack }).await.is_err() {
            // The cmd channel is already closed: the driver task is gone.
            // Await its join so `joined` reports the actual join result
            // (a still-held handle is not proof of a join).
            let driver = self.driver.take();
            let (joined, release) = match driver {
                Some(driver) => match driver.await {
                    Ok(driver_release) => (true, driver_release),
                    Err(_) => (false, None),
                },
                None => (false, None),
            };
            return L2RuntimeClose { joined, release };
        }
        let reported = rx.await.ok().flatten();
        match self.driver.take() {
            Some(driver) => match driver.await {
                Ok(driver_release) => L2RuntimeClose {
                    joined: true,
                    release: driver_release.or(reported),
                },
                Err(_) => L2RuntimeClose {
                    joined: false,
                    release: reported,
                },
            },
            None => L2RuntimeClose {
                joined: false,
                release: reported,
            },
        }
    }
}

impl Drop for L2Runtime {
    fn drop(&mut self) {
        // Best effort only: an explicit [`L2Runtime::close`] is the normal,
        // awaited path. Aborting the driver drops the owner and its queues
        // without reporting a release.
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

fn push_egress(
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
    key: (u32, u32),
    bytes: Vec<u8>,
    stats: &RuntimeStats,
) {
    // FIFO priority per port (unit 25): frames already pending for this
    // port must be delivered first. A new frame must not overtake them
    // through the device egress channel.
    if pending.get(&key).is_some_and(|queue| !queue.is_empty()) {
        enqueue_pending(pending, pending_total, key, bytes, stats);
        return;
    }
    match egress.get_mut(&key) {
        Some(tx) => match tx.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(bytes)) => {
                enqueue_pending(pending, pending_total, key, bytes, stats);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            }
        },
        None => {
            // Port reclaimed by detach/close: no stale delivery.
            stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Append one frame to the per-port pending queue, bounded by the shared
/// total `PENDING_CAP`. At the bound the frame is dropped and counted.
fn enqueue_pending(
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
    key: (u32, u32),
    bytes: Vec<u8>,
    stats: &RuntimeStats,
) {
    if *pending_total >= PENDING_CAP {
        // Total pending bound reached: drop (counted).
        stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
    } else {
        pending.entry(key).or_default().push_back(bytes);
        *pending_total += 1;
    }
}

fn flush_pending(
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
) {
    let keys: Vec<(u32, u32)> = pending.keys().copied().collect();
    for key in keys {
        let empty = {
            let Some(queue) = pending.get_mut(&key) else {
                continue;
            };
            while let Some(bytes) = queue.pop_front() {
                let sent = match egress.get_mut(&key) {
                    Some(tx) => tx.try_send(bytes),
                    None => {
                        // Port reclaimed: the frame is dropped with the queue.
                        *pending_total = pending_total.saturating_sub(1);
                        break;
                    }
                };
                match sent {
                    Ok(()) => {
                        *pending_total = pending_total.saturating_sub(1);
                    }
                    Err(mpsc::error::TrySendError::Full(bytes)) => {
                        queue.push_front(bytes);
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        // Port/channel closed: the frame is dropped.
                        *pending_total = pending_total.saturating_sub(1);
                        break;
                    }
                }
            }
            queue.is_empty()
        };
        if empty {
            pending.remove(&key);
        }
    }
}

fn forward(
    lifecycle: &mut crate::l2_lifecycle::L2Lifecycle,
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
    key: (u32, u32),
    frame: Vec<u8>,
    stats: &RuntimeStats,
) {
    // Frame size contract (unit 27): the per-role bound is enforced before
    // the frame is queued in the model. The handle already rejects an
    // oversized frame before enqueueing; this keeps the driver's model-queue
    // boundary fail-closed. An oversized frame is dropped (counted) and
    // never reaches the model queues.
    let (vni, port) = key;
    let role = match lifecycle.role(vni, port) {
        Some(role) => role,
        None => {
            stats.bridge_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    if frame.len() > frame_cap(role) {
        stats.bridge_dropped.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let link_in = match role {
        PortRole::Ethernet => lifecycle.receive_ethernet(vni, port, &frame),
        PortRole::Vxlans => lifecycle.receive_vxlans(vni, port, &frame),
    };
    let link_in = match link_in {
        Ok(link_in) => link_in,
        Err(_) => {
            stats.bridge_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    stats.frames_in.fetch_add(1, Ordering::Relaxed);
    // Core-side counts are reported separately from runtime adapter drops.
    stats
        .core_dropped_copies
        .fetch_add(link_in.core_dropped_copies as u64, Ordering::Relaxed);
    if link_in.core_not_forwarded {
        stats.core_dropped_frames.fetch_add(1, Ordering::Relaxed);
    }

    let egress_ports = link_in.egress_ports;
    for egress_port in egress_ports {
        let out_role = match lifecycle.role(vni, egress_port) {
            Some(role) => role,
            None => continue,
        };
        let sent = match out_role {
            PortRole::Ethernet => lifecycle.send_ethernet(vni, egress_port),
            PortRole::Vxlans => lifecycle.send_vxlans(vni, egress_port),
        };
        match sent {
            Ok(Some(bytes)) => {
                // Egress/pending contract (unit 27): the device egress
                // channel and the shared pending only receive frames within
                // their destination role's bound. The bridge output follows
                // from the ingress contract, but this fail-closed check
                // keeps an out-of-contract frame out of the queues instead
                // of delivering it to the device.
                let out_cap = frame_cap(out_role);
                if bytes.len() > out_cap {
                    stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                stats.frames_out.fetch_add(1, Ordering::Relaxed);
                push_egress(
                    egress,
                    pending,
                    pending_total,
                    (vni, egress_port),
                    bytes,
                    stats,
                );
            }
            Ok(None) => {}
            Err(_) => {
                stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Advance the shared FDB clock by the integer seconds elapsed since the
/// last call, keeping the sub-second remainder. The clock is monotonic and
/// read once per iteration; a delayed/stopped driver catches up on the next
/// event, and a zero-second delta is a no-op. Expired-entry counts are
/// reported through the stats for tests/observability. The whole lifecycle
/// advances exactly once per call: the clock is shared across links, so a
/// per-VNI loop would add the interval once per link and expire entries
/// early (review 8284799896 B1). A bridge error fails that sweep closed
/// (no fallback delivery path) and leaves the next tick to retry.
fn advance_fdb_time(
    owner: &mut L2Owner,
    clock: &MonotonicClock,
    last: &mut tokio::time::Instant,
    carry_ns: &mut u64,
    stats: &RuntimeStats,
) {
    let now = clock();
    let elapsed = now.saturating_duration_since(*last);
    *last = now;
    let total_ns = u128::from(*carry_ns) + elapsed.as_nanos();
    let whole = u64::try_from(total_ns / 1_000_000_000).unwrap_or(u64::MAX);
    *carry_ns = u64::try_from(total_ns % 1_000_000_000).unwrap_or(0);
    if whole == 0 {
        return;
    }
    let mut expired = 0usize;
    if let Some(lifecycle) = owner.lifecycle_mut() {
        // Exactly one shared-clock advance/expire for all links.
        if let Ok(n) = lifecycle.advance(whole) {
            expired = n;
        }
    }
    if expired > 0 {
        stats
            .fdb_expired
            .fetch_add(expired as u64, Ordering::Relaxed);
    }
}

async fn driver_loop(
    mut owner: L2Owner,
    mut ingress: BTreeMap<(u32, u32), mpsc::Receiver<Vec<u8>>>,
    mut egress: BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    mut cmd: mpsc::Receiver<Cmd>,
    stats: Arc<RuntimeStats>,
    clock: MonotonicClock,
) -> Option<L2LifecycleRelease> {
    // Total number of frames currently held in the pending egress buffers
    // (finite bound shared by all egress ports).
    let mut pending_total: usize = 0;
    // Real-elapsed FDB clock: integer seconds plus a sub-second carry, so a
    // delayed/stopped driver still catches up and time is never added twice.
    let mut last_clock = clock();
    let mut carry_ns: u64 = 0;
    // Round-robin cursor over the ingress keys (unit 25): frames are
    // served in cyclic key order, starting after the key of the last
    // served frame.
    let mut ingress_turn: usize = 0;
    let mut tick = Box::pin(tokio::time::sleep(FLUSH_INTERVAL));
    loop {
        let event = poll_fn(|cx: &mut Context<'_>| -> Poll<DriverEvent> {
            if tick.as_mut().poll(cx).is_ready() {
                tick.as_mut()
                    .reset(tokio::time::Instant::now() + FLUSH_INTERVAL);
                return Poll::Ready(DriverEvent::Tick);
            }
            if let Poll::Ready(received) = cmd.poll_recv(cx) {
                return match received {
                    Some(cmd) => Poll::Ready(DriverEvent::Cmd(cmd)),
                    None => Poll::Ready(DriverEvent::CmdClosed),
                };
            }
            // Round-robin over the ingress keys (unit 25): scan starting
            // after the key of the last served frame so a continuously
            // ready low-key port does not starve higher-key ports. The
            // scan still returns the first ready frame in cyclic order.
            let keys: Vec<(u32, u32)> = ingress.keys().copied().collect();
            let count = keys.len();
            if count > 0 {
                let start = ingress_turn % count;
                for offset in 0..count {
                    let index = (start + offset) % count;
                    let key = keys[index];
                    if let Some(rx) = ingress.get_mut(&key) {
                        match rx.poll_recv(cx) {
                            Poll::Ready(Some(frame)) => {
                                ingress_turn = (index + 1) % count;
                                return Poll::Ready(DriverEvent::Frame(key, frame));
                            }
                            Poll::Ready(None) => {}
                            Poll::Pending => {}
                        }
                    }
                }
            }
            Poll::Pending
        })
        .await;

        // Advance FDB time from real elapsed before any event/forward so a
        // delayed tick or an idle gap is not lost and a frame is never
        // forwarded with stale FDB state.
        advance_fdb_time(&mut owner, &clock, &mut last_clock, &mut carry_ns, &stats);

        match event {
            DriverEvent::Frame(key, frame) => {
                if let Some(lifecycle) = owner.lifecycle_mut() {
                    forward(
                        lifecycle,
                        &mut egress,
                        &mut pending,
                        &mut pending_total,
                        key,
                        frame,
                        &stats,
                    );
                    flush_pending(&mut egress, &mut pending, &mut pending_total);
                }
            }
            DriverEvent::Cmd(Cmd::Register {
                vni,
                port,
                mac,
                ack,
            }) => {
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.register_port(vni, port, mac),
                    None => Err(L2LifecycleError::Empty),
                };
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::Attach { vni, port, ack }) => {
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.attach_port(vni, port),
                    None => Err(L2LifecycleError::Empty),
                };
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::AddTerminal {
                vni,
                port,
                mac,
                ack,
            }) => {
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.add_terminal(vni, port, mac),
                    None => Err(L2LifecycleError::Empty),
                };
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::Detach { vni, port, ack }) => {
                // Drain frames already queued on this port's ingress channel
                // before detaching. A release sends the detach on the command
                // channel, which the driver can poll before the data frames
                // sent before it, so without this drain a reply sent just
                // before release could be dropped by the detach.
                while let Some(rx) = ingress.get_mut(&(vni, port)) {
                    let frame = match rx.try_recv() {
                        Ok(frame) => frame,
                        Err(_) => break,
                    };
                    if let Some(lifecycle) = owner.lifecycle_mut() {
                        forward(
                            lifecycle,
                            &mut egress,
                            &mut pending,
                            &mut pending_total,
                            (vni, port),
                            frame,
                            &stats,
                        );
                        flush_pending(&mut egress, &mut pending, &mut pending_total);
                    }
                }
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.detach_port(vni, port),
                    None => Err(L2LifecycleError::Empty),
                };
                // Reclaim the port's channels and pending frames only
                // when the detach succeeded, so the reclaim matches the
                // result; a failed detach keeps the port.
                if result.is_ok() {
                    ingress.remove(&(vni, port));
                    egress.remove(&(vni, port));
                    if let Some(queue) = pending.remove(&(vni, port)) {
                        // Frames still held in the dropped queue leave the
                        // total bound.
                        pending_total = pending_total.saturating_sub(queue.len());
                    }
                }
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::Shutdown { ack }) => {
                let release = owner.close();
                let _ = ack.send(release);
                break release;
            }
            DriverEvent::CmdClosed => {
                // The runtime handle was dropped without close(): best effort
                // release through the existing paths, then exit.
                break owner.close();
            }
            DriverEvent::Tick => {
                // The egress channel may have drained since the frame was
                // queued; flush the pending buffers now instead of waiting
                // for another frame to wake the driver.
                flush_pending(&mut egress, &mut pending, &mut pending_total);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use crate::l2::Mac;
    use crate::vxlan::{build_packet, parse_packet, ETHERTYPE_IPV4};

    const MAC_A: Mac = [0x02, 0, 0, 0, 0, 0x01];
    const MAC_B: Mac = [0x02, 0, 0, 0, 0, 0x02];
    const MAC_C: Mac = [0x02, 0, 0, 0, 0, 0x03];
    const MAC_D: Mac = [0x02, 0, 0, 0, 0, 0x04];
    const MAC_E: Mac = [0x02, 0, 0, 0, 0, 0x05];
    const MAC_F1: Mac = [0x02, 0, 0, 0, 0, 0x06];
    const MAC_F2: Mac = [0x02, 0, 0, 0, 0, 0x07];
    const BROADCAST: Mac = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

    /// Fixed 46-byte payload; header + payload = 60 bytes (Ethernet II min).
    const PAYLOAD: [u8; 46] = [0x5A; 46];
    const PAYLOAD_2: [u8; 46] = [0xA5; 46];

    fn eth_frame(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&src);
        frame.extend_from_slice(&ethertype.to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn inner_bytes(parsed: &crate::vxlan::ParsedPacket) -> Vec<u8> {
        let mut out = Vec::with_capacity(14 + parsed.payload.len());
        out.extend_from_slice(&parsed.dst_mac);
        out.extend_from_slice(&parsed.src_mac);
        out.extend_from_slice(&parsed.ethertype.to_be_bytes());
        out.extend_from_slice(&parsed.payload);
        out
    }

    /// Two explicit VNIs from a real config file: VNI100 ports 1/2 Ethernet,
    /// VNI200 port 3 Ethernet and port 4 VXLAN. In-memory only.
    ///
    /// The driver selects ready ingress frames in cyclic key order
    /// (round-robin), so the test keeps at most one frame pending on a port
    /// before moving to the next send (a frame queued on port 1 that the
    /// driver has not picked up yet would otherwise be handed to port 2's
    /// ingress key first and change the order the assertions see).
    fn config_toml() -> String {
        r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true

[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"

[[l2_lifecycle.links]]
vni = 200
segment = 200
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 4
role = "vxlans"
"#
        .to_string()
    }

    /// Build the runtime from the actual config loader (not a direct L2Lifecycle
    /// construction) from a temporary config file; the file is removed with
    /// the process's temp dir and is not needed by the runtime afterwards.
    fn runtime_from_config() -> L2Runtime {
        runtime_from_config_with_clock(system_clock())
    }

    /// Build with an injected monotonic clock (unit-26 test seam). The clock
    /// is shared so a test can jump it past the FDB window without a real
    /// 60s wait; production uses [`system_clock`].
    fn manual_clock() -> (MonotonicClock, Arc<std::sync::Mutex<tokio::time::Instant>>) {
        let now = Arc::new(std::sync::Mutex::new(tokio::time::Instant::now()));
        let clock = {
            let now = Arc::clone(&now);
            Arc::new(move || *now.lock().expect("clock lock")) as MonotonicClock
        };
        (clock, now)
    }

    fn write_test_config(toml: &str) -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-l2rt-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, toml).expect("write config");
        path
    }

    fn owner_from_config_toml(toml: &str) -> Result<crate::l2_lifecycle::L2Owner, String> {
        let path = write_test_config(toml);
        let resolved = ResolvedConfig::load(&path).expect("config resolves");
        crate::l2_lifecycle::owner_for_run(resolved.l2_lifecycle_spec)
    }

    fn runtime_from_config_toml(toml: &str) -> L2Runtime {
        let path = write_test_config(toml);
        let resolved = ResolvedConfig::load(&path).expect("config resolves");
        let spec = resolved
            .l2_lifecycle_spec
            .expect("explicit [l2_lifecycle] spec");
        let owner = crate::l2_lifecycle::owner_for_run(Some(spec)).expect("owner");
        // The real serve path (no injected clock): same owner creation and
        // runtime construction as `serve::run_on_managed`.
        L2Runtime::new(owner).expect("runtime")
    }

    fn runtime_from_config_with_clock(clock: MonotonicClock) -> L2Runtime {
        let path = write_test_config(&config_toml());
        let resolved = ResolvedConfig::load(&path).expect("config resolves");
        let spec = resolved
            .l2_lifecycle_spec
            .expect("explicit [l2_lifecycle] spec");
        let owner = crate::l2_lifecycle::owner_for_run(Some(spec)).expect("owner");
        L2Runtime::with_clock(owner, clock).expect("runtime")
    }

    async fn recv_eth(rt: &mut L2Runtime, vni: u32, port: u32) -> Option<Vec<u8>> {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            match rt.eth_mut(vni, port) {
                Some(handle) => handle.recv().await,
                None => None,
            }
        })
        .await
        .unwrap_or_default()
    }

    async fn recv_vxlans(rt: &mut L2Runtime, vni: u32, port: u32) -> Option<Vec<u8>> {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            match rt.vxlans_mut(vni, port) {
                Some(handle) => handle.recv().await,
                None => None,
            }
        })
        .await
        .unwrap_or_default()
    }

    // Unit 24 (review 8146796808): the runtime adapter built from the real
    // config loader carries two VNIs through one owner with FIFO byte-exact
    // Ethernet/Ethernet and Ethernet/VXLAN both ways, no input loopback,
    // independent VNIs, explicit detach reclaiming the port, and a normal
    // close with no segment left. No socket/listener/VTEP/TUN/external I/O.
    //
    // The FDB is authoritative per port (unit 12 correction, review
    // 8139196744): the sender only learns its source, so each unicast is
    // seeded with a normal frame from the sender to the destination first,
    // then the payload frames are sent on the sender port and drained FIFO on
    // the destination port. Broadcast frames are used for the independent-VNI
    // and post-detach checks because they need no learning.
    //
    // The driver selects ready ingress frames in cyclic key order
    // (round-robin), so a seed frame and the payloads that follow it must
    // be interleaved per port in the test (no frames can be queued on a
    // later key before the seed without being delivered first).
    #[tokio::test]
    async fn l2_runtime_two_vni_fifo_loopback_detach_close() {
        let mut rt = runtime_from_config();
        assert_eq!(rt.role(100, 1), Some(PortRole::Ethernet));
        assert_eq!(rt.role(200, 4), Some(PortRole::Vxlans));
        assert_eq!(rt.role(100, 9), None, "undeclared port has no handle");
        assert!(rt.eth(100, 9).is_none());

        rt.register_port(100, 1, MAC_A).await.expect("A");
        rt.register_port(100, 2, MAC_B).await.expect("B");
        rt.register_port(200, 3, MAC_C).await.expect("C");
        rt.register_port(200, 4, MAC_D).await.expect("D");

        // Learn B on port 2 with a normal unicast from A, then ordinary
        // unicast frames FIFO and byte exact on port 1, with no input
        // loopback and no extra copy. The driver polls per-port ingress
        // channels in cyclic key order, so every frame is sent and drained
        // before the next; a frame still queued when a later ingress key
        // becomes ready could be handed to that port first and change the
        // order.
        // Establish the learned pair first: a broadcast from A via port 1
        // egresses a copy on port 2, then a unicast A->B via port 2
        // egresses a copy on port 1.
        let bc0 = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc0.clone())
            .expect("bc0");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(bc0));
        let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(learn.clone())
            .expect("learn");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(learn));
        let seed = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));
        assert!(rt.try_recv(100, 1).is_none(), "no input loopback");
        let u1 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u1.clone())
            .expect("u1");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u1));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");
        assert!(rt.try_recv(100, 1).is_none(), "no input loopback");
        assert!(rt.try_recv(200, 3).is_none(), "VNI 200 untouched");
        assert!(rt.try_recv(200, 4).is_none(), "VNI 200 untouched");
        // A later ordinary unicast from the still-registered sender is
        // delivered on the same learned pair without a fresh learning frame.
        let u2 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u2.clone())
            .expect("u2");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u2));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");
        let u3 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u3.clone())
            .expect("u3");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u3));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");

        // VNI independence: nothing leaked from VNI 100 into VNI 200.
        assert!(rt.try_recv(200, 3).is_none());
        assert!(rt.try_recv(200, 4).is_none());

        // Ethernet -> VXLAN (re-encapsulated with the link VNI), byte exact.
        let bc = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc.clone())
            .expect("send bc");
        let outer = recv_vxlans(&mut rt, 200, 4).await.expect("vxlans egress");
        let parsed = parse_packet(&outer, 200).expect("parse recap");
        assert_eq!(inner_bytes(&parsed), bc);

        // VXLAN -> Ethernet (decapsulated), byte exact.
        let inner = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD);
        let outer_in = build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(outer_in)
            .expect("send outer");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(inner));

        // Explicit detach reclaims the port (queue/FDB/terminals) and the
        // runtime's channels: nothing is delivered afterwards, and the other
        // VNI keeps working. The detached port still carries one queued
        // frame (broadcast from A, no learning needed); it must be dropped
        // with the port's channels rather than delivered to the owner.
        let queued = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(queued.clone())
            .expect("queue");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(queued.clone()));
        rt.detach_port(100, 2).await.expect("detach 100/2");
        assert!(
            rt.try_recv(100, 2).is_none(),
            "detached port delivers nothing"
        );
        assert!(rt.eth(100, 2).is_none(), "detached port has no handle");
        assert_eq!(rt.stats().detaches(), 1);

        // The other VNI continues after the detach.
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc.clone())
            .expect("send bc2");
        let outer2 = recv_vxlans(&mut rt, 200, 4)
            .await
            .expect("vxlans egress after detach");
        let parsed2 = parse_packet(&outer2, 200).expect("parse recap 2");
        assert_eq!(inner_bytes(&parsed2), bc);

        // Normal close: driver joined, owner released through the existing
        // paths, no segment left.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
        assert!(close.release.is_some());
    }

    // Unit 25 (review 8161157180): a frame already pending for a port is
    // delivered before a new frame that arrives after the device channel
    // has room again; the new frame must not overtake it through the channel.
    #[test]
    fn push_egress_pending_keeps_fifo_before_new_frame() {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(1);
        let key = (1u32, 1u32);
        let mut egress = BTreeMap::new();
        egress.insert(key, tx);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        let stats = Arc::new(RuntimeStats::default());

        // Fill the channel, then let the device drain it so the next frame
        // could legitimately enter the channel — but must not overtake the
        // frame that is already pending.
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key,
            vec![0u8],
            &stats,
        );
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key,
            vec![1u8],
            &stats,
        );
        assert_eq!(
            rx.try_recv().ok(),
            Some(vec![0u8]),
            "first frame to the device"
        );
        assert_eq!(total, 1, "one frame pending");
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key,
            vec![2u8],
            &stats,
        );
        assert!(
            rx.try_recv().is_err(),
            "new frame must not overtake the pending frame"
        );
        assert_eq!(total, 2, "both frames pending");

        flush_pending(&mut egress, &mut pending, &mut total);
        assert_eq!(
            rx.try_recv().ok(),
            Some(vec![1u8]),
            "old pending frame first"
        );
        assert_eq!(total, 1, "one frame still pending");
        flush_pending(&mut egress, &mut pending, &mut total);
        assert_eq!(
            rx.try_recv().ok(),
            Some(vec![2u8]),
            "new frame after old pending"
        );
        assert_eq!(total, 0, "pending drained");
        assert_eq!(stats.egress_dropped(), 0, "nothing dropped");
    }

    // Unit 25 (review 8161157180): the pending bound is shared by all
    // egress ports — two ports' queues sum to PENDING_CAP and the next
    // frame on either port is dropped instead of exceeding the total.
    #[test]
    fn push_egress_two_egress_ports_share_pending_total() {
        let (tx_a, _rx_a) = mpsc::channel::<Vec<u8>>(1);
        let (tx_b, _rx_b) = mpsc::channel::<Vec<u8>>(1);
        let key_a = (1u32, 1u32);
        let key_b = (1u32, 2u32);
        let mut egress = BTreeMap::new();
        egress.insert(key_a, tx_a);
        egress.insert(key_b, tx_b);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        let stats = Arc::new(RuntimeStats::default());

        // Port A: one frame in the channel (not counted), then pending up to
        // one below the shared bound.
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key_a,
            vec![0u8],
            &stats,
        );
        let mut n = 0usize;
        while total < PENDING_CAP - 1 {
            push_egress(
                &mut egress,
                &mut pending,
                &mut total,
                key_a,
                vec![n as u8],
                &stats,
            );
            n += 1;
        }
        assert_eq!(total, PENDING_CAP - 1, "A pending reaches bound - 1");
        // A frame in B's channel is not counted either; the next B frame
        // fills the shared bound, and the one after that is dropped.
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key_b,
            vec![0u8],
            &stats,
        );
        assert_eq!(total, PENDING_CAP - 1, "B channel is not counted");
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key_b,
            vec![1u8],
            &stats,
        );
        assert_eq!(total, PENDING_CAP, "B pending reaches the shared bound");
        push_egress(
            &mut egress,
            &mut pending,
            &mut total,
            key_b,
            vec![2u8],
            &stats,
        );
        assert_eq!(total, PENDING_CAP, "bound is not exceeded");
        assert_eq!(stats.egress_dropped(), 1, "overflow frame dropped");

        let a_len = pending.get(&key_a).map_or(0, |queue| queue.len());
        let b_len = pending.get(&key_b).map_or(0, |queue| queue.len());
        assert_eq!(a_len + b_len, PENDING_CAP, "queues sum to the shared bound");
        assert_eq!(total, a_len + b_len, "total accounts for both queues");
    }

    // Unit 25 (review 8161157180): ordinary small frames on two ports are
    // delivered byte exact in order, both ports progress, and VNI 200 stays
    // isolated. Fixed small memory-only fixture; no external I/O.
    #[tokio::test]
    async fn l2_runtime_two_port_simultaneous_frames_round_robin() {
        let mut rt = runtime_from_config();
        rt.register_port(100, 1, MAC_A).await.expect("A");
        rt.register_port(100, 2, MAC_B).await.expect("B");
        rt.register_port(200, 3, MAC_C).await.expect("C");
        rt.register_port(200, 4, MAC_D).await.expect("D");

        // Learn the pair with ordinary frames; the seed copies are consumed
        // as they arrive, so both egress channels start empty.
        let bc = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc.clone())
            .expect("bc");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(bc));
        let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(learn.clone())
            .expect("learn");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(learn));

        // Interleave a fixed small number on both ports and require each
        // destination to receive its own sequence in order. The driver
        // selects ingress keys cyclically, so the continuously ready low
        // key port cannot suppress the other port.
        const N: usize = 8;
        let mut from_a: Vec<Vec<u8>> = Vec::new();
        let mut from_b: Vec<Vec<u8>> = Vec::new();
        for i in 0..N {
            let payload_a = [i as u8; 46];
            let fa = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &payload_a);
            rt.eth(100, 1)
                .expect("h1")
                .try_send(fa.clone())
                .expect("send A->B");
            from_a.push(fa);
            let payload_b = [(i + 1) as u8; 46];
            let fb = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &payload_b);
            rt.eth(100, 2)
                .expect("h2")
                .try_send(fb.clone())
                .expect("send B->A");
            from_b.push(fb);
        }
        for expected in &from_a {
            assert_eq!(
                recv_eth(&mut rt, 100, 2).await,
                Some(expected.clone()),
                "A->B frame in order"
            );
        }
        for expected in &from_b {
            assert_eq!(
                recv_eth(&mut rt, 100, 1).await,
                Some(expected.clone()),
                "B->A frame in order"
            );
        }
        assert!(rt.try_recv(100, 1).is_none(), "no extra copy on port 1");
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy on port 2");
        assert!(rt.try_recv(200, 3).is_none(), "VNI 200 untouched");
        assert!(rt.try_recv(200, 4).is_none(), "VNI 200 untouched");

        // Normal close: driver joined and both segments released.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // Unit 25 (review 8161157180): a normal detach reclaims the port's
    // queued/pending frames and channel, reports the detach, and the other
    // VNI keeps working; a failed detach of an undeclared port reclaims
    // nothing.
    #[tokio::test]
    async fn l2_runtime_detach_reclaims_pending_and_keeps_other_vni() {
        let mut rt = runtime_from_config();
        rt.register_port(100, 1, MAC_A).await.expect("A");
        rt.register_port(100, 2, MAC_B).await.expect("B");
        rt.register_port(200, 3, MAC_C).await.expect("C");
        rt.register_port(200, 4, MAC_D).await.expect("D");

        // Learn 1<->2 with ordinary frames; the seed copies are consumed.
        let bc = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc.clone())
            .expect("bc");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(bc));
        let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(learn.clone())
            .expect("learn");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(learn));

        // A failed detach of an undeclared port must not reclaim anything:
        // the live port and the other VNI still work afterwards.
        assert!(
            rt.detach_port(100, 999).await.is_err(),
            "unknown port detach fails"
        );
        let bc2 = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc2.clone())
            .expect("send bc2");
        let outer = recv_vxlans(&mut rt, 200, 4)
            .await
            .expect("vxlans egress after failed detach");
        let parsed = parse_packet(&outer, 200).expect("parse recap");
        assert_eq!(inner_bytes(&parsed), bc2);

        // Fill port 2's egress channel (64) so later frames overflow into
        // the shared pending, then detach: queued/pending frames must not
        // be delivered and the port handle must be gone.
        // The ingress channel is also bounded (64); retry the overflow so the
        // driver can drain it while we fill the egress side.
        for i in 0..70u8 {
            let f = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[i; 46]);
            let mut sent = false;
            for _ in 0..2000 {
                match rt.eth(100, 1).expect("h1").try_send(f.clone()) {
                    Ok(()) => {
                        sent = true;
                        break;
                    }
                    Err(PortSendError::Full(_)) => {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                    Err(PortSendError::Closed(_)) => {
                        panic!("ingress channel closed while filling");
                    }
                    Err(PortSendError::Oversized { .. }) => {
                        panic!("normal-size frame rejected as oversized");
                    }
                }
            }
            assert!(sent, "ingress accepted fill frame");
        }
        let mut got = 0usize;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while got < 64 && tokio::time::Instant::now() < deadline {
            if rt.try_recv(100, 2).is_some() {
                got += 1;
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        }
        assert_eq!(got, 64, "port 2 egress channel full");

        rt.detach_port(100, 2).await.expect("detach with pending");
        assert!(rt.eth(100, 2).is_none(), "detached port has no handle");
        assert!(
            rt.try_recv(100, 2).is_none(),
            "detached port delivers nothing"
        );
        assert_eq!(rt.stats().detaches(), 1);

        // The other VNI continues after the detach.
        let bc3 = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc3.clone())
            .expect("send bc3");
        let outer3 = recv_vxlans(&mut rt, 200, 4)
            .await
            .expect("vxlans egress after detach");
        let parsed3 = parse_packet(&outer3, 200).expect("parse recap 3");
        assert_eq!(inner_bytes(&parsed3), bc3);

        // Normal close: driver joined and both segments released.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // The pending egress bound is global (PENDING_CAP total across all
    // egress ports): one frame fills the device egress channel, further
    // frames fill the shared pending buffer up to PENDING_CAP, and the
    // next frame is dropped and counted.
    #[test]
    fn push_egress_total_pending_cap_bounds_all_ports() {
        let (tx, _rx) = mpsc::channel::<Vec<u8>>(1);
        let key = (1u32, 1u32);
        let mut egress = BTreeMap::new();
        egress.insert(key, tx);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        let stats = Arc::new(RuntimeStats::default());
        for i in 0..=PENDING_CAP + 1 {
            push_egress(
                &mut egress,
                &mut pending,
                &mut total,
                key,
                vec![i as u8],
                &stats,
            );
        }
        assert_eq!(total, PENDING_CAP, "total pending bound is PENDING_CAP");
        let queued = pending.get(&key).expect("pending queue");
        assert_eq!(
            queued.len(),
            PENDING_CAP,
            "pending holds PENDING_CAP frames"
        );
        assert_eq!(
            stats.egress_dropped(),
            1,
            "only the overflow frame is dropped"
        );
    }

    // flush_pending must decrement the shared total for every frame that
    // leaves the pending buffer (sent to a device egress channel) and
    // remove the queue when it empties.
    #[test]
    fn flush_pending_reclaims_total_after_send() {
        let (tx, _rx) = mpsc::channel::<Vec<u8>>(4);
        let key = (1u32, 1u32);
        let mut egress = BTreeMap::new();
        egress.insert(key, tx);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        for i in 0..2 {
            pending.entry(key).or_default().push_back(vec![i as u8]);
            total += 1;
        }
        flush_pending(&mut egress, &mut pending, &mut total);
        assert_eq!(total, 0, "sent frames leave the pending total");
        assert!(
            !pending.contains_key(&key),
            "empty pending queue is removed"
        );
    }

    // Unit 26 (review 8168027036): a configured port can carry multiple
    // explicitly registered terminals (register_port first, add_terminal
    // additional), one copy per port is delivered even when two MACs share a
    // port, the VXLAN port follows the same contract, the other VNI stays
    // independent, and detach/close release both terminals/FDB through the
    // existing paths. No sockets/listeners/VTEP/TUN/external I/O.
    #[tokio::test]
    async fn l2_runtime_multi_mac_same_port_and_vxlans_port() {
        let mut rt = runtime_from_config();
        assert_eq!(rt.role(100, 1), Some(PortRole::Ethernet));
        assert_eq!(rt.role(200, 4), Some(PortRole::Vxlans));

        // VNI100: A and B share Ethernet port 1; C is on port 2.
        rt.register_port(100, 1, MAC_A).await.expect("A");
        rt.add_terminal(100, 1, MAC_B).await.expect("B");
        rt.register_port(100, 2, MAC_C).await.expect("C");
        // VNI200: E on Ethernet port 3; F1/F2 share the VXLAN port 4.
        rt.register_port(200, 3, MAC_E).await.expect("E");
        rt.register_port(200, 4, MAC_F1).await.expect("F1");
        rt.add_terminal(200, 4, MAC_F2).await.expect("F2");

        // Learn VNI100 with a broadcast seed, then one-copy deliveries.
        // Port delivery requires a live FDB entry for the destination, so
        // the broadcast (which learns A but not C) is followed by a C->A
        // warm-up that delivers and learns C before the first A->C.
        let seed = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));
        assert!(rt.try_recv(100, 1).is_none(), "no input loopback");

        let warm = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(warm.clone())
            .expect("warm");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(warm));

        let a2c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(a2c.clone())
            .expect("a2c");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(a2c));
        let c2a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(c2a.clone())
            .expect("c2a");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(c2a));
        assert!(rt.try_recv(100, 1).is_none(), "one copy only for A");

        let b2c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(b2c.clone())
            .expect("b2c");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(b2c));
        let c2b = eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(c2b.clone())
            .expect("c2b");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(c2b));
        assert!(rt.try_recv(100, 1).is_none(), "one copy only for B");
        assert!(rt.try_recv(100, 2).is_none(), "no extra copies");

        // VNI200: F1->E is decapsulated to Ethernet port 3; E->F1 is
        // re-encapsulated and delivered once to the shared VXLAN port 4.
        let e_bc = eth_frame(BROADCAST, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(e_bc.clone())
            .expect("e bc");
        let e_bc_outer = recv_vxlans(&mut rt, 200, 4).await.expect("vxlans bc");
        let e_bc_parsed = parse_packet(&e_bc_outer, 200).expect("parse bc");
        assert_eq!(inner_bytes(&e_bc_parsed), e_bc);

        let f12e_outer = build_packet(200, MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(f12e_outer)
            .expect("f12e");
        assert_eq!(
            recv_eth(&mut rt, 200, 3).await,
            Some(eth_frame(MAC_E, MAC_F1, ETHERTYPE_IPV4, &PAYLOAD))
        );
        let e2f1 = eth_frame(MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3).expect("h3").try_send(e2f1).expect("e2f1");
        let e2f1_recv = recv_vxlans(&mut rt, 200, 4).await.expect("e->f1");
        let e2f1_parsed = parse_packet(&e2f1_recv, 200).expect("parse e->f1");
        assert_eq!(
            inner_bytes(&e2f1_parsed),
            eth_frame(MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2)
        );
        assert!(rt.try_recv(200, 4).is_none(), "one VXLAN copy only for F1");

        let f22e_outer = build_packet(200, MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(f22e_outer)
            .expect("f22e");
        assert_eq!(
            recv_eth(&mut rt, 200, 3).await,
            Some(eth_frame(MAC_E, MAC_F2, ETHERTYPE_IPV4, &PAYLOAD_2))
        );
        let e2f2 = eth_frame(MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(200, 3).expect("h3").try_send(e2f2).expect("e2f2");
        let e2f2_recv = recv_vxlans(&mut rt, 200, 4).await.expect("e->f2");
        let e2f2_parsed = parse_packet(&e2f2_recv, 200).expect("parse e->f2");
        assert_eq!(
            inner_bytes(&e2f2_parsed),
            eth_frame(MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD)
        );
        assert!(rt.try_recv(200, 4).is_none(), "one VXLAN copy only for F2");

        // VNI independence: nothing leaked from VNI 100 into 200 or back.
        assert!(rt.try_recv(200, 3).is_none());
        assert!(rt.try_recv(200, 4).is_none());

        // Detach the multi-terminal Ethernet port: both terminals/FDB/queue
        // are released; the other VNI/port keeps working. Then close and
        // verify full teardown through the existing paths.
        rt.detach_port(100, 1).await.expect("detach 100/1");
        assert!(rt.eth(100, 1).is_none(), "detached port handle gone");
        assert_eq!(rt.stats().detaches(), 1);
        let e_bc2 = eth_frame(BROADCAST, MAC_E, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(e_bc2.clone())
            .expect("e bc2");
        let e_bc2_outer = recv_vxlans(&mut rt, 200, 4)
            .await
            .expect("vxlans after detach");
        let e_bc2_parsed = parse_packet(&e_bc2_outer, 200).expect("parse bc2");
        assert_eq!(inner_bytes(&e_bc2_parsed), e_bc2);

        let closed = rt.close().await;
        assert!(closed.joined, "driver joined normally");
        let release = closed.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // Unit 26 (review 8168027036): the runtime advances FDB from a monotonic
    // clock (injected here) using real elapsed integer seconds with a
    // sub-second carry, before forwarding; an expired destination is dropped
    // and normal relearning restores one-copy delivery. Detach/close cleanup
    // is included. The injected clock advances in sub-second steps that
    // sum past the 60s window, so there is no real 60s wait and no external
    // I/O; the carry is checked explicitly.
    #[tokio::test]
    async fn l2_runtime_fdb_expiry_relearn_with_injected_clock() {
        let (clock, now) = manual_clock();
        let mut rt = runtime_from_config_with_clock(clock);
        rt.attach_port(100, 1).await.expect("A");
        rt.add_terminal(100, 1, MAC_B).await.expect("B");
        rt.attach_port(100, 2).await.expect("C");

        // Learn A/B on port 1 and C on port 2 before expiry. The broadcast
        // learns A only; a C->A warm-up delivers and learns C first, since
        // port delivery has no static fallback for an unlearned destination.
        let seed = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));
        let warm = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(warm.clone())
            .expect("warm");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(warm));
        let a2c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(a2c.clone())
            .expect("a2c");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(a2c));
        let b2c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(b2c.clone())
            .expect("b2c");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(b2c));

        // A static barrier source on port 2: the clock-pump broadcasts below
        // must not refresh A/C (which are the entries under test). With the
        // corrected single shared-clock advance, 60.5 s is the first window,
        // so the pump must use a third, static MAC rather than C itself.
        rt.add_terminal(100, 2, MAC_D).await.expect("D static");

        let before = rt.stats().fdb_expired();
        // Carry/no-double-add: advance in sub-second steps whose sum
        // (1.9 + 0.2 + 58.4 = 60.5s) crosses the 60s FDB window. A dropped
        // carry would see only 59 whole seconds and not expire.
        for (i, step) in [
            Duration::from_millis(1900),
            Duration::from_millis(200),
            Duration::from_millis(58400),
        ]
        .into_iter()
        .enumerate()
        {
            {
                let mut guard = now.lock().expect("clock lock");
                *guard += step;
            }
            let barrier = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
            rt.eth(100, 2)
                .expect("h2")
                .try_send(barrier.clone())
                .expect("step barrier");
            assert_eq!(
                recv_eth(&mut rt, 100, 1).await,
                Some(barrier),
                "step {i} barrier"
            );
            if i < 2 {
                assert_eq!(
                    rt.stats().fdb_expired(),
                    before,
                    "early expiry before the 60s window (step {i})"
                );
            }
        }
        assert!(
            rt.stats().fdb_expired() > before,
            "sub-second carry did not reach the 60s window"
        );
        assert!(
            rt.stats().fdb_expired() > before + 1,
            "both dynamic A/C entries should have expired before the probe"
        );
        let after_first = rt.stats().fdb_expired();
        // Second window: re-learn A and C (the first window already expired
        // them, and expired entries are not counted again), advance another
        // 60 s, and sweep with a static-D barrier so neither A nor C is
        // refreshed; both fresh entries must expire.
        let rl_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(rl_a.clone())
            .expect("rl_a");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(rl_a));
        let rl_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(rl_c.clone())
            .expect("rl_c");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(rl_c));
        {
            let mut guard = now.lock().expect("clock lock");
            *guard += Duration::from_millis(1900)
                + Duration::from_millis(200)
                + Duration::from_millis(58400);
        }
        // Pump with a static-D barrier (does not refresh A or C) so the
        // driver processes the advanced clock and sweeps both entries.
        let d_barrier = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(d_barrier.clone())
            .expect("d barrier");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(d_barrier));
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
        while rt.stats().fdb_expired() < after_first && tokio::time::Instant::now() < deadline2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            rt.stats().fdb_expired() > after_first + 1,
            "the second window must expire both re-learned entries (got {:?})",
            rt.stats().fdb_expired() - after_first
        );
        // Probe an expired destination (C->A) only after the sweep: it must
        // not be delivered back to port 1, though it relearns C as the source.
        let probe = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(probe.clone())
            .expect("probe");

        let barrier = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(barrier.clone())
            .expect("barrier");
        // Consume frames until the barrier; if the expired probe had been
        // delivered it would appear here and fail the assertion. Stale
        // copies from earlier steps are allowed but must not be the probe.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut saw_barrier = false;
        loop {
            match tokio::time::timeout(Duration::from_millis(100), recv_eth(&mut rt, 100, 1)).await
            {
                Ok(Some(frame)) => {
                    assert_ne!(frame, probe, "expired probe was delivered");
                    if frame == barrier {
                        saw_barrier = true;
                        break;
                    }
                }
                Ok(None) => panic!("receiver closed before barrier"),
                Err(_) => break,
            }
            if tokio::time::Instant::now() > deadline {
                break;
            }
        }
        assert!(
            saw_barrier,
            "barrier not received after draining stale frames"
        );
        // The probe (C->A) may still reach port 2 as an unknown-unicast
        // flood now that C's entry expired; the new core floods unknown
        // unicast, so the frame-level check cannot assert a drop. Expiry
        // itself is asserted by the FDB expiry counter above; the probe
        // relearns A as the source and the section below re-warms C.
        let _ = rt.try_recv(100, 2);
        assert!(rt.try_recv(100, 1).is_none(), "extra probe copy");

        // Normal relearning: A->C and B->C (C is relearned by the probe),
        // then C->A/C->B are delivered once to port 1.
        let a2c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(a2c2.clone())
            .expect("a2c2");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(a2c2));
        let b2c2 = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(b2c2.clone())
            .expect("b2c2");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(b2c2));
        let c2a2 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(c2a2.clone())
            .expect("c2a2");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(c2a2));
        assert!(rt.try_recv(100, 1).is_none(), "one C->A copy only");
        let c2b2 = eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(c2b2.clone())
            .expect("c2b2");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(c2b2));
        assert!(rt.try_recv(100, 1).is_none(), "one C->B copy only");

        // Detach the multi-terminal port and close; the other VNI remains
        // functional and teardown leaves no segment.
        rt.detach_port(100, 1).await.expect("detach 100/1");
        assert!(rt.eth(100, 1).is_none());
        let closed = rt.close().await;
        assert!(closed.joined, "driver joined normally");
        let release = closed.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // Unit 26 (review 8168027036): VXLAN port 4 carries two MACs (F1/F2);
    // ingress unicast F1->E/F2->E reaches Ethernet port 3, and the reverse
    // unicast E->F1/E->F2 is re-encapsulated once to port 4. Port delivery
    // needs live FDB entries, so E is warmed with a broadcast first.
    #[tokio::test]
    async fn l2_runtime_vxlans_multi_mac_unicast() {
        let mut rt = runtime_from_config();
        rt.register_port(200, 3, MAC_E).await.unwrap();
        rt.register_port(200, 4, MAC_F1).await.unwrap();
        rt.add_terminal(200, 4, MAC_F2).await.unwrap();

        let e_bc = eth_frame(BROADCAST, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3).unwrap().try_send(e_bc.clone()).unwrap();
        assert_eq!(
            recv_vxlans(&mut rt, 200, 4)
                .await
                .map(|f| parse_packet(&f, 200).map(|p| inner_bytes(&p)).unwrap()),
            Some(e_bc)
        );

        let f12e = build_packet(200, MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD);
        rt.vxlans(200, 4).unwrap().try_send(f12e).unwrap();
        assert_eq!(
            recv_eth(&mut rt, 200, 3).await,
            Some(eth_frame(MAC_E, MAC_F1, ETHERTYPE_IPV4, &PAYLOAD))
        );
        let e2f1 = eth_frame(MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3).unwrap().try_send(e2f1).unwrap();
        let e2f1_recv = recv_vxlans(&mut rt, 200, 4).await.expect("e->f1");
        assert_eq!(
            inner_bytes(&parse_packet(&e2f1_recv, 200).expect("parse e->f1")),
            eth_frame(MAC_F1, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2)
        );
        assert!(rt.try_recv(200, 4).is_none(), "one VXLAN copy only for F1");

        let f22e = build_packet(200, MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(200, 4).unwrap().try_send(f22e).unwrap();
        assert_eq!(
            recv_eth(&mut rt, 200, 3).await,
            Some(eth_frame(MAC_E, MAC_F2, ETHERTYPE_IPV4, &PAYLOAD_2))
        );
        let e2f2 = eth_frame(MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(200, 3).unwrap().try_send(e2f2).unwrap();
        let e2f2_recv = recv_vxlans(&mut rt, 200, 4).await.expect("e->f2");
        assert_eq!(
            inner_bytes(&parse_packet(&e2f2_recv, 200).expect("parse e->f2")),
            eth_frame(MAC_F2, MAC_E, ETHERTYPE_IPV4, &PAYLOAD)
        );
        assert!(rt.try_recv(200, 4).is_none(), "one VXLAN copy only for F2");
    }

    // Unit 27 (review 8169239646): the per-role frame size contract is
    // enforced at the bounded ingress and at the egress/pending. Ethernet
    // max = FRAME_CAP (plain frame including header); VXLAN max =
    // FRAME_CAP + VXLAN_LEN (outer frame with the existing header), whose
    // inner frame is then <= FRAME_CAP. Normal small and maximum frames
    // round-trip Ethernet<->VXLAN byte exactly (outer length included) and
    // keep FIFO; oversized frames are rejected as Oversized (not
    // Full/Closed) and never queued. Close releases both links.
    // Test-only/in-memory, no external I/O.
    #[tokio::test]
    async fn l2_runtime_frame_size_contract_and_round_trip() {
        let mut rt = runtime_from_config();
        rt.register_port(200, 3, MAC_C).await.expect("C");
        rt.register_port(200, 4, MAC_D).await.expect("D");

        // Learn C on port 3 (broadcast from port 3) and D on port 4
        // (D->C warm-up), so ordinary unicast works both ways. The driver
        // round-robins ingress keys, so one frame is sent and drained before
        // the next.
        let warm_c = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(warm_c.clone())
            .expect("warm C");
        let warm_outer = recv_vxlans(&mut rt, 200, 4).await.expect("warm C");
        assert_eq!(
            inner_bytes(&parse_packet(&warm_outer, 200).expect("parse warm C")),
            warm_c
        );

        let warm_dc = build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(warm_dc)
            .expect("warm D->C");
        assert_eq!(
            recv_eth(&mut rt, 200, 3).await,
            Some(eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2))
        );

        // C->D: small, maximum (inner 16384 / outer 16392), small again.
        let small = eth_frame(MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(small.clone())
            .expect("small C->D");
        let outer_small = recv_vxlans(&mut rt, 200, 4).await.expect("small C->D");
        assert_eq!(outer_small.len(), 8 + 14 + PAYLOAD_2.len());
        assert_eq!(
            inner_bytes(&parse_packet(&outer_small, 200).expect("parse small C->D")),
            small
        );

        let max_payload_len = crate::l2::FRAME_CAP - 14;
        let mut max_payload = vec![0x5A; max_payload_len];
        max_payload[0] = 0x11;
        *max_payload.last_mut().expect("last payload byte") = 0x22;
        let max_inner = eth_frame(MAC_D, MAC_C, ETHERTYPE_IPV4, &max_payload);
        assert_eq!(max_inner.len(), crate::l2::FRAME_CAP);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(max_inner.clone())
            .expect("max C->D");
        let outer_max = recv_vxlans(&mut rt, 200, 4).await.expect("max C->D");
        assert_eq!(
            outer_max.len(),
            crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN
        );
        assert_eq!(
            inner_bytes(&parse_packet(&outer_max, 200).expect("parse max C->D")),
            max_inner
        );

        let small2 = eth_frame(MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(small2.clone())
            .expect("small2 C->D");
        let outer_small2 = recv_vxlans(&mut rt, 200, 4).await.expect("small2 C->D");
        assert_eq!(
            inner_bytes(&parse_packet(&outer_small2, 200).expect("parse small2 C->D")),
            small2
        );
        assert!(rt.try_recv(200, 4).is_none(), "one VXLAN copy only");

        // D->C: small, maximum, small again, checked on the Ethernet port.
        let small_back_inner = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2))
            .expect("small D->C");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(small_back_inner));

        let max_back_inner = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &max_payload);
        let max_back = build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &max_payload);
        assert_eq!(
            max_back.len(),
            crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN
        );
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(max_back)
            .expect("max D->C");
        let eth_max_back = recv_eth(&mut rt, 200, 3).await.expect("max D->C");
        assert_eq!(eth_max_back.len(), crate::l2::FRAME_CAP);
        assert_eq!(eth_max_back, max_back_inner);

        let small_back2_inner = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD))
            .expect("small2 D->C");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(small_back2_inner));

        // Oversized frames are rejected by the handle before enqueueing as
        // Oversized (not Full/Closed) and are not queued: the next normal
        // frame is the only one delivered.
        let oversized_eth = vec![0u8; crate::l2::FRAME_CAP + 1];
        match rt.eth(200, 3).expect("h3").try_send(oversized_eth) {
            Err(PortSendError::Oversized { len, cap }) => {
                assert_eq!(len, crate::l2::FRAME_CAP + 1);
                assert_eq!(cap, crate::l2::FRAME_CAP);
            }
            other => panic!("expected Oversized Ethernet, got {other:?}"),
        }
        let oversized_vx = vec![0u8; crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN + 1];
        match rt.vxlans(200, 4).expect("h4").try_send(oversized_vx) {
            Err(PortSendError::Oversized { len, cap }) => {
                assert_eq!(len, crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN + 1);
                assert_eq!(cap, crate::l2::FRAME_CAP + crate::vxlan::VXLAN_LEN);
            }
            other => panic!("expected Oversized VXLAN, got {other:?}"),
        }
        let after = eth_frame(MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(after.clone())
            .expect("after");
        let after_outer = recv_vxlans(&mut rt, 200, 4).await.expect("after");
        assert_eq!(
            inner_bytes(&parse_packet(&after_outer, 200).expect("parse after")),
            after,
            "oversized frame was not queued"
        );

        // Normal close releases both links.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // Unit 28 (review 8169637488): the real ResolvedConfig::load ->
    // owner_for_run (the same path serve uses) -> runtime registers explicit
    // per-port MACs (first register_port, rest add_terminal) with no manual
    // fixture registration. Two MACs on port 1 and one on port 2 round-trip
    // byte-exactly; VNI 200 is isolated; close/join releases both links.
    const CONFIG_HEADER: &str = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true

"#;

    fn config_toml_with_macs() -> String {
        format!(
            "{CONFIG_HEADER}[l2_lifecycle]\n\
             [[l2_lifecycle.links]]\n\
             vni = 100\n\
             segment = 100\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 1\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:01\", \"02:00:00:00:00:02\"]\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 2\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:03\"]\n\
             \n\
             [[l2_lifecycle.links]]\n\
             vni = 200\n\
             segment = 200\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 3\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:04\"]\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 4\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:05\"]\n"
        )
    }

    fn config_toml_one_port_without_macs() -> String {
        format!(
            "{CONFIG_HEADER}[l2_lifecycle]\n\
             [[l2_lifecycle.links]]\n\
             vni = 100\n\
             segment = 100\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 1\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:01\"]\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 2\n\
             role = \"ethernet\"\n\
             \n\
             [[l2_lifecycle.links]]\n\
             vni = 200\n\
             segment = 200\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 3\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:04\"]\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 4\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:05\"]\n"
        )
    }

    fn config_toml_duplicate_mac() -> String {
        format!(
            "{CONFIG_HEADER}[l2_lifecycle]\n\
             [[l2_lifecycle.links]]\n\
             vni = 100\n\
             segment = 100\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 1\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:01\"]\n\
             [[l2_lifecycle.links.ports]]\n\
             port = 2\n\
             role = \"ethernet\"\n\
             macs = [\"02:00:00:00:00:01\"]\n"
        )
    }

    #[tokio::test]
    async fn l2_runtime_config_initial_registers_terminals() {
        let mut rt = runtime_from_config_toml(&config_toml_with_macs());

        // Static explicit terminals make A/B (port 1) -> C (port 2) and the
        // reverse work. Like unit26, port delivery still requires a live FDB
        // entry, so seed/learn first; the terminal registration itself is
        // automatic (no manual fixture registration).
        let seed = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));

        let warm = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(warm.clone())
            .expect("warm");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(warm));

        let a2c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(a2c.clone())
            .expect("A->C");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(a2c));

        let b2c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(b2c.clone())
            .expect("B->C");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(b2c));

        let c2a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(c2a.clone())
            .expect("C->A");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(c2a));
        assert!(rt.try_recv(100, 1).is_none(), "one C->A copy only");

        // VNI 200 isolation: D/E exchange works and leaks nothing into VNI 100.
        // Same live-FDB warm-up requirement as unit26 before delivery.
        let seed200 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(seed200.clone())
            .expect("seed200");
        assert_eq!(recv_eth(&mut rt, 200, 4).await, Some(seed200));

        let warm200 = eth_frame(MAC_D, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 4)
            .expect("h4")
            .try_send(warm200.clone())
            .expect("warm200");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(warm200));

        let d2e = eth_frame(MAC_E, MAC_D, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(d2e.clone())
            .expect("D->E");
        assert_eq!(recv_eth(&mut rt, 200, 4).await, Some(d2e));
        assert!(rt.try_recv(100, 1).is_none(), "no VNI 100 leak");
        assert!(rt.try_recv(100, 2).is_none(), "no VNI 100 leak");

        // Normal close/join and full release.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    #[tokio::test]
    async fn l2_runtime_config_port_without_macs_is_not_delivered() {
        let mut rt = runtime_from_config_toml(&config_toml_one_port_without_macs());

        // A port with no explicit MACs stays unregistered: A->port2 is not
        // delivered, while the other VNI with explicit MACs still works.
        let a2p2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(a2p2)
            .expect("A->port2");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            rt.try_recv(100, 2).is_none(),
            "unregistered port must not deliver"
        );

        // VNI 200 needs the same live-FDB warm-up as unit26 before delivery.
        let seed200 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(seed200.clone())
            .expect("seed200");
        assert_eq!(recv_eth(&mut rt, 200, 4).await, Some(seed200));

        let warm200 = eth_frame(MAC_D, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 4)
            .expect("h4")
            .try_send(warm200.clone())
            .expect("warm200");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(warm200));

        let d2e = eth_frame(MAC_E, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(d2e.clone())
            .expect("D->E");
        assert_eq!(recv_eth(&mut rt, 200, 4).await, Some(d2e));

        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
    }

    #[test]
    fn l2_config_initial_registration_fail_closed_and_default_disabled() {
        // Duplicate terminal MAC on the same VNI/segment: owner creation must
        // fail (no partial owner/serving).
        assert!(
            owner_from_config_toml(&config_toml_duplicate_mac()).is_err(),
            "duplicate MAC registration must fail closed"
        );

        // No [l2_lifecycle] table: default disabled.
        let owner = owner_from_config_toml(CONFIG_HEADER).expect("disabled owner builds");
        assert!(!owner.is_enabled(), "default disabled");
    }

    fn frame_a_to_c() -> Vec<u8> {
        eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD)
    }

    fn frame_c_to_a() -> Vec<u8> {
        eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2)
    }

    #[tokio::test]
    async fn l2_runtime_take_port_exclusive_two_consumers_and_release() {
        let mut rt = runtime_from_config_toml(&config_toml_with_macs());

        // Warm both VNIs through the registry (static MACs + live FDB).
        let seed1 = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed1.clone())
            .expect("seed1");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed1));
        let warm1 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(warm1.clone())
            .expect("warm1");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(warm1));

        let seed2 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(seed2.clone())
            .expect("seed2");
        assert_eq!(recv_eth(&mut rt, 200, 4).await, Some(seed2));
        let warm2 = eth_frame(MAC_D, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 4)
            .expect("h4")
            .try_send(warm2.clone())
            .expect("warm2");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(warm2));

        // Exclusive handover: two normal ports to two separate in-process
        // consumers (tasks). The registry no longer answers for either.
        let h1 = rt.take_port(100, 1).expect("take port1");
        let h2 = rt.take_port(100, 2).expect("take port2");
        assert!(rt.take_port(100, 1).is_none(), "double take rejected");
        assert!(rt.role(100, 1).is_none() && rt.role(100, 2).is_none());
        assert!(rt.eth(100, 2).is_none(), "no second receiver");

        let a = tokio::spawn(async move {
            let mut h = h1;
            let fwd = frame_a_to_c();
            h.try_send(fwd.clone()).expect("A send");
            let reply = tokio::time::timeout(Duration::from_secs(2), h.recv())
                .await
                .expect("A reply timeout")
                .expect("A reply");
            assert_eq!(reply, frame_c_to_a());
            let release = h.release().await.expect("A release");
            assert_eq!(release.egress_frames_reclaimed, 0);
            release
        });
        let b = tokio::spawn(async move {
            let mut h = h2;
            let got = tokio::time::timeout(Duration::from_secs(2), h.recv())
                .await
                .expect("B recv timeout")
                .expect("B frame");
            assert_eq!(got, frame_a_to_c());
            let reply = frame_c_to_a();
            h.try_send(reply.clone()).expect("B send");
            let release = h.release().await.expect("B release");
            assert_eq!(release.egress_frames_reclaimed, 0);
            release
        });

        let ra = a.await.expect("A task");
        let rb = b.await.expect("B task");
        assert_eq!(ra.egress_frames_reclaimed, 0);
        assert_eq!(rb.egress_frames_reclaimed, 0);
        assert!(rt.role(100, 1).is_none() && rt.role(100, 2).is_none());

        // Multiple ports: VNI200 still works after VNI100 was released.
        let mut h3 = rt.take_port(200, 3).expect("take port3");
        let mut h4 = rt.take_port(200, 4).expect("take port4");
        let seed2 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        h3.try_send(seed2.clone()).expect("seed2");
        assert_eq!(h4.recv().await, Some(seed2));
        let warm2 = eth_frame(MAC_D, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        h4.try_send(warm2.clone()).expect("warm2");
        assert_eq!(h3.recv().await, Some(warm2));
        let d2e = eth_frame(MAC_E, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        h3.try_send(d2e.clone()).expect("D->E");
        assert_eq!(h4.recv().await, Some(d2e));
        h3.release().await.expect("release port3");
        h4.release().await.expect("release port4");
        assert!(rt.role(200, 3).is_none() && rt.role(200, 4).is_none());

        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    #[tokio::test]
    async fn l2_runtime_release_reclaims_queued_egress_and_keeps_other_ports() {
        let mut rt = runtime_from_config_toml(&config_toml_with_macs());

        // Warm 1->2 through the registry.
        let seed = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));
        let warm = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(warm.clone())
            .expect("warm");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(warm));

        let h1 = rt.take_port(100, 1).expect("take port1");
        let h2 = rt.take_port(100, 2).expect("take port2");

        // Flood h1 -> h2 without draining h2: the handle's egress queue and
        // the driver pending must hold frames. try_send retries on the
        // bounded ingress channel instead of dropping under test load.
        for _ in 0..200 {
            let f = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            loop {
                match h1.try_send(f.clone()) {
                    Ok(()) => break,
                    Err(PortSendError::Full(_)) => {
                        tokio::time::sleep(Duration::from_millis(1)).await
                    }
                    Err(e) => panic!("send: {e:?}"),
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Release the slow consumer: its queued egress is reclaimed and
        // counted, the port is detached, and the release completes.
        let release = h2.release().await.expect("release h2");
        assert!(
            release.egress_frames_reclaimed > 0,
            "queued egress reclaimed: {}",
            release.egress_frames_reclaimed
        );
        h1.release().await.expect("release h1");
        assert!(rt.role(100, 1).is_none() && rt.role(100, 2).is_none());

        // Other ports are unaffected: VNI200 still works.
        let mut h3 = rt.take_port(200, 3).expect("take port3");
        let mut h4 = rt.take_port(200, 4).expect("take port4");
        let seed2 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        h3.try_send(seed2.clone()).expect("seed2");
        assert_eq!(h4.recv().await, Some(seed2));
        let warm2 = eth_frame(MAC_D, MAC_E, ETHERTYPE_IPV4, &PAYLOAD_2);
        h4.try_send(warm2.clone()).expect("warm2");
        assert_eq!(h3.recv().await, Some(warm2));
        let d2e = eth_frame(MAC_E, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        h3.try_send(d2e.clone()).expect("D->E");
        assert_eq!(h4.recv().await, Some(d2e));
        h3.release().await.expect("release port3");
        h4.release().await.expect("release port4");

        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // B1 (review 8284799896): the runtime advances the shared FDB clock once
    // per interval, not once per VNI. With two VNIs holding dynamic entries
    // on both, 59 s must not expire them and 61 s must expire exactly the two
    // dynamic entries (the static pins are not counted). The old per-VNI loop
    // would age 59 s as 118 s and expire early. Injected clock: no real
    // waiting, no external I/O.
    #[tokio::test]
    async fn l2_runtime_shared_clock_single_advance_two_vni() {
        let (clock, now) = manual_clock();
        let mut rt = runtime_from_config_with_clock(clock);
        rt.attach_port(100, 1).await.expect("attach 100/1");
        rt.register_port(100, 2, MAC_B).await.expect("static B");
        rt.attach_port(200, 4).await.expect("attach 200/4");
        rt.register_port(200, 3, MAC_D).await.expect("static D");

        // Learn A on 100/1 (broadcast to static B) and C on 200/4 (an outer
        // from C to static D on 200/3). Barriers originate from the static
        // ports so they sweep the clock without refreshing A/C.
        let bc = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc.clone())
            .expect("bc");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(bc));

        let c_outer = crate::vxlan::build_packet(200, MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(c_outer)
            .expect("c outer");
        let c_inner = recv_eth(&mut rt, 200, 3).await.expect("c inner");
        assert_eq!(
            c_inner,
            eth_frame(MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2),
            "C learned on 200/4, delivered to static D on 200/3"
        );

        // 59 s: no dynamic entry may expire on either VNI.
        for step in 1..=59u64 {
            {
                let mut guard = now.lock().expect("clock lock");
                *guard += Duration::from_secs(1);
            }
            // Barrier from the static ports: sweeps the shared clock on both
            // VNIs without refreshing the dynamic A/C entries.
            let b1 = eth_frame(BROADCAST, MAC_B, ETHERTYPE_IPV4, &[0x11]);
            rt.eth(100, 2)
                .expect("h1b")
                .try_send(b1.clone())
                .expect("barrier1");
            assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(b1));
            let b2 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &[0x22]);
            rt.eth(200, 3)
                .expect("h3b")
                .try_send(b2.clone())
                .expect("barrier2");
            let outer_b2 = recv_vxlans(&mut rt, 200, 4).await.expect("barrier2 outer");
            let parsed_b2 = crate::vxlan::parse_eth_vxlan(&outer_b2, 200).expect("parse barrier2");
            assert_eq!(parsed_b2.frame, b2, "barrier2 inner byte-exact");
            assert_eq!(
                rt.stats().fdb_expired(),
                0,
                "expired at {step}s: shared clock advanced more than once per interval"
            );
        }

        // 61 s: exactly the two dynamic entries (A on 100/1, C on 200/4)
        // expire; B/D static pins are not expired.
        {
            let mut guard = now.lock().expect("clock lock");
            *guard += Duration::from_secs(2);
        }
        {
            let b1 = eth_frame(BROADCAST, MAC_B, ETHERTYPE_IPV4, &[0x33]);
            rt.eth(100, 2)
                .expect("h1b")
                .try_send(b1.clone())
                .expect("barrier1");
            assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(b1));
            let b2 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &[0x44]);
            rt.eth(200, 3)
                .expect("h3b")
                .try_send(b2.clone())
                .expect("barrier2");
            let outer_b2 = recv_vxlans(&mut rt, 200, 4).await.expect("barrier2 outer");
            let parsed_b2 = crate::vxlan::parse_eth_vxlan(&outer_b2, 200).expect("parse barrier2");
            assert_eq!(parsed_b2.frame, b2, "barrier2 inner byte-exact");
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while rt.stats().fdb_expired() < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            rt.stats().fdb_expired(),
            2,
            "only the two dynamic entries expire at 61 s (static pins excluded)"
        );

        // The static B pin is still live after the window: a frame sourced
        // from port 1 (A's expired destination state does not matter; the
        // source is relearned) to static B on port 2 is known unicast and
        // must still deliver exactly once.
        let after = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(after.clone())
            .expect("after");
        assert_eq!(
            recv_eth(&mut rt, 100, 2).await,
            Some(after),
            "static B still delivers known unicast after expiry"
        );

        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }

    // B3b (review 8284799896): an explicit `attach = true` port without
    // static MACs is attached at owner build and learns/forwards dynamically;
    // the old behavior (port with no macs not attached) is preserved when the
    // field is absent.
    #[tokio::test]
    async fn l2_runtime_explicit_attach_port_without_macs_learns() {
        let toml = r#"[server]
        listen = "127.0.0.1:8443"
        max_clients = 4

        [tls]
        cert_file = "fullchain.pem"
        key_file = "privkey.pem"
        server_name = "localhost"

        [auth]
        users_file = "users.toml"

        [network]
        subnet = "10.100.0.0/24"
        server_ip = "10.100.0.1"
        pool_start = "10.100.0.100"
        pool_end = "10.100.0.199"
        external_access = true

        [l2_lifecycle]
        [[l2_lifecycle.links]]
        vni = 100
        segment = 100
          [[l2_lifecycle.links.ports]]
          port = 1
          role = "ethernet"
          macs = ["02:00:00:00:00:01"]
          [[l2_lifecycle.links.ports]]
          port = 2
          role = "ethernet"
          attach = true
        "#;
        let mut rt = runtime_from_config_toml(toml);
        // Port 2 is attached (learning-only) even with no static MAC.
        let frame = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(frame.clone())
            .expect("send");
        assert_eq!(
            recv_eth(&mut rt, 100, 1).await,
            Some(frame),
            "attached port 2 forwards known unicast to static port 1"
        );

        // The same config without `attach` must leave port 2 unattached: the
        // old behavior is preserved (no delivery).
        let old = r#"[server]
        listen = "127.0.0.1:8443"
        max_clients = 4

        [tls]
        cert_file = "fullchain.pem"
        key_file = "privkey.pem"
        server_name = "localhost"

        [auth]
        users_file = "users.toml"

        [network]
        subnet = "10.100.0.0/24"
        server_ip = "10.100.0.1"
        pool_start = "10.100.0.100"
        pool_end = "10.100.0.199"
        external_access = true

        [l2_lifecycle]
        [[l2_lifecycle.links]]
        vni = 100
        segment = 100
          [[l2_lifecycle.links.ports]]
          port = 1
          role = "ethernet"
          macs = ["02:00:00:00:00:01"]
          [[l2_lifecycle.links.ports]]
          port = 2
          role = "ethernet"
        "#;
        let mut rt_old = runtime_from_config_toml(old);
        let stale = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt_old
            .eth(100, 2)
            .expect("h2")
            .try_send(stale)
            .expect("send");
        if let Ok(delivered) =
            tokio::time::timeout(Duration::from_millis(500), recv_eth(&mut rt_old, 100, 1)).await
        {
            panic!("old config must not attach port 2, delivered: {delivered:?}")
        }
        let _ = rt_old.close().await;
    }

    // C: a short runtime/lifecycle fixture with three ports in one segment
    // (Ethernet, VXLAN, Ethernet) and a second isolated VNI: actual runtime
    // channel send/recv, ETHER<->VXLAN encapsulated outer bytes, known
    // unicast single-egress with the VXLAN port idle, and VNI isolation
    // (review 8284799896 C). No socket/listener/VTEP/external I/O.
    #[tokio::test]
    async fn l2_runtime_three_port_ether_vxlan_outer_bytes() {
        let toml = r#"[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true

[l2_lifecycle]
        [[l2_lifecycle.links]]
        vni = 100
        segment = 100
          [[l2_lifecycle.links.ports]]
          port = 1
          role = "ethernet"
          macs = ["02:00:00:00:00:01"]
          [[l2_lifecycle.links.ports]]
          port = 2
          role = "ethernet"
          attach = true
          [[l2_lifecycle.links.ports]]
          port = 3
          role = "vxlans"
          attach = true
        [[l2_lifecycle.links]]
        vni = 200
        segment = 200
          [[l2_lifecycle.links.ports]]
          port = 4
          role = "ethernet"
          macs = ["02:00:00:00:00:04"]
          [[l2_lifecycle.links.ports]]
          port = 5
          role = "ethernet"
          attach = true
        "#;
        let mut rt = runtime_from_config_toml(toml);

        // Learn C on the attached learning-only port 2 with a C->A unicast,
        // then verify known unicast uses one egress and leaves the VXLAN
        // port idle.
        let learn_c = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(learn_c.clone())
            .expect("learn_c");
        assert_eq!(
            recv_eth(&mut rt, 100, 1).await,
            Some(learn_c),
            "learn C reaches static port 1"
        );
        assert!(rt.try_recv(100, 3).is_none(), "learn C leaves vxlan idle");

        // Known unicast 100/1 -> 100/2: one egress on port 2, VXLAN port 3
        // idle (no flood, no extra copy).
        let f12 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(f12.clone())
            .expect("f12");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(f12));
        assert!(
            rt.try_recv(100, 3).is_none(),
            "vxlan port idle for known unicast"
        );

        // Reverse known unicast C->A (static pin on port 1) mirrors it and
        // also leaves the VXLAN port idle.
        let f21 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(f21.clone())
            .expect("f21");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(f21));
        assert!(
            rt.try_recv(100, 3).is_none(),
            "vxlan port idle for reverse unicast"
        );

        // VXLAN -> Ethernet: outer on port 3 (VNI 100, src B -> dst A)
        // decapsulates and delivers the inner Ethernet frame to port 1.
        let inner = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        let outer = crate::vxlan::build_packet(100, MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.vxlans(100, 3)
            .expect("h3")
            .try_send(outer)
            .expect("outer");
        assert_eq!(
            recv_eth(&mut rt, 100, 1).await,
            Some(inner),
            "vxlan->ether inner byte-exact"
        );

        // Ethernet -> VXLAN broadcast: one outer copy on port 3 (VNI 100)
        // and one plain copy on port 2, byte-exact.
        let bc = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc.clone())
            .expect("bc");
        let outer_bc = recv_vxlans(&mut rt, 100, 3).await.expect("bc outer");
        let parsed_bc = crate::vxlan::parse_eth_vxlan(&outer_bc, 100).expect("parse bc outer");
        assert_eq!(parsed_bc.frame, bc, "ether->vxlan inner byte-exact");
        assert_eq!(
            recv_eth(&mut rt, 100, 2).await,
            Some(bc),
            "broadcast also egresses the ethernet port"
        );

        // VNI isolation: a broadcast on VNI 200 must not appear on VNI 100.
        let bc20 = eth_frame(BROADCAST, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 4)
            .expect("h4")
            .try_send(bc20.clone())
            .expect("bc20");
        assert_eq!(recv_eth(&mut rt, 200, 5).await, Some(bc20));
        assert!(rt.try_recv(100, 1).is_none(), "no VNI 200 leak into 100/1");
        assert!(rt.try_recv(100, 2).is_none(), "no VNI 200 leak into 100/2");
        assert!(rt.try_recv(100, 3).is_none(), "no VNI 200 leak into 100/3");

        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
    }
}
