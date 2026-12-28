//! In-memory Ethernet L2 port model — U4 first implementation unit
//! (v0.2.0 usernet integration, review 8125499151).
//!
//! Single shared-L2-segment model with one bounded inbox per port.
//! Purely in-memory: no sockets, no async, no VTEP, no TUN/TAP, and no
//! wiring into the L3 router (`router.rs` L3 behavior is untouched by
//! this unit).
//!
//! Ethernet II header handling is byte-level with explicit length
//! checks, exactly like the existing `vxlan.rs` Ethernet II codec:
//! the smoltcp `wire::EthernetFrame` type is compiled out in our
//! dependency build (feature-gated behind `medium-ethernet`, not
//! enabled via netstack-smoltcp), so the shared `ETH_LEN` and
//! EtherType constants from `vxlan` are reused instead. No dependency
//! or feature change is introduced by this unit.
//!
//! Scope of this first unit (normal path only):
//! - explicit port registration/leave with one unique unicast MAC per
//!   port (static registration; no dynamic MAC learning)
//! - known-unicast forwarding to the registered owner port, byte-exact
//! - input-port foldback prevention: a frame is never returned to its
//!   sender port (the standing bridge rule of
//!   docs/V0_2_0_USERNET_INTEGRATION.md §2)
//!
//! Unit 2 (review 8125870667) adds the explicit finite-resource
//! contract (port table, segment table, frame length; AGENTS.md §8.1)
//! and `L2Network`: a bounded set of independent in-memory segments
//! with per-segment port/MAC namespaces. Segments share nothing, so a
//! frame inside one segment cannot reach another.
//!
//! Unit 3 (review 8126137613) added normal broadcast delivery: a frame
//! addressed to `ff:ff:ff:ff:ff:ff` is delivered byte-exact to every
//! registered port of the same segment except the ingress port
//! (foldback prevention), all-or-nothing against the finite per-port
//! inbox bounds.
//!
//! Unit 4 (review 8126411735) corrects unit 3's scope: broadcast
//! delivery is an EXPLICIT model selection (`with_broadcast()`), not
//! the switch default. `EthernetSwitch::new()` keeps the standing
//! default of unit 1/2 — a broadcast frame is declined with
//! `DroppedGroup` just like any other group-addressed destination —
//! so no existing default behavior changed. Unit 4 also adds the
//! pending-frame release contract fixture (unregister drops a
//! departed port's unreceived frames; re-registration starts empty)
//! and minimal internal queue-resource counting
//! (`queued_frames`/`queued_bytes`).
//!
//! Unit 5 (review 8126678292) confirms normal ARP-equivalent usage on
//! top of the model: the model itself stays MAC-based and does NOT
//! interpret ARP (no new ARP stack — the fixtures reuse the existing
//! `vxlan.rs` ARP codec `parse_arp`/`build_arp_reply` from the
//! endpoint side only), and `L2Network` gains whole-model queue
//! counts as computed sums reusing the per-segment sums.
//!
//! Multicast (any other group-bit MAC), unknown-unicast flooding and
//! dynamic MAC learning are out of scope and keep their standing
//! drop outcomes — only the broadcast form of group delivery is
//! implemented, and only under explicit selection.
//!
//! Unit 6 (review 8127613103) adds a finite, purely observational
//! learning table (FDB) with normal update and expiry, plus its
//! release on a normal port leave and on segment removal. Learning
//! records which port last observed an ordinary unicast frame from a
//! registered MAC; it never feeds the delivery decision (static
//! registration stays the only owner truth) and never widens
//! unknown-unicast or group handling. Virtual time is explicit
//! (`advance_time`), so expiry is deterministic and needs no real
//! waiting.
//!
//! Unit 7 (review 8133539586) adds the small construction contract that
//! lets an explicit in-memory model user place a caller-supplied switch
//! (including `EthernetSwitch::with_broadcast()`) in each independent
//! segment: `L2Network::add_segment_with` reuses the existing duplicate-id
//! and `SEGMENT_CAP` checks and inserts the supplied switch as-is, and
//! `add_broadcast_segment` is the convenience for the existing explicit
//! broadcast model. `add_segment` still builds only the default switch,
//! so the standing default non-delivery is unchanged. New normal fixtures
//! show two independent explicit-BC segments (a normal ARP-equivalent
//! request/reply/data exchange in one, its own normal receive in the
//! other, no cross-segment leak), the contract preserving a supplied
//! default switch, duplicate ids rejected without rebuilding a segment,
//! and normal segment-level leave releasing that segment's pending frames
//! from the whole-model totals while another segment stays untouched.
//!
//! Deliberately NOT in this unit (mapping tracked in
//! docs/V0_2_0_U4_INTERNAL_L2.md): VNI-scoped forwarding (VXLAN
//! integration), unknown-unicast flooding, and multicast delivery
//! scope. The FDB is per segment (not per VNI) and is not consulted
//! for forwarding. Frames in those classes keep their distinct
//! outcome so a later unit changes observable behavior, not a silent
//! default.
//!
//! Unit 10 (review 8136163527) adds one test-only fixture that wraps
//! ordinary inner Ethernet frames with the shipped `vxlan.rs` codec and
//! moves them between registered ports of one in-memory segment. The
//! fixture is the only place the two meet: there is still no production
//! VXLAN/underlay/VTEP wiring, no VNI selection or access decision, and
//! real VNI/VTEP/ARP interoperability is unchanged and unmeasured.

use std::collections::{BTreeMap, VecDeque};

use crate::vxlan::ETH_LEN;

/// Per-port inbox bound: a slow endpoint cannot grow the switch without
/// limit (AGENTS.md §8.1 finite-resource rule).
const INBOX_CAP: usize = 64;

/// Maximum registered ports in one segment. The static registration
/// table is the model's FDB; this bounds both maps (`ports`,
/// `mac_owners`) per segment. Value is a model-level design choice;
/// the integration unit ties it to configuration.
const PORT_CAP: usize = 64;

/// Maximum segments in one `L2Network` (finite segment contract).
const SEGMENT_CAP: usize = 16;

/// Maximum learning entries in one segment's finite FDB (unit 6).
/// Equal to `PORT_CAP` by construction: an entry is only ever created
/// for a MAC bound to a registered port, and `register()` refuses new
/// ports beyond `PORT_CAP`, so the FDB cannot outgrow the port table.
/// The equal values keep the bound finite and provable while the two
/// tables stay in one-to-one correspondence; the integration unit may
/// decouple them and then needs an explicit overflow policy.
const FDB_CAP: usize = PORT_CAP;

/// Observation/management window (virtual seconds) of a learning
/// entry (unit 6). An entry not observed again within this window is
/// expired by `advance_time`. Model-level design value: the integration
/// unit derives the real window from configuration
/// (AGENTS.md §15.3 / §11.2), exactly as the frame and queue bounds
/// are tied to the underlay MTU.
const FDB_OBSERVE_WINDOW_SECS: u64 = 60;

/// Maximum accepted frame length in bytes. A finite memory bound for
/// the in-memory model, deliberately above common Ethernet and jumbo
/// sizes; the VXLAN integration unit derives the real bound from the
/// configured underlay MTU (AGENTS.md §15.3: underlay_mtu - 50).
const FRAME_CAP: usize = 16 * 1024;

/// Ethernet broadcast destination address. Delivery to it is the one
/// group-addressed form this model implements, and only when the
/// switch was built with the explicit `with_broadcast()` selection
/// (unit 4, review 8126411735); the default switch declines it with
/// `DroppedGroup` like every other group destination.
const BROADCAST_MAC: Mac = [0xFF; 6];

/// Ethernet MAC address of a registered port endpoint.
pub type Mac = [u8; 6];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum L2Error {
    /// The port id is already registered.
    PortAlreadyRegistered,
    /// Another registered port already owns this MAC.
    MacAlreadyInUse,
    /// The MAC is not a unicast endpoint address (group bit set).
    NotUnicastMac,
    /// The port id is not registered.
    PortNotRegistered,
    /// The segment's port table is at its finite capacity (`PORT_CAP`).
    PortTableFull,
    /// The segment id already exists in the network.
    SegmentAlreadyExists,
    /// The network's segment table is at its finite capacity
    /// (`SEGMENT_CAP`).
    SegmentTableFull,
}

/// Result of one forwarding attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardOutcome {
    /// Delivered byte-exact to the single registered owner port.
    Delivered { to: u32 },
    /// Broadcast (`ff:ff:ff:ff:ff:ff`) delivery on a switch explicitly
    /// built with `with_broadcast()`: the frame was copied byte-exact
    /// to every registered port of the segment except the ingress port
    /// (unit 3, gated to explicit selection in unit 4). `recipients`
    /// counts the delivered ports.
    Broadcasted { recipients: usize },
    /// Destination MAC has no registered owner. Unknown-unicast
    /// flooding is NOT implemented in this unit.
    DroppedUnknown,
    /// Destination is the sending port itself: foldback prevention.
    DroppedFoldback,
    /// Multicast destination (group bit set, not the broadcast
    /// address): multicast delivery scope is NOT implemented.
    DroppedGroup,
    /// Destination inbox full (finite per-port bound).
    DroppedInboxFull,
    /// Frame longer than the model's finite frame bound (`FRAME_CAP`).
    DroppedOversize,
    /// Frame shorter than the Ethernet II header.
    DroppedMalformed,
}

struct PortEntry {
    mac: Mac,
    inbox: VecDeque<Vec<u8>>,
}

/// One finite FDB learning entry (unit 6): the port that last observed
/// an ordinary unicast frame from `mac`, the virtual time of that
/// observation, and a saturating observation count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FdbEntry {
    /// Ingress port that last observed the frame carrying `mac`.
    pub port: u32,
    /// Virtual time (`EthernetSwitch::now`) of the last observation.
    pub last_seen: u64,
    /// Observations of this (mac, port) pair; saturating at `u64::MAX`.
    pub hits: u64,
}

/// Finite per-segment learning table (unit 6).
///
/// Observational only: nothing in this crate consults a table entry to
/// decide forwarding. Delivery remains on the static registration
/// (`EthernetSwitch::mac_owners`), so the FDB can record and expire
/// without changing what is delivered or to whom, and it never
/// introduces an owner for an unregistered MAC.
#[derive(Debug, Default)]
pub struct FdbTable {
    entries: BTreeMap<Mac, FdbEntry>,
}

impl FdbTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Live (unexpired) entry count. Computed, never cached.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry for `mac`, if it is still live (unit 6).
    pub fn get(&self, mac: &Mac) -> Option<FdbEntry> {
        self.entries.get(mac).copied()
    }

    /// Remove one entry (normal port leave, unit 6). Returns whether
    /// an entry was present.
    pub fn remove(&mut self, mac: &Mac) -> bool {
        self.entries.remove(mac).is_some()
    }

    /// Record or refresh one observation of `mac` arriving at `port`
    /// at virtual time `now` (unit 6).
    ///
    /// Returns `false` only when the table is at its finite bound
    /// (`FDB_CAP`) and `mac` has no entry. That state is unreachable
    /// by construction: entries are inserted only for MACs bound to a
    /// registered port, and `register()` refuses ports beyond
    /// `PORT_CAP == FDB_CAP`. The refusal keeps the contract explicit
    /// if a later unit decouples the caps; it neither evicts nor
    /// queues, and leaves all existing entries untouched.
    fn observe(&mut self, mac: Mac, port: u32, now: u64) -> bool {
        match self.entries.get_mut(&mac) {
            Some(entry) => {
                entry.port = port;
                entry.last_seen = now;
                entry.hits = entry.hits.saturating_add(1);
                true
            }
            None => {
                if self.entries.len() >= FDB_CAP {
                    return false;
                }
                self.entries.insert(
                    mac,
                    FdbEntry {
                        port,
                        last_seen: now,
                        hits: 1,
                    },
                );
                true
            }
        }
    }

    /// Drop every entry whose observation window has elapsed at `now`
    /// (unit 6) and return how many were dropped. Pure removal: no
    /// forwarding decision reads the table, so expiry cannot change a
    /// delivery. `now` is never before an entry's `last_seen` (time
    /// only advances), so no wrap or backdating is possible.
    pub fn expire(&mut self, now: u64) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| now.saturating_sub(entry.last_seen) < FDB_OBSERVE_WINDOW_SECS);
        before - self.entries.len()
    }
}

