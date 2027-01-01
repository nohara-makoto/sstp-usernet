//! Connector-independent minimal L2 core (U4-R3a).
//!
//! A small, synchronous, single-owner core with no external I/O, no
//! sockets, no async, and no dependency on the old static-MAC model
//! (`crate::l2`) or the VXLAN adapter (`crate::vxlan_link`). It implements
//! the first part of the new design only: finite port/segment resources,
//! a (SegmentId, Mac) FDB with dynamic/static entries, dynamic learning
//! with refresh/move, static pins that dynamic learning never overwrites,
//! monotonic expiry with an injectable clock, and port/segment detach with
//! generation-tagged handles.
//!
//! Scope boundary (U4-R3b): connector-independent Ethernet forwarding with
//! per-port/global bounded queues, MAC move/expiry forwarding, and
//! generation-checked dequeue. Per-port egress allow-lists and arbitrary
//! ingress source-MAC restriction are intentionally NOT implemented yet;
//! in R3b every port in the ingress segment is an egress port, and frames
//! with a zero/group source are dropped without learning. The next unit
//! separates port policies from this core.
//!
//! License: original code, MIT OR Apache-2.0. The OpenBSD ISC-2-clause
//! material this is modelled on is NOT copied; see NOTICE.l2_core_openbsd
//! and the porting mapping in
//! `docs/results/R42/U4_R0_R1_R2_DESIGN_AUDIT.md` §2.3.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Ethernet II header length in bytes.
pub const ETH_LEN: usize = 14;

use crate::fdb::{Entry, EntryType, FdbError, MapOutcome};
/// Re-export the shared neutral key/port types so the core and the FDB
/// cannot drift into two definitions of `(SegmentId, Mac)` / `PortId`.
pub use crate::fdb::{Mac, PortId, SegmentId};
use crate::veb_policy::{
    is_8021_reserved, is_ip_like, parse_veb_frame, pvlan_filter, rule_block, DropCounter,
    ParsedFrame, PortConfig, PortCounters, Pvlan, PvlanKind, Rule, PVID_MAX, PVID_MIN,
};

/// Generation-tagged handle returned when a port is created. An old handle
/// stops being valid if the port id is reused after a detach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortHandle {
    port: PortId,
    generation: u64,
}

impl PortHandle {
    pub fn port(&self) -> PortId {
        self.port
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Debug, Clone)]
struct PortState {
    segment: SegmentId,
    generation: u64,
    /// Per-port policy moved here from the old Veb facade so the core is the
    /// single L2 switch: one config, one generation. Counters live in a
    /// separate map so ingress can hold the config immutable while updating
    /// that port's counters/queues/stats for one frame.
    config: PortConfig,
}

#[derive(Debug, Clone, Copy)]
struct IngressCtx {
    handle: PortHandle,
    src: Mac,
    now: u64,
    segment: SegmentId,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub learned: u64,
    pub refreshed: u64,
    pub moved: u64,
    pub static_blocked: u64,
    pub dropped_full: u64,
    pub dropped_mac_limit: u64,
    pub not_learned_source: u64,
    pub expired: u64,
    pub reclaimed_entries: u64,
    pub ports_added: u64,
    pub ports_removed: u64,
    pub frames_enqueued: u64,
    pub frames_dequeued: u64,
    pub bytes_enqueued: u64,
    pub bytes_dequeued: u64,
    /// Queue copies that could not be accepted because a port or global
    /// limit was reached. One ingress frame can contribute more than one.
    pub queue_drop_copies: u64,
    /// Ingress frames rejected while learning because a segment's raw FDB
    /// (including entries not yet aged out) was at its limit.
    pub dropped_segment_full: u64,
    /// Ingress frames with no egress copy accepted (for example hairpin
    /// with no other port, or every copy globally full).
    pub frame_dropped_no_egress: u64,
    pub frame_dropped_all_copies: u64,
    /// Frames with a zero or group source MAC: not learned and not delivered.
    pub invalid_source_dropped: u64,
    /// Frames addressed to the ingress port (not reflected).
    pub hairpin_dropped: u64,
    /// Queue frames/bytes reclaimed by port/segment detach.
    pub reclaimed_queue_frames: u64,
    pub reclaimed_queue_bytes: u64,
}

/// Errors of the finite core contract. All are configuration/state
/// violations; none is a silent fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreError {
    SegmentExists,
    SegmentFull,
    SegmentNotFound,
    PortExists,
    PortFull,
    PolicyFull,
    PortNotFound,
    FdbFull,
    SegmentFdbFull,
    MacLimitPerPort,
    StaleHandle,
    GenerationExhausted,
    InvalidSegmentId,
    InvalidPortId,
    LearningDisabled,
    FrameTooSmall,
    FrameTooLarge,
    InvalidPolicy,
    InvalidMac,
    StaticConflict,
    SegmentMismatch,
}

/// Deterministic, injectable clock. Time only moves forward; the core
/// never reads a real clock itself unless given `SystemClock`.
pub trait Clock: Send + Sync {
    fn now(&self) -> u64;
}

/// Virtual clock for deterministic fixtures.
#[derive(Default)]
pub struct VirtualClock {
    now: AtomicU64,
}

impl VirtualClock {
    pub fn new() -> Self {
        Self {
            now: AtomicU64::new(0),
        }
    }

    /// Advance the virtual clock by `delta` seconds (saturating).
    pub fn advance(&self, delta: u64) {
        let mut current = self.now.load(Ordering::Relaxed);
        loop {
            let next = current.saturating_add(delta);
            match self.now.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }
}

impl Clock for VirtualClock {
    fn now(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }
}

/// Real-time clock. Time is monotonic elapsed seconds since core creation
/// (`Instant`), not the Unix epoch, so it cannot move backwards on wall-clock
/// adjustments. Fixtures must use `VirtualClock` for determinism.
pub struct SystemClock {
    start: std::time::Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        self.start.elapsed().as_secs()
    }
}

/// Finite resource policy. Every value is explicit: this core has no
/// product defaults. `max_macs_per_port` counts dynamic entries only;
/// static entries are explicit management and are not counted against it.
/// Queues are independent limits: per-port frame/byte counts and global
/// frame/byte counts, plus the maximum accepted Ethernet frame length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub max_segments: u32,
    pub max_ports: u32,
    pub max_ports_per_segment: Option<u32>,
    /// Maximum rule entries per ingress/egress direction on one port.
    pub max_rules_per_port: usize,
    /// Maximum entries in an explicit per-port source allow-list.
    pub max_source_macs_per_port: usize,
    /// Maximum protected-domain IDs on one port.
    pub max_protected_domains_per_port: usize,
    pub max_fdb: u32,
    pub max_macs_per_port: Option<u32>,
    /// Maximum number of FDB entries (static and dynamic, including expired
    /// dynamic entries not yet aged out) per segment. `None` means no
    /// per-segment limit beyond the global `max_fdb`. This is an explicit
    /// test/design setting; the core has no product default.
    pub max_fdb_per_segment: Option<u32>,
    /// Virtual seconds before a dynamic entry expires. Must be non-zero.
    pub dynamic_timeout: u64,
    /// Maximum Ethernet frame length (including the 14-byte header) accepted
    /// by ingress. Larger frames are rejected before any allocation.
    pub max_frame_len: usize,
    /// Per-queue frame count and byte budget (payload including header).
    pub per_port_max_frames: u32,
    pub per_port_max_bytes: u64,
    /// Global queue frame count and byte budget across all ports.
    pub global_max_frames: u32,
    pub global_max_bytes: u64,
}

/// How a source entry changed during ingress learning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnAction {
    Added,
    Refreshed,
    Moved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceReject {
    ZeroSource,
    GroupSource,
    FdbFull,
    SegmentFdbFull,
    MacLimitPerPort,
}

/// Result of one ingress learning decision. Delivery is attempted by the
/// same call and is reported separately by [`Core::ingress_report`] (see
/// [`ForwardOutcome`]); the egress queues/dequeue remain observable. This
/// enum reports only the FDB/learning decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressOutcome {
    Learned {
        mac: Mac,
        port: PortId,
        generation: u64,
        action: LearnAction,
    },
    StaticProtected {
        mac: Mac,
    },
    NotLearned {
        mac: Mac,
        reason: SourceReject,
    },
}

/// Per-frame forwarding result, reported separately from the learning
/// decision by [`Core::ingress_report`]. Counts are per copy (a flooded
/// frame can contribute one per egress port); `no_egress`/`hairpin_dropped`
/// distinguish cases where no copy was attempted from all attempted copies
/// being refused by queue limits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardOutcome {
    pub egress_ports: u32,
    pub accepted_copies: u32,
    pub dropped_copies: u32,
    pub no_egress: bool,
    pub hairpin_dropped: bool,
    pub all_copies_dropped: bool,
}

/// Result of one ingress call: the FDB/learning decision plus the delivery
/// result for the same frame. `learning` is `None` when the ingress port has
/// learning disabled; the forwarding result is always present. This is the
/// explicit separation the adapter should consume; [`Core::ingress`] returns
/// the same decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressReport {
    pub learning: Option<IngressOutcome>,
    pub forward: ForwardOutcome,
}

/// Neutral destination classification of a frame that reached the core's
/// forwarding decision, computed once from the FDB lookup and the
/// destination group bit. Adapters must use this instead of re-deriving
/// known/unknown from the frame or performing a second FDB lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstClass {
    /// A live FDB entry owns the destination (including the ingress port,
    /// i.e. hairpin).
    KnownUnicast,
    /// No live FDB entry; flood-enabled ports may copy the frame.
    UnknownUnicast,
    /// Group/multicast destination (group bit set), including broadcast.
    Group,
}

/// Result of one ingress call: learning decision (`None` when the ingress
/// port has learning disabled), per-copy forwarding result, the ingress
/// drop counter when the frame was not delivered, the explicit port ids
/// that accepted a copy, and the neutral destination class. The adapter
/// must use these ids as the delivery basis (it must not re-derive
/// candidates or destinations); the list is in ascending port-id order
/// because the core scans its port table in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressDecision {
    pub learning: Option<IngressOutcome>,
    pub forward: ForwardOutcome,
    pub dropped: Option<DropCounter>,
    /// Ports that accepted exactly one copy of this frame. Empty when the
    /// frame was not delivered (no egress, hairpin, or every copy dropped).
    pub egress_ports: Vec<u32>,
    /// Destination classification, or `None` when the frame was rejected
    /// before the destination was classified (port down, malformed,
    /// policy denial, or invalid source). Adapters must not invent a class
    /// for `None`.
    pub dst_class: Option<DstClass>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub segments: u32,
    pub ports: u32,
    /// Active entries: dynamic entries that have not aged out plus static
    /// entries. This is the logical view used by forwarding lookups.
    pub fdb_entries: u32,
    /// Raw entries stored in the FDB, including expired dynamic entries that
    /// have not been collected by `expire` yet. Capacity (`max_fdb` and
    /// `max_fdb_per_segment`) is enforced on this raw view, so a full raw FDB
    /// is never hidden by an active-only count.
    pub fdb_raw_entries: u32,
    /// Dynamic entries in the raw FDB that are past `dynamic_timeout`.
    pub expired_entries: u32,
    pub dynamic_entries: u32,
    pub static_entries: u32,
    pub dynamic_macs_per_port: BTreeMap<PortId, u32>,
    /// Raw dynamic entries per port, including expired entries not yet
    /// collected. Lets a caller see allocated-but-not-yet-active entries.
    pub allocated_dynamic_macs_per_port: BTreeMap<PortId, u32>,
    /// Raw FDB entries per segment (dynamic + static, including expired
    /// dynamic entries not yet collected).
    pub fdb_entries_per_segment: BTreeMap<SegmentId, u32>,
    pub queue_frames: u32,
    pub queue_bytes: u64,
    pub port_queue_frames: BTreeMap<PortId, u32>,
    pub port_queue_bytes: BTreeMap<PortId, u64>,
    pub stats: Stats,
}

/// One bounded FIFO per port. Entries share one allocation per ingress
/// frame; frame/byte counts are logical per queued copy (a flooded frame
/// is counted once per destination port, conservatively).
#[derive(Debug, Default)]
struct PortQueue {
    frames: VecDeque<Arc<[u8]>>,
    frame_count: u32,
    bytes: u64,
}

/// One frame handed to the adapter by `dequeue`. Bytes include the Ethernet
/// header; the core does not interpret the payload. Ownership moves with the
/// returned value.
#[derive(Debug, Clone)]
pub struct QueuedFrame {
    pub port: PortId,
    pub frame: Arc<[u8]>,
}

/// Connector-independent L2 core. Single owner, synchronous, `&mut self`
/// state transitions with an injected shared clock.
pub struct Core {
    policy: Policy,
    clock: Arc<dyn Clock>,
    segments: BTreeMap<SegmentId, u32>,
    ports: BTreeMap<PortId, PortState>,
    /// PVLAN/protected-domain definitions, owned by the core so no second
    /// port table or fixed segment exists beside it.
    pvlans: BTreeMap<u16, Pvlan>,
    /// Single forwarding database authority: learning, static pins, lookup,
    /// deletion, detach/flush and aging all go through `crate::fdb::Fdb`.
    /// Core keeps no second entry map or per-entry generation/hits state.
    fdb: crate::fdb::Fdb,
    queues: BTreeMap<PortId, PortQueue>,
    /// Per-port drop counters, kept apart from `ports` so ingress can hold a
    /// port config immutable while updating that port's counters for one
    /// frame (no config clone, no per-frame allocation).
    port_counters: BTreeMap<PortId, PortCounters>,
    queue_frames: u32,
    queue_bytes: u64,
    stats: Stats,
    next_generation: u64,
}

/// PVLAN/protected domain for a VID, defaulting to a primary domain.
fn pvlan_for(pvlans: &BTreeMap<u16, Pvlan>, vid: u16) -> Pvlan {
    pvlans
        .get(&vid)
        .copied()
        .unwrap_or_else(|| Pvlan::primary(vid))
}

