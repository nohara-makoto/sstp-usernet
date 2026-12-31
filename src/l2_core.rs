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

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Ethernet II header length in bytes.
pub const ETH_LEN: usize = 14;

/// A 48-bit Ethernet MAC address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mac(pub [u8; 6]);

impl Mac {
    pub const ZERO: Mac = Mac([0u8; 6]);
    pub const BROADCAST: Mac = Mac([0xff; 6]);

    pub fn is_zero(self) -> bool {
        self.0 == [0u8; 6]
    }

    /// Group/multicast address (least significant bit of the first octet).
    pub fn is_group(self) -> bool {
        self.0[0] & 0x01 != 0
    }
}

/// Neutral logical segment id. The adapter maps a 24-bit VNI to a
/// `SegmentId` 1:1; the core never sees a VNI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(pub u32);

/// Bridge-global stable port id. Ids are arbitrary; the core does not
/// assign them, and it never keeps tombstones for retired ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortId(pub u32);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dynamic,
    Static,
}

#[derive(Debug, Clone, Copy)]
pub struct FdbEntry {
    pub port: PortId,
    pub generation: u64,
    kind: Kind,
    pub last_seen: u64,
    pub hits: u64,
}

#[derive(Debug, Clone, Copy)]
struct PortState {
    segment: SegmentId,
    generation: u64,
    dynamic_macs: u32,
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
    PortNotFound,
    FdbFull,
    MacLimitPerPort,
    StaleHandle,
    GenerationExhausted,
    InvalidSegmentId,
    InvalidPortId,
    FrameTooSmall,
    FrameTooLarge,
    InvalidPolicy,
    InvalidMac,
    StaticConflict,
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
    pub max_fdb: u32,
    pub max_macs_per_port: Option<u32>,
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

/// Result of one ingress learning decision. Delivery is attempted by the
/// same call and is observable through the egress queues/dequeue; the
/// outcome reports only the FDB/learning decision.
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
    MacLimitPerPort,
}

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

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub segments: u32,
    pub ports: u32,
    pub fdb_entries: u32,
    pub dynamic_entries: u32,
    pub static_entries: u32,
    pub dynamic_macs_per_port: BTreeMap<PortId, u32>,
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
    fdb: BTreeMap<(SegmentId, Mac), FdbEntry>,
    queues: BTreeMap<PortId, PortQueue>,
    queue_frames: u32,
    queue_bytes: u64,
    stats: Stats,
    next_generation: u64,
}