/// In-memory single-segment Ethernet port model.
///
/// Broadcast delivery is an explicit selection (`with_broadcast()`),
/// never the default: `new()`/`Default` keep the standing non-delivery
/// policy of units 1/2 for every group-addressed destination, including
/// `ff:ff:ff:ff:ff:ff` (unit 4 correction, review 8126411735 — unit 3
/// had made the new broadcast path the switch default, which was a
/// default-behavior change, not an explicit model selection).
#[derive(Default)]
pub struct EthernetSwitch {
    ports: BTreeMap<u32, PortEntry>,
    mac_owners: BTreeMap<Mac, u32>,
    /// Explicit model selection for broadcast delivery (unit 4).
    /// `false` on `new()`/`Default`: broadcast frames are declined
    /// with `DroppedGroup` exactly as in units 1/2.
    broadcast: bool,
    /// Deterministic model clock in virtual seconds (unit 6). Never
    /// read from a real clock: expiry is driven only by explicit
    /// `advance_time` calls, so tests and the next unit control it.
    now: u64,
    /// Finite observational learning table (unit 6). Never consulted
    /// for delivery; `mac_owners` above stays the only owner truth.
    fdb: FdbTable,
}

impl EthernetSwitch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicit selection of broadcast delivery (unit 4, review
    /// 8126411735): a `ff:ff:ff:ff:ff:ff` frame is copied byte-exact
    /// to every registered port of the segment except the ingress
    /// port, all-or-nothing against the finite per-port inbox bounds.
    /// This is a model-level choice for a caller that deliberately
    /// wants broadcast; nothing in this crate constructs it
    /// implicitly, and no configuration path selects it yet (the
    /// VXLAN integration unit decides how the real config maps to
    /// it).
    pub fn with_broadcast() -> Self {
        Self {
            broadcast: true,
            ..Self::default()
        }
    }

    /// Whether this switch was explicitly built with broadcast
    /// delivery (`with_broadcast()`).
    pub fn broadcast_enabled(&self) -> bool {
        self.broadcast
    }

    /// Register a port with its unicast endpoint MAC. One port owns one
    /// MAC and one MAC belongs to one port; both are enforced so the
    /// known-unicast owner is always unambiguous.
    pub fn register(&mut self, port: u32, mac: Mac) -> Result<(), L2Error> {
        if mac[0] & 0x01 != 0 {
            // Group bit (broadcast and multicast included): not a
            // normal endpoint address.
            return Err(L2Error::NotUnicastMac);
        }
        if self.ports.contains_key(&port) {
            return Err(L2Error::PortAlreadyRegistered);
        }
        if self.mac_owners.contains_key(&mac) {
            return Err(L2Error::MacAlreadyInUse);
        }
        // Finite port-table contract (AGENTS.md §8.1): the static FDB is
        // bounded per segment; a normal registration beyond the bound
        // is refused, never queued or silently dropped.
        if self.ports.len() >= PORT_CAP {
            return Err(L2Error::PortTableFull);
        }
        self.ports.insert(
            port,
            PortEntry {
                mac,
                inbox: VecDeque::new(),
            },
        );
        self.mac_owners.insert(mac, port);
        Ok(())
    }

    /// Normal leave: remove the port and its MAC binding. Frames to its
    /// MAC are no longer delivered, and — including the case where the
    /// port still holds unreceived delivered frames in its inbox —
    /// the whole port entry is released immediately: those pending
    /// frames are dropped with the entry, never handed to a later
    /// incarnation (a re-registration of the same port/MAC starts
    /// with an empty inbox). The port's finite FDB learning entry is
    /// released in the same operation (unit 6), so a departed terminal
    /// leaves no stale window behind. Returns whether the port had
    /// been registered.
    pub fn unregister(&mut self, port: u32) -> bool {
        match self.ports.remove(&port) {
            Some(entry) => {
                self.mac_owners.remove(&entry.mac);
                self.fdb.remove(&entry.mac);
                true
            }
            None => false,
        }
    }

    /// Whether the port is currently registered.
    pub fn is_registered(&self, port: u32) -> bool {
        self.ports.contains_key(&port)
    }

    /// Advance the model clock by `delta_secs` and expire every FDB
    /// entry whose observation window has elapsed (unit 6). Returns
    /// the number of expired entries.
    ///
    /// The clock is virtual and only moves by explicit calls: this
    /// model never reads a real clock, so tests and the next unit
    /// drive expiry with controlled times and no waiting. Delivery does
    /// not read the clock and is unaffected by advancing it.
    pub fn advance_time(&mut self, delta_secs: u64) -> usize {
        self.now = self.now.saturating_add(delta_secs);
        self.fdb.expire(self.now)
    }

    /// The live finite learning entry for `mac`, if one has been
    /// observed and not expired (unit 6). Observational only: the
    /// delivery decision never reads it.
    pub fn fdb_entry(&self, mac: &Mac) -> Option<FdbEntry> {
        self.fdb.get(mac)
    }

    /// Number of live (unexpired) learning entries in this segment
    /// (unit 6). Computed from the table, never cached.
    pub fn fdb_entries(&self) -> usize {
        self.fdb.len()
    }

    /// Forward one Ethernet II frame entered at port `from`. Delivery
    /// is byte-exact: the model stores the frame as given and never
    /// rewrites or re-encodes the header.
    pub fn forward(&mut self, from: u32, frame: &[u8]) -> Result<ForwardOutcome, L2Error> {
        let sender_mac = match self.ports.get(&from) {
            Some(entry) => entry.mac,
            None => return Err(L2Error::PortNotRegistered),
        };
        if frame.len() < ETH_LEN {
            return Ok(ForwardOutcome::DroppedMalformed);
        }
        if frame.len() > FRAME_CAP {
            // Finite memory contract: an oversized frame is dropped with
            // a distinct outcome rather than copied into an inbox.
            return Ok(ForwardOutcome::DroppedOversize);
        }
        // Ethernet II header: dst [0..6], src [6..12], ethertype
        // [12..14] — byte-level, as in the existing `vxlan.rs` codec.
        let mut dst = [0u8; 6];
        dst.copy_from_slice(&frame[0..6]);
        if dst == BROADCAST_MAC && self.broadcast {
            // Normal broadcast delivery, only on the explicit
            // `with_broadcast()` selection (unit 3; gated to explicit
            // by unit 4, review 8126411735). On the default switch
            // this branch is skipped and the frame falls through to
            // the group-bit decline below — the units 1/2 default.
            // The scope is exactly the registered ports of this segment
            // minus the ingress port (foldback prevention), the copy
            // is byte-exact, and delivery is all-or-nothing against
            // the finite per-port inbox bounds: if any recipient
            // inbox is full the frame is dropped for everyone rather
            // than partially delivered. A registered sender MAC is
            // always unicast (register rejects group MACs), so
            // broadcast never collides with the foldback rule below.
            let recipients: Vec<u32> = self
                .ports
                .keys()
                .copied()
                .filter(|&port| port != from)
                .collect();
            for &port in &recipients {
                if let Some(entry) = self.ports.get(&port) {
                    if entry.inbox.len() >= INBOX_CAP {
                        return Ok(ForwardOutcome::DroppedInboxFull);
                    }
                }
            }
            let count = recipients.len();
            for &port in &recipients {
                if let Some(entry) = self.ports.get_mut(&port) {
                    entry.inbox.push_back(frame.to_vec());
                }
            }
            return Ok(ForwardOutcome::Broadcasted { recipients: count });
        }
        if dst[0] & 0x01 != 0 {
            // Group-addressed destination this switch does not
            // deliver: multicast always, and broadcast unless the
            // explicit `with_broadcast()` selection was made above.
            return Ok(ForwardOutcome::DroppedGroup);
        }
        // Unit 6 (finite FDB normal lifecycle): record or refresh one
        // learning entry for this ordinary unicast frame's sender.
        // The sender identity is the ingress port's registered MAC —
        // the model never re-parses the Ethernet source field (the
        // units 1/2 contract), so no new trust source is introduced:
        // the learned MAC is already a statically registered owner.
        // This is purely observational: the delivery decision below
        // still uses `mac_owners` alone, so learning never changes
        // what is delivered, to whom, or the unknown-unicast drop
        // (a learned MAC always has a registered port, and its entry
        // is dropped when that port leaves).
        self.fdb.observe(sender_mac, from, self.now);
        if dst == sender_mac {
            // Never deliver a frame back to its ingress port.
            return Ok(ForwardOutcome::DroppedFoldback);
        }
        // MACs are unique per port, so the owner lookup cannot resolve
        // back to the sender (its own MAC was handled above).
        let to = match self.mac_owners.get(&dst) {
            Some(&port) => port,
            None => return Ok(ForwardOutcome::DroppedUnknown),
        };
        let entry = self.ports.get_mut(&to).ok_or(L2Error::PortNotRegistered)?; // invariant: owner is always registered
        if entry.inbox.len() >= INBOX_CAP {
            return Ok(ForwardOutcome::DroppedInboxFull);
        }
        entry.inbox.push_back(frame.to_vec());
        Ok(ForwardOutcome::Delivered { to })
    }

    /// Pop the oldest delivered frame from the port inbox. `None` when
    /// the port is unregistered or the inbox is empty.
    pub fn recv(&mut self, port: u32) -> Option<Vec<u8>> {
        self.ports.get_mut(&port)?.inbox.pop_front()
    }

    // ---- minimal internal queue-resource counting (unit 4,
    // review 8126411735) ----
    //
    // Computed sums over the bounded port table (never cached state,
    // so they cannot drift). These make the model's queue-resource
    // occupancy an observable countable number for normal use and
    // release checks, WITHOUT any large allocation or load test: the
    // worst-case theoretical queue-payload bound stays
    // SEGMENT_CAP × PORT_CAP × INBOX_CAP × FRAME_CAP
    // = 16 × 64 × 64 × 16,384 B = 1 GiB per `L2Network` (queue payload
    // only, per-frame bookkeeping excluded). That is a model-level
    // bound, deliberately NOT a measured RSS figure, and deliberately
    // generous at this stage: the practical byte budget is derived
    // from real configuration (underlay MTU, port counts) in the
    // VXLAN integration unit, per AGENTS.md §15.3/§17. Iterating at
    // most PORT_CAP inboxes keeps these O(ports × inbox) and bounded.

    /// Total number of frames currently held in all port inboxes of
    /// this segment.
    pub fn queued_frames(&self) -> usize {
        self.ports.values().map(|e| e.inbox.len()).sum()
    }

    /// Total queued frame bytes currently held in all port inboxes of
    /// this segment (sum of stored frame lengths; bookkeeping memory
    /// per frame is not counted).
    pub fn queued_bytes(&self) -> usize {
        self.ports
            .values()
            .map(|e| e.inbox.iter().map(|f| f.len()).sum::<usize>())
            .sum()
    }
}

/// A bounded set of independent in-memory L2 segments (U4 unit 2).
///
/// Segments share nothing: port ids and MAC bindings are per-segment
/// namespaces, and a frame forwarded inside one segment can never
/// reach another. The segment count is bounded (`SEGMENT_CAP`), and
/// every segment carries the same finite contract (`PORT_CAP` ports,
/// `INBOX_CAP` frames per port inbox, `FRAME_CAP` bytes per frame).
///
/// The segment id is a plain namespace key for the in-memory model. It
/// is not yet a VXLAN VNI mapping; VNI-scoped forwarding (per-VNI MAC
/// learning / FDB) is a later unit and no behavior here anticipates it.
#[derive(Default)]
pub struct L2Network {
    segments: BTreeMap<u32, EthernetSwitch>,
}