/// Per-egress-port policy for one candidate, pure over the two port configs
/// and the PVLAN definitions. No core state is read or mutated here.
#[allow(clippy::too_many_arguments)]
fn egress_allowed_cfg(
    ingress_port: PortId,
    ingress_cfg: &PortConfig,
    ingress_pvlan: Pvlan,
    tp: PortId,
    tp_cfg: &PortConfig,
    pvlans: &BTreeMap<u16, Pvlan>,
    parsed: &ParsedFrame,
    raw: &[u8],
) -> Result<(), DropCounter> {
    if ingress_port == tp {
        return Err(DropCounter::Hairpin);
    }
    if !tp_cfg.running {
        return Err(DropCounter::PortDown);
    }
    if ingress_cfg
        .protected
        .iter()
        .any(|domain| tp_cfg.protected.contains(domain))
    {
        return Err(DropCounter::Protected);
    }
    let dest = pvlan_for(pvlans, tp_cfg.pvid);
    // Neutral frames carry the ingress port PVID as their effective VID;
    // VLAN tag conversion is deferred, so this is the policy VID only.
    if pvlan_filter(ingress_pvlan, ingress_cfg.pvid, tp_cfg.pvid, dest) {
        return Err(DropCounter::Pvlan);
    }
    if rule_block(
        &tp_cfg.rules_out,
        parsed,
        raw,
        parsed.src,
        parsed.dst,
        parsed.vid,
    ) {
        return Err(DropCounter::RuleOut);
    }
    if tp_cfg.block_nonip && !is_ip_like(parsed.ethertype) {
        return Err(DropCounter::BlockNonipOut);
    }
    Ok(())
}

/// Per-copy queue admission + enqueue with one shared Arc. Mirrors the old
/// per-copy check/enqueue pair; the caller must enqueue immediately after a
/// successful check so global counters cannot be bypassed by batching.
#[allow(clippy::too_many_arguments)]
fn enqueue_copy(
    queues: &mut BTreeMap<PortId, PortQueue>,
    queue_frames: &mut u32,
    queue_bytes: &mut u64,
    stats: &mut Stats,
    policy: &Policy,
    port: PortId,
    frame: &[u8],
    owned: &mut Option<Arc<[u8]>>,
) -> bool {
    let Some(q) = queues.get(&port) else {
        return false;
    };
    let len = frame.len() as u64;
    if q.frame_count >= policy.per_port_max_frames {
        return false;
    }
    let Some(room) = policy.per_port_max_bytes.checked_sub(q.bytes) else {
        return false;
    };
    if len > room {
        return false;
    }
    if *queue_frames >= policy.global_max_frames {
        return false;
    }
    let Some(room) = policy.global_max_bytes.checked_sub(*queue_bytes) else {
        return false;
    };
    if len > room {
        return false;
    }
    let arc = match owned {
        Some(arc) => Arc::clone(arc),
        None => {
            let arc: Arc<[u8]> = Arc::from(frame);
            *owned = Some(arc.clone());
            arc
        }
    };
    if let Some(q) = queues.get_mut(&port) {
        q.frames.push_back(arc);
        q.frame_count = q.frame_count.saturating_add(1);
        q.bytes = q.bytes.saturating_add(len);
    }
    *queue_frames = queue_frames.saturating_add(1);
    *queue_bytes = queue_bytes.saturating_add(len);
    stats.frames_enqueued = stats.frames_enqueued.saturating_add(1);
    stats.bytes_enqueued = stats.bytes_enqueued.saturating_add(len);
    true
}

enum DispatchOutcome {
    Delivered,
    QueueFull,
    PolicyDenied(DropCounter),
}

/// Policy check, queue admission, counter update and enqueue for one
/// candidate. A policy denial never attempts a queue allocation; a queue-full
/// copy never blocks other candidates.
#[allow(clippy::too_many_arguments)]
fn dispatch_candidate(
    ingress_port: PortId,
    ingress_cfg: &PortConfig,
    ingress_pvlan: Pvlan,
    tp: PortId,
    tp_cfg: &PortConfig,
    pvlans: &BTreeMap<u16, Pvlan>,
    parsed: &ParsedFrame,
    frame: &[u8],
    queues: &mut BTreeMap<PortId, PortQueue>,
    counters: &mut BTreeMap<PortId, PortCounters>,
    queue_frames: &mut u32,
    queue_bytes: &mut u64,
    stats: &mut Stats,
    policy: &Policy,
    owned: &mut Option<Arc<[u8]>>,
) -> DispatchOutcome {
    match egress_allowed_cfg(
        ingress_port,
        ingress_cfg,
        ingress_pvlan,
        tp,
        tp_cfg,
        pvlans,
        parsed,
        frame,
    ) {
        Ok(()) => {
            if enqueue_copy(
                queues,
                queue_frames,
                queue_bytes,
                stats,
                policy,
                tp,
                frame,
                owned,
            ) {
                DispatchOutcome::Delivered
            } else {
                DispatchOutcome::QueueFull
            }
        }
        Err(counter) => {
            if let Some(slot) = counters.get_mut(&tp) {
                slot.bump(counter);
            }
            DispatchOutcome::PolicyDenied(counter)
        }
    }
}