impl Core {
    pub fn new(policy: Policy, clock: Arc<dyn Clock>) -> Result<Self, CoreError> {
        if policy.max_segments == 0 || policy.max_ports == 0 || policy.max_fdb == 0 {
            return Err(CoreError::InvalidSegmentId);
        }
        if policy.dynamic_timeout == 0 {
            return Err(CoreError::InvalidSegmentId);
        }
        if let Some(per) = policy.max_ports_per_segment {
            if per == 0 {
                return Err(CoreError::InvalidPortId);
            }
        }
        if let Some(per) = policy.max_macs_per_port {
            if per == 0 {
                return Err(CoreError::InvalidPortId);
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
            fdb: BTreeMap::new(),
            queues: BTreeMap::new(),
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

    pub fn add_port(&mut self, port: PortId, segment: SegmentId) -> Result<PortHandle, CoreError> {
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
                dynamic_macs: 0,
            },
        );
        self.queues.insert(port, PortQueue::default());
        if let Some(used) = self.segments.get_mut(&segment) {
            *used += 1;
        }
        self.stats.ports_added += 1;
        Ok(handle)
    }

    /// Remove a port and reclaim its dynamic/static FDB entries and queue.
    /// The generation is not reused for the same id; a later `add_port`
    /// returns a new generation.
    pub fn remove_port(&mut self, handle: PortHandle) -> Result<(), CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .copied()
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        self.ports.remove(&handle.port);
        if let Some(used) = self.segments.get_mut(&state.segment) {
            *used = used.saturating_sub(1);
        }
        let before = self.fdb.len();
        self.fdb.retain(|_, entry| entry.port != handle.port);
        let removed = before - self.fdb.len();
        self.stats.reclaimed_entries += removed as u64;
        self.reclaim_queue(handle.port);
        self.stats.ports_removed += 1;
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

    pub fn remove_segment(&mut self, segment: SegmentId) -> Result<(), CoreError> {
        if !self.segments.contains_key(&segment) {
            return Err(CoreError::SegmentNotFound);
        }
        let before = self.fdb.len();
        let removed_ports: Vec<PortId> = self
            .ports
            .iter()
            .filter(|(_, state)| state.segment == segment)
            .map(|(port, _)| *port)
            .collect();
        let port_count = removed_ports.len() as u64;
        self.ports.retain(|_, state| state.segment != segment);
        self.segments.remove(&segment);
        self.fdb.retain(|(seg, _), _| *seg != segment);
        let removed = before - self.fdb.len();
        for port in removed_ports {
            self.reclaim_queue(port);
        }
        self.stats.reclaimed_entries += removed as u64;
        self.stats.ports_removed = self.stats.ports_removed.saturating_add(port_count);
        Ok(())
    }

    /// Explicit static destination registration. Dynamic learning never
    /// overwrites a static entry. Re-registering the same static key on the
    /// same current-generation port is idempotent; a different port or a
    /// dynamic entry for the same key is rejected so management moves are
    /// never silent.
    pub fn add_static(
        &mut self,
        segment: SegmentId,
        mac: Mac,
        port: PortId,
    ) -> Result<(), CoreError> {
        if mac.is_zero() || mac.is_group() {
            return Err(CoreError::InvalidMac);
        }
        let state = self
            .ports
            .get(&port)
            .copied()
            .ok_or(CoreError::PortNotFound)?;
        if state.segment != segment {
            return Err(CoreError::PortNotFound);
        }
        let key = (segment, mac);
        match self.fdb.get(&key) {
            Some(existing) if existing.kind == Kind::Static => {
                // Idempotent only for the same port/generation. Detach
                // reclaims every entry on a port, so a reused port id with a
                // new generation cannot inherit this static entry.
                if existing.port == port && existing.generation == state.generation {
                    return Ok(());
                }
                return Err(CoreError::StaticConflict);
            }
            Some(_) => return Err(CoreError::StaticConflict),
            None => {}
        }
        if self.fdb.len() as u32 >= self.policy.max_fdb {
            return Err(CoreError::FdbFull);
        }
        self.fdb.insert(
            key,
            FdbEntry {
                port,
                generation: state.generation,
                kind: Kind::Static,
                last_seen: 0,
                hits: 0,
            },
        );
        Ok(())
    }

    fn entry_expired(&self, entry: &FdbEntry, now: u64) -> bool {
        entry.kind == Kind::Dynamic
            && now.saturating_sub(entry.last_seen) >= self.policy.dynamic_timeout
    }

    /// Active lookup: an expired dynamic entry is not returned; forwarding
    /// treats it as unknown and ingress relearns that source as new.
    pub fn lookup(&self, segment: SegmentId, mac: Mac) -> Option<FdbEntry> {
        let entry = self.fdb.get(&(segment, mac)).copied()?;
        if self.entry_expired(&entry, self.clock.now()) {
            None
        } else {
            Some(entry)
        }
    }

    fn lookup_active(&self, segment: SegmentId, mac: Mac, now: u64) -> Option<FdbEntry> {
        let entry = self.fdb.get(&(segment, mac)).copied()?;
        if self.entry_expired(&entry, now) {
            None
        } else {
            Some(entry)
        }
    }

    /// Recompute one port's dynamic counter from active FDB entries. Called
    /// whenever a port's count can change (new/move/expire) so a per-port
    /// limit and the snapshot never trust a stale increment.
    fn reconcile_port(&mut self, port: PortId, now: u64) {
        let mut count = 0u32;
        for entry in self.fdb.values() {
            if entry.kind == Kind::Dynamic && entry.port == port && !self.entry_expired(entry, now)
            {
                count = count.saturating_add(1);
            }
        }
        if let Some(state) = self.ports.get_mut(&port) {
            state.dynamic_macs = count;
        }
    }

    fn queue_can_accept(&self, port: PortId, len: usize) -> bool {
        let Some(q) = self.queues.get(&port) else {
            return false;
        };
        let len = len as u64;
        q.frame_count < self.policy.per_port_max_frames
            && q.bytes.saturating_add(len) <= self.policy.per_port_max_bytes
            && self.queue_frames < self.policy.global_max_frames
            && self.queue_bytes.saturating_add(len) <= self.policy.global_max_bytes
    }

    fn enqueue(&mut self, port: PortId, frame: Arc<[u8]>) {
        let len = frame.len() as u64;
        if let Some(q) = self.queues.get_mut(&port) {
            q.frames.push_back(frame);
            q.frame_count = q.frame_count.saturating_add(1);
            q.bytes = q.bytes.saturating_add(len);
        }
        self.queue_frames = self.queue_frames.saturating_add(1);
        self.queue_bytes = self.queue_bytes.saturating_add(len);
        self.stats.frames_enqueued = self.stats.frames_enqueued.saturating_add(1);
        self.stats.bytes_enqueued = self.stats.bytes_enqueued.saturating_add(len);
    }

    /// Learn/refresh/move the source MAC of one ingress frame, then forward
    /// the frame according to its destination. Frames are parsed as Ethernet
    /// II; the source affects learning and the destination selects egress.
    /// A zero/group source is neither learned nor delivered.
    pub fn ingress(
        &mut self,
        handle: PortHandle,
        frame: &[u8],
    ) -> Result<IngressOutcome, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .copied()
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation {
            return Err(CoreError::StaleHandle);
        }
        if frame.len() < ETH_LEN {
            return Err(CoreError::FrameTooSmall);
        }
        if frame.len() > self.policy.max_frame_len {
            return Err(CoreError::FrameTooLarge);
        }
        let dst = Mac([frame[0], frame[1], frame[2], frame[3], frame[4], frame[5]]);
        let src = Mac([frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]]);
        let now = self.clock.now();
        let segment = state.segment;

