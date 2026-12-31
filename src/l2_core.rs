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
//! Scope boundary (U4-R3a): forwarding, per-port queues, arbitrary
//! ingress source-MAC restriction and VNI adapter mapping are NOT
//! implemented here. There is no egress/queue API yet, so `ingress`
//! updates the FDB and reports the learning outcome without delivering
//! any frame; the next unit adds delivery without changing this contract.
//!
//! License: original code, MIT OR Apache-2.0. The OpenBSD ISC-2-clause
//! material this is modelled on is NOT copied; see the porting mapping in
//! `docs/results/R42/U4_R0_R1_R2_DESIGN_AUDIT.md` §2.3.

use std::collections::BTreeMap;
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

/// Real-time clock (seconds since the Unix epoch). Fixtures must use
/// `VirtualClock` for determinism.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// Finite resource policy. Every value is explicit: this core has no
/// product defaults. `max_macs_per_port` counts dynamic entries only;
/// static entries are explicit management and are not counted against it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub max_segments: u32,
    pub max_ports: u32,
    pub max_ports_per_segment: Option<u32>,
    pub max_fdb: u32,
    pub max_macs_per_port: Option<u32>,
    /// Virtual seconds before a dynamic entry expires. Must be non-zero.
    pub dynamic_timeout: u64,
}

/// Result of one ingress learning decision (delivery is deferred in R3a).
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
    pub stats: Stats,
}

/// Connector-independent L2 core. Single owner, synchronous, `&mut self`
/// state transitions with an injected shared clock.
pub struct Core {
    policy: Policy,
    clock: Arc<dyn Clock>,
    segments: BTreeMap<SegmentId, u32>,
    ports: BTreeMap<PortId, PortState>,
    fdb: BTreeMap<(SegmentId, Mac), FdbEntry>,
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
        Ok(Self {
            policy,
            clock,
            segments: BTreeMap::new(),
            ports: BTreeMap::new(),
            fdb: BTreeMap::new(),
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
        if let Some(used) = self.segments.get_mut(&segment) {
            *used += 1;
        }
        self.stats.ports_added += 1;
        Ok(handle)
    }

    /// Remove a port and reclaim its dynamic/static FDB entries only.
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
        self.stats.ports_removed += 1;
        Ok(())
    }

    pub fn remove_segment(&mut self, segment: SegmentId) -> Result<(), CoreError> {
        if !self.segments.contains_key(&segment) {
            return Err(CoreError::SegmentNotFound);
        }
        let before = self.fdb.len();
        self.ports.retain(|_, state| state.segment != segment);
        self.segments.remove(&segment);
        self.fdb.retain(|(seg, _), _| *seg != segment);
        let removed = before - self.fdb.len();
        self.stats.reclaimed_entries += removed as u64;
        Ok(())
    }

    /// Explicit static destination registration. Dynamic learning never
    /// overwrites a static entry. Re-registering the same static key is
    /// idempotent; a dynamic entry for the same key is rejected so the
    /// two management mechanisms are not conflated.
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
            Some(existing) if existing.kind == Kind::Static => return Ok(()),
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

    pub fn lookup(&self, segment: SegmentId, mac: Mac) -> Option<FdbEntry> {
        self.fdb.get(&(segment, mac)).copied()
    }