/// Read-only view of the in-memory L2 model's finite resource contract and
/// current usage (U4 unit 9).
///
/// Contract values are the existing compile-time constants. Usage is computed
/// on demand by reusing the existing per-segment sums (`queued_frames`,
/// `queued_bytes`, `fdb_entries_total`); no cached counter or device access
/// is added. This is an in-memory model/accounting view, not RSS or a real
/// device measurement. The contract constants are compile-time today; in a
/// future real integration they may become config-derived, while usage
/// remains a runtime count of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct L2ResourceSnapshot {
    pub segment_cap: usize,
    pub port_cap: usize,
    pub frame_cap: usize,
    pub inbox_cap: usize,
    pub fdb_cap: usize,
    pub segments: usize,
    pub queued_frames: usize,
    pub queued_bytes: usize,
    pub fdb_entries: usize,
}

impl L2Network {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a switch under `id` with the finite segment checks shared by
    /// every construction entry: duplicate-id and `SEGMENT_CAP` rejection
    /// before any insertion, then an unconditional insert. The supplied
    /// switch is inserted as-is, so its own model selection (default or
    /// explicit broadcast, or any other existing construction) is
    /// preserved rather than rebuilt.
    fn insert_segment(&mut self, id: u32, switch: EthernetSwitch) -> Result<(), L2Error> {
        if self.segments.contains_key(&id) {
            return Err(L2Error::SegmentAlreadyExists);
        }
        if self.segments.len() >= SEGMENT_CAP {
            return Err(L2Error::SegmentTableFull);
        }
        self.segments.insert(id, switch);
        Ok(())
    }

    /// Add a new empty segment. Normal lifecycle entry at the segment
    /// level; a re-added id starts empty (no stale ports or frames).
    pub fn add_segment(&mut self, id: u32) -> Result<(), L2Error> {
        self.insert_segment(id, EthernetSwitch::new())
    }

    /// Add a segment with a caller-supplied switch, reusing the existing
    /// finite segment management: the duplicate-id and `SEGMENT_CAP`
    /// checks are the same as `add_segment`, and the supplied switch is
    /// inserted as-is, so its own model selection (default or explicit
    /// broadcast, or any other existing construction) is preserved
    /// rather than rebuilt. This is the small construction contract that
    /// lets an in-memory model user place explicit-broadcast switches in
    /// independent segments (unit 7). No socket, no VTEP, no network, and
    /// no product path calls it yet.
    pub fn add_segment_with(&mut self, id: u32, switch: EthernetSwitch) -> Result<(), L2Error> {
        self.insert_segment(id, switch)
    }

    /// Convenience for the explicit broadcast model: an empty segment
    /// built by `EthernetSwitch::with_broadcast()`, reusing
    /// `add_segment_with` for the same duplicate-id and capacity checks.
    pub fn add_broadcast_segment(&mut self, id: u32) -> Result<(), L2Error> {
        self.add_segment_with(id, EthernetSwitch::with_broadcast())
    }

    /// Normal leave at the segment level: the whole segment and all its
    /// port/MAC bindings are removed. Returns whether the id existed.
    pub fn remove_segment(&mut self, id: u32) -> bool {
        self.segments.remove(&id).is_some()
    }

    /// Access one segment for register/forward/recv. `None` when the
    /// id is not present.
    pub fn segment(&mut self, id: u32) -> Option<&mut EthernetSwitch> {
        self.segments.get_mut(&id)
    }

    /// Number of currently present segments.
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    // ---- whole-model queue counting (unit 5, review 8126678292) ----
    //
    // Computed sums over the bounded segment table, REUSING the
    // per-segment computed sums (no new cached state, so they cannot
    // drift). Cost is O(SEGMENT_CAP × PORT_CAP × INBOX_CAP) and thus
    // bounded. Same model-level (not measured-RSS) meaning as the
    // per-segment counters of unit 4.

    /// Total frames currently held in all port inboxes of all segments
    /// of this network.
    pub fn queued_frames(&self) -> usize {
        self.segments.values().map(|s| s.queued_frames()).sum()
    }

    /// Total queued frame bytes currently held in all port inboxes of
    /// all segments of this network (sum of stored frame lengths;
    /// per-frame bookkeeping memory is not counted).
    pub fn queued_bytes(&self) -> usize {
        self.segments.values().map(|s| s.queued_bytes()).sum()
    }

    /// Total live (unexpired) learning entries across all segments
    /// (unit 6): a computed sum reusing each segment's per-segment
    /// count, with no cached state of its own. Bounded by
    /// `SEGMENT_CAP × FDB_CAP`; a segment-level normal leave drops
    /// that segment's entries from the total immediately.
    pub fn fdb_entries_total(&self) -> usize {
        self.segments.values().map(|s| s.fdb_entries()).sum()
    }

    /// Read-only snapshot of the finite contract constants and current model
    /// usage (unit 9). Reuses the existing computed sums; no new counter is
    /// stored. `fdb_entries` counts live learning entries (observation-only,
    /// not a delivery queue).
    pub fn resource_snapshot(&self) -> L2ResourceSnapshot {
        L2ResourceSnapshot {
            segment_cap: SEGMENT_CAP,
            port_cap: PORT_CAP,
            frame_cap: FRAME_CAP,
            inbox_cap: INBOX_CAP,
            fdb_cap: FDB_CAP,
            segments: self.segments.len(),
            queued_frames: self.queued_frames(),
            queued_bytes: self.queued_bytes(),
            fdb_entries: self.fdb_entries_total(),
        }
    }