impl Core {
    pub fn new(policy: Policy, clock: Arc<dyn Clock>) -> Result<Self, CoreError> {
        if policy.max_segments == 0 || policy.max_ports == 0 || policy.max_fdb == 0 {
            return Err(CoreError::InvalidPolicy);
        }
        if policy.max_rules_per_port == 0
            || policy.max_source_macs_per_port == 0
            || policy.max_protected_domains_per_port == 0
        {
            return Err(CoreError::InvalidPolicy);
        }
        if policy.dynamic_timeout == 0 {
            return Err(CoreError::InvalidPolicy);
        }
        if let Some(per) = policy.max_ports_per_segment {
            if per == 0 {
                return Err(CoreError::InvalidPolicy);
            }
        }
        if let Some(per) = policy.max_macs_per_port {
            if per == 0 {
                return Err(CoreError::InvalidPolicy);
            }
        }
        if let Some(per) = policy.max_fdb_per_segment {
            if per == 0 {
                return Err(CoreError::InvalidPolicy);
            }
        }
        if policy.max_frame_len < ETH_LEN
            || policy.per_port_max_frames == 0
            || policy.per_port_max_bytes == 0
            || policy.global_max_frames == 0
            || policy.global_max_bytes == 0
        {
            return Err(CoreError::InvalidPolicy);
        }
        Ok(Self {
            policy,
            clock,
            segments: BTreeMap::new(),
            ports: BTreeMap::new(),
            pvlans: BTreeMap::new(),
            fdb: crate::fdb::Fdb::new(policy.max_fdb, policy.dynamic_timeout),
            queues: BTreeMap::new(),
            port_counters: BTreeMap::new(),
            queue_frames: 0,
            queue_bytes: 0,
            stats: Stats::default(),
            next_generation: 1,
        })
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn add_segment(&mut self, segment: SegmentId) -> Result<(), CoreError> {
        if segment.0 == 0 {
            return Err(CoreError::InvalidSegmentId);
        }
        if self.segments.contains_key(&segment) {
            return Err(CoreError::SegmentExists);
        }
        if self.segments.len() as u32 >= self.policy.max_segments {
            return Err(CoreError::SegmentFull);
        }
        self.segments.insert(segment, 0);
        Ok(())
    }

    /// Add a port with the default policy (learning on, flood unknown on,
    /// PVID 1, running, no rules/source allow-list/protected domains).
    pub fn add_port(&mut self, port: PortId, segment: SegmentId) -> Result<PortHandle, CoreError> {
        self.add_port_config(port, segment, PortConfig::default())
    }

    /// Add a port with an explicit policy. The PVID must be in 1..=4094;
    /// the config is stored per port and the counters start at zero. A
    /// stale/removed port id is always a new generation.
    pub fn add_port_config(
        &mut self,
        port: PortId,
        segment: SegmentId,
        config: PortConfig,
    ) -> Result<PortHandle, CoreError> {
        if port.0 == 0 {
            return Err(CoreError::InvalidPortId);
        }
        if !self.segments.contains_key(&segment) {
            return Err(CoreError::SegmentNotFound);
        }
        if self.ports.contains_key(&port) {
            return Err(CoreError::PortExists);
        }
        if self.ports.len() as u32 >= self.policy.max_ports {
            return Err(CoreError::PortFull);
        }
        if let Some(per) = self.policy.max_ports_per_segment {
            let used = self.segments.get(&segment).copied().unwrap_or(0);
            if used >= per {
                return Err(CoreError::PortFull);
            }
        }
        if config.rules_in.len() > self.policy.max_rules_per_port
            || config.rules_out.len() > self.policy.max_rules_per_port
            || config
                .source_allow
                .as_ref()
                .is_some_and(|allowed| allowed.len() > self.policy.max_source_macs_per_port)
            || config.protected.len() > self.policy.max_protected_domains_per_port
        {
            return Err(CoreError::PolicyFull);
        }
        if !(PVID_MIN..=PVID_MAX).contains(&config.pvid) {
            return Err(CoreError::InvalidPolicy);
        }
        let generation = match self.next_generation.checked_add(1) {
            Some(g) => g,
            None => return Err(CoreError::GenerationExhausted),
        };
        self.next_generation = generation;
        let handle = PortHandle { port, generation };
        self.ports.insert(
            port,
            PortState {
                segment,
                generation,
                config,
            },
        );
        self.queues.insert(port, PortQueue::default());
        self.port_counters.insert(port, PortCounters::default());
        if let Some(used) = self.segments.get_mut(&segment) {
            *used += 1;
        }
        self.stats.ports_added = self.stats.ports_added.saturating_add(1);
        Ok(handle)
    }

    /// Remove a port and reclaim its dynamic/static FDB entries and queue.
    /// The generation is not reused for the same id; a later `add_port`
    /// returns a new generation.
    pub fn remove_port(&mut self, handle: PortHandle) -> Result<(), CoreError> {
        let (segment, generation) = self
            .ports
            .get(&handle.port)
            .map(|state| (state.segment, state.generation))
            .ok_or(CoreError::PortNotFound)?;
        if generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        self.ports.remove(&handle.port);
        self.port_counters.remove(&handle.port);
        if let Some(used) = self.segments.get_mut(&segment) {
            *used = used.saturating_sub(1);
        }
        let removed = self.fdb.detach_port(handle.port);
        self.stats.reclaimed_entries = self.stats.reclaimed_entries.saturating_add(removed as u64);
        self.reclaim_queue(handle.port);
        self.stats.ports_removed = self.stats.ports_removed.saturating_add(1);
        Ok(())
    }

    fn reclaim_queue(&mut self, port: PortId) {
        if let Some(q) = self.queues.remove(&port) {
            self.queue_frames = self.queue_frames.saturating_sub(q.frame_count);
            self.queue_bytes = self.queue_bytes.saturating_sub(q.bytes);
            self.stats.reclaimed_queue_frames = self
                .stats
                .reclaimed_queue_frames
                .saturating_add(q.frame_count as u64);
            self.stats.reclaimed_queue_bytes =
                self.stats.reclaimed_queue_bytes.saturating_add(q.bytes);
        }
    }

    fn config_mut_handle(&mut self, handle: PortHandle) -> Result<&mut PortConfig, CoreError> {
        let state = self
            .ports
            .get_mut(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation() {
            return Err(CoreError::StaleHandle);
        }
        Ok(&mut state.config)
    }

    /// Per-port policy setters. The handle must be current (generation
    /// checked) and every add/update is validated against the finite policy
    /// limits; overflow returns `PolicyFull` instead of growing without bound.
    pub fn set_pvid(&mut self, handle: PortHandle, pvid: u16) -> Result<(), CoreError> {
        if !(PVID_MIN..=PVID_MAX).contains(&pvid) {
            return Err(CoreError::InvalidPolicy);
        }
        self.config_mut_handle(handle)?.pvid = pvid;
        Ok(())
    }

    pub fn set_rule_in(&mut self, handle: PortHandle, rule: Rule) -> Result<(), CoreError> {
        let max = self.policy.max_rules_per_port;
        let config = self.config_mut_handle(handle)?;
        if config.rules_in.len() >= max {
            return Err(CoreError::PolicyFull);
        }
        config.rules_in.push(rule);
        Ok(())
    }

    pub fn set_rule_out(&mut self, handle: PortHandle, rule: Rule) -> Result<(), CoreError> {
        let max = self.policy.max_rules_per_port;
        let config = self.config_mut_handle(handle)?;
        if config.rules_out.len() >= max {
            return Err(CoreError::PolicyFull);
        }
        config.rules_out.push(rule);
        Ok(())
    }

    pub fn set_locked(&mut self, handle: PortHandle, locked: bool) -> Result<(), CoreError> {
        self.config_mut_handle(handle)?.locked = locked;
        Ok(())
    }

    pub fn set_block_nonip(&mut self, handle: PortHandle, enabled: bool) -> Result<(), CoreError> {
        self.config_mut_handle(handle)?.block_nonip = enabled;
        Ok(())
    }

    pub fn set_flood_unknown(
        &mut self,
        handle: PortHandle,
        enabled: bool,
    ) -> Result<(), CoreError> {
        self.config_mut_handle(handle)?.flood_unknown = enabled;
        Ok(())
    }

    pub fn set_learning(&mut self, handle: PortHandle, enabled: bool) -> Result<(), CoreError> {
        self.config_mut_handle(handle)?.learning = enabled;
        Ok(())
    }

    pub fn set_source_allow(
        &mut self,
        handle: PortHandle,
        allowed: Option<BTreeSet<Mac>>,
    ) -> Result<(), CoreError> {
        let max = self.policy.max_source_macs_per_port;
        if let Some(allowed) = &allowed {
            if allowed.len() > max {
                return Err(CoreError::PolicyFull);
            }
        }
        self.config_mut_handle(handle)?.source_allow = allowed;
        Ok(())
    }

    pub fn set_running(&mut self, handle: PortHandle, running: bool) -> Result<(), CoreError> {
        self.config_mut_handle(handle)?.running = running;
        Ok(())
    }

    /// Register a PVLAN/protected domain. The port's PVID selects its own
    /// entry; unknown VIDs behave as a primary domain of that VID.
    pub fn add_pvlan(&mut self, vid: u16, primary: u16, kind: PvlanKind) {
        self.pvlans.insert(vid, Pvlan { primary, kind });
    }

    /// Per-port counters, or `None` when the port does not exist.
    pub fn counters(&self, port: PortId) -> Option<PortCounters> {
        self.port_counters.get(&port).copied()
    }

    /// Segment-explicit lookup. Multi-segment callers must pass the segment;
    /// there is deliberately no segment-crossing "first match" convenience.
    pub fn lookup_port(&self, segment: SegmentId, mac: Mac) -> Option<PortId> {
        self.lookup(segment, mac).map(|entry| entry.port)
    }

    /// Read-only observation: is this port id currently owned by the Core
    /// (not detached)? Used by the boundary to distinguish a detached port
    /// from an idle queue without a second port table.
    pub fn is_registered(&self, port: PortId) -> bool {
        self.ports.contains_key(&port)
    }

    /// Read-only observation: the static terminal MACs currently owned by
    /// `port`, read from the single FDB (no second terminal table). An
    /// empty result means the port exists but has no static terminal.
    pub fn static_macs(&self, port: PortId) -> Vec<Mac> {
        self.fdb
            .entries()
            .filter(|(_, entry)| entry.kind == EntryType::Static && entry.port == port)
            .map(|((_segment, mac), _entry)| mac)
            .collect()
    }

    pub fn remove_segment(&mut self, segment: SegmentId) -> Result<(), CoreError> {
        if !self.segments.contains_key(&segment) {
            return Err(CoreError::SegmentNotFound);
        }
        let removed_ports: Vec<PortId> = self
            .ports
            .iter()
            .filter(|(_, state)| state.segment == segment)
            .map(|(port, _)| *port)
            .collect();
        let port_count = removed_ports.len() as u64;
        let removed = self.fdb.remove_segment(segment);
        self.ports.retain(|_, state| state.segment != segment);
        self.port_counters
            .retain(|port, _| !removed_ports.contains(port));
        self.segments.remove(&segment);
        for port in removed_ports {
            self.reclaim_queue(port);
        }
        self.stats.reclaimed_entries = self.stats.reclaimed_entries.saturating_add(removed as u64);
        self.stats.ports_removed = self.stats.ports_removed.saturating_add(port_count);
        Ok(())
    }

    /// Explicit static destination registration. Dynamic learning never
    /// overwrites a static entry. The management handle must be current:
    /// a stale handle (for example after a port id was detached and reused)
    /// is rejected, and only a re-registration on the same current port
    /// generation is idempotent. A different port or a dynamic entry for the
    /// same key is rejected so management moves are never silent.
    pub fn add_static(&mut self, handle: PortHandle, mac: Mac) -> Result<(), CoreError> {
        if mac.is_zero() || mac.is_group() {
            return Err(CoreError::InvalidMac);
        }
        let state = self
            .ports
            .get(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        let segment = state.segment;
        let existing = self.fdb.entry(segment, mac);
        if let Some(existing) = existing {
            // Idempotent only for the same current port. Detach reclaims
            // every entry on a port, so a reused port id with a new
            // generation cannot inherit this static entry.
            if existing.kind == EntryType::Static && existing.port == handle.port {
                return Ok(());
            }
            return Err(CoreError::StaticConflict);
        }
        if self.fdb.len() >= self.policy.max_fdb {
            return Err(CoreError::FdbFull);
        }
        if let Some(limit) = self.policy.max_fdb_per_segment {
            if self.fdb.segment_raw(segment) >= limit {
                return Err(CoreError::SegmentFdbFull);
            }
        }
        let now = self.clock.now();
        match self.fdb.add_static(now, handle.port, segment, mac) {
            Ok(()) => Ok(()),
            Err(FdbError::Eaddrinuse) => Err(CoreError::StaticConflict),
            Err(FdbError::Enospc) => Err(CoreError::FdbFull),
            Err(FdbError::Eaddrnotavail) => Err(CoreError::InvalidMac),
            Err(FdbError::Esrch) => Ok(()), // unreachable: key was absent
        }
    }

    /// Remove one static entry owned by the current port handle. Returns
    /// `Ok(false)` when the key is absent or belongs to another port; the
    /// entry is never silently deleted by a different handle. Removing a
    /// static pin does not require detaching the port.
    pub fn remove_static(&mut self, handle: PortHandle, mac: Mac) -> Result<bool, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        let segment = state.segment;
        match self.fdb.remove_owned(handle.port, segment, mac) {
            Ok(true) => {
                self.stats.reclaimed_entries = self.stats.reclaimed_entries.saturating_add(1);
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(FdbError::Esrch) => Ok(false),
            Err(FdbError::Eaddrnotavail) => Err(CoreError::InvalidMac),
            Err(FdbError::Eaddrinuse) | Err(FdbError::Enospc) => Err(CoreError::StaticConflict),
        }
    }

    /// Remove one dynamic entry owned by the current port handle and
    /// decrement that port's dynamic count and the segment raw count through
    /// the FDB's maintained counters.
    pub fn remove_dynamic(&mut self, handle: PortHandle, mac: Mac) -> Result<bool, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        let segment = state.segment;
        match self.fdb.remove_dynamic_owned(handle.port, segment, mac) {
            Ok(true) => {
                self.stats.reclaimed_entries = self.stats.reclaimed_entries.saturating_add(1);
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(FdbError::Esrch) => Ok(false),
            Err(FdbError::Eaddrnotavail) => Err(CoreError::InvalidMac),
            Err(FdbError::Eaddrinuse) | Err(FdbError::Enospc) => Err(CoreError::StaticConflict),
        }
    }

    /// Remove every dynamic entry owned by the current port handle, keeping
    /// static entries and other ports. Returns the number removed. The FDB's
    /// per-port dynamic count is reset by the same mutation.
    pub fn flush_dynamic(&mut self, handle: PortHandle) -> Result<u32, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        let removed = self.fdb.remove_port_dynamic(handle.port);
        if removed > 0 {
            self.stats.reclaimed_entries =
                self.stats.reclaimed_entries.saturating_add(removed as u64);
        }
        Ok(removed)
    }

    /// Active lookup: the FDB's `active_entry` is the sole judgment; an expired
    /// dynamic entry is not returned. The returned entry is the shared FDB
    /// entry view (port/kind/age), without per-entry generation or hit
    /// counters. Exact `max_age` is still active until `age()` sweeps it.
    pub fn lookup(&self, segment: SegmentId, mac: Mac) -> Option<Entry> {
        self.fdb.active_entry(self.clock.now(), segment, mac)
    }

    fn lookup_active(&self, segment: SegmentId, mac: Mac, now: u64) -> Option<Entry> {
        self.fdb.active_entry(now, segment, mac)
    }

    /// The single ingress path. Resolves the current port generation, validates
    /// the frame, applies per-port ingress policy, learns when the port
    /// enables it, resolves the destination, applies per-egress-port policy,
    /// and enqueues allowed copies with one shared frame allocation in one
    /// pass over the candidate ports. There is no second policy/forward entry
    /// point for an adapter to call and no config clone, per-frame FDB scan,
    /// or candidate re-computation; the only per-frame allocation is the
    /// accepted egress port-id list the adapter needs as the delivery basis.
    pub fn ingress(
        &mut self,
        handle: PortHandle,
        frame: &[u8],
    ) -> Result<IngressDecision, CoreError> {
        let now = self.clock.now();

        // Resolve generation/segment/running without cloning the config.
        let (segment, running) = {
            let state = self
                .ports
                .get(&handle.port)
                .ok_or(CoreError::PortNotFound)?;
            if state.generation != handle.generation() {
                return Err(CoreError::StaleHandle);
            }
            (state.segment, state.config.running)
        };
        if !running {
            return Ok(self.ingress_drop(handle.port(), DropCounter::PortDown, None));
        }
        if frame.len() < ETH_LEN {
            return Err(CoreError::FrameTooSmall);
        }
        if frame.len() > self.policy.max_frame_len {
            return Err(CoreError::FrameTooLarge);
        }

        let parsed = {
            let state = self
                .ports
                .get(&handle.port)
                .ok_or(CoreError::PortNotFound)?;
            if state.generation != handle.generation() {
                return Err(CoreError::StaleHandle);
            }
            parse_veb_frame(frame, &state.config)
        };
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(counter) => return Ok(self.ingress_drop(handle.port(), counter, None)),
        };

        // Ingress policy checks. The config borrow ends before any counter
        // update; one clock read (`now`) serves LOCKED and learning.
        let check: Option<DropCounter> = {
            let state = self
                .ports
                .get(&handle.port)
                .ok_or(CoreError::PortNotFound)?;
            if state.generation != handle.generation() {
                return Err(CoreError::StaleHandle);
            }
            let cfg = &state.config;
            let mut counter: Option<DropCounter> = None;
            // Independent checks in the documented order: reserved destination,
            // the LOCKED verdict for this ingress port, non-IP blocking, ingress
            // rules, and the explicit source allow-list. A LOCKED frame that is
            // legitimately pinned/learned on this port must still be evaluated by
            // the remaining policies; an else-if chain would skip them (review
            // 8275636718, B).
            if is_8021_reserved(parsed.dst) && !cfg.allow_reserved_dst {
                counter = Some(DropCounter::ReservedDst);
            }
            if counter.is_none() && cfg.locked {
                let pinned = matches!(
                    self.lookup_active(segment, parsed.src, now),
                    Some(entry) if entry.port == handle.port()
                );
                if !pinned {
                    counter = Some(DropCounter::Locked);
                }
            }
            if counter.is_none() && cfg.block_nonip && !is_ip_like(parsed.ethertype) {
                counter = Some(DropCounter::BlockNonipIn);
            }
            if counter.is_none()
                && rule_block(
                    &cfg.rules_in,
                    &parsed,
                    frame,
                    parsed.src,
                    parsed.dst,
                    parsed.vid,
                )
            {
                counter = Some(DropCounter::RuleIn);
            }
            if counter.is_none() {
                if let Some(allowed) = &cfg.source_allow {
                    if !allowed.contains(&parsed.src) {
                        counter = Some(DropCounter::SourceDenied);
                    }
                }
            }
            counter
        };
        if let Some(counter) = check {
            return Ok(self.ingress_drop(handle.port(), counter, None));
        }

        let learning_enabled = {
            let state = self
                .ports
                .get(&handle.port)
                .ok_or(CoreError::PortNotFound)?;
            if state.generation != handle.generation() {
                return Err(CoreError::StaleHandle);
            }
            state.config.learning
        };
        let learning = if learning_enabled {
            let ctx = IngressCtx {
                handle,
                src: parsed.src,
                now,
                segment,
            };
            Some(self.learn_internal(&ctx)?)
        } else {
            None
        };

        // A zero/group source is never learned and never delivered. When
        // learning is enabled the decision is reported as NotLearned with the
        // specific reason; when it is disabled the drop counter is the only
        // observable result.
        if matches!(
            learning,
            Some(IngressOutcome::NotLearned {
                reason: SourceReject::ZeroSource | SourceReject::GroupSource,
                ..
            })
        ) {
            return Ok(self.ingress_drop(handle.port(), DropCounter::InvalidSource, learning));
        }
        if parsed.src.is_zero() || parsed.src.is_group() {
            // Learning disabled: no NotLearned decision exists, but the
            // frame must still not be delivered.
            return Ok(self.ingress_drop(handle.port(), DropCounter::InvalidSource, learning));
        }

        // Known unicast is a single port (or hairpin). Broadcast/multicast
        // and unknown unicast are one pass over the port table below, with
        // no candidate/egress Vec and no per-port dedup.
        let known = if parsed.dst.is_zero() || parsed.dst.is_group() {
            None
        } else {
            self.lookup_active(segment, parsed.dst, now)
                .map(|entry| entry.port)
        };
        if let Some(port) = known {
            if port == handle.port() {
                // Hairpin: the owning port is the ingress port. Report the
                // dedicated reason (not a generic no-egress) and count it.
                self.stats.hairpin_dropped = self.stats.hairpin_dropped.saturating_add(1);
                return Ok(IngressDecision {
                    learning,
                    forward: ForwardOutcome {
                        hairpin_dropped: true,
                        ..ForwardOutcome::default()
                    },
                    dropped: Some(DropCounter::Hairpin),
                    egress_ports: Vec::new(),
                    dst_class: Some(DstClass::KnownUnicast),
                });
            }
        }

        // The classification is computed once here, from the same lookup and
        // group bit used for forwarding; the adapter must not re-derive it.
        let dst_class = if parsed.dst.is_group() {
            DstClass::Group
        } else if known.is_some() {
            DstClass::KnownUnicast
        } else {
            DstClass::UnknownUnicast
        };

        let ingress_cfg = {
            let state = self
                .ports
                .get(&handle.port)
                .ok_or(CoreError::PortNotFound)?;
            if state.generation != handle.generation() {
                return Err(CoreError::StaleHandle);
            }
            &state.config
        };
        let ingress_pvlan = pvlan_for(&self.pvlans, ingress_cfg.pvid);

        // Disjoint field borrows: immutable port configs/pvlans/policy and
        // mutable counters/queues/stats. One pass over the port table per
        // frame; no config clone, no per-frame Vec, no dedup scan.
        let ports = &self.ports;
        let counters = &mut self.port_counters;
        let queues = &mut self.queues;
        let queue_frames = &mut self.queue_frames;
        let queue_bytes = &mut self.queue_bytes;
        let stats = &mut self.stats;
        let pvlans = &self.pvlans;
        let policy = self.policy;

        let mut considered: u32 = 0;
        let mut policy_allowed: u32 = 0;
        let mut accepted: u32 = 0;
        let mut queue_full: u32 = 0;
        let mut last_drop: Option<DropCounter> = None;
        let mut owned: Option<Arc<[u8]>> = None;
        // Ports that accepted a copy, in ascending port-id order (the port
        // table is scanned in that order). The adapter uses this list as the
        // delivery basis and does not re-derive egress candidates.
        let mut egress_ports: Vec<u32> = Vec::new();

        let mut consider = |tp: PortId, tp_cfg: &PortConfig| {
            considered += 1;
            match dispatch_candidate(
                handle.port(),
                ingress_cfg,
                ingress_pvlan,
                tp,
                tp_cfg,
                pvlans,
                &parsed,
                frame,
                queues,
                counters,
                queue_frames,
                queue_bytes,
                stats,
                &policy,
                &mut owned,
            ) {
                DispatchOutcome::Delivered => {
                    policy_allowed += 1;
                    accepted += 1;
                    egress_ports.push(tp.0);
                }
                DispatchOutcome::QueueFull => {
                    policy_allowed += 1;
                    queue_full += 1;
                }
                DispatchOutcome::PolicyDenied(counter) => {
                    last_drop = Some(counter);
                }
            }
        };

        match known {
            Some(port) => {
                let tp_cfg = &ports.get(&port).ok_or(CoreError::PortNotFound)?.config;
                consider(port, tp_cfg);
            }
            None => {
                if !parsed.dst.is_zero() {
                    for (tp, state) in ports.iter() {
                        let tp = *tp;
                        if tp == handle.port() {
                            continue;
                        }
                        if state.segment != segment || !state.config.running {
                            continue;
                        }
                        if parsed.dst.is_group() {
                            // Broadcast/multicast: every other running port in
                            // the ingress segment.
                        } else if !state.config.flood_unknown {
                            // Unknown unicast: only flood-enabled ports.
                            continue;
                        }
                        consider(tp, &state.config);
                    }
                }
            }
        }

        drop(consider);

        if queue_full > 0 {
            stats.queue_drop_copies = stats.queue_drop_copies.saturating_add(queue_full as u64);
        }
        let forward = if considered == 0 || policy_allowed == 0 {
            ForwardOutcome {
                no_egress: true,
                ..ForwardOutcome::default()
            }
        } else if accepted == 0 {
            stats.frame_dropped_all_copies = stats.frame_dropped_all_copies.saturating_add(1);
            ForwardOutcome {
                egress_ports: policy_allowed,
                accepted_copies: 0,
                dropped_copies: queue_full,
                no_egress: false,
                all_copies_dropped: true,
                ..ForwardOutcome::default()
            }
        } else {
            ForwardOutcome {
                egress_ports: policy_allowed,
                accepted_copies: accepted,
                dropped_copies: queue_full,
                no_egress: false,
                all_copies_dropped: false,
                ..ForwardOutcome::default()
            }
        };
        let dropped = if considered == 0 || policy_allowed == 0 {
            Some(last_drop.unwrap_or(DropCounter::UnknownNoFlood))
        } else {
            None
        };
        Ok(IngressDecision {
            learning,
            forward,
            dropped,
            egress_ports,
            dst_class: Some(dst_class),
        })
    }

    /// Diagnostic/test wrapper around the single ingress path: returns only the
    /// learning decision and still performs the same forwarding. It is
    /// `pub(crate)` so the product adapter entry point remains [`Core::ingress`]
    /// (which reports the full forwarding result) and external callers cannot
    /// drop the delivery half by accident.
    #[cfg(test)]
    pub(crate) fn ingress_learn(
        &mut self,
        handle: PortHandle,
        frame: &[u8],
    ) -> Result<IngressOutcome, CoreError> {
        self.ingress(handle, frame)?
            .learning
            .ok_or(CoreError::LearningDisabled)
    }

    /// Same decision as [`Core::ingress`] in the report shape, so callers that
    /// only need learning/forward separation do not fork the path.
    pub fn ingress_report(
        &mut self,
        handle: PortHandle,
        frame: &[u8],
    ) -> Result<IngressReport, CoreError> {
        let decision = self.ingress(handle, frame)?;
        Ok(IngressReport {
            learning: decision.learning,
            forward: decision.forward,
        })
    }

    fn ingress_drop(
        &mut self,
        port: PortId,
        counter: DropCounter,
        learning: Option<IngressOutcome>,
    ) -> IngressDecision {
        if let Some(counters) = self.port_counters.get_mut(&port) {
            counters.bump(counter);
        }
        IngressDecision {
            learning,
            forward: ForwardOutcome {
                no_egress: true,
                ..ForwardOutcome::default()
            },
            dropped: Some(counter),
            egress_ports: Vec::new(),
            dst_class: None,
        }
    }

    fn learn_internal(&mut self, ctx: &IngressCtx) -> Result<IngressOutcome, CoreError> {
        let handle = ctx.handle;
        let segment = ctx.segment;
        let src = ctx.src;
        let now = ctx.now;

        if src.is_zero() {
            self.stats.not_learned_source = self.stats.not_learned_source.saturating_add(1);
            self.stats.invalid_source_dropped = self.stats.invalid_source_dropped.saturating_add(1);
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::ZeroSource,
            });
        }
        if src.is_group() {
            self.stats.not_learned_source = self.stats.not_learned_source.saturating_add(1);
            self.stats.invalid_source_dropped = self.stats.invalid_source_dropped.saturating_add(1);
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::GroupSource,
            });
        }

        let existing = self.fdb.entry(segment, src);
        let learning = if let Some(existing) = existing {
            if existing.kind == EntryType::Static {
                self.stats.static_blocked = self.stats.static_blocked.saturating_add(1);
                IngressOutcome::StaticProtected { mac: src }
            } else if existing.port == handle.port {
                // Same-port refresh, even when the raw entry is past max_age:
                // the C map updates the age instead of deleting/re-creating.
                match self.fdb.map(now, handle.port, segment, src) {
                    MapOutcome::Refreshed => {
                        self.stats.refreshed = self.stats.refreshed.saturating_add(1);
                        IngressOutcome::Learned {
                            mac: src,
                            port: handle.port,
                            generation: handle.generation,
                            action: LearnAction::Refreshed,
                        }
                    }
                    MapOutcome::Moved => {
                        self.stats.moved = self.stats.moved.saturating_add(1);
                        IngressOutcome::Learned {
                            mac: src,
                            port: handle.port,
                            generation: handle.generation,
                            action: LearnAction::Moved,
                        }
                    }
                    _ => unreachable!("existing key must refresh or move"),
                }
            } else {
                // Move: the destination must have room for one more dynamic
                // MAC. A full destination rejects without touching the old
                // entry or either counter. The FDB already contains the key,
                // so global FDB capacity does not block a legitimate move.
                let destination_has_room = match self.policy.max_macs_per_port {
                    Some(limit) => self.fdb.port_dynamic_raw(handle.port) < limit,
                    None => true,
                };
                if !destination_has_room {
                    self.stats.dropped_mac_limit = self.stats.dropped_mac_limit.saturating_add(1);
                    IngressOutcome::NotLearned {
                        mac: src,
                        reason: SourceReject::MacLimitPerPort,
                    }
                } else {
                    match self.fdb.map(now, handle.port, segment, src) {
                        MapOutcome::Moved => {
                            self.stats.moved = self.stats.moved.saturating_add(1);
                            IngressOutcome::Learned {
                                mac: src,
                                port: handle.port,
                                generation: handle.generation,
                                action: LearnAction::Moved,
                            }
                        }
                        MapOutcome::Refreshed => {
                            self.stats.refreshed = self.stats.refreshed.saturating_add(1);
                            IngressOutcome::Learned {
                                mac: src,
                                port: handle.port,
                                generation: handle.generation,
                                action: LearnAction::Refreshed,
                            }
                        }
                        _ => unreachable!("existing key must refresh or move"),
                    }
                }
            }
        } else {
            self.learn_new(segment, src, handle, now)
        };
        Ok(learning)
    }

    /// Add a new dynamic entry. Capacity is the raw FDB view: expired dynamic
    /// entries still occupy a slot until `expire` or an ingress refresh/move
    /// reclaims them. At a full raw boundary this returns FdbFull instead of
    /// evicting live entries; the owner must call `expire` on its schedule
    /// (or batch-expire before learning) when capacity is required. Snapshot
    /// exposes raw/expired/active separately so the constraint is not hidden.
    fn learn_new(
        &mut self,
        segment: SegmentId,
        mac: Mac,
        handle: PortHandle,
        now: u64,
    ) -> IngressOutcome {
        if self.fdb.len() >= self.policy.max_fdb {
            self.stats.dropped_full = self.stats.dropped_full.saturating_add(1);
            return IngressOutcome::NotLearned {
                mac,
                reason: SourceReject::FdbFull,
            };
        }
        if let Some(limit) = self.policy.max_fdb_per_segment {
            if self.fdb.segment_raw(segment) >= limit {
                self.stats.dropped_segment_full = self.stats.dropped_segment_full.saturating_add(1);
                return IngressOutcome::NotLearned {
                    mac,
                    reason: SourceReject::SegmentFdbFull,
                };
            }
        }
        if let Some(limit) = self.policy.max_macs_per_port {
            if self.fdb.port_dynamic_raw(handle.port) >= limit {
                self.stats.dropped_mac_limit = self.stats.dropped_mac_limit.saturating_add(1);
                return IngressOutcome::NotLearned {
                    mac,
                    reason: SourceReject::MacLimitPerPort,
                };
            }
        }
        match self.fdb.map(now, handle.port, segment, mac) {
            MapOutcome::Created => {
                self.stats.learned = self.stats.learned.saturating_add(1);
                IngressOutcome::Learned {
                    mac,
                    port: handle.port,
                    generation: handle.generation,
                    action: LearnAction::Added,
                }
            }
            _ => unreachable!("capacity checked before Fdb::map"),
        }
    }

    /// Remove one queued frame and hand ownership to the adapter. The port
    /// generation must still be current; an old handle never drains a queue.
    pub fn dequeue(&mut self, handle: PortHandle) -> Result<Option<QueuedFrame>, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        let Some(q) = self.queues.get_mut(&handle.port) else {
            return Err(CoreError::PortNotFound);
        };
        match q.frames.pop_front() {
            Some(frame) => {
                let len = frame.len() as u64;
                q.frame_count = q.frame_count.saturating_sub(1);
                q.bytes = q.bytes.saturating_sub(len);
                self.queue_frames = self.queue_frames.saturating_sub(1);
                self.queue_bytes = self.queue_bytes.saturating_sub(len);
                self.stats.frames_dequeued = self.stats.frames_dequeued.saturating_add(1);
                self.stats.bytes_dequeued = self.stats.bytes_dequeued.saturating_add(len);
                Ok(Some(QueuedFrame {
                    port: handle.port,
                    frame,
                }))
            }
            None => Ok(None),
        }
    }

    /// Remove dynamic entries older than or equal to the timeout using the
    /// injected clock. One FDB scan collects expirations and decrements the
    /// per-port and per-segment counters incrementally; there is no second
    /// per-port rescan.
    pub fn expire(&mut self) -> usize {
        let now = self.clock.now();
        let removed = self.fdb.age(now);
        if removed > 0 {
            self.stats.expired = self.stats.expired.saturating_add(removed as u64);
        }
        removed as usize
    }

    pub fn snapshot(&self) -> Snapshot {
        let now = self.clock.now();
        let mut dynamic_entries = 0u32;
        let mut static_entries = 0u32;
        let mut expired_entries = 0u32;
        let mut active_per_port: BTreeMap<PortId, u32> =
            self.ports.keys().copied().map(|p| (p, 0)).collect();
        let mut allocated_per_port: BTreeMap<PortId, u32> =
            self.ports.keys().copied().map(|p| (p, 0)).collect();
        for (key, entry) in self.fdb.entries() {
            match entry.kind {
                EntryType::Static => static_entries += 1,
                EntryType::Dynamic => {
                    if let Some(count) = allocated_per_port.get_mut(&entry.port) {
                        *count = count.saturating_add(1);
                    } else {
                        allocated_per_port.insert(entry.port, 1);
                    }
                    if self.fdb.active_entry(now, key.0, key.1).is_some() {
                        dynamic_entries += 1;
                        if let Some(count) = active_per_port.get_mut(&entry.port) {
                            *count = count.saturating_add(1);
                        } else {
                            active_per_port.insert(entry.port, 1);
                        }
                    } else {
                        expired_entries += 1;
                    }
                }
            }
        }
        let mut port_queue_frames: BTreeMap<PortId, u32> = BTreeMap::new();
        let mut port_queue_bytes: BTreeMap<PortId, u64> = BTreeMap::new();
        for (&port, q) in &self.queues {
            port_queue_frames.insert(port, q.frame_count);
            port_queue_bytes.insert(port, q.bytes);
        }
        Snapshot {
            segments: self.segments.len() as u32,
            ports: self.ports.len() as u32,
            fdb_entries: dynamic_entries + static_entries,
            fdb_raw_entries: self.fdb.len(),
            expired_entries,
            dynamic_entries,
            static_entries,
            dynamic_macs_per_port: active_per_port,
            allocated_dynamic_macs_per_port: allocated_per_port,
            fdb_entries_per_segment: self.fdb.segment_raw_map().clone(),
            queue_frames: self.queue_frames,
            queue_bytes: self.queue_bytes,
            port_queue_frames,
            port_queue_bytes,
            stats: self.stats,
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac(n: u8) -> Mac {
        Mac([0x02, 0, 0, 0, 0, n])
    }

    fn frame(src: [u8; 6], dst: [u8; 6]) -> Vec<u8> {
        let mut f = Vec::with_capacity(ETH_LEN);
        f.extend_from_slice(&dst);
        f.extend_from_slice(&src);
        f.extend_from_slice(&0x0800u16.to_be_bytes());
        f
    }

    fn frame_payload(src: [u8; 6], dst: [u8; 6], payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(ETH_LEN + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&src);
        f.extend_from_slice(&0x0800u16.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    fn dequeue_owned(c: &mut Core, h: PortHandle) -> Option<Vec<u8>> {
        c.dequeue(h).ok().flatten().map(|q| q.frame.to_vec())
    }

    fn drain_both(c: &mut Core, h1: PortHandle, h2: PortHandle) {
        // Drain whatever the two learning broadcasts queued, in any order.
        for _ in 0..2 {
            let mut progressed = false;
            if dequeue_owned(&mut *c, h1).is_some() {
                progressed = true;
            }
            if dequeue_owned(&mut *c, h2).is_some() {
                progressed = true;
            }
            if !progressed {
                break;
            }
        }
    }

    /// Learn one source on `src_h` with a static unicast destination on
    /// `dst_h`, then drain the resulting copy so queue counts do not obscure
    /// FDB assertions.
    fn learn_via_static(c: &mut Core, src_h: PortHandle, dst_h: PortHandle, src: Mac, dst: Mac) {
        c.ingress_learn(src_h, &frame(src.0, dst.0)).unwrap();
        while dequeue_owned(c, dst_h).is_some() {}
    }

    /// Learn one source on `src_h` with a broadcast destination (flooded to
    /// `dst_h`), draining the copy so queue counts do not obscure FDB
    /// assertions. Leaves no static entry behind.
    fn learn_broadcast(c: &mut Core, src_h: PortHandle, dst_h: PortHandle, src: Mac) {
        c.ingress_learn(src_h, &frame(src.0, Mac::BROADCAST.0))
            .unwrap();
        while dequeue_owned(c, dst_h).is_some() {}
    }

    fn policy(max_fdb: u32, max_macs_per_port: Option<u32>) -> Policy {
        Policy {
            max_segments: 8,
            max_ports: 8,
            max_ports_per_segment: None,
            max_rules_per_port: 8,
            max_source_macs_per_port: 16,
            max_protected_domains_per_port: 8,
            max_fdb,
            max_macs_per_port,
            max_fdb_per_segment: None,
            dynamic_timeout: 60,
            max_frame_len: 1514,
            per_port_max_frames: 64,
            per_port_max_bytes: 65536,
            global_max_frames: 256,
            global_max_bytes: 1048576,
        }
    }

    fn core(p: Policy) -> (Core, Arc<VirtualClock>) {
        let clock = Arc::new(VirtualClock::new());
        let c = Core::new(p, clock.clone() as Arc<dyn Clock>).expect("test policy");
        (c, clock)
    }

    #[test]
    fn r3a_ports_without_mac_and_multiple_macs_on_one_port() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert_eq!(c.snapshot().ports, 2);
        for i in 1..=5u8 {
            assert!(matches!(
                c.ingress_learn(h1, &frame(mac(i).0, [0xff; 6])).unwrap(),
                IngressOutcome::Learned {
                    action: LearnAction::Added,
                    ..
                }
            ));
        }
        for i in 11..=13u8 {
            assert!(matches!(
                c.ingress_learn(h2, &frame(mac(i).0, [0xff; 6])).unwrap(),
                IngressOutcome::Learned { .. }
            ));
        }
        let s = c.snapshot();
        assert_eq!(s.ports, 2);
        assert_eq!(s.fdb_entries, 8);
        assert_eq!(s.dynamic_entries, 8);
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(1)), Some(&5));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(2)), Some(&3));
    }

    #[test]
    fn r3a_same_mac_in_different_segments_is_independent() {
        let (mut c, clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(2)).unwrap();
        let m = mac(0x2a);
        assert!(matches!(
            c.ingress_learn(h1, &frame(m.0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame(m.0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.lookup(SegmentId(1), m).unwrap().port, PortId(1));
        assert_eq!(c.lookup(SegmentId(2), m).unwrap().port, PortId(2));
        clock.advance(61);
        assert_eq!(c.expire(), 2);
        assert_eq!(c.snapshot().fdb_entries, 0);
    }

    #[test]
    fn r3a_refresh_move_and_full_rejection_keep_existing() {
        let (mut c, _clock) = core(policy(4, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        for i in 1..=4u8 {
            assert!(matches!(
                c.ingress_learn(h1, &frame(mac(i).0, [0xff; 6])).unwrap(),
                IngressOutcome::Learned { .. }
            ));
        }
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(9).0, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::FdbFull,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_entries, 4);
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(3).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.lookup(SegmentId(1), mac(3)).unwrap().port, PortId(2));
        let s = c.snapshot();
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(1)), Some(&3));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(2)), Some(&1));
        assert_eq!(s.fdb_entries, 4);
    }

    #[test]
    fn r3a_static_pin_survives_and_port_limit_covers_dynamic_only() {
        let (mut c, _clock) = core(policy(8, Some(2)));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        c.add_static(h1, mac(0x30)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(0x30).0, [0xff; 6])).unwrap(),
            IngressOutcome::StaticProtected { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(3).0, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::MacLimitPerPort,
                ..
            }
        ));
        c.add_static(h1, mac(0x31)).unwrap();
        assert_eq!(c.snapshot().static_entries, 2);
        assert_eq!(c.snapshot().dynamic_entries, 2);
        c.add_static(h1, mac(0x30)).unwrap();
        assert_eq!(
            c.add_static(h1, mac(1)).unwrap_err(),
            CoreError::StaticConflict
        );
    }

    #[test]
    fn r3a_expiry_boundary_and_static_survives() {
        let (mut c, clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h = c.add_port(PortId(1), SegmentId(1)).unwrap();
        c.add_static(h, mac(0x40)).unwrap();
        assert!(matches!(
            c.ingress_learn(h, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        clock.advance(59);
        assert_eq!(c.expire(), 0);
        assert!(c.lookup(SegmentId(1), mac(1)).is_some());
        clock.advance(1);
        assert_eq!(c.expire(), 1);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        assert!(c.lookup(SegmentId(1), mac(0x40)).is_some());
    }

    #[test]
    fn r3a_detach_reclaims_fdb_and_old_handle_is_stale() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().fdb_entries, 1);
        c.remove_port(h1).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(c.snapshot().stats.reclaimed_entries, 1);
        let h2 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert_ne!(h1.generation(), h2.generation());
        assert_eq!(
            c.ingress_learn(h1, &frame(mac(2).0, [0xff; 6]))
                .unwrap_err(),
            CoreError::StaleHandle
        );
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.lookup(SegmentId(1), mac(2)).unwrap().port, h2.port);
    }

    #[test]
    fn r3a_segment_detach_reclaims_only_that_segment() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(2)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        c.remove_segment(SegmentId(1)).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 1);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        assert!(c.lookup(SegmentId(2), mac(2)).is_some());
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(3).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
    }

    #[test]
    fn r3a_finite_caps_reject_then_reclaim() {
        let p = Policy {
            max_segments: 2,
            max_ports: 2,
            max_ports_per_segment: None,
            max_rules_per_port: 8,
            max_source_macs_per_port: 16,
            max_protected_domains_per_port: 8,
            max_fdb: 16,
            max_macs_per_port: None,
            max_fdb_per_segment: None,
            dynamic_timeout: 60,
            max_frame_len: 1514,
            per_port_max_frames: 64,
            per_port_max_bytes: 65536,
            global_max_frames: 256,
            global_max_bytes: 1048576,
        };
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert_eq!(
            c.add_port(PortId(3), SegmentId(1)).unwrap_err(),
            CoreError::PortFull
        );
        assert_eq!(
            c.add_segment(SegmentId(3)).unwrap_err(),
            CoreError::SegmentFull
        );
        c.remove_port(h2).unwrap();
        assert_eq!(h1.port(), PortId(1));
        assert_eq!(
            c.add_port(PortId(3), SegmentId(1)).unwrap().port(),
            PortId(3)
        );
        assert_eq!(c.snapshot().ports, 2);
        assert_eq!(
            c.add_port(PortId(0), SegmentId(1)).unwrap_err(),
            CoreError::InvalidPortId
        );
        assert_eq!(
            c.add_segment(SegmentId(0)).unwrap_err(),
            CoreError::InvalidSegmentId
        );
        assert_eq!(
            c.add_port(PortId(9), SegmentId(9)).unwrap_err(),
            CoreError::SegmentNotFound
        );
    }

    #[test]
    fn r3a_frame_validation_and_source_reject() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert_eq!(
            c.ingress_learn(h, &[0u8; 13]).unwrap_err(),
            CoreError::FrameTooSmall
        );
        assert!(matches!(
            c.ingress_learn(h, &frame([0u8; 6], [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::ZeroSource,
                ..
            }
        ));
        let mut group = [0x01u8; 6];
        group[5] = 0x09;
        assert!(matches!(
            c.ingress_learn(h, &frame(group, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::GroupSource,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(c.snapshot().stats.not_learned_source, 2);
    }

    #[test]
    fn r3a_invalid_source_is_not_forwarded() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        // Learn mac(2) on h2 with a normal broadcast from h2.
        c.ingress_learn(h2, &frame_payload(mac(2).0, mac(3).0, b"learn"))
            .unwrap();
        assert!(dequeue_owned(&mut c, h1).is_some());

        // A zero source must not learn and must not deliver to the known
        // destination; the old unconditional forward was the defect.
        let report = c
            .ingress_report(
                h1,
                &frame_payload([0x00, 0, 0, 0, 0, 0], mac(2).0, b"invalid"),
            )
            .unwrap();
        assert!(matches!(
            report.learning.unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::ZeroSource,
                ..
            }
        ));
        assert!(report.forward.no_egress);
        assert_eq!(report.forward.accepted_copies, 0);
        assert!(dequeue_owned(&mut c, h2).is_none());
        assert_eq!(c.snapshot().stats.invalid_source_dropped, 1);

        // Group source is likewise dropped without delivery.
        let group = [0x01u8, 0, 0, 0, 0, 0x09];
        let report = c
            .ingress_report(h1, &frame_payload(group, mac(2).0, b"invalid-group"))
            .unwrap();
        assert!(matches!(
            report.learning.unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::GroupSource,
                ..
            }
        ));
        assert!(report.forward.no_egress);
        assert!(dequeue_owned(&mut c, h2).is_none());
        assert_eq!(c.snapshot().stats.invalid_source_dropped, 2);
    }

    #[test]
    fn r3b_move_rejected_when_destination_full_and_state_preserved() {
        let (mut c, clock) = core(policy(16, Some(1)));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        // P2 is full: moving mac(1) there must be rejected without changing
        // the old entry or either per-port counter.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(1).0, mac(2).0, b"x"))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::MacLimitPerPort,
                ..
            }
        ));
        let s = c.snapshot();
        assert_eq!(c.lookup(SegmentId(1), mac(1)).unwrap().port, PortId(1));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(1)), Some(&1));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(2)), Some(&1));
        // A same-port refresh is allowed even when the port is full.
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"refresh"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        // Expire only mac(2) by advancing past its age while refreshing
        // mac(1) first so it stays active.
        clock.advance(1);
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"refresh2"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        clock.advance(59);
        assert_eq!(c.expire(), 1);
        assert_eq!(c.snapshot().dynamic_macs_per_port.get(&PortId(2)), Some(&0));
        // Now the move into the freed port succeeds.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(1).0, mac(2).0, b"moved"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.lookup(SegmentId(1), mac(1)).unwrap().port, PortId(2));
        let s = c.snapshot();
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(1)), Some(&0));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(2)), Some(&1));
    }

    #[test]
    fn r3b_move_allowed_when_global_fdb_full_for_existing_entry() {
        let (mut c, _clock) = core(policy(2, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().fdb_entries, 2);
        // Moving an existing key does not allocate a new FDB slot.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(1).0, mac(2).0, b"move"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.lookup(SegmentId(1), mac(1)).unwrap().port, PortId(2));
        assert_eq!(c.snapshot().fdb_entries, 2);
    }

    #[test]
    fn r3b_expiry_resets_all_port_counters_and_allows_relearn() {
        let (mut c, clock) = core(policy(16, Some(1)));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        clock.advance(61);
        assert_eq!(c.expire(), 2);
        let s = c.snapshot();
        assert_eq!(s.fdb_entries, 0);
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(1)), Some(&0));
        assert_eq!(s.dynamic_macs_per_port.get(&PortId(2)), Some(&0));
        // Relearn on a port whose counter used to be stale.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(3).0, [0xff; 6], b"c"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().dynamic_macs_per_port.get(&PortId(2)), Some(&1));
        assert_eq!(c.snapshot().dynamic_macs_per_port.get(&PortId(1)), Some(&0));
    }

    #[test]
    fn r3b_lookup_and_forward_treat_expired_as_unknown() {
        let (mut c, clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        clock.advance(59);
        assert!(c.lookup(SegmentId(1), mac(1)).is_some());
        clock.advance(1);
        // Exact max_age before the periodic sweep is still known (Fdb uses
        // `> max_age`); only after age() at the same time is it unknown.
        assert!(c.lookup(SegmentId(1), mac(1)).is_some());
        assert_eq!(c.expire(), 1);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        // Expired destination is unknown: flood from P2 to P1 (not a P2 copy).
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, mac(1).0, b"expired-dst"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        let q = dequeue_owned(&mut c, h1).expect("flooded to P1");
        assert_eq!(&q[0..6], mac(1).0);
        assert_eq!(&q[6..12], mac(2).0);
        assert_eq!(c.lookup(SegmentId(1), mac(2)).unwrap().port, PortId(2));
    }

    #[test]
    fn r3b_system_clock_is_monotonic_elapsed_not_epoch() {
        let clock = SystemClock::new();
        let a = clock.now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let b = clock.now();
        assert!(b >= a);
        // The clock is seconds since core creation, so it stays small even
        // though the Unix epoch is huge.
        assert!(b < 10_000_000);
    }

    #[test]
    fn r3b_add_static_idempotent_only_for_same_port() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(h1, mac(0x30)).unwrap();
        c.add_static(h1, mac(0x30)).unwrap();
        assert_eq!(
            c.add_static(h2, mac(0x30)).unwrap_err(),
            CoreError::StaticConflict
        );
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(1));
        // Detach reclaims the static entry; a new generation on P2 may use it.
        c.remove_port(h1).unwrap();
        c.add_static(h2, mac(0x30)).unwrap();
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(2));
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(2));
        let _ = h2;
    }

    #[test]
    fn r3b_known_unicast_single_copy_and_no_hairpin() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a1"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"b2"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        // A -> B from P1: exactly one copy to P2, none to P1.
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"payload"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        let q = dequeue_owned(&mut c, h2).expect("one copy to P2");
        assert_eq!(&q[0..6], mac(2).0);
        assert_eq!(&q[6..12], mac(1).0);
        assert_eq!(q.len(), 14 + 7);
        assert!(dequeue_owned(&mut c, h1).is_none());
        // B -> A from P2: one copy to P1.
        c.ingress_learn(h2, &frame_payload(mac(2).0, mac(1).0, b"back"))
            .unwrap();
        let q = dequeue_owned(&mut c, h1).expect("one copy to P1");
        assert_eq!(&q[0..6], mac(1).0);
        // A -> A from P1: hairpin dropped, no queue.
        let before = c.snapshot().queue_frames;
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(1).0, b"self"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, before);
        assert_eq!(c.snapshot().stats.hairpin_dropped, 1);
    }

    #[test]
    fn r3b_unknown_and_broadcast_flood_one_copy_per_other_port() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        // Unknown unicast from P1 -> P2 and P3, one copy each, never P1.
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(9).0, b"u"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        let q2 = dequeue_owned(&mut c, h2).expect("P2 copy");
        let q3 = dequeue_owned(&mut c, h3).expect("P3 copy");
        assert_eq!(&q2[0..6], mac(9).0);
        assert_eq!(&q3[0..6], mac(9).0);
        assert!(dequeue_owned(&mut c, h1).is_none());
        // Broadcast from P2 -> P1 and P3.
        c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"bc"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        let q1 = dequeue_owned(&mut c, h1).expect("P1 broadcast copy");
        let q3b = dequeue_owned(&mut c, h3).expect("P3 broadcast copy");
        assert_eq!(&q1[0..6], &[0xff; 6]);
        assert_eq!(&q3b[0..6], &[0xff; 6]);
        assert!(dequeue_owned(&mut c, h2).is_none());
    }

    #[test]
    fn r3b_never_delivers_across_segments() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(2)).unwrap();
        // Learn A only in segment 2.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        // The only other segment-2 port is none, so the broadcast produced
        // no queue; the entry is still learned.
        assert_eq!(c.snapshot().queue_frames, 0);
        assert_eq!(c.lookup(SegmentId(2), mac(1)).unwrap().port, PortId(2));
        // From segment 1, A is unknown: flood within segment 1 only (P3),
        // never to the segment-2 port.
        c.ingress_learn(h1, &frame_payload(mac(2).0, mac(1).0, b"x"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        let q = dequeue_owned(&mut c, h3).expect("segment-1 flood copy");
        assert_eq!(&q[0..6], mac(1).0);
        assert!(dequeue_owned(&mut c, h2).is_none());
    }

    #[test]
    fn r3b_mac_move_forwards_to_new_port_only() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        // Clear all broadcast copies from every port before the move check.
        while dequeue_owned(&mut c, h1).is_some() {}
        while dequeue_owned(&mut c, h2).is_some() {}
        while dequeue_owned(&mut c, h3).is_some() {}
        assert_eq!(c.snapshot().queue_frames, 0);
        // Move A to P2 by sending it out of P2 toward known B on P2.
        assert!(matches!(
            c.ingress_learn(h2, &frame_payload(mac(1).0, mac(2).0, b"move"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        while dequeue_owned(&mut c, h2).is_some() {}
        assert_eq!(c.snapshot().queue_frames, 0);
        // After the move, dst A from P1 goes to P2 only.
        c.ingress_learn(h1, &frame_payload(mac(3).0, mac(1).0, b"to-a"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        let q = dequeue_owned(&mut c, h2).expect("copy to new port");
        assert_eq!(&q[0..6], mac(1).0);
        assert!(dequeue_owned(&mut c, h1).is_none());
        assert!(dequeue_owned(&mut c, h3).is_none());
    }

    #[test]
    fn r3b_per_port_frame_cap_drops_only_full_port() {
        let mut p = policy(64, None);
        p.per_port_max_frames = 2;
        p.global_max_frames = 1024;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let _h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        c.add_static(_h2, mac(2)).unwrap();
        c.add_static(_h3, mac(3)).unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"1"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"2"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(3).0, b"3"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(2)), Some(&2));
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(3)), Some(&1));
        // Unknown dst floods: P2 is full and drops only its copy, P3 accepts.
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(9).0, b"flood"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(2)), Some(&2));
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(3)), Some(&2));
        assert_eq!(c.snapshot().stats.queue_drop_copies, 1);
    }

    #[test]
    fn r3b_per_port_byte_cap_drops_only_full_port() {
        let mut p = policy(64, None);
        p.per_port_max_bytes = 24;
        p.global_max_bytes = 1048576;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let _h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        c.add_static(_h2, mac(2)).unwrap();
        c.add_static(_h3, mac(3)).unwrap();
        // Fill P2 with one 16-byte frame (14 + 2).
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"12"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_bytes.get(&PortId(2)), Some(&16));
        // A 24-byte flooded frame: P2 exceeds its byte budget, P3 does not.
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(9).0, &[7u8; 10]))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(2)), Some(&1));
        assert_eq!(c.snapshot().port_queue_bytes.get(&PortId(2)), Some(&16));
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(3)), Some(&1));
        assert_eq!(c.snapshot().port_queue_bytes.get(&PortId(3)), Some(&24));
        assert_eq!(c.snapshot().stats.queue_drop_copies, 1);
    }

    #[test]
    fn r3b_global_frame_cap_drops_when_global_full() {
        let mut p = policy(64, None);
        p.global_max_frames = 2;
        p.per_port_max_frames = 64;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let _h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        c.add_static(_h2, mac(2)).unwrap();
        c.add_static(_h3, mac(3)).unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"1"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(3).0, b"2"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        // A third single copy cannot be accepted globally.
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"3"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        assert_eq!(c.snapshot().stats.frame_dropped_all_copies, 1);
        assert_eq!(c.snapshot().stats.queue_drop_copies, 1);
    }

    #[test]
    fn r3b_max_frame_len_rejected_before_queueing() {
        let mut p = policy(64, None);
        p.max_frame_len = 30;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let _h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(_h2, mac(2)).unwrap();
        let oversized = frame_payload(mac(1).0, mac(2).0, &[9u8; 30]);
        assert_eq!(oversized.len(), 44);
        assert_eq!(
            c.ingress_learn(h1, &oversized).unwrap_err(),
            CoreError::FrameTooLarge
        );
        assert_eq!(c.snapshot().queue_frames, 0);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        // A frame at the limit is accepted.
        let ok = frame_payload(mac(1).0, mac(2).0, &[9u8; 16]);
        assert_eq!(ok.len(), 30);
        c.ingress_learn(h1, &ok).unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
    }

    #[test]
    fn r3b_queue_fifo_order_and_content() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(h2, mac(2)).unwrap();
        for i in 0..4u8 {
            c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, &[i, i + 1, i + 2]))
                .unwrap();
        }
        assert_eq!(c.snapshot().queue_frames, 4);
        for i in 0..4u8 {
            let q = dequeue_owned(&mut c, h2).expect("FIFO copy");
            assert_eq!(&q[0..6], mac(2).0);
            assert_eq!(&q[6..12], mac(1).0);
            assert_eq!(&q[14..], &[i, i + 1, i + 2]);
        }
        assert!(dequeue_owned(&mut c, h2).is_none());
        assert_eq!(c.snapshot().queue_frames, 0);
    }

    #[test]
    fn r3b_stale_dequeue_and_detach_reclaims_queue() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(h2, mac(2)).unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"one"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        assert_eq!(c.snapshot().queue_bytes, 14 + 3);
        c.remove_port(h2).unwrap();
        assert_eq!(c.snapshot().queue_frames, 0);
        assert_eq!(c.snapshot().queue_bytes, 0);
        assert_eq!(c.snapshot().stats.reclaimed_queue_frames, 1);
        assert_eq!(c.snapshot().stats.reclaimed_queue_bytes, 14 + 3);
        assert_eq!(c.dequeue(h2).unwrap_err(), CoreError::PortNotFound);
        // Reusing the id gives a new generation; the old handle is stale.
        let h3 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert_ne!(h2.generation(), h3.generation());
        assert_eq!(c.dequeue(h2).unwrap_err(), CoreError::StaleHandle);
        assert!(dequeue_owned(&mut c, h3).is_none());
    }

    #[test]
    fn r3b_segment_detach_reclaims_queue_and_counts_ports() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let _h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(2)).unwrap();
        let h4 = c.add_port(PortId(4), SegmentId(2)).unwrap();
        c.add_static(_h2, mac(2)).unwrap();
        c.add_static(h3, mac(4)).unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"x"))
            .unwrap();
        c.ingress_learn(h4, &frame_payload(mac(5).0, mac(4).0, b"y"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        c.remove_segment(SegmentId(1)).unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(3)), Some(&1));
        assert_eq!(c.snapshot().stats.ports_removed, 2);
        assert_eq!(c.snapshot().stats.reclaimed_queue_frames, 1);
        assert!(dequeue_owned(&mut c, h3).is_some());
        assert!(dequeue_owned(&mut c, h1).is_none());
        assert!(dequeue_owned(&mut c, h4).is_none());
    }

    #[test]
    fn r3c_global_frame_cap_applies_per_copy_not_per_batch() {
        let mut p = policy(64, None);
        p.global_max_frames = 1;
        p.per_port_max_frames = 64;
        p.global_max_bytes = 1048576;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        let h4 = c.add_port(PortId(4), SegmentId(1)).unwrap();

        // Unknown dst floods to P2/P3/P4 while the global frame budget is
        // one: exactly one copy must be accepted, not all three.
        c.ingress_learn(h1, &frame(mac(1).0, mac(9).0)).unwrap();
        let s = c.snapshot();
        assert_eq!(s.queue_frames, 1);
        assert_eq!(s.stats.queue_drop_copies, 2);
        assert_eq!(s.stats.frame_dropped_all_copies, 0);
        assert_eq!(s.port_queue_frames.values().sum::<u32>(), s.queue_frames);

        let mut accepted = 0;
        for h in [h2, h3, h4] {
            if dequeue_owned(&mut c, h).is_some() {
                accepted += 1;
            }
        }
        assert_eq!(accepted, 1);
        assert_eq!(c.snapshot().queue_frames, 0);

        // The freed global slot is reusable after dequeue.
        c.ingress_learn(h1, &frame(mac(1).0, mac(9).0)).unwrap();
        let s = c.snapshot();
        assert_eq!(s.queue_frames, 1);
        assert_eq!(s.stats.queue_drop_copies, 4);
        assert_eq!(s.port_queue_frames.values().sum::<u32>(), s.queue_frames);
    }

    #[test]
    fn r3c_global_byte_cap_applies_per_copy() {
        let mut p = policy(64, None);
        p.global_max_bytes = 24; // exactly one 24-byte frame
        p.global_max_frames = 1024;
        p.per_port_max_bytes = 1048576;
        p.per_port_max_frames = 1024;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        let h4 = c.add_port(PortId(4), SegmentId(1)).unwrap();

        let f = frame_payload(mac(1).0, mac(9).0, &[7u8; 10]);
        assert_eq!(f.len(), 24);
        c.ingress_learn(h1, &f).unwrap();
        let s = c.snapshot();
        assert_eq!(s.queue_frames, 1);
        assert_eq!(s.queue_bytes, 24);
        assert_eq!(s.stats.queue_drop_copies, 2);
        assert_eq!(s.stats.frame_dropped_all_copies, 0);
        assert_eq!(s.port_queue_bytes.values().sum::<u64>(), s.queue_bytes);

        let mut accepted = 0;
        for h in [h2, h3, h4] {
            if dequeue_owned(&mut c, h).is_some() {
                accepted += 1;
            }
        }
        assert_eq!(accepted, 1);
        assert_eq!(c.snapshot().queue_frames, 0);

        c.ingress_learn(h1, &f).unwrap();
        let s = c.snapshot();
        assert_eq!(s.queue_frames, 1);
        assert_eq!(s.queue_bytes, 24);
        assert_eq!(s.stats.queue_drop_copies, 4);
    }

    #[test]
    fn r3c_ingress_report_separates_learning_and_forward() {
        let mut p = policy(64, None);
        p.global_max_frames = 1;
        p.per_port_max_frames = 64;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        let h4 = c.add_port(PortId(4), SegmentId(1)).unwrap();

        let report = c.ingress_report(h1, &frame(mac(1).0, mac(9).0)).unwrap();
        assert!(matches!(
            report.learning.unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Added,
                ..
            }
        ));
        assert_eq!(report.forward.egress_ports, 3);
        assert_eq!(report.forward.accepted_copies, 1);
        assert_eq!(report.forward.dropped_copies, 2);
        assert!(!report.forward.no_egress);
        assert!(!report.forward.hairpin_dropped);
        assert!(!report.forward.all_copies_dropped);

        // Exactly one of the three egress ports received the frame.
        let mut accepted = 0;
        for h in [h2, h3, h4] {
            if c.dequeue(h).unwrap().is_some() {
                accepted += 1;
            }
        }
        assert_eq!(accepted, 1);
        assert_eq!(c.snapshot().queue_frames, 0);

        // A no-egress frame and a hairpin are reported with their own
        // reasons, not as generic drops.
        let (mut c2, _clock2) = core(policy(64, None));
        c2.add_segment(SegmentId(1)).unwrap();
        let h1b = c2.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2b = c2.add_port(PortId(2), SegmentId(1)).unwrap();
        let report = c2
            .ingress_report(h1b, &frame(mac(1).0, [0, 0, 0, 0, 0, 0]))
            .unwrap();
        assert!(matches!(
            report.learning.unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(report.forward.egress_ports, 0);
        assert_eq!(report.forward.accepted_copies, 0);
        assert!(report.forward.no_egress);
        assert!(!report.forward.all_copies_dropped);

        // Hairpin: the destination is the ingress port itself.
        c2.add_static(h2b, mac(2)).unwrap();
        let report = c2.ingress_report(h2b, &frame(mac(3).0, mac(2).0)).unwrap();
        assert!(matches!(
            report.learning.unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(report.forward.hairpin_dropped);
        assert_eq!(report.forward.accepted_copies, 0);
        assert_eq!(report.forward.egress_ports, 0);
        assert!(!report.forward.no_egress);
    }

    #[test]
    fn r3c_per_port_full_drops_only_that_copy() {
        let mut p = policy(64, None);
        p.per_port_max_frames = 2;
        p.global_max_frames = 1024;
        p.global_max_bytes = 1048576;
        p.per_port_max_bytes = 1048576;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        let _h4 = c.add_port(PortId(4), SegmentId(1)).unwrap();
        c.add_static(h2, mac(2)).unwrap();

        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"12"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"34"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_frames[&PortId(2)], 2);

        // Flood to P2..P4: the full P2 drops only its copy.
        c.ingress_learn(h1, &frame(mac(1).0, mac(9).0)).unwrap();
        let s = c.snapshot();
        assert_eq!(s.port_queue_frames[&PortId(2)], 2);
        assert_eq!(s.port_queue_frames[&PortId(3)], 1);
        assert_eq!(s.port_queue_frames[&PortId(4)], 1);
        assert_eq!(s.queue_frames, 4);
        assert_eq!(s.stats.queue_drop_copies, 1);
        assert_eq!(s.port_queue_frames.values().sum::<u32>(), s.queue_frames);

        // Free P2; a later flood must accept its copy again.
        assert!(dequeue_owned(&mut c, h2).is_some());
        assert!(dequeue_owned(&mut c, h2).is_some());
        let s = c.snapshot();
        assert_eq!(s.port_queue_frames[&PortId(2)], 0);
        assert_eq!(s.queue_frames, 2);
        c.ingress_learn(h1, &frame(mac(1).0, mac(9).0)).unwrap();
        let s = c.snapshot();
        assert_eq!(s.port_queue_frames[&PortId(2)], 1);
        assert_eq!(s.port_queue_frames[&PortId(3)], 2);
        assert_eq!(s.port_queue_frames[&PortId(4)], 2);
        assert_eq!(s.queue_frames, 5);
        assert_eq!(s.stats.queue_drop_copies, 1);
    }

    #[test]
    fn r3c_detach_reclaims_queue_fdb_and_global_counts() {
        let mut p = policy(64, None);
        p.global_max_frames = 1024;
        p.per_port_max_frames = 1024;
        p.global_max_bytes = 1048576;
        p.per_port_max_bytes = 1048576;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();
        c.add_static(h2, mac(2)).unwrap();
        c.add_static(h3, mac(3)).unwrap();

        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"12"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(2).0, b"34"))
            .unwrap();
        c.ingress_learn(h1, &frame_payload(mac(1).0, mac(3).0, b"56"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 3);
        assert_eq!(c.snapshot().queue_bytes, 48);

        // Learn one dynamic entry on P2, then detach P2: queue and FDB
        // entries are reclaimed together and all totals stay consistent.
        c.ingress_learn(h2, &frame(mac(4).0, mac(3).0)).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 4);
        // mac1 dynamic (learned from P1), mac2/mac3 static, mac4 dynamic.
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);

        let before = c.snapshot();
        c.remove_port(h2).unwrap();
        let after = c.snapshot();
        assert_eq!(after.queue_frames, before.queue_frames - 2);
        assert_eq!(after.queue_bytes, before.queue_bytes - 32);
        assert_eq!(after.stats.reclaimed_queue_frames, 2);
        assert_eq!(after.stats.reclaimed_queue_bytes, 32);
        assert_eq!(after.fdb_entries, before.fdb_entries - 2);
        assert_eq!(
            after.fdb_entries_per_segment[&SegmentId(1)],
            before.fdb_entries_per_segment[&SegmentId(1)] - 2
        );
        assert_eq!(after.port_queue_frames.get(&PortId(2)), None);
        assert_eq!(
            after.port_queue_frames.values().sum::<u32>(),
            after.queue_frames
        );
        assert_eq!(
            after.port_queue_bytes.values().sum::<u64>(),
            after.queue_bytes
        );

        while dequeue_owned(&mut c, h3).is_some() {}
        assert_eq!(c.snapshot().queue_frames, 0);
        assert_eq!(c.snapshot().queue_bytes, 0);
    }

    #[test]
    fn r3c_fdb_counts_incremental_move_expiry_and_relearn() {
        let mut p = policy(256, None);
        p.dynamic_timeout = 100;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        for i in 1..=64u8 {
            learn_broadcast(&mut c, h1, h2, mac(i));
        }
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 64);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 0);
        assert_eq!(c.snapshot().fdb_entries, 64);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 64);

        // Moves update old/new port counts without an FDB rescan.
        for i in 1..=10u8 {
            let out = c
                .ingress_learn(h2, &frame(mac(i).0, Mac::BROADCAST.0))
                .unwrap();
            assert!(matches!(
                out,
                IngressOutcome::Learned {
                    action: LearnAction::Moved,
                    ..
                }
            ));
            while dequeue_owned(&mut c, h1).is_some() {}
        }
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 54);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 10);
        assert_eq!(c.snapshot().fdb_entries, 64);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 64);

        // Refreshes do not change counts.
        for i in 11..=15u8 {
            let out = c
                .ingress_learn(h1, &frame(mac(i).0, Mac::BROADCAST.0))
                .unwrap();
            assert!(matches!(
                out,
                IngressOutcome::Learned {
                    action: LearnAction::Refreshed,
                    ..
                }
            ));
            while dequeue_owned(&mut c, h2).is_some() {}
        }
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 54);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 10);

        // Expiry decrements port and segment counts in the same scan.
        clock.advance(101);
        assert_eq!(c.expire(), 64);
        let s = c.snapshot();
        assert_eq!(s.fdb_entries, 0);
        assert_eq!(s.fdb_raw_entries, 0);
        assert_eq!(s.expired_entries, 0);
        assert_eq!(s.dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(s.dynamic_macs_per_port[&PortId(2)], 0);
        assert_eq!(s.fdb_entries_per_segment.get(&SegmentId(1)), None);

        // Slots are reusable after collection.
        learn_broadcast(&mut c, h1, h2, mac(7));
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 1);
    }

    #[test]
    fn r3c_segment_fdb_limit_boundary_and_management() {
        let mut p = policy(64, None);
        p.max_fdb_per_segment = Some(4);
        p.dynamic_timeout = 100;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(2)).unwrap();

        for i in 1..=4u8 {
            learn_broadcast(&mut c, h1, h2, mac(i));
        }
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);
        assert_eq!(c.snapshot().fdb_entries, 4);

        // The fifth dynamic entry is rejected by the segment cap, not the
        // global cap (max_fdb is 64).
        let out = c
            .ingress_learn(h1, &frame(mac(5).0, Mac::BROADCAST.0))
            .unwrap();
        assert!(matches!(
            out,
            IngressOutcome::NotLearned {
                reason: SourceReject::SegmentFdbFull,
                ..
            }
        ));
        assert_eq!(c.snapshot().stats.dropped_segment_full, 1);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);

        // Static entries are capped per segment too.
        assert_eq!(c.add_static(h2, mac(0x50)), Err(CoreError::SegmentFdbFull));

        // A move does not need a segment slot and succeeds while full.
        let out = c
            .ingress_learn(h2, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        assert!(matches!(
            out,
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        while dequeue_owned(&mut c, h1).is_some() {}
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 3);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 1);

        // Expiry frees the whole segment (no static entries yet).
        clock.advance(101);
        assert_eq!(c.expire(), 4);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );
        assert_eq!(c.snapshot().fdb_entries, 0);

        // remove_dynamic frees exactly one slot; static registration then
        // fits, and the next one is rejected again.
        for i in 6..=9u8 {
            learn_broadcast(&mut c, h1, h2, mac(i));
        }
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);
        assert_eq!(c.remove_dynamic(h1, mac(6)), Ok(true));
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 3);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 3);
        assert_eq!(c.add_static(h2, mac(0x50)), Ok(()));
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);
        assert_eq!(c.snapshot().static_entries, 1);
        assert_eq!(c.add_static(h2, mac(0x51)), Err(CoreError::SegmentFdbFull));

        // remove_dynamic frees a slot for a static entry again.
        assert_eq!(c.remove_dynamic(h1, mac(7)), Ok(true));
        assert_eq!(c.add_static(h2, mac(0x51)), Ok(()));
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);
        assert_eq!(c.snapshot().static_entries, 2);

        // Segment removal reclaims all of its entries and counters.
        c.remove_segment(SegmentId(1)).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );
        assert_eq!(c.snapshot().ports, 1); // h3 in segment 2 remains
        assert_eq!(c.snapshot().dynamic_macs_per_port.get(&PortId(1)), None);
    }

    #[test]
    fn r3c_static_management_handle_generation_flush_and_counts() {
        let p = policy(32, None);
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let _h3 = c.add_port(PortId(3), SegmentId(2)).unwrap();

        c.add_static(h1, mac(0x30)).unwrap();
        c.add_static(h1, mac(0x30)).unwrap(); // idempotent
        assert_eq!(c.snapshot().fdb_entries, 1);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 1);
        assert_eq!(c.add_static(h2, mac(0x30)), Err(CoreError::StaticConflict));
        assert_eq!(c.remove_static(h2, mac(0x30)), Ok(false));
        assert_eq!(c.snapshot().fdb_entries, 1);
        assert_eq!(c.remove_static(h1, mac(0x30)), Ok(true));
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );

        // Dynamic individual removal and flush keep static entries and counts.
        c.add_static(h2, mac(0x40)).unwrap();
        learn_via_static(&mut c, h1, h2, mac(1), mac(0x40));
        learn_via_static(&mut c, h1, h2, mac(2), mac(0x40));
        c.ingress_learn(h2, &frame(mac(3).0, mac(0x40).0)).unwrap(); // hairpin, learns only
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(c.snapshot().static_entries, 1);
        assert_eq!(c.snapshot().fdb_entries, 4);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 4);

        assert_eq!(c.flush_dynamic(h1), Ok(2));
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(c.snapshot().fdb_entries, 2); // 0x40 static + mac3 dynamic
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 2);

        assert_eq!(c.remove_dynamic(h2, mac(3)), Ok(true));
        assert_eq!(c.snapshot().fdb_entries, 1);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(2)], 0);
        assert_eq!(c.remove_dynamic(h2, mac(99)), Ok(false));
        assert_eq!(c.remove_dynamic(h1, mac(3)), Ok(false)); // not owned
        assert_eq!(c.remove_static(h2, mac(0x40)), Ok(true));
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );

        // A static entry owned by another port is not removed by this handle.
        c.add_static(h1, mac(0x31)).unwrap();
        assert_eq!(c.remove_static(h2, mac(0x31)), Ok(false));
        assert_eq!(c.snapshot().fdb_entries, 1);

        // Stale handle after detach and id reuse; the new generation works.
        c.remove_port(h1).unwrap();
        let h1b = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert_ne!(h1.generation(), h1b.generation());
        assert_eq!(c.add_static(h1, mac(0x32)), Err(CoreError::StaleHandle));
        assert_eq!(c.remove_static(h1, mac(0x31)), Err(CoreError::StaleHandle));
        assert_eq!(c.flush_dynamic(h1), Err(CoreError::StaleHandle));
        c.add_static(h1b, mac(0x32)).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 1);
        c.remove_port(h1b).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );
        assert_eq!(c.snapshot().ports, 2); // h2 and h3 remain; h1b was detached
    }

    #[test]
    fn r3c_snapshot_shows_raw_full_and_expired_entries() {
        let mut p = policy(3, None); // global max_fdb = 3: static + 2 dynamic
        p.dynamic_timeout = 60;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(h2, mac(0xEE)).unwrap();

        learn_via_static(&mut c, h1, h2, mac(1), mac(0xEE));
        learn_via_static(&mut c, h1, h2, mac(2), mac(0xEE));
        assert_eq!(c.snapshot().fdb_raw_entries, 3);
        assert_eq!(c.snapshot().fdb_entries, 3);
        assert_eq!(c.snapshot().dynamic_entries, 2);

        clock.advance(61);
        let s = c.snapshot();
        assert_eq!(s.fdb_entries, 1); // static only
        assert_eq!(s.fdb_raw_entries, 3);
        assert_eq!(s.expired_entries, 2);
        assert_eq!(s.dynamic_entries, 0);
        assert_eq!(s.dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(1)], 3);

        // Raw capacity is still full: new learning is rejected even though
        // the active count is zero.
        let out = c.ingress_learn(h1, &frame(mac(3).0, mac(0xEE).0)).unwrap();
        assert!(matches!(
            out,
            IngressOutcome::NotLearned {
                reason: SourceReject::FdbFull,
                ..
            }
        ));
        assert_eq!(c.snapshot().stats.dropped_full, 1);

        // expire collects the raw entries and frees the slots.
        assert_eq!(c.expire(), 2);
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 1);
        assert_eq!(s.expired_entries, 0);
        assert_eq!(s.fdb_entries, 1); // static remains
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(1)], 1);
        learn_via_static(&mut c, h1, h2, mac(3), mac(0xEE));
        assert_eq!(c.snapshot().fdb_entries, 2);
        assert_eq!(c.snapshot().dynamic_entries, 1);
    }

    #[test]
    fn r3c_expired_source_refreshes_without_relearn() {
        let mut p = policy(16, None);
        p.dynamic_timeout = 60;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        while dequeue_owned(&mut c, h2).is_some() {}
        clock.advance(61);
        // The raw entry is expired but not swept: C map refreshes it in place
        // rather than deleting and re-creating it as a new key.
        let out = c
            .ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        assert!(matches!(
            out,
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert_eq!(c.snapshot().stats.expired, 0);
        assert_eq!(c.snapshot().dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 1);
        assert_eq!(c.snapshot().fdb_raw_entries, 1);
    }

    #[test]
    fn r3c_policy_invalid_values_are_rejected() {
        let clock = Arc::new(VirtualClock::new());
        let mut p = policy(16, None);
        p.max_fdb = 0;
        assert_eq!(
            Core::new(p, clock.clone() as Arc<dyn Clock>).err(),
            Some(CoreError::InvalidPolicy)
        );

        let mut p = policy(16, None);
        p.max_fdb_per_segment = Some(0);
        assert_eq!(
            Core::new(p, clock.clone() as Arc<dyn Clock>).err(),
            Some(CoreError::InvalidPolicy)
        );

        let mut p = policy(16, None);
        p.dynamic_timeout = 0;
        assert_eq!(
            Core::new(p, clock.clone() as Arc<dyn Clock>).err(),
            Some(CoreError::InvalidPolicy)
        );
    }

    #[test]
    fn r3e_fdb_counters_and_authority_match_snapshot() {
        let (mut c, clock) = core(policy(8, Some(4)));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();

        for i in 1..=3u8 {
            c.ingress_learn(h1, &frame(mac(i).0, Mac::BROADCAST.0))
                .unwrap();
        }
        // Move one source to p2, add a static pin on p3, then exercise
        // explicit deletion through the FDB-owned counters.
        c.ingress_learn(h2, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.add_static(h3, mac(0x30)).unwrap();
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(0x30).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::StaticProtected { .. }
        ));
        assert_eq!(c.remove_static(h3, mac(0x30)), Ok(true));
        assert_eq!(c.remove_dynamic(h1, mac(3)), Ok(true));

        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 2);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(1)], 2);
        assert_eq!(s.dynamic_entries, 2);
        assert_eq!(s.static_entries, 0);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(c.fdb.len(), 2);
        assert_eq!(c.fdb.segment_raw(SegmentId(1)), 2);
        assert_eq!(c.fdb.port_dynamic_raw(PortId(1)), 1);
        assert_eq!(c.fdb.port_dynamic_raw(PortId(2)), 1);
        c.fdb.check_invariants();

        // Expired raw entries are reclaimed by the sweep and both counter
        // families return to zero without a separate Core-side scan.
        clock.advance(61);
        assert_eq!(c.expire(), 2);
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 0);
        assert_eq!(s.fdb_entries_per_segment.get(&SegmentId(1)), None);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(2)], 0);
        assert_eq!(s.stats.expired, 2);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_expired_refresh_move_keeps_counts() {
        let mut p = policy(8, Some(4));
        p.dynamic_timeout = 60;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(1)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h2, &frame(mac(3).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_raw_entries, 3);

        clock.advance(61);
        // Expired but unswept: same-port refresh and cross-port move do not
        // delete/re-create keys or change the raw count.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h3, &frame(mac(2).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_raw_entries, 3);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 3);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(3)], 1);
        assert_eq!(c.snapshot().stats.expired, 0);
        assert_eq!(c.snapshot().stats.moved, 1);
        c.fdb.check_invariants();

        clock.advance(61);
        assert_eq!(c.expire(), 3);
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 0);
        assert_eq!(s.fdb_entries_per_segment.get(&SegmentId(1)), None);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(3)], 0);
        assert_eq!(s.stats.expired, 3);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_full_raw_allows_refresh_move_new_refused() {
        let mut p = policy(2, None);
        p.dynamic_timeout = 60;
        let (mut c, clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h2, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_raw_entries, 2);

        clock.advance(61);
        // Full raw FDB: existing keys still refresh/move; a new key is
        // refused without touching counts or entries.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_raw_entries, 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 0);

        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(3).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::FdbFull,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_raw_entries, 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().stats.dropped_full, 1);
        c.fdb.check_invariants();

        // The refreshed/moved entries are fresh again; let them age before
        // the sweep so the raw table returns to zero.
        clock.advance(61);
        assert_eq!(c.expire(), 2);
        assert_eq!(c.snapshot().fdb_raw_entries, 0);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_segment_cap_refuses_new_and_static_but_allows_existing() {
        let mut p = policy(8, None);
        p.max_fdb_per_segment = Some(2);
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 2);

        // New keys (dynamic or static) are refused at the segment cap.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(3).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::SegmentFdbFull,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(4).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::SegmentFdbFull,
                ..
            }
        ));
        assert_eq!(c.add_static(h2, mac(5)), Err(CoreError::SegmentFdbFull));
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);

        // Existing keys refresh/move even at the cap.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(2).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_port_cap_refuses_new_and_move_but_allows_existing() {
        let mut p = policy(8, Some(2));
        p.max_fdb_per_segment = None;
        let (mut c, _clock) = core(p);
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);

        // New key on a full port is refused; a different port can learn it.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(3).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::MacLimitPerPort,
                ..
            }
        ));
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(3).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);

        // Moving a full-port entry back onto the full port is refused and
        // leaves the old ownership/counters untouched.
        assert!(matches!(
            c.ingress_learn(h1, &frame(mac(3).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::MacLimitPerPort,
                ..
            }
        ));
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(c.lookup(SegmentId(1), mac(3)).unwrap().port, PortId(2));

        // A move to a port with room is allowed, keeping the raw count fixed.
        assert!(matches!(
            c.ingress_learn(h2, &frame(mac(1).0, Mac::BROADCAST.0))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_raw_entries, 3);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 2);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_detach_reclaims_all_and_reregister_generation() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.add_static(h1, mac(0x30)).unwrap();
        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h2, &frame(mac(3).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_raw_entries, 4);
        assert_eq!(c.snapshot().static_entries, 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);

        assert_eq!(c.remove_port(h1), Ok(()));
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 1); // only mac(3) on p2
        assert_eq!(s.static_entries, 0);
        assert_eq!(s.allocated_dynamic_macs_per_port.get(&PortId(1)), None);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(2)], 1);
        assert_eq!(s.fdb_entries_per_segment.get(&SegmentId(1)), Some(&1));
        assert_eq!(s.stats.reclaimed_entries, 3); // static + 2 dynamic

        // Reusing the port id gets a new generation and cannot inherit the
        // old entries; management and dynamic operations on the old handle
        // are stale, and the new generation can own the key again.
        let h1b = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert_ne!(h1.generation(), h1b.generation());
        c.add_static(h1b, mac(0x30)).unwrap();
        c.ingress_learn(h1b, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(1));
        assert_eq!(c.lookup(SegmentId(1), mac(2)).unwrap().port, PortId(1));
        assert_eq!(c.remove_static(h1, mac(0x30)), Err(CoreError::StaleHandle));
        assert_eq!(c.flush_dynamic(h1), Err(CoreError::StaleHandle));
        assert_eq!(c.flush_dynamic(h1b), Ok(1)); // dynamic only, static remains
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 2); // static 0x30 + mac(3) on p2
        assert_eq!(s.static_entries, 1);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(c.remove_port(h1b), Ok(()));
        assert_eq!(c.snapshot().fdb_raw_entries, 1); // mac(3) remains on p2
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 1);
        assert_eq!(c.remove_port(h2), Ok(()));
        assert_eq!(c.snapshot().fdb_raw_entries, 0);
        assert_eq!(
            c.snapshot().fdb_entries_per_segment.get(&SegmentId(1)),
            None
        );
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_remove_segment_clears_counters_and_keeps_other_segment() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(2)).unwrap();

        c.ingress_learn(h1, &frame(mac(1).0, Mac::BROADCAST.0))
            .unwrap();
        c.add_static(h1, mac(2)).unwrap();
        c.ingress_learn(h3, &frame(mac(3).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(1)], 2);
        assert_eq!(c.snapshot().fdb_entries_per_segment[&SegmentId(2)], 1);

        assert_eq!(c.remove_segment(SegmentId(1)), Ok(()));
        let s = c.snapshot();
        assert_eq!(s.fdb_entries_per_segment.get(&SegmentId(1)), None);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(2)], 1);
        assert_eq!(s.fdb_raw_entries, 1);
        assert_eq!(s.ports, 1);
        assert_eq!(s.allocated_dynamic_macs_per_port.get(&PortId(1)), None);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(3)], 1);
        assert_eq!(s.stats.reclaimed_entries, 2);
        assert_eq!(
            c.remove_segment(SegmentId(1)),
            Err(CoreError::SegmentNotFound)
        );
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_remove_static_dynamic_owner_rules_and_flush() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();

        c.add_static(h1, mac(1)).unwrap();
        c.ingress_learn(h1, &frame(mac(2).0, Mac::BROADCAST.0))
            .unwrap();
        c.ingress_learn(h2, &frame(mac(3).0, Mac::BROADCAST.0))
            .unwrap();
        assert_eq!(c.snapshot().fdb_raw_entries, 3);
        assert_eq!(c.snapshot().static_entries, 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(1)], 1);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 1);

        // Static is not dynamic and cannot be removed as dynamic; another
        // port cannot remove it either.
        assert_eq!(c.remove_dynamic(h1, mac(1)), Ok(false));
        assert_eq!(c.remove_static(h2, mac(1)), Ok(false));
        assert_eq!(c.snapshot().fdb_raw_entries, 3);

        // Dynamic ownership rules and the per-port flush.
        assert_eq!(c.remove_dynamic(h2, mac(3)), Ok(true));
        assert_eq!(c.remove_dynamic(h1, mac(3)), Ok(false));
        assert_eq!(c.snapshot().fdb_raw_entries, 2);
        assert_eq!(c.snapshot().allocated_dynamic_macs_per_port[&PortId(2)], 0);
        assert_eq!(c.flush_dynamic(h1), Ok(1));
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 1);
        assert_eq!(s.static_entries, 1);
        assert_eq!(s.allocated_dynamic_macs_per_port[&PortId(1)], 0);
        assert_eq!(c.remove_static(h1, mac(1)), Ok(true));
        assert_eq!(c.snapshot().fdb_raw_entries, 0);
        c.fdb.check_invariants();
    }

    #[test]
    fn r3e_full_segment_ids_no_collapse_and_no_cross_segment_forward() {
        let (mut c, _clock) = core(policy(16, None));
        for segment in [SegmentId(1), SegmentId(65537), SegmentId(0xFF0001)] {
            c.add_segment(segment).unwrap();
        }
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        let h3 = c.add_port(PortId(3), SegmentId(65537)).unwrap();
        let h4 = c.add_port(PortId(4), SegmentId(65537)).unwrap();
        let h5 = c.add_port(PortId(5), SegmentId(0xFF0001)).unwrap();
        let h6 = c.add_port(PortId(6), SegmentId(0xFF0001)).unwrap();

        let m = mac(0x2A);
        c.ingress_learn(h1, &frame(m.0, Mac::BROADCAST.0)).unwrap();
        c.ingress_learn(h3, &frame(m.0, Mac::BROADCAST.0)).unwrap();
        c.ingress_learn(h5, &frame(m.0, Mac::BROADCAST.0)).unwrap();
        let s = c.snapshot();
        assert_eq!(s.fdb_raw_entries, 3);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(1)], 1);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(65537)], 1);
        assert_eq!(s.fdb_entries_per_segment[&SegmentId(0xFF0001)], 1);
        assert_eq!(c.lookup(SegmentId(1), m).unwrap().port, PortId(1));
        assert_eq!(c.lookup(SegmentId(65537), m).unwrap().port, PortId(3));
        assert_eq!(c.lookup(SegmentId(0xFF0001), m).unwrap().port, PortId(5));

        // Clear broadcast copies before testing known-unicast isolation.
        for h in [h1, h2, h3, h4, h5, h6] {
            while dequeue_owned(&mut c, h).is_some() {}
        }

        // Known unicast in segment 1 must not reach the same MAC in the
        // other two segments (the old 16-bit packing would collapse them).
        c.ingress_learn(h2, &frame(mac(9).0, m.0)).unwrap();
        assert!(dequeue_owned(&mut c, h1).is_some());
        assert!(dequeue_owned(&mut c, h3).is_none());
        assert!(dequeue_owned(&mut c, h5).is_none());
        assert!(dequeue_owned(&mut c, h4).is_none());
        assert!(dequeue_owned(&mut c, h6).is_none());

        c.ingress_learn(h4, &frame(mac(10).0, m.0)).unwrap();
        assert!(dequeue_owned(&mut c, h3).is_some());
        assert!(dequeue_owned(&mut c, h1).is_none());
        assert!(dequeue_owned(&mut c, h5).is_none());

        c.ingress_learn(h6, &frame(mac(11).0, m.0)).unwrap();
        assert!(dequeue_owned(&mut c, h5).is_some());
        assert!(dequeue_owned(&mut c, h3).is_none());
        assert!(dequeue_owned(&mut c, h1).is_none());
    }
}