    /// Learn/refresh/move the source MAC of one ingress frame. Frames are
    /// parsed as Ethernet II (dst/src/ethertype); only the source address
    /// affects the FDB in R3a.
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
        let src = Mac([frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]]);
        let now = self.clock.now();

        if src.is_zero() {
            self.stats.not_learned_source += 1;
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::ZeroSource,
            });
        }
        if src.is_group() {
            self.stats.not_learned_source += 1;
            return Ok(IngressOutcome::NotLearned {
                mac: src,
                reason: SourceReject::GroupSource,
            });
        }

        let key = (state.segment, src);
        let existing = self.fdb.get(&key).copied();
        match existing {
            Some(existing) if existing.kind == Kind::Static => {
                self.stats.static_blocked += 1;
                Ok(IngressOutcome::StaticProtected { mac: src })
            }
            Some(existing) => {
                let moved = existing.port != handle.port;
                let entry = FdbEntry {
                    port: handle.port,
                    generation: handle.generation,
                    kind: Kind::Dynamic,
                    last_seen: now,
                    hits: existing.hits.saturating_add(1),
                };
                self.fdb.insert(key, entry);
                if moved {
                    if let Some(old) = self.ports.get_mut(&existing.port) {
                        old.dynamic_macs = old.dynamic_macs.saturating_sub(1);
                    }
                    if let Some(cur) = self.ports.get_mut(&handle.port) {
                        cur.dynamic_macs += 1;
                    }
                    self.stats.moved += 1;
                    Ok(IngressOutcome::Learned {
                        mac: src,
                        port: handle.port,
                        generation: handle.generation,
                        action: LearnAction::Moved,
                    })
                } else {
                    self.stats.refreshed += 1;
                    Ok(IngressOutcome::Learned {
                        mac: src,
                        port: handle.port,
                        generation: handle.generation,
                        action: LearnAction::Refreshed,
                    })
                }
            }
            None => {
                if self.fdb.len() as u32 >= self.policy.max_fdb {
                    self.stats.dropped_full += 1;
                    return Ok(IngressOutcome::NotLearned {
                        mac: src,
                        reason: SourceReject::FdbFull,
                    });
                }
                if let Some(limit) = self.policy.max_macs_per_port {
                    let used = self
                        .ports
                        .get(&handle.port)
                        .map(|p| p.dynamic_macs)
                        .unwrap_or(0);
                    if used >= limit {
                        self.stats.dropped_mac_limit += 1;
                        return Ok(IngressOutcome::NotLearned {
                            mac: src,
                            reason: SourceReject::MacLimitPerPort,
                        });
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
                if let Some(cur) = self.ports.get_mut(&handle.port) {
                    cur.dynamic_macs += 1;
                }
                self.stats.learned += 1;
                Ok(IngressOutcome::Learned {
                    mac: src,
                    port: handle.port,
                    generation: handle.generation,
                    action: LearnAction::Added,
                })
            }
        }
    }

    /// Drop dynamic entries older than or equal to the timeout at `now`.
    /// Static entries never expire.
    pub fn expire(&mut self, now: u64) -> usize {
        let timeout = self.policy.dynamic_timeout;
        let before = self.fdb.len();
        self.fdb.retain(|_, entry| {
            entry.kind == Kind::Static || now.saturating_sub(entry.last_seen) < timeout
        });
        let expired = before - self.fdb.len();
        if expired > 0 {
            self.stats.expired += expired as u64;
            let mut per_port: BTreeMap<PortId, u32> = BTreeMap::new();
            for entry in self.fdb.values() {
                if entry.kind == Kind::Dynamic {
                    *per_port.entry(entry.port).or_insert(0) += 1;
                }
            }
            for (port, count) in per_port {
                if let Some(state) = self.ports.get_mut(&port) {
                    state.dynamic_macs = count;
                }
            }
        }
        expired
    }

    pub fn snapshot(&self) -> Snapshot {
        let dynamic_entries = self
            .fdb
            .values()
            .filter(|e| e.kind == Kind::Dynamic)
            .count() as u32;
        let static_entries = self.fdb.values().filter(|e| e.kind == Kind::Static).count() as u32;
        let mut dynamic_macs_per_port: BTreeMap<PortId, u32> = BTreeMap::new();
        for entry in self.fdb.values() {
            if entry.kind == Kind::Dynamic {
                *dynamic_macs_per_port.entry(entry.port).or_insert(0) += 1;
            }
        }
        Snapshot {
            segments: self.segments.len() as u32,
            ports: self.ports.len() as u32,
            fdb_entries: self.fdb.len() as u32,
            dynamic_entries,
            static_entries,
            dynamic_macs_per_port,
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

    fn policy(max_fdb: u32, max_macs_per_port: Option<u32>) -> Policy {
        Policy {
            max_segments: 8,
            max_ports: 8,
            max_ports_per_segment: None,
            max_fdb,
            max_macs_per_port,
            dynamic_timeout: 60,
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
        assert_eq!(c.expire(61), 2);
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
        assert_eq!(c.expire(59), 0);
        assert!(c.lookup(SegmentId(1), mac(1)).is_some());
        clock.advance(1);
        assert_eq!(c.expire(60), 1);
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
}