    /// Theoretical in-memory queue payload upper bound from the existing
    /// contract constants: `SEGMENT_CAP × PORT_CAP × INBOX_CAP ×
    /// FRAME_CAP` (1 GiB with the current values). This is a model bound,
    /// not measured RSS. Returns `None` only if the product would overflow
    /// `usize` (not reachable with the current constants).
    pub fn queued_payload_upper_bound() -> Option<usize> {
        SEGMENT_CAP
            .checked_mul(PORT_CAP)?
            .checked_mul(INBOX_CAP)?
            .checked_mul(FRAME_CAP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vxlan::{
        build_arp_reply, build_packet, parse_arp, parse_packet, ETHERTYPE_ARP, ETHERTYPE_IPV4,
    };

    const MAC_A: Mac = [0x02, 0, 0, 0, 0, 0x01];
    const MAC_B: Mac = [0x02, 0, 0, 0, 0, 0x02];
    const MAC_C: Mac = [0x02, 0, 0, 0, 0, 0x03];

    /// Fixed Ethernet II frame (dst, src, ethertype, payload) built as
    /// plain bytes. The model must deliver exactly these bytes.
    fn eth_frame(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(ETH_LEN + payload.len());
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&src);
        frame.extend_from_slice(&ethertype.to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    /// Fixed 46-byte payload: header + payload = 60 bytes (the usual
    /// minimum Ethernet II frame size). Contents are arbitrary fixed
    /// bytes; no inner-packet validity is implied or checked at L2.
    const PAYLOAD: [u8; 46] = [0x5A; 46];
    /// Distinct 46-byte payloads for the unit 10 codec roundtrip, so a
    /// swapped/duplicated frame cannot pass a byte comparison.
    const PAYLOAD_2: [u8; 46] = [0xA5; 46];
    const PAYLOAD_3: [u8; 46] = [0x3C; 46];

    // ---- U4 unit 7 (review 8133539586): construction contract for
    // explicit-broadcast switches in independent segments, with normal
    // ARP-equivalent exchange, normal receive in the other segment, and
    // isolation. Purely in-memory, fixed frames, normal paths only:
    // no socket, no VTEP/VXLAN, no NIC/TUN, no network. FDB remains
    // observation-only (this unit adds no forwarding use of it). The
    // model still does not interpret ARP; the existing `vxlan.rs` codec
    // is reused from the endpoint side only.
    #[test]
    fn l2_network_two_explicit_bc_segments_arp_exchange_and_isolation() {
        let mut net = L2Network::new();
        assert_eq!(net.segment_count(), 0);
        net.add_broadcast_segment(1).unwrap();
        net.add_broadcast_segment(2).unwrap();
        assert_eq!(net.segment_count(), 2);
        assert!(net.segment(1).unwrap().broadcast_enabled());
        assert!(net.segment(2).unwrap().broadcast_enabled());

        let (mac_a, mac_b, mac_c) = (seg_mac(1, 1), seg_mac(1, 2), seg_mac(1, 3));
        let (mac_d, mac_e) = (seg_mac(2, 1), seg_mac(2, 2));
        net.segment(1).unwrap().register(1, mac_a).unwrap();
        net.segment(1).unwrap().register(2, mac_b).unwrap();
        net.segment(1).unwrap().register(3, mac_c).unwrap();
        net.segment(2).unwrap().register(1, mac_d).unwrap();
        net.segment(2).unwrap().register(2, mac_e).unwrap();

        let ip_a: [u8; 4] = [10, 30, 0, 10];
        let ip_b: [u8; 4] = [10, 30, 0, 20];
        let ip_c: [u8; 4] = [10, 30, 0, 30];

        // --- Segment 1: normal ARP-equivalent request broadcast ---
        let req_payload = arp_request_payload(mac_a, ip_a, ip_b);
        let req_frame = eth_frame(BROADCAST_MAC, mac_a, ETHERTYPE_ARP, &req_payload);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &req_frame),
            Ok(ForwardOutcome::Broadcasted { recipients: 2 })
        );
        // Isolation before draining: the other independent segment holds
        // nothing (no cross-segment leak in either direction).
        assert_eq!(
            net.segment(2).unwrap().recv(1),
            None,
            "no cross-segment leak 1->2"
        );
        assert_eq!(
            net.segment(2).unwrap().recv(2),
            None,
            "no cross-segment leak 1->2"
        );
        assert_eq!(net.segment(1).unwrap().queued_frames(), 2);
        assert_eq!(net.segment(1).unwrap().queued_bytes(), 2 * req_frame.len());

        let req_at_b = net
            .segment(1)
            .unwrap()
            .recv(2)
            .expect("request reaches port 2");
        let req_at_c = net
            .segment(1)
            .unwrap()
            .recv(3)
            .expect("request reaches port 3");
        assert_eq!(req_at_b, req_frame, "byte-exact copy at port 2");
        assert_eq!(req_at_c, req_frame, "byte-exact copy at port 3");
        assert_eq!(net.segment(1).unwrap().recv(1), None, "no foldback");
        assert_eq!(net.segment(1).unwrap().queued_frames(), 0, "normal release");

        // Endpoint decision at the fixture level: port 2 owns the
        // requested IP and answers; port 3 does not own it and stays
        // silent. Both requests are parsed with the existing codec.
        let req_b = parse_arp(&req_at_b[ETH_LEN..]).expect("existing codec parses request");
        assert_eq!(req_b.opcode, 1);
        assert_eq!(req_b.sender_mac, mac_a);
        assert_eq!(req_b.sender_ip, ip_a);
        assert_eq!(req_b.target_ip, ip_b);
        let req_c = parse_arp(&req_at_c[ETH_LEN..]).expect("existing codec parses request");
        assert_eq!(req_c.target_ip, ip_b);
        assert_ne!(req_c.target_ip, ip_c, "port 3 is not the owner");

        // Directed normal reply from the owner to the requester, built
        // by the existing `build_arp_reply`.
        let reply_payload = build_arp_reply(&req_b, mac_b, ip_b);
        let reply_frame = eth_frame(mac_a, mac_b, ETHERTYPE_ARP, &reply_payload);
        assert_eq!(
            net.segment(1).unwrap().forward(2, &reply_frame),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        let reply_at_a = net
            .segment(1)
            .unwrap()
            .recv(1)
            .expect("reply reaches requester");
        assert_eq!(reply_at_a, reply_frame, "byte-exact reply at port 1");
        assert_eq!(
            net.segment(1).unwrap().recv(2),
            None,
            "sender receives nothing back"
        );
        assert_eq!(
            net.segment(1).unwrap().recv(3),
            None,
            "reply reaches no other port"
        );
        let reply = parse_arp(&reply_at_a[ETH_LEN..]).expect("existing codec parses reply");
        assert_eq!(reply.opcode, 2);
        assert_eq!(reply.sender_mac, mac_b);
        assert_eq!(reply.sender_ip, ip_b);
        assert_eq!(reply.target_mac, mac_a);
        assert_eq!(reply.target_ip, ip_a);
        assert_eq!(net.segment(1).unwrap().queued_frames(), 0, "reply release");

        // Normal directed data exchange after resolution, both ways.
        let data_ab = eth_frame(mac_b, mac_a, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &data_ab),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv(2).as_deref(),
            Some(&data_ab[..]),
            "data A->B byte-exact"
        );
        let data_ba = eth_frame(mac_a, mac_b, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(2, &data_ba),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv(1).as_deref(),
            Some(&data_ba[..]),
            "data B->A byte-exact"
        );
        assert_eq!(
            net.segment(1).unwrap().queued_frames(),
            0,
            "normal release leaves nothing in segment 1"
        );

        // --- Segment 2: its own normal receive, independent of segment 1
        let seg2_ab = eth_frame(mac_e, mac_d, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            net.segment(2).unwrap().forward(1, &seg2_ab),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            net.segment(2).unwrap().recv(2).as_deref(),
            Some(&seg2_ab[..]),
            "segment 2 own data byte-exact"
        );
        assert_eq!(
            net.segment(2).unwrap().recv(1),
            None,
            "no foldback in segment 2"
        );
        assert_eq!(net.queued_frames(), 0, "both segments released");

        // Reverse direction: a segment 2 frame must not appear in
        // segment 1 either (isolation checked with a live delivery).
        let seg2_rev = eth_frame(mac_d, mac_e, ETHERTYPE_ARP, &[0x44; 46]);
        assert_eq!(
            net.segment(2).unwrap().forward(2, &seg2_rev),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv(1),
            None,
            "no cross-segment leak 2->1"
        );
        assert_eq!(
            net.segment(1).unwrap().recv(3),
            None,
            "no cross-segment leak 2->1"
        );
        assert_eq!(
            net.segment(2).unwrap().recv(1).as_deref(),
            Some(&seg2_rev[..]),
            "segment 2 receives its own reverse frame"
        );
        assert_eq!(net.queued_frames(), 0, "whole model released");
    }

    // ---- U4 unit 7 (review 8133539586): construction contract and
    // normal segment-level leave release, plus the standing default
    // contract. Purely in-memory, fixed frames, normal paths only: no
    // socket, no VTEP/VXLAN, no NIC/TUN, no network. FDB remains
    // observation-only.
    #[test]
    fn l2_network_construction_contract_leave_release_and_default_contract() {
        let mut net = L2Network::new();
        net.add_broadcast_segment(1).unwrap();
        net.add_segment(2).unwrap();
        net.add_broadcast_segment(3).unwrap();
        assert_eq!(net.segment_count(), 3);

        // Default segment 2: the standing non-delivery for broadcast is
        // unchanged (a plain add_segment builds EthernetSwitch::new()).
        net.segment(2).unwrap().register(1, seg_mac(2, 1)).unwrap();
        net.segment(2).unwrap().register(2, seg_mac(2, 2)).unwrap();
        let bc2 = eth_frame(BROADCAST_MAC, seg_mac(2, 1), ETHERTYPE_IPV4, &[0x51; 46]);
        assert_eq!(
            net.segment(2).unwrap().forward(1, &bc2),
            Ok(ForwardOutcome::DroppedGroup),
            "default segment must not deliver broadcast"
        );
        assert_eq!(net.segment(2).unwrap().queued_frames(), 0);

        // General contract with an explicitly supplied default switch:
        // it stays default (not silently upgraded to explicit broadcast).
        net.add_segment_with(4, EthernetSwitch::new()).unwrap();
        net.segment(4).unwrap().register(1, seg_mac(4, 1)).unwrap();
        net.segment(4).unwrap().register(2, seg_mac(4, 2)).unwrap();
        let bc4 = eth_frame(BROADCAST_MAC, seg_mac(4, 1), ETHERTYPE_IPV4, &[0x52; 46]);
        assert_eq!(
            net.segment(4).unwrap().forward(1, &bc4),
            Ok(ForwardOutcome::DroppedGroup),
            "add_segment_with preserves the supplied default selection"
        );

        // Duplicate id is refused and the existing segment is not
        // rebuilt: the explicit broadcast selection still holds.
        assert!(matches!(
            net.add_segment_with(1, EthernetSwitch::new()),
            Err(L2Error::SegmentAlreadyExists)
        ));
        assert_eq!(net.segment_count(), 4);
        assert!(net.segment(1).unwrap().broadcast_enabled());
        net.segment(1).unwrap().register(1, seg_mac(1, 1)).unwrap();
        net.segment(1).unwrap().register(2, seg_mac(1, 2)).unwrap();
        let dup = eth_frame(BROADCAST_MAC, seg_mac(1, 1), ETHERTYPE_IPV4, &[0x53; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &dup),
            Ok(ForwardOutcome::Broadcasted { recipients: 1 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv(2).as_deref(),
            Some(&dup[..]),
            "existing segment intact after the refused duplicate"
        );
        assert_eq!(net.segment(1).unwrap().recv(1), None, "no foldback");

        // Pending frames in segments 1 and 2; segment 3 is empty.
        let f1 = eth_frame(seg_mac(1, 2), seg_mac(1, 1), ETHERTYPE_IPV4, &[0x61; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &f1),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        let f2 = eth_frame(seg_mac(2, 2), seg_mac(2, 1), ETHERTYPE_IPV4, &[0x62; 46]);
        assert_eq!(
            net.segment(2).unwrap().forward(1, &f2),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(net.queued_frames(), 2);
        assert_eq!(net.queued_bytes(), f1.len() + f2.len());

        // Normal segment-level leave: segment 1's pending frame leaves
        // the whole-model totals, segment 2's frame is untouched, and
        // the removed segment is gone with its bindings.
        assert!(net.remove_segment(1));
        assert_eq!(net.segment_count(), 3);
        assert_eq!(net.queued_frames(), 1, "segment 2 pending frame remains");
        assert_eq!(net.queued_bytes(), f2.len());
        assert_eq!(
            net.segment(2).unwrap().recv(2).as_deref(),
            Some(&f2[..]),
            "segment 2 delivery unaffected by segment 1 leave"
        );
        assert_eq!(net.queued_frames(), 0);
        assert!(net.segment(1).is_none(), "removed segment is gone");

        // Re-adding the id starts empty: no stale port/MAC/FDB state.
        net.add_segment(1).unwrap();
        assert_eq!(net.segment(1).unwrap().queued_frames(), 0);
        assert_eq!(net.segment(1).unwrap().fdb_entries(), 0);
        net.segment(1).unwrap().register(1, seg_mac(1, 1)).unwrap();
        let stale = eth_frame(seg_mac(1, 2), seg_mac(1, 1), ETHERTYPE_IPV4, &[0x63; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &stale),
            Ok(ForwardOutcome::DroppedUnknown),
            "no stale registration after normal leave and re-add"
        );
        // The unknown destination is still not delivered, but the
        // observational FDB records the source on the ordinary unicast
        // path (unit 6: observation precedes the delivery decision, so a
        // drop also records). No entry exists for the unknown dst MAC.
        assert_eq!(
            net.segment(1).unwrap().fdb_entries(),
            1,
            "only the observed source is recorded"
        );
        assert_eq!(
            net.segment(1)
                .unwrap()
                .fdb_entry(&seg_mac(1, 1))
                .map(|e| (e.port, e.hits)),
            Some((1, 1))
        );
        assert!(net.segment(1).unwrap().fdb_entry(&seg_mac(1, 2)).is_none());

        // Full release: the last pending frame leaves the totals.
        net.segment(2).unwrap().register(3, seg_mac(2, 3)).unwrap();
        let f3 = eth_frame(seg_mac(2, 2), seg_mac(2, 3), ETHERTYPE_IPV4, &[0x64; 46]);
        assert_eq!(
            net.segment(2).unwrap().forward(3, &f3),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(net.queued_frames(), 1);
        assert_eq!(net.segment(2).unwrap().recv(2).as_deref(), Some(&f3[..]));
        assert_eq!(net.queued_frames(), 0, "whole model released");
        assert_eq!(net.queued_bytes(), 0);
    }

    #[test]
    fn l2_two_port_unicast_delivery_byte_exact() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        // Byte-exact delivery: the receiver gets the frame as given.
        assert_eq!(sw.recv(2).as_deref(), Some(&frame[..]));
        assert_eq!(sw.recv(2), None, "no duplicate delivery");
        assert_eq!(sw.recv(1), None, "sender port receives nothing");
    }

    #[test]
    fn l2_three_port_delivery_only_to_destination() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        let frame = eth_frame(MAC_C, MAC_A, ETHERTYPE_ARP, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 3 })
        );
        assert_eq!(sw.recv(3).as_deref(), Some(&frame[..]));
        assert_eq!(sw.recv(2), None, "unrelated port receives nothing");
        assert_eq!(sw.recv(1), None);
        // Bidirectional use on the same segment (normal reverse path).
        let back = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(3, &back),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv(1).as_deref(), Some(&back[..]));
    }

    #[test]
    fn l2_register_leave_normal_lifecycle() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        // One port / one MAC uniqueness.
        assert_eq!(sw.register(1, MAC_C), Err(L2Error::PortAlreadyRegistered));
        assert_eq!(sw.register(3, MAC_A), Err(L2Error::MacAlreadyInUse));
        // Normal delivery before leave.
        let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert!(sw.recv(2).is_some());
        // Normal leave: frames to the departed endpoint are no longer
        // delivered (no registered owner; flooding is a later unit).
        assert!(sw.unregister(2));
        assert!(!sw.is_registered(2));
        assert_eq!(sw.forward(1, &frame), Ok(ForwardOutcome::DroppedUnknown));
        // Re-registration with the same port/MAC: delivery resumes with
        // a fresh inbox (no stale frame from the previous incarnation).
        sw.register(2, MAC_B).unwrap();
        assert_eq!(sw.recv(2), None, "re-registered port starts empty");
        assert_eq!(
            sw.forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv(2).as_deref(), Some(&frame[..]));
        // Leave of a never-registered port is a no-op.
        assert!(!sw.unregister(9));
    }