        if src.is_zero() {
            self.stats.not_learned_source += 1;
            self.stats.invalid_source_dropped = self.stats.invalid_source_dropped.saturating_add(1);
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::ZeroSource,
            });
        }
        if src.is_group() {
            self.stats.not_learned_source += 1;
            self.stats.invalid_source_dropped = self.stats.invalid_source_dropped.saturating_add(1);
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::GroupSource,
            });
        }

        let key = (segment, src);
        let existing = self.fdb.get(&key).copied();
        let learning = if let Some(existing) = existing {
            if existing.kind == Kind::Static {
                self.stats.static_blocked += 1;
                IngressOutcome::StaticProtected { mac: src }
            } else if self.entry_expired(&existing, now) {
                // Expired source: remove only that entry, then learn anew.
                self.fdb.remove(&key);
                self.reconcile_port(existing.port, now);
                self.learn_new(key, handle, now)
            } else if existing.port == handle.port {
                let entry = FdbEntry {
                    port: handle.port,
                    generation: handle.generation,
                    kind: Kind::Dynamic,
                    last_seen: now,
                    hits: existing.hits.saturating_add(1),
                };
                self.fdb.insert(key, entry);
                self.stats.refreshed += 1;
                IngressOutcome::Learned {
                    mac: src,
                    port: handle.port,
                    generation: handle.generation,
                    action: LearnAction::Refreshed,
                }
            } else {
                // Move: the destination must have room for one more dynamic
                // MAC. A full destination rejects without touching the old
                // entry or either counter. The FDB already contains the key,
                // so global FDB capacity does not block a legitimate move.
                let destination_has_room = match self.policy.max_macs_per_port {
                    Some(limit) => {
                        self.reconcile_port(handle.port, now);
                        self.ports
                            .get(&handle.port)
                            .map(|p| p.dynamic_macs < limit)
                            .unwrap_or(false)
                    }
                    None => true,
                };
                if !destination_has_room {
                    self.stats.dropped_mac_limit += 1;
                    IngressOutcome::NotLearned {
                        mac: src,
                        reason: SourceReject::MacLimitPerPort,
                    }
                } else {
                    let entry = FdbEntry {
                        port: handle.port,
                        generation: handle.generation,
                        kind: Kind::Dynamic,
                        last_seen: now,
                        hits: existing.hits.saturating_add(1),
                    };
                    self.fdb.insert(key, entry);
                    self.reconcile_port(existing.port, now);
                    self.reconcile_port(handle.port, now);
                    self.stats.moved += 1;
                    IngressOutcome::Learned {
                        mac: src,
                        port: handle.port,
                        generation: handle.generation,
                        action: LearnAction::Moved,
                    }
                }
            }
        } else {
            self.learn_new(key, handle, now)
        };

        self.forward(handle, frame, dst, segment, now);
        Ok(learning)
    }

    fn learn_new(&mut self, key: (SegmentId, Mac), handle: PortHandle, now: u64) -> IngressOutcome {
        if self.fdb.len() as u32 >= self.policy.max_fdb {
            self.stats.dropped_full += 1;
            return IngressOutcome::NotLearned {
                mac: key.1,
                reason: SourceReject::FdbFull,
            };
        }
        if let Some(limit) = self.policy.max_macs_per_port {
            self.reconcile_port(handle.port, now);
            let used = self
                .ports
                .get(&handle.port)
                .map(|p| p.dynamic_macs)
                .unwrap_or(0);
            if used >= limit {
                self.stats.dropped_mac_limit += 1;
                return IngressOutcome::NotLearned {
                    mac: key.1,
                    reason: SourceReject::MacLimitPerPort,
                };
            }
        }
        self.fdb.insert(
            key,
            FdbEntry {
                port: handle.port,
                generation: handle.generation,
                kind: Kind::Dynamic,
                last_seen: now,
                hits: 1,
            },
        );
        self.reconcile_port(handle.port, now);
        self.stats.learned += 1;
        IngressOutcome::Learned {
            mac: key.1,
            port: handle.port,
            generation: handle.generation,
            action: LearnAction::Added,
        }
    }

    /// Deliver one frame to its egress queues. Known unicast: exactly one
    /// copy to the live owning port in the ingress segment. Unknown unicast,
    /// broadcast and multicast: one copy to every other port in the segment.
    /// A destination equal to the ingress port is never reflected. Stale or
    /// foreign entries are not delivered to. Queue-full drops are per copy;
    /// a frame with no accepted copy counts as fully dropped.
    fn forward(
        &mut self,
        handle: PortHandle,
        frame: &[u8],
        dst: Mac,
        segment: SegmentId,
        now: u64,
    ) {
        if dst.is_zero() {
            self.stats.frame_dropped_no_egress =
                self.stats.frame_dropped_no_egress.saturating_add(1);
            return;
        }
        let mut egress: Vec<PortId> = Vec::new();
        if dst.is_group() {
            for (port, state) in &self.ports {
                if state.segment == segment && *port != handle.port {
                    egress.push(*port);
                }
            }
        } else if let Some(entry) = self.lookup_active(segment, dst, now) {
            if entry.port == handle.port {
                self.stats.hairpin_dropped = self.stats.hairpin_dropped.saturating_add(1);
                return;
            }
            match self.ports.get(&entry.port) {
                Some(state) if state.segment == segment && state.generation == entry.generation => {
                    egress.push(entry.port);
                }
                _ => {
                    // Stale/foreign entry: never deliver to it.
                    self.stats.frame_dropped_no_egress =
                        self.stats.frame_dropped_no_egress.saturating_add(1);
                    return;
                }
            }
        } else {
            for (port, state) in &self.ports {
                if state.segment == segment && *port != handle.port {
                    egress.push(*port);
                }
            }
        }

        if egress.is_empty() {
            self.stats.frame_dropped_no_egress =
                self.stats.frame_dropped_no_egress.saturating_add(1);
            return;
        }

        let mut accepted: Vec<PortId> = Vec::new();
        let mut dropped_copies = 0u32;
        for &port in &egress {
            if self.queue_can_accept(port, frame.len()) {
                accepted.push(port);
            } else {
                dropped_copies = dropped_copies.saturating_add(1);
            }
        }
        if accepted.is_empty() {
            self.stats.frame_dropped_all_copies =
                self.stats.frame_dropped_all_copies.saturating_add(1);
            self.stats.queue_drop_copies = self
                .stats
                .queue_drop_copies
                .saturating_add(dropped_copies as u64);
            return;
        }
        let owned: Arc<[u8]> = Arc::from(frame);
        for port in &accepted {
            self.enqueue(*port, Arc::clone(&owned));
        }
        if dropped_copies > 0 {
            self.stats.queue_drop_copies = self
                .stats
                .queue_drop_copies
                .saturating_add(dropped_copies as u64);
        }
    }

    /// Remove one queued frame and hand ownership to the adapter. The port
    /// generation must still be current; an old handle never drains a queue.
    pub fn dequeue(&mut self, handle: PortHandle) -> Result<Option<QueuedFrame>, CoreError> {
        let state = self
            .ports
            .get(&handle.port)
            .copied()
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

    /// Drop dynamic entries older than or equal to the timeout using the
    /// injected clock (no separate wall-clock argument). Recomputes every
    /// port's dynamic counter, including ports left at zero.
    pub fn expire(&mut self) -> usize {
        let now = self.clock.now();
        let timeout = self.policy.dynamic_timeout;
        let before = self.fdb.len();
        self.fdb.retain(|_, entry| {
            entry.kind == Kind::Static || now.saturating_sub(entry.last_seen) < timeout
        });
        let expired = before - self.fdb.len();
        if expired > 0 {
            self.stats.expired += expired as u64;
        }
        let ports: Vec<PortId> = self.ports.keys().copied().collect();
        for port in ports {
            self.reconcile_port(port, now);
        }
        expired
    }

    pub fn snapshot(&self) -> Snapshot {
        let now = self.clock.now();
        let mut dynamic_entries = 0u32;
        let mut static_entries = 0u32;
        let mut dynamic_macs_per_port: BTreeMap<PortId, u32> =
            self.ports.keys().copied().map(|p| (p, 0)).collect();
        for entry in self.fdb.values() {
            if entry.kind == Kind::Static {
                static_entries += 1;
            } else if !self.entry_expired(entry, now) {
                dynamic_entries += 1;
                if let Some(count) = dynamic_macs_per_port.get_mut(&entry.port) {
                    *count = count.saturating_add(1);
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
            dynamic_entries,
            static_entries,
            dynamic_macs_per_port,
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

    fn policy(max_fdb: u32, max_macs_per_port: Option<u32>) -> Policy {
        Policy {
            max_segments: 8,
            max_ports: 8,
            max_ports_per_segment: None,
            max_fdb,
            max_macs_per_port,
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
                c.ingress(h1, &frame(mac(i).0, [0xff; 6])).unwrap(),
                IngressOutcome::Learned {
                    action: LearnAction::Added,
                    ..
                }
            ));
        }
        for i in 11..=13u8 {
            assert!(matches!(
                c.ingress(h2, &frame(mac(i).0, [0xff; 6])).unwrap(),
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
            c.ingress(h1, &frame(m.0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame(m.0, [0xff; 6])).unwrap(),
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
                c.ingress(h1, &frame(mac(i).0, [0xff; 6])).unwrap(),
                IngressOutcome::Learned { .. }
            ));
        }
        assert!(matches!(
            c.ingress(h1, &frame(mac(9).0, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::FdbFull,
                ..
            }
        ));
        assert!(matches!(
            c.ingress(h1, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Refreshed,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_entries, 4);
        assert!(matches!(
            c.ingress(h2, &frame(mac(3).0, [0xff; 6])).unwrap(),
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
        c.add_static(SegmentId(1), mac(0x30), PortId(1)).unwrap();
        assert!(matches!(
            c.ingress(h1, &frame(mac(0x30).0, [0xff; 6])).unwrap(),
            IngressOutcome::StaticProtected { .. }
        ));
        assert!(matches!(
            c.ingress(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h1, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h1, &frame(mac(3).0, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::MacLimitPerPort,
                ..
            }
        ));
        c.add_static(SegmentId(1), mac(0x31), PortId(1)).unwrap();
        assert_eq!(c.snapshot().static_entries, 2);
        assert_eq!(c.snapshot().dynamic_entries, 2);
        c.add_static(SegmentId(1), mac(0x30), PortId(1)).unwrap();
        assert_eq!(
            c.add_static(SegmentId(1), mac(1), PortId(1)).unwrap_err(),
            CoreError::StaticConflict
        );
    }

    #[test]
    fn r3a_expiry_boundary_and_static_survives() {
        let (mut c, clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h = c.add_port(PortId(1), SegmentId(1)).unwrap();
        c.add_static(SegmentId(1), mac(0x40), PortId(1)).unwrap();
        assert!(matches!(
            c.ingress(h, &frame(mac(1).0, [0xff; 6])).unwrap(),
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
            c.ingress(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().fdb_entries, 1);
        c.remove_port(h1).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(c.snapshot().stats.reclaimed_entries, 1);
        let h2 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        assert_ne!(h1.generation(), h2.generation());
        assert_eq!(
            c.ingress(h1, &frame(mac(2).0, [0xff; 6])).unwrap_err(),
            CoreError::StaleHandle
        );
        assert!(matches!(
            c.ingress(h2, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(
            c.lookup(SegmentId(1), mac(2)).unwrap().generation,
            h2.generation()
        );
    }

    #[test]
    fn r3a_segment_detach_reclaims_only_that_segment() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        c.add_segment(SegmentId(2)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(2)).unwrap();
        assert!(matches!(
            c.ingress(h1, &frame(mac(1).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame(mac(2).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
        c.remove_segment(SegmentId(1)).unwrap();
        assert_eq!(c.snapshot().fdb_entries, 1);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        assert!(c.lookup(SegmentId(2), mac(2)).is_some());
        assert!(matches!(
            c.ingress(h2, &frame(mac(3).0, [0xff; 6])).unwrap(),
            IngressOutcome::Learned { .. }
        ));
    }

    #[test]
    fn r3a_finite_caps_reject_then_reclaim() {
        let p = Policy {
            max_segments: 2,
            max_ports: 2,
            max_ports_per_segment: None,
            max_fdb: 16,
            max_macs_per_port: None,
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
            c.ingress(h, &[0u8; 13]).unwrap_err(),
            CoreError::FrameTooSmall
        );
        assert!(matches!(
            c.ingress(h, &frame([0u8; 6], [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::ZeroSource,
                ..
            }
        ));
        let mut group = [0x01u8; 6];
        group[5] = 0x09;
        assert!(matches!(
            c.ingress(h, &frame(group, [0xff; 6])).unwrap(),
            IngressOutcome::NotLearned {
                reason: SourceReject::GroupSource,
                ..
            }
        ));
        assert_eq!(c.snapshot().fdb_entries, 0);
        assert_eq!(c.snapshot().stats.not_learned_source, 2);
    }

    #[test]
    fn r3b_move_rejected_when_destination_full_and_state_preserved() {
        let (mut c, clock) = core(policy(16, Some(1)));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        // P2 is full: moving mac(1) there must be rejected without changing
        // the old entry or either per-port counter.
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(1).0, mac(2).0, b"x"))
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
            c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"refresh"))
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
            c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"refresh2"))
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
            c.ingress(h2, &frame_payload(mac(1).0, mac(2).0, b"moved"))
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
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert_eq!(c.snapshot().fdb_entries, 2);
        // Moving an existing key does not allocate a new FDB slot.
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(1).0, mac(2).0, b"move"))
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
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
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
            c.ingress(h2, &frame_payload(mac(3).0, [0xff; 6], b"c"))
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
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        clock.advance(59);
        assert!(c.lookup(SegmentId(1), mac(1)).is_some());
        clock.advance(1);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        // Expired destination is unknown: flood from P2 to P1 (not a P2 copy).
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, mac(1).0, b"expired-dst"))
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
        c.add_static(SegmentId(1), mac(0x30), PortId(1)).unwrap();
        c.add_static(SegmentId(1), mac(0x30), PortId(1)).unwrap();
        assert_eq!(
            c.add_static(SegmentId(1), mac(0x30), PortId(2))
                .unwrap_err(),
            CoreError::StaticConflict
        );
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(1));
        // Detach reclaims the static entry; a new generation on P2 may use it.
        c.remove_port(h1).unwrap();
        c.add_static(SegmentId(1), mac(0x30), PortId(2)).unwrap();
        assert_eq!(c.lookup(SegmentId(1), mac(0x30)).unwrap().port, PortId(2));
        assert_eq!(
            c.lookup(SegmentId(1), mac(0x30)).unwrap().generation,
            h2.generation()
        );
        let _ = h2;
    }

    #[test]
    fn r3b_known_unicast_single_copy_and_no_hairpin() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        assert!(matches!(
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a1"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"b2"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        drain_both(&mut c, h1, h2);
        // A -> B from P1: exactly one copy to P2, none to P1.
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"payload"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
        let q = dequeue_owned(&mut c, h2).expect("one copy to P2");
        assert_eq!(&q[0..6], mac(2).0);
        assert_eq!(&q[6..12], mac(1).0);
        assert_eq!(q.len(), 14 + 7);
        assert!(dequeue_owned(&mut c, h1).is_none());
        // B -> A from P2: one copy to P1.
        c.ingress(h2, &frame_payload(mac(2).0, mac(1).0, b"back"))
            .unwrap();
        let q = dequeue_owned(&mut c, h1).expect("one copy to P1");
        assert_eq!(&q[0..6], mac(1).0);
        // A -> A from P1: hairpin dropped, no queue.
        let before = c.snapshot().queue_frames;
        c.ingress(h1, &frame_payload(mac(1).0, mac(1).0, b"self"))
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
        c.ingress(h1, &frame_payload(mac(1).0, mac(9).0, b"u"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        let q2 = dequeue_owned(&mut c, h2).expect("P2 copy");
        let q3 = dequeue_owned(&mut c, h3).expect("P3 copy");
        assert_eq!(&q2[0..6], mac(9).0);
        assert_eq!(&q3[0..6], mac(9).0);
        assert!(dequeue_owned(&mut c, h1).is_none());
        // Broadcast from P2 -> P1 and P3.
        c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"bc"))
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
            c.ingress(h2, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        // The only other segment-2 port is none, so the broadcast produced
        // no queue; the entry is still learned.
        assert_eq!(c.snapshot().queue_frames, 0);
        assert_eq!(c.lookup(SegmentId(2), mac(1)).unwrap().port, PortId(2));
        // From segment 1, A is unknown: flood within segment 1 only (P3),
        // never to the segment-2 port.
        c.ingress(h1, &frame_payload(mac(2).0, mac(1).0, b"x"))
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
            c.ingress(h1, &frame_payload(mac(1).0, [0xff; 6], b"a"))
                .unwrap(),
            IngressOutcome::Learned { .. }
        ));
        assert!(matches!(
            c.ingress(h2, &frame_payload(mac(2).0, [0xff; 6], b"b"))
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
            c.ingress(h2, &frame_payload(mac(1).0, mac(2).0, b"move"))
                .unwrap(),
            IngressOutcome::Learned {
                action: LearnAction::Moved,
                ..
            }
        ));
        while dequeue_owned(&mut c, h2).is_some() {}
        assert_eq!(c.snapshot().queue_frames, 0);
        // After the move, dst A from P1 goes to P2 only.
        c.ingress(h1, &frame_payload(mac(3).0, mac(1).0, b"to-a"))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        c.add_static(SegmentId(1), mac(3), PortId(3)).unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"1"))
            .unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"2"))
            .unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(3).0, b"3"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(2)), Some(&2));
        assert_eq!(c.snapshot().port_queue_frames.get(&PortId(3)), Some(&1));
        // Unknown dst floods: P2 is full and drops only its copy, P3 accepts.
        c.ingress(h1, &frame_payload(mac(1).0, mac(9).0, b"flood"))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        c.add_static(SegmentId(1), mac(3), PortId(3)).unwrap();
        // Fill P2 with one 16-byte frame (14 + 2).
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"12"))
            .unwrap();
        assert_eq!(c.snapshot().port_queue_bytes.get(&PortId(2)), Some(&16));
        // A 24-byte flooded frame: P2 exceeds its byte budget, P3 does not.
        c.ingress(h1, &frame_payload(mac(1).0, mac(9).0, &[7u8; 10]))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        c.add_static(SegmentId(1), mac(3), PortId(3)).unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"1"))
            .unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(3).0, b"2"))
            .unwrap();
        assert_eq!(c.snapshot().queue_frames, 2);
        // A third single copy cannot be accepted globally.
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"3"))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        let oversized = frame_payload(mac(1).0, mac(2).0, &[9u8; 30]);
        assert_eq!(oversized.len(), 44);
        assert_eq!(
            c.ingress(h1, &oversized).unwrap_err(),
            CoreError::FrameTooLarge
        );
        assert_eq!(c.snapshot().queue_frames, 0);
        assert!(c.lookup(SegmentId(1), mac(1)).is_none());
        // A frame at the limit is accepted.
        let ok = frame_payload(mac(1).0, mac(2).0, &[9u8; 16]);
        assert_eq!(ok.len(), 30);
        c.ingress(h1, &ok).unwrap();
        assert_eq!(c.snapshot().queue_frames, 1);
    }

    #[test]
    fn r3b_queue_fifo_order_and_content() {
        let (mut c, _clock) = core(policy(16, None));
        c.add_segment(SegmentId(1)).unwrap();
        let h1 = c.add_port(PortId(1), SegmentId(1)).unwrap();
        let h2 = c.add_port(PortId(2), SegmentId(1)).unwrap();
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        for i in 0..4u8 {
            c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, &[i, i + 1, i + 2]))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"one"))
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
        c.add_static(SegmentId(1), mac(2), PortId(2)).unwrap();
        c.add_static(SegmentId(2), mac(4), PortId(3)).unwrap();
        c.ingress(h1, &frame_payload(mac(1).0, mac(2).0, b"x"))
            .unwrap();
        c.ingress(h4, &frame_payload(mac(5).0, mac(4).0, b"y"))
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
}