    #[test]
    fn l2_standing_drop_policies() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        // Foldback: destination is the sending port itself.
        let own = eth_frame(MAC_A, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &own), Ok(ForwardOutcome::DroppedFoldback));
        // Broadcast destination on the DEFAULT switch: restored
        // standing default (unit 4 correction, review 8126411735 —
        // unit 3 had replaced this assert with a multicast example,
        // which was a default-behavior change). Broadcast delivery
        // exists only behind the explicit `with_broadcast()` selection
        // (see the dedicated fixtures below).
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &bc), Ok(ForwardOutcome::DroppedGroup));
        // Multicast destination (group bit, not the broadcast address):
        // multicast delivery scope stays out of the model's scope in
        // every configuration.
        let mc = eth_frame(
            [0x01, 0x00, 0x5E, 0, 0, 0x01],
            MAC_A,
            ETHERTYPE_IPV4,
            &PAYLOAD,
        );
        assert_eq!(sw.forward(1, &mc), Ok(ForwardOutcome::DroppedGroup));
        // Unknown unicast (no registered owner).
        let unknown = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &unknown), Ok(ForwardOutcome::DroppedUnknown));
        // Sender must be a registered port.
        assert_eq!(sw.forward(9, &mc), Err(L2Error::PortNotRegistered));
        // Frame shorter than the Ethernet II header.
        assert_eq!(
            sw.forward(1, &[0u8; 10]),
            Ok(ForwardOutcome::DroppedMalformed)
        );
        // Nothing was delivered through any of the drop outcomes above.
        assert_eq!(sw.recv(1), None);
        assert_eq!(sw.recv(2), None);
    }

    // ---- U4 unit 2 (review 8125870667): normal-path fixtures ----

    /// Eight distinct fixed frames, one per ethertype/payload byte, so
    /// per-frame byte equality is meaningful and FIFO order is
    /// observable (each frame is unique).
    fn frames_a_to_b() -> Vec<Vec<u8>> {
        (0..8u8)
            .map(|i| {
                let payload: [u8; 46] = [i; 46];
                let ethertype = if i % 2 == 0 {
                    ETHERTYPE_IPV4
                } else {
                    ETHERTYPE_ARP
                };
                eth_frame(MAC_B, MAC_A, ethertype, &payload)
            })
            .collect()
    }

    #[test]
    fn l2_multi_frame_fifo_order_and_byte_match() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        let frames = frames_a_to_b();
        // Normal burst: all eight delivered to the destination port.
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(
                sw.forward(1, frame),
                Ok(ForwardOutcome::Delivered { to: 2 }),
                "frame {i}"
            );
        }
        // FIFO ordering and byte-exact delivery: frames come out in
        // send order, each exactly the bytes that were forwarded.
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(sw.recv(2).as_deref(), Some(&frame[..]), "frame {i}");
        }
        assert_eq!(sw.recv(2), None, "inbox drained, no duplicates");
        assert_eq!(sw.recv(3), None, "non-destination port received nothing");
        assert_eq!(sw.recv(1), None, "sender port received nothing");
    }

    #[test]
    fn l2_segments_are_independent_namespaces() {
        let mut net = L2Network::new();
        net.add_segment(10).unwrap();
        net.add_segment(20).unwrap();
        assert_eq!(net.segment_count(), 2);
        // The same port ids AND the same MACs on both segments: port
        // and MAC namespaces are per segment, so no conflict arises.
        net.segment(10).unwrap().register(1, MAC_A).unwrap();
        net.segment(10).unwrap().register(2, MAC_B).unwrap();
        net.segment(20).unwrap().register(1, MAC_A).unwrap();
        net.segment(20).unwrap().register(2, MAC_B).unwrap();
        let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        let back = eth_frame(MAC_A, MAC_B, ETHERTYPE_ARP, &PAYLOAD);
        // Normal bidirectional delivery inside segment 10.
        assert_eq!(
            net.segment(10).unwrap().forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            net.segment(10).unwrap().recv(2).as_deref(),
            Some(&frame[..])
        );
        assert_eq!(
            net.segment(10).unwrap().forward(2, &back),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(net.segment(10).unwrap().recv(1).as_deref(), Some(&back[..]));
        // Segment 20 received nothing from segment 10 traffic.
        assert_eq!(net.segment(20).unwrap().recv(1), None);
        assert_eq!(net.segment(20).unwrap().recv(2), None);
        // Independent normal delivery inside segment 20 (same bytes,
        // separate namespace): both ports deliver and drain normally.
        assert_eq!(
            net.segment(20).unwrap().forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            net.segment(20).unwrap().recv(2).as_deref(),
            Some(&frame[..])
        );
        // Segment-level normal leave: removing 10 drops only its own
        // bindings; a re-added segment 10 starts with an empty
        // namespace, while segment 20 keeps its registrations.
        assert!(net.remove_segment(10));
        assert_eq!(net.segment_count(), 1);
        assert!(net.segment(10).is_none());
        net.add_segment(10).unwrap();
        net.segment(10).unwrap().register(1, MAC_A).unwrap();
        assert_eq!(
            net.segment(20).unwrap().register(1, MAC_C),
            Err(L2Error::PortAlreadyRegistered),
            "segment 20 bindings survive segment 10's removal/re-add"
        );
    }

    #[test]
    fn l2_finite_capacity_contract_normal_registrations() {
        let mut net = L2Network::new();
        // Segment table bound: SEGMENT_CAP normal additions succeed,
        // the next normal addition is refused (finite contract, not a
        // malformed-input case).
        for id in 0..SEGMENT_CAP as u32 {
            net.add_segment(id).unwrap();
        }
        assert_eq!(net.segment_count(), SEGMENT_CAP);
        assert_eq!(
            net.add_segment(SEGMENT_CAP as u32),
            Err(L2Error::SegmentTableFull)
        );
        assert_eq!(net.add_segment(0), Err(L2Error::SegmentAlreadyExists));
        // Port table bound inside one segment: PORT_CAP normal
        // registrations succeed, the next is refused.
        for i in 0..PORT_CAP as u8 {
            net.segment(0)
                .unwrap()
                .register(u32::from(i), [0x02, 0, 0, 0, 0, i])
                .unwrap();
        }
        assert_eq!(
            net.segment(0)
                .unwrap()
                .register(PORT_CAP as u32, [0x02, 0, 0, 0, 0, 0xAA]),
            Err(L2Error::PortTableFull)
        );
        // The bound is per segment: another segment still accepts the
        // same registrations (independent finite namespaces).
        net.segment(1)
            .unwrap()
            .register(0, [0x02, 0, 0, 0, 0, 0])
            .unwrap();
        // Normal delivery still works at a full port table.
        let frame = eth_frame(
            [0x02, 0, 0, 0, 0, 1],
            [0x02, 0, 0, 0, 0, 0],
            ETHERTYPE_IPV4,
            &PAYLOAD,
        );
        assert_eq!(
            net.segment(0).unwrap().forward(0, &frame),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(net.segment(0).unwrap().recv(1).as_deref(), Some(&frame[..]));
    }

    // ---- U4 unit 3 (review 8126137613), gated to explicit selection
    // by unit 4 (review 8126411735): normal broadcast delivery ----

    /// The restored standing default (review 8126411735): a normal
    /// fixed broadcast frame on a DEFAULT switch is declined and no
    /// port receives anything. Normal-input fixture only — the
    /// standing-drop abnormal cases live in
    /// `l2_standing_drop_policies` and are not part of this round's
    /// targeted execution.
    #[test]
    fn l2_broadcast_default_non_delivery() {
        let mut sw = EthernetSwitch::new();
        assert!(!sw.broadcast_enabled(), "default is non-delivery");
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        // One normal fixed frame addressed to the Ethernet broadcast.
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &bc), Ok(ForwardOutcome::DroppedGroup));
        // Declined, not queued: no port holds any frame.
        assert_eq!(sw.queued_frames(), 0);
        assert_eq!(sw.queued_bytes(), 0);
        assert_eq!(sw.recv(1), None, "sender receives nothing");
        assert_eq!(sw.recv(2), None, "port 2 receives nothing");
        assert_eq!(sw.recv(3), None, "port 3 receives nothing");
    }

    /// The explicit selection (review 8126411735 keeps unit 3's
    /// delivery semantics behind `with_broadcast()`): 3 ports, one
    /// normal fixed frame, byte-exact to both non-ingress ports, no
    /// foldback, no duplicates.
    #[test]
    fn l2_broadcast_explicit_delivery_three_ports() {
        let mut sw = EthernetSwitch::with_broadcast();
        assert!(sw.broadcast_enabled(), "explicit selection is observable");
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        // One normal fixed frame addressed to the Ethernet broadcast.
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &bc),
            Ok(ForwardOutcome::Broadcasted { recipients: 2 })
        );
        // Both other ports of the same segment receive the exact same
        // bytes (byte-exact copy per recipient, in send order).
        assert_eq!(sw.recv(2).as_deref(), Some(&bc[..]));
        assert_eq!(sw.recv(3).as_deref(), Some(&bc[..]));
        // No duplicates at either recipient.
        assert_eq!(sw.recv(2), None, "recipient 2 gets exactly one copy");
        assert_eq!(sw.recv(3), None, "recipient 3 gets exactly one copy");
        // Foldback prevention: the sender never receives its own
        // broadcast.
        assert_eq!(sw.recv(1), None, "no foldback to the broadcast sender");
    }

    // ---- U4 unit 4 (review 8126411735): pending-frame release and
    // minimal queue-resource counting ----

    /// Normal leave while the departing port still holds unreceived
    /// delivered frames (review 8126411735 item 2): the whole entry
    /// including those pending frames is released immediately, other
    /// ports' pending frames are untouched, and a re-registration of
    /// the same port/MAC starts from an empty inbox.
    #[test]
    fn l2_unregister_pending_frames_resource_release() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        // Normal small fixed frames: two delivered to port 2 and one
        // to port 3, all left unreceived in their inboxes.
        let f2a = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        let f2b = eth_frame(MAC_B, MAC_A, ETHERTYPE_ARP, &[0x5B; 46]);
        let f3 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &f2a), Ok(ForwardOutcome::Delivered { to: 2 }));
        assert_eq!(sw.forward(1, &f2b), Ok(ForwardOutcome::Delivered { to: 2 }));
        assert_eq!(sw.forward(1, &f3), Ok(ForwardOutcome::Delivered { to: 3 }));
        assert_eq!(sw.queued_frames(), 3, "three unreceived frames held");
        assert_eq!(sw.queued_bytes(), f2a.len() + f2b.len() + f3.len());
        // Normal leave of port 2 with its two frames still unreceived:
        // both pending frames are released with the entry.
        assert!(sw.unregister(2));
        assert_eq!(sw.queued_frames(), 1, "only port 3's pending frame remains");
        assert_eq!(sw.queued_bytes(), f3.len());
        // Other ports' pending frames survive the leave byte-exact.
        assert_eq!(sw.recv(3).as_deref(), Some(&f3[..]));
        // Re-registration of the same port/MAC starts empty: the two
        // old pending frames are gone, nothing is handed over.
        sw.register(2, MAC_B).unwrap();
        assert_eq!(sw.recv(2), None, "re-registered port starts empty");
        assert_eq!(sw.queued_frames(), 0);
        assert_eq!(sw.queued_bytes(), 0);
        // Delivery to the re-registered port resumes normally.
        assert_eq!(sw.forward(1, &f2a), Ok(ForwardOutcome::Delivered { to: 2 }));
        assert_eq!(sw.recv(2).as_deref(), Some(&f2a[..]));
        assert_eq!(sw.queued_frames(), 0, "drained again");
    }

    /// Minimal internal queue-resource counting (review 8126411735
    /// item 3): the counters are computed sums over the bounded port
    /// table — they rise exactly by the delivered frame lengths,
    /// fall on receive, and fall to zero when a departing port's
    /// pending frames are released. No large allocation or load test
    /// is involved anywhere in this fixture.
    #[test]
    fn l2_queued_resource_counts_normal_use() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        // Empty model: nothing queued.
        assert_eq!(sw.queued_frames(), 0);
        assert_eq!(sw.queued_bytes(), 0);
        // One normal frame delivered but unreceived.
        let f1 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &f1), Ok(ForwardOutcome::Delivered { to: 2 }));
        assert_eq!(sw.queued_frames(), 1);
        assert_eq!(sw.queued_bytes(), f1.len());
        // A second, different-length normal frame to another port:
        // counts accumulate across ports by exact frame length.
        let long_payload = [0x7A; 100];
        let f2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_ARP, &long_payload);
        assert_eq!(sw.forward(1, &f2), Ok(ForwardOutcome::Delivered { to: 3 }));
        assert_eq!(sw.queued_frames(), 2);
        assert_eq!(sw.queued_bytes(), f1.len() + f2.len());
        // Receiving a frame reduces the counts by exactly that frame.
        assert_eq!(sw.recv(2).as_deref(), Some(&f1[..]));
        assert_eq!(sw.queued_frames(), 1);
        assert_eq!(sw.queued_bytes(), f2.len());
        // A declined frame (unknown unicast) queues nothing.
        let unk = eth_frame([0x02, 0, 0, 0, 0, 0xEE], MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &unk), Ok(ForwardOutcome::DroppedUnknown));
        assert_eq!(sw.queued_frames(), 1);
        assert_eq!(sw.queued_bytes(), f2.len());
        // Leaving port 3 with its frame unreceived releases exactly it.
        assert!(sw.unregister(3));
        assert_eq!(sw.queued_frames(), 0);
        assert_eq!(sw.queued_bytes(), 0);
    }

    // ---- U4 unit 5 (review 8126678292): ARP-equivalent normal usage
    // on the in-memory model ----
    //
    // The model stays MAC-based and does NOT interpret ARP (review:
    // no new ARP stack when the model does not need to interpret it).
    // These fixtures reuse the existing `vxlan.rs` ARP codec
    // (`parse_arp` / `build_arp_reply`, RFC 826 Ethernet/IPv4 6/4
    // layout) from the endpoint side only: the request bytes are fixed
    // fixture bytes in the same layout as the existing
    // `vxlan::tests::arp_reply_roundtrip`, and the reply is built by
    // the existing `build_arp_reply`. Nothing here is wired into any
    // product acceptance/verification path or any real VTEP — this is
    // a normal in-memory data exchange, NOT an ARP real-environment
    // interop PASS.

    /// Fixed normal ARP request payload (RFC 826 Ethernet/IPv4, opcode
    /// 1), same layout as the existing `vxlan::tests::arp_reply_roundtrip`
    /// request fixture. `target_mac` is the conventional all-zero field
    /// of a request (owner unknown).
    fn arp_request_payload(sender_mac: Mac, sender_ip: [u8; 4], target_ip: [u8; 4]) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(28);
        pkt.extend_from_slice(&1u16.to_be_bytes()); // htype Ethernet
        pkt.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes()); // ptype IPv4
        pkt.push(6); // hlen
        pkt.push(4); // plen
        pkt.extend_from_slice(&1u16.to_be_bytes()); // opcode: request
        pkt.extend_from_slice(&sender_mac);
        pkt.extend_from_slice(&sender_ip);
        pkt.extend_from_slice(&[0u8; 6]); // target_mac unknown in a request
        pkt.extend_from_slice(&target_ip);
        pkt
    }

    /// Normal ARP-equivalent address resolution over the in-memory model
    /// (review 8126678292): three statically registered ports on one
    /// explicit-broadcast segment. Port 1 (A) broadcasts a normal ARP
    /// request; both other ports receive the exact bytes; the fixture
    /// endpoint owning the requested IP answers with a directed unicast
    /// ARP reply built by the existing `vxlan::build_arp_reply`; the
    /// requester then performs a normal directed data exchange with the
    /// resolved MAC. Transfer bytes, recipients, normal release, and
    /// resource counts are asserted separately.
    #[test]
    fn l2_arp_resolution_normal_exchange() {
        let mut sw = EthernetSwitch::with_broadcast();
        assert!(sw.broadcast_enabled());
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();
        let ip_a: [u8; 4] = [10, 20, 0, 10];
        let ip_b: [u8; 4] = [10, 20, 0, 20];
        let ip_c: [u8; 4] = [10, 20, 0, 30];

        // 1) Normal address-resolution request: A broadcasts one fixed
        //    "who-has ip_b, tell ip_a" ARP frame.
        let req_payload = arp_request_payload(MAC_A, ip_a, ip_b);
        let req_frame = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_ARP, &req_payload);
        assert_eq!(
            sw.forward(1, &req_frame),
            Ok(ForwardOutcome::Broadcasted { recipients: 2 })
        );
        // Resource counts: both unreceived copies are held in inboxes.
        assert_eq!(sw.queued_frames(), 2);
        assert_eq!(sw.queued_bytes(), 2 * req_frame.len());

        // 2) Recipients: both other ports receive the exact request
        //    bytes; the sender receives nothing (no foldback).
        let req_at_b = sw.recv(2).expect("request broadcast reaches port 2");
        let req_at_c = sw.recv(3).expect("request broadcast reaches port 3");
        assert_eq!(req_at_b, req_frame, "byte-exact copy at port 2");
        assert_eq!(req_at_c, req_frame, "byte-exact copy at port 3");
        assert_eq!(sw.recv(1), None, "no foldback of the request");
        // Normal receive release: drained inboxes return counts to zero.
        assert_eq!(sw.queued_frames(), 0);
        assert_eq!(sw.queued_bytes(), 0);

        // 3) Endpoint decision at the fixture level (the model does not
        //    interpret ARP): port 2 owns the requested IP and answers;
        //    port 3 does not own it and stays silent. Both requests are
        //    verified with the existing codec, payload behind the
        //    Ethernet header.
        let req_b = parse_arp(&req_at_b[ETH_LEN..]).expect("existing codec parses request");
        assert_eq!(req_b.opcode, 1);
        assert_eq!(req_b.sender_mac, MAC_A);
        assert_eq!(req_b.sender_ip, ip_a);
        assert_eq!(req_b.target_ip, ip_b);
        let req_c = parse_arp(&req_at_c[ETH_LEN..]).expect("existing codec parses request");
        assert_eq!(req_c.target_ip, ip_b);
        assert_ne!(req_c.target_ip, ip_c, "port 3 is not the owner");

        // 4) Directed normal reply: B answers A by unicast using the
        //    existing `build_arp_reply` (the fixed-gateway reply
        //    builder reused unchanged).
        let reply_payload = build_arp_reply(&req_b, MAC_B, ip_b);
        let reply_frame = eth_frame(MAC_A, MAC_B, ETHERTYPE_ARP, &reply_payload);
        assert_eq!(
            sw.forward(2, &reply_frame),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        let reply_at_a = sw.recv(1).expect("directed reply reaches the requester");
        assert_eq!(reply_at_a, reply_frame, "byte-exact reply at port 1");
        assert_eq!(sw.recv(2), None, "sender port receives nothing back");
        assert_eq!(sw.recv(3), None, "directed reply reaches no other port");
        let reply = parse_arp(&reply_at_a[ETH_LEN..]).expect("existing codec parses reply");
        assert_eq!(reply.opcode, 2);
        assert_eq!(reply.sender_mac, MAC_B);
        assert_eq!(reply.sender_ip, ip_b);
        assert_eq!(reply.target_mac, MAC_A);
        assert_eq!(reply.target_ip, ip_a);

        // 5) Normal directed data exchange after resolution: A sends one
        //    fixed data frame to the resolved MAC_B, and B answers in
        //    the reverse direction; byte-exact both ways, and
        //    everything ends released (no queued resource left).
        let data_a_to_b = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &data_a_to_b),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv(2).as_deref(), Some(&data_a_to_b[..]));
        let data_b_to_a = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &[0xA5; 46]);
        assert_eq!(
            sw.forward(2, &data_b_to_a),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv(1).as_deref(), Some(&data_b_to_a[..]));
        assert_eq!(sw.queued_frames(), 0, "normal release leaves nothing");
        assert_eq!(sw.queued_bytes(), 0);
    }

    /// Whole-model queue counting as computed sums over the bounded
    /// segment table (review 8126678292: reuse the existing
    /// per-segment computation sums): the `L2Network` totals are exact
    /// across independent segments, drop by exactly the received frame
    /// on normal receive release, and drop with a segment's own
    /// pending frames on the segment-level normal leave. Small fixed
    /// frames only; no load test.
    #[test]
    fn l2_network_queue_counts_computed_sums() {
        let mut net = L2Network::new();
        assert_eq!(net.queued_frames(), 0);
        assert_eq!(net.queued_bytes(), 0);
        net.add_segment(1).unwrap();
        net.add_segment(2).unwrap();
        net.segment(1).unwrap().register(1, MAC_A).unwrap();
        net.segment(1).unwrap().register(2, MAC_B).unwrap();
        net.segment(2).unwrap().register(1, MAC_A).unwrap();
        net.segment(2).unwrap().register(2, MAC_B).unwrap();
        // One normal fixed frame left pending in each independent
        // segment (delivered, unreceived).
        let f1 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        let f2 = eth_frame(MAC_A, MAC_B, ETHERTYPE_ARP, &[0xC3; 46]);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &f1),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            net.segment(2).unwrap().forward(2, &f2),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        // The network totals are the exact sum of the per-segment
        // occupancy across independent namespaces.
        assert_eq!(net.queued_frames(), 2);
        assert_eq!(net.queued_bytes(), f1.len() + f2.len());
        // Normal receive release in segment 1 drops exactly f1 from
        // the network totals; segment 2's pending frame is untouched.
        assert_eq!(net.segment(1).unwrap().recv(2).as_deref(), Some(&f1[..]));
        assert_eq!(net.queued_frames(), 1);
        assert_eq!(net.queued_bytes(), f2.len());
        // Segment-level normal leave releases that segment's pending
        // frames from the whole-model totals.
        assert!(net.remove_segment(2));
        assert_eq!(net.queued_frames(), 0);
        assert_eq!(net.queued_bytes(), 0);
        assert_eq!(net.segment_count(), 1, "segment 1 unaffected");
    }

    // ---- U4 unit 9 (review 8135928578): read-only resource contract /
    // current usage for an explicit small normal configuration ----
    //
    // In-memory model only. The snapshot is an accounting view (caps +
    // computed usage), not RSS or a device measurement. No limit change,
    // load test, real wiring, or ACL change. Reuses the existing
    // queued_frames/queued_bytes/fdb_entries_total sums.

    #[test]
    fn l2_resource_snapshot_contract_and_normal_usage() {
        let empty = L2Network::new().resource_snapshot();
        assert_eq!(empty.segment_cap, SEGMENT_CAP);
        assert_eq!(empty.port_cap, PORT_CAP);
        assert_eq!(empty.frame_cap, FRAME_CAP);
        assert_eq!(empty.inbox_cap, INBOX_CAP);
        assert_eq!(empty.fdb_cap, FDB_CAP);
        assert_eq!(empty.segments, 0);
        assert_eq!(empty.queued_frames, 0);
        assert_eq!(empty.queued_bytes, 0);
        assert_eq!(empty.fdb_entries, 0);
        assert_eq!(
            L2Network::queued_payload_upper_bound(),
            Some(SEGMENT_CAP * PORT_CAP * INBOX_CAP * FRAME_CAP)
        );
        assert_eq!(L2Network::queued_payload_upper_bound(), Some(1 << 30));

        let mut net = L2Network::new();
        net.add_segment(1).unwrap();
        net.segment(1).unwrap().register(1, MAC_A).unwrap();
        net.segment(1).unwrap().register(2, MAC_B).unwrap();

        // Normal registration only: no queue and no FDB entry yet.
        let after_register = net.resource_snapshot();
        assert_eq!(after_register.segments, 1);
        assert_eq!(after_register.queued_frames, 0);
        assert_eq!(after_register.queued_bytes, 0);
        assert_eq!(after_register.fdb_entries, 0);

        // One normal unicast delivered but unreceived: queue counts and the
        // sender's observation entry appear; the snapshot stays consistent.
        let f1 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            net.segment(1).unwrap().forward(1, &f1),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        let with_frame = net.resource_snapshot();
        assert_eq!(with_frame.segments, 1);
        assert_eq!(with_frame.queued_frames, 1);
        assert_eq!(with_frame.queued_bytes, f1.len());
        assert_eq!(with_frame.fdb_entries, 1, "sender observed (unit 6)");

        // Normal receive release: the queue returns to zero; the FDB
        // observation remains (it is not a queued frame).
        assert_eq!(net.segment(1).unwrap().recv(2).as_deref(), Some(&f1[..]));
        let drained = net.resource_snapshot();
        assert_eq!(drained.queued_frames, 0);
        assert_eq!(drained.queued_bytes, 0);
        assert_eq!(drained.fdb_entries, 1);

        // Normal sender leave releases the observed FDB entry; the segment
        // is then removed and the snapshot is empty again.
        assert!(net.segment(1).unwrap().unregister(1));
        let after_leave = net.resource_snapshot();
        assert_eq!(after_leave.fdb_entries, 0);
        assert_eq!(after_leave.queued_frames, 0);
        assert_eq!(after_leave.queued_bytes, 0);

        assert!(net.remove_segment(1));
        let removed = net.resource_snapshot();
        assert_eq!(removed.segments, 0);
        assert_eq!(removed.queued_frames, 0);
        assert_eq!(removed.queued_bytes, 0);
        assert_eq!(removed.fdb_entries, 0);
    }

    // ---- U4 unit 6 (review 8127613103): finite FDB normal lifecycle
    // management — observation, normal update, expiry, release ----
    //
    // Purely in-memory, fixed frames, normal paths only. The model
    // clock is virtual and only moved by explicit `advance_time`
    // calls, so every expiry below is exact and needs no real wait.
    // No abnormal input, spoofing, flooding or real network input is
    // involved, and no delivery outcome is expected to change.

    /// Fixed MAC of the i-th model terminal (i in 1..=64, so the
    /// u8 last octet is in range).
    fn mac_of_port(port: u32) -> Mac {
        [0x02, 0, 0, 0, 0, port as u8]
    }

    /// Fixed MAC of a terminal in a named explicit-BC segment of a
    /// multi-segment model (unit 7). The segment octet keeps the
    /// namespaces of independent segments visibly distinct while the
    /// last octet stays in u8 range for small port counts.
    fn seg_mac(segment: u32, port: u32) -> Mac {
        [0x02, 0, 0, 0, (segment as u8) << 4, port as u8]
    }

    /// Forward every (ingress port, frame) pair and collect the
    /// outcomes, failing the test on any `Err`. These fixtures only
    /// use registered ports and well-formed unicast frames.
    fn run_frames(sw: &mut EthernetSwitch, frames: &[(u32, Vec<u8>)]) -> Vec<ForwardOutcome> {
        frames
            .iter()
            .map(|(from, frame)| sw.forward(*from, frame).expect("normal frame delivery"))
            .collect()
    }

    /// Ordinary unicast frames from three registered terminals record
    /// one finite learning entry each (mac, last-observed port,
    /// virtual time, observation count) and update the existing entry
    /// on re-observation without duplicating it. Delivery is decided by
    /// the static registration table alone, so the fixture compares the
    /// learned switch against the expected outcomes of the ordinary
    /// unicast contract (destination port, per-port delivery order and
    /// byte-exact frames) — not against a second switch: both
    /// configurations learn, so an ON/OFF comparison would not be a
    /// control. An unknown destination is still dropped even though its
    /// sender is learned, and a dropped frame creates no entry for the
    /// unknown destination.
    #[test]
    fn l2_fdb_records_updates_and_delivery_is_unchanged() {
        // (ingress port, frame); the sender is the ingress port's
        // registered MAC, which is the model's sender identity.
        let frames: Vec<(u32, Vec<u8>)> = vec![
            (1, eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD)),
            (2, eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x11; 46])),
            (1, eth_frame(MAC_C, MAC_A, ETHERTYPE_ARP, &[0x22; 46])),
            (3, eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &[0x33; 46])),
        ];

        let mut learned = EthernetSwitch::new();
        learned.register(1, MAC_A).unwrap();
        learned.register(2, MAC_B).unwrap();
        learned.register(3, MAC_C).unwrap();

        // The expected outcomes of the ordinary unicast contract, in
        // frame order (destination port, in the model's ingress-port
        // sender identity):
        //   1. ingress 1 (MAC_A) -> MAC_B (port 2): Delivered { to: 2 }
        //   2. ingress 2 (MAC_B) -> MAC_C (port 3): Delivered { to: 3 }
        //   3. ingress 1 (MAC_A) -> MAC_C (port 3): Delivered { to: 3 }
        //   4. ingress 3 (MAC_C) -> MAC_B (port 2): Delivered { to: 2 }
        // The per-port sequences below are the explicit order/bytes
        // evidence: port 2 gets frame 1 then frame 4, port 3 gets
        // frame 2 then frame 3, port 1 receives nothing.
        let expected: Vec<ForwardOutcome> = vec![
            ForwardOutcome::Delivered { to: 2 },
            ForwardOutcome::Delivered { to: 3 },
            ForwardOutcome::Delivered { to: 3 },
            ForwardOutcome::Delivered { to: 2 },
        ];
        let observed = run_frames(&mut learned, &frames);
        assert_eq!(
            observed, expected,
            "explicit ordinary-unicast expectations (destination and order)"
        );

        // Per-port receive order, drained per port: port 2 gets frame 1
        // then frame 4, port 3 gets frame 2 then frame 3, port 1
        // receives nothing.
        let expected_by_port: [(u32, Vec<Vec<u8>>); 3] = [
            (1, Vec::new()),
            (2, vec![frames[0].1.clone(), frames[3].1.clone()]),
            (3, vec![frames[1].1.clone(), frames[2].1.clone()]),
        ];
        for (port, expected) in expected_by_port {
            let mut got: Vec<Vec<u8>> = Vec::new();
            while let Some(frame) = learned.recv(port) {
                got.push(frame);
            }
            assert_eq!(
                got, expected,
                "port {port}: delivery order and byte-exact frames"
            );
        }
        assert_eq!(
            learned.fdb_entries(),
            3,
            "one entry per distinct sender MAC"
        );

        // A: two observations from port 1; B: one from port 2;
        // C: one from port 3 (frames 1..4 in order).
        let a = learned.fdb_entry(&MAC_A).expect("A learned");
        assert_eq!((a.port, a.last_seen, a.hits), (1, 0, 2));
        let b = learned.fdb_entry(&MAC_B).expect("B learned");
        assert_eq!((b.port, b.last_seen, b.hits), (2, 0, 1));
        let c = learned.fdb_entry(&MAC_C).expect("C learned");
        assert_eq!((c.port, c.last_seen, c.hits), (3, 0, 1));

        // A normal re-observation updates the existing entry in place:
        // hits grows, last_seen moves to the current virtual time, and
        // the entry count stays 3 (no duplicate entry).
        assert_eq!(learned.advance_time(10), 0, "nothing expired at t=10");
        // Sender A (port 1) is observed again: its entry is refreshed
        // rather than duplicated, and delivery is unchanged.
        let refresh = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            learned.forward(1, &refresh),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        let a = learned.fdb_entry(&MAC_A).expect("A still learned");
        assert_eq!(
            (a.port, a.last_seen, a.hits),
            (1, 10, 3),
            "normal update refreshes"
        );
        assert_eq!(
            learned.fdb_entries(),
            3,
            "update does not duplicate the entry"
        );

        // The unknown-unicast drop is untouched by learning: learned
        // sender A still cannot deliver to an unregistered MAC, the
        // drop creates no entry for it, and the entry count is stable.
        let unk = eth_frame([0x02, 0, 0, 0, 0, 0xEE], MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(learned.forward(1, &unk), Ok(ForwardOutcome::DroppedUnknown));
        assert_eq!(
            learned.fdb_entries(),
            3,
            "a dropped frame learns no new entry"
        );
        assert!(learned.fdb_entry(&[0x02, 0, 0, 0, 0, 0xEE]).is_none());

        // Byte-exact delivery still works after the update and the
        // declined frame: the per-port drain above ran before this
        // forward, so the refreshed frame is the only copy on port 2.
        // Consume it, re-forward, and confirm exactly one byte-exact
        // copy with no duplicate.
        assert_eq!(learned.recv(2).as_deref(), Some(&refresh[..]));
        assert_eq!(learned.recv(2), None, "no duplicate after the first copy");
        assert_eq!(
            learned.forward(1, &refresh),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(learned.recv(2).as_deref(), Some(&refresh[..]));
        assert_eq!(learned.recv(2), None, "no duplicate delivery");
    }

    /// Normal expiry with controlled virtual time: the window boundary
    /// is exact (59s keeps the entry, 60s expires it), every normal
    /// send/receive pair is consumed and checked (no unconsumed frame is
    /// reused as if it were the new delivery), expiry never changes
    /// delivery (static registration still forwards a fresh, ordinary
    /// frame byte-exact), and re-observation after expiry re-creates
    /// the entry at the current time with a fresh observation count
    /// instead of reviving a stale window. `hits` counts observations
    /// on the registered port, not delivery successes: the observation
    /// is recorded before the delivery decision, so a drop also
    /// increments it.
    #[test]
    fn l2_fdb_expiry_boundary_and_delivery_unchanged() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();

        let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &frame),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        // Consume the first normal exchange and confirm the inbox is
        // empty, so a later frame cannot be mistaken for it.
        assert_eq!(sw.recv(2).as_deref(), Some(&frame[..]));
        assert_eq!(sw.recv(2), None, "no duplicate delivery");
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| e.last_seen), Some(0));

        // Inside the window: still live at t=59.
        assert_eq!(sw.advance_time(59), 0, "no entry expired at t=59");
        assert!(
            sw.fdb_entry(&MAC_A).is_some(),
            "entry live before the window elapses"
        );
        assert_eq!(sw.fdb_entries(), 1);

        // Exactly the window: expired at t=60.
        assert_eq!(sw.advance_time(1), 1, "60s total elapsed == window");
        assert_eq!(sw.fdb_entries(), 0, "entry expired at the boundary");
        assert!(sw.fdb_entry(&MAC_A).is_none());

        // Expiry is not a delivery change: a new ordinary frame with a
        // different payload still reaches B byte-exact through static
        // registration, and its own receipt is checked.
        let after = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[0x77; 46]);
        assert_ne!(after, frame, "the post-expiry frame is a different payload");
        assert_eq!(
            sw.forward(1, &after),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            sw.recv(2).as_deref(),
            Some(&after[..]),
            "fresh frame received"
        );
        assert_eq!(sw.recv(2), None, "no leftover or duplicate frame");
        assert_eq!(
            sw.fdb_entries(),
            1,
            "the new observation recorded a fresh entry"
        );

        // The fresh entry carries the current virtual time and a fresh
        // observation count (hits = observations on the port, not
        // deliveries); the old window is not revived.
        let entry = sw.fdb_entry(&MAC_A).expect("fresh entry");
        assert_eq!((entry.port, entry.last_seen, entry.hits), (1, 60, 1));

        // Advancing without any observation does not resurrect it.
        assert_eq!(sw.advance_time(59), 0, "live at t=119");
        assert!(sw.fdb_entry(&MAC_A).is_some());
        assert_eq!(sw.advance_time(1), 1, "expired at t=120");
        assert_eq!(sw.fdb_entries(), 0);
        assert_eq!(sw.recv(2), None, "no leftover frame after expiry");
    }

    /// Normal release: unregistering a port drops that terminal's FDB
    /// entry together with its registration (no stale window, and an
    /// entry cannot keep a MAC alive after its port leaves), other
    /// terminals' entries are untouched, and re-registration starts
    /// with no entry until that terminal is observed again. Segment
    /// removal drops that segment's entries from the whole-model
    /// total, and the FDB is per segment: the same MAC in two
    /// independent segments has two independent entries with
    /// independent expiry.
    #[test]
    fn l2_fdb_released_on_normal_leave_and_segment_removal() {
        let mut sw = EthernetSwitch::new();
        sw.register(1, MAC_A).unwrap();
        sw.register(2, MAC_B).unwrap();
        sw.register(3, MAC_C).unwrap();

        let f_ab = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        let f_bc = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x51; 46]);
        let f_ca = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x52; 46]);
        assert_eq!(
            sw.forward(1, &f_ab),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            sw.forward(2, &f_bc),
            Ok(ForwardOutcome::Delivered { to: 3 })
        );
        assert_eq!(
            sw.forward(3, &f_ca),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.fdb_entries(), 3);

        // Normal leave of port 2 (MAC_B): its entry is released with
        // the registration; A and C entries remain.
        assert!(sw.unregister(2));
        assert_eq!(sw.fdb_entries(), 2, "B's entry released with port 2");
        assert!(sw.fdb_entry(&MAC_B).is_none());
        assert!(sw.fdb_entry(&MAC_A).is_some());
        assert!(sw.fdb_entry(&MAC_C).is_some());

        // B's MAC is no longer an owner: delivery drops it, and
        // learning does not re-create an owner.
        assert_eq!(sw.forward(1, &f_ab), Ok(ForwardOutcome::DroppedUnknown));
        assert_eq!(sw.fdb_entries(), 2, "a dropped frame learns no entry for B");

        // Re-registration starts empty: B's entry reappears only when
        // B is observed again, and delivery resumes.
        sw.register(2, MAC_B).unwrap();
        assert!(
            sw.fdb_entry(&MAC_B).is_none(),
            "re-registered port starts with no entry"
        );
        assert_eq!(
            sw.forward(2, &f_bc),
            Ok(ForwardOutcome::Delivered { to: 3 })
        );
        assert_eq!(sw.fdb_entry(&MAC_B).map(|e| e.port), Some(2));
        assert_eq!(sw.fdb_entries(), 3);

        // Whole-model accounting across independent segments: the same
        // MAC in segment 1 and segment 2 has two entries, and
        // per-segment expiry affects only its own segment.
        let mut net = L2Network::new();
        net.add_segment(1).unwrap();
        net.add_segment(2).unwrap();
        for seg in [1u32, 2] {
            let segment = net.segment(seg).unwrap();
            segment.register(1, MAC_A).unwrap();
            segment.register(2, MAC_B).unwrap();
            let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            assert_eq!(
                segment.forward(1, &frame),
                Ok(ForwardOutcome::Delivered { to: 2 })
            );
        }
        assert_eq!(
            net.fdb_entries_total(),
            2,
            "two independent entries, one per segment"
        );

        // Expire segment 1 only; segment 2 keeps its entry.
        assert_eq!(net.segment(1).unwrap().advance_time(60), 1);
        assert_eq!(net.segment(1).unwrap().fdb_entries(), 0);
        assert_eq!(
            net.segment(2).unwrap().fdb_entries(),
            1,
            "segment 2 unaffected"
        );
        assert_eq!(net.fdb_entries_total(), 1);

        // Segment-level normal leave drops that segment's entries.
        assert!(net.remove_segment(2));
        assert_eq!(net.fdb_entries_total(), 0);
        assert_eq!(net.segment_count(), 1);
    }

    /// Finite capacity: the FDB is bounded by the port table, so the
    /// maximum live entries equals the maximum registered ports (64),
    /// all of them live and correct, and the 65th registration is
    /// refused by the existing `PortTableFull` bound — no overflow,
    /// no eviction, no queued state. A frame from a never-registered
    /// port is refused before any learning.
    #[test]
    fn l2_fdb_capacity_bounded_by_port_table() {
        const PORTS: u32 = 64;
        let mut sw = EthernetSwitch::new();
        for port in 1..=PORTS {
            sw.register(port, mac_of_port(port))
                .expect("normal registration within the finite contract");
        }
        assert_eq!(sw.fdb_entries(), 0, "empty FDB before any observation");

        // One ordinary unicast frame per terminal: exactly FDB_CAP
        // entries, and no earlier entry evicted.
        for port in 1..=PORTS {
            let dst = if port == PORTS { 1 } else { port + 1 };
            let frame = eth_frame(
                mac_of_port(dst),
                mac_of_port(port),
                ETHERTYPE_IPV4,
                &PAYLOAD,
            );
            assert_eq!(
                sw.forward(port, &frame),
                Ok(ForwardOutcome::Delivered { to: dst })
            );
        }
        assert_eq!(sw.fdb_entries(), FDB_CAP, "FDB finite bound == PORT_CAP");
        assert_eq!(sw.fdb_entry(&mac_of_port(1)).map(|e| e.port), Some(1));
        assert_eq!(
            sw.fdb_entry(&mac_of_port(PORTS)).map(|e| e.port),
            Some(PORTS)
        );

        // The bound is a contract, not a measured limit: a 65th port
        // is refused by the existing registration bound.
        assert_eq!(
            sw.register(PORTS + 1, mac_of_port(PORTS + 1)),
            Err(L2Error::PortTableFull)
        );
        assert_eq!(
            sw.fdb_entries(),
            FDB_CAP,
            "refused registration adds no entry"
        );

        // A frame from the new, never-registered port is refused
        // before any learning: the ingress is not a registered port.
        let frame = eth_frame(
            mac_of_port(1),
            mac_of_port(PORTS + 1),
            ETHERTYPE_IPV4,
            &PAYLOAD,
        );
        assert_eq!(
            sw.forward(PORTS + 1, &frame),
            Err(L2Error::PortNotRegistered)
        );
        assert_eq!(sw.fdb_entries(), FDB_CAP);
    }

    /// Learning source selection (unit 6): only ordinary unicast
    /// frames from a registered port create or update an entry. A
    /// broadcast (even with the explicit `with_broadcast()` delivery
    /// selection) and a group-addressed destination are not learning
    /// sources, so the table stays empty for them and their delivery
    /// paths are unchanged.
    #[test]
    fn l2_fdb_learning_source_selection() {
        // Broadcast on the explicit-broadcast switch: delivered to the
        // other port byte-exact as before, but no learning entry.
        let mut bc = EthernetSwitch::with_broadcast();
        bc.register(1, MAC_A).unwrap();
        bc.register(2, MAC_B).unwrap();
        let request = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            bc.forward(1, &request),
            Ok(ForwardOutcome::Broadcasted { recipients: 1 })
        );
        assert_eq!(bc.fdb_entries(), 0, "broadcast is not a learning source");
        assert_eq!(
            bc.recv(2).as_deref(),
            Some(&request[..]),
            "broadcast delivery unchanged"
        );

        // Group-addressed (multicast) on the default switch: declined
        // as before, and still no learning entry — and the next
        // unicast from the same sender records exactly one hit,
        // proving the group frame contributed nothing.
        let mut mc = EthernetSwitch::new();
        mc.register(1, MAC_A).unwrap();
        mc.register(2, MAC_B).unwrap();
        let group = eth_frame([0x01, 0, 0, 0, 0, 0x01], MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(mc.forward(1, &group), Ok(ForwardOutcome::DroppedGroup));
        assert_eq!(
            mc.fdb_entries(),
            0,
            "group destination is not a learning source"
        );

        let unicast = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            mc.forward(1, &unicast),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(mc.fdb_entries(), 1);
        assert_eq!(
            mc.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)),
            Some((1, 1)),
            "one entry, one hit: the group frame was not a learning source"
        );
    }

    // ---- U4 unit 10 (review 8136163527): the shipped VXLAN codec and
    // the in-memory L2 model combined in a test fixture only ----
    //
    // One fixed test VNI label is used as an opaque test constant. No
    // socket, underlay, VTEP, network input, VNI selection, or access
    // decision is involved; the model still moves an opaque Ethernet
    // frame between registered ports, and the inner Ethernet frame must
    // come back byte-identical on both sides. Neither `vxlan.rs` nor
    // `l2.rs` production code is changed by this unit. Real VNI/VTEP
    // boundaries and real ARP interoperability remain unmeasured.
    /// Existing VXLAN codec + in-memory L2 model: codec roundtrip, normal
    /// unicast delivery between two registered ports, per-step receive
    /// and release, and re-encapsulation byte equality (test-only,
    /// review 8136163527). No production wiring or new packet path.
    #[test]
    fn l2_vxlan_codec_roundtrip_and_normal_data_exchange() {
        const TEST_VNI: u32 = 100; // fixed test label only

        /// Wrap one inner Ethernet II frame with the existing codec:
        /// VXLAN header + Ethernet header + inner payload.
        fn wrap_vxlan(inner: &[u8], vni: u32) -> Vec<u8> {
            let dst: [u8; 6] = inner[0..6].try_into().expect("6-byte dst MAC");
            let src: [u8; 6] = inner[6..12].try_into().expect("6-byte src MAC");
            let ethertype = u16::from_be_bytes([inner[12], inner[13]]);
            build_packet(vni, src, dst, ethertype, &inner[14..])
        }

        /// Parse an outer VXLAN frame with the existing codec and
        /// reassemble the inner Ethernet frame byte-for-byte.
        fn unwrap_vxlan(frame: &[u8], vni: u32) -> Vec<u8> {
            let parsed =
                parse_packet(frame, vni).unwrap_or_else(|e| panic!("test codec parse failed: {e}"));
            eth_frame(
                parsed.dst_mac,
                parsed.src_mac,
                parsed.ethertype,
                &parsed.payload,
            )
        }

        let mut net = L2Network::new();
        assert_eq!(net.add_segment(7), Ok(()));
        {
            let seg = net.segment(7).expect("test segment");
            assert_eq!(seg.register(1, MAC_A), Ok(()));
            assert_eq!(seg.register(2, MAC_B), Ok(()));
        }

        // Three normal unidirectional steps with distinct payloads:
        // A->B, B->A, A->B. Each is received and released before the
        // next, so a swapped, duplicated, or leftover frame cannot
        // pass a byte comparison.
        let steps: [(u32, u32, Mac, Mac, [u8; 46]); 3] = [
            (1, 2, MAC_A, MAC_B, PAYLOAD),
            (2, 1, MAC_B, MAC_A, PAYLOAD_2),
            (1, 2, MAC_A, MAC_B, PAYLOAD_3),
        ];
        for (from, to_port, src, dst, payload) in steps {
            let inner = eth_frame(dst, src, ETHERTYPE_IPV4, &payload);

            // Codec roundtrip on the wire side before the model sees it,
            // including the fixed VNI label.
            let outer = wrap_vxlan(&inner, TEST_VNI);
            assert_eq!(
                unwrap_vxlan(&outer, TEST_VNI),
                inner,
                "ingress codec roundtrip (inner frame byte-exact)"
            );
            assert!(
                parse_packet(&outer, TEST_VNI.wrapping_add(1)).is_err(),
                "the fixed test VNI is the label actually used"
            );

            let seg = net.segment(7).expect("test segment");
            assert_eq!(
                seg.queued_frames(),
                0,
                "inbox empty before each normal step"
            );
            // The model carries the inner Ethernet frame; the codec is
            // the underlay representation around it. Pass the decoded
            // frame (not the original byte string) so the roundtrip-to-
            // delivery continuity is explicit.
            let decoded = unwrap_vxlan(&outer, TEST_VNI);
            assert_eq!(
                seg.forward(from, &decoded),
                Ok(ForwardOutcome::Delivered { to: to_port })
            );
            let got = seg.recv(to_port).expect("destination port received");
            assert_eq!(got, decoded, "inner frame byte-exact through the model");
            assert_eq!(
                wrap_vxlan(&got, TEST_VNI),
                outer,
                "re-encapsulated form byte-exact"
            );
            assert_eq!(
                seg.queued_frames(),
                0,
                "received frame released; no leftover or swapped frame"
            );
        }

        // Learning is observational and did not change delivery: two
        // endpoints were seen (A twice, B once) while the model still
        // delivered by static registration alone.
        let seg = net.segment(7).expect("test segment");
        assert_eq!(
            seg.fdb_entries(),
            2,
            "one observational entry per seen endpoint"
        );
        assert_eq!(
            seg.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)),
            Some((1, 2))
        );
        assert_eq!(
            seg.fdb_entry(&MAC_B).map(|e| (e.port, e.hits)),
            Some((2, 1))
        );

        // Normal release: segment removal drops ports, inboxes and
        // learning entries; nothing remains queued or registered.
        assert!(net.remove_segment(7));
        assert_eq!(net.segment_count(), 0);
        assert_eq!(net.queued_frames(), 0);
        assert_eq!(net.queued_bytes(), 0);
        assert_eq!(net.fdb_entries_total(), 0);
    }
}
