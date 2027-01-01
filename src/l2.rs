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
//!
//! Unit 12 (review 8138638728) adds the port-level normal frame
//! delivery contract: an explicit `with_port_delivery()` mode whose
//! Ethernet-link ingress queues one frame per egress port (not once per
//! terminal behind it) in a per-port receive FIFO, with static
//! registration ownership authoritative and a live FDB entry that
//! agrees with it supplying the learned delivery basis. The
//! terminal-inbox path and `new()`/`Default` are unchanged.
//!
//! Unit 12 correction (review 8139196744): in port-delivery mode the
//! live FDB entry must agree with static ownership and actually choose
//! the egress; a missing/stale/expired entry is a non-delivery
//! (`DroppedUnlearned`), never a static fallback. In the explicit
//! port-delivery+BC combination the broadcast source is learned so an
//! ARP-equivalent request can seed the reply's destination; the
//! terminal-inbox BC path (`with_broadcast()` without port delivery)
//! remains non-learning. The terminal-inbox and port FIFO queues share
//! one per-segment payload budget, so the combined network bound stays
//! 1 GiB, not 2 GiB.
//!
//! Unit 11 (review 8137838783) adds explicit multi-terminal ports and
//! the first dynamic-FDB delivery path: one Ethernet-side port may own
//! several normal terminal MACs (each with its own inbox) through the
//! explicit `add_terminal` construction, and an
//! explicitly selected dynamic-delivery switch (`with_dynamic_delivery`)
//! consults the finite FDB first for ordinary known-unicast delivery,
//! using static registration ownership as the authoritative fallback and
//! staleness check. The default `new()`/`Default` switch and the
//! `register` one-MAC-per-port contract are unchanged. Unknown-unicast
//! flooding and multicast delivery scopes remain out of scope; broadcast
//! remains the explicit `with_broadcast()` selection and, for the first
//! multi-terminal time, delivers to every terminal on a recipient port
//! except the ingress port (the single-terminal cases are unchanged).

use std::collections::{BTreeMap, VecDeque};

use crate::vxlan::ETH_LEN;

/// Per-port inbox bound: a slow endpoint cannot grow the switch without
/// limit (AGENTS.md §8.1 finite-resource rule). The standing terminal
/// inboxes and, in the unit 12 port-level path, each port's receive FIFO
/// share this finite per-port bound.
const INBOX_CAP: usize = 64;

/// Maximum registered ports in one segment. The static registration
/// table is the model's FDB; this bounds both maps (`ports`,
/// `mac_owners`) per segment. Value is a model-level design choice;
/// the integration unit ties it to configuration. The product-side
/// VXLAN link boundary (`src/vxlan_link.rs`) reuses this as the
/// per-link port cap so a link cannot be configured beyond the L2
/// port table it is built on.
pub(crate) const PORT_CAP: usize = 64;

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
pub const FRAME_CAP: usize = 16 * 1024;

/// Combined per-segment payload bound for every queue (the standing
/// terminal inboxes and the unit 12 port-level FIFO):
/// `PORT_CAP * INBOX_CAP * FRAME_CAP` (64 MiB with current values). The
/// two queue families are alternative ingress paths in normal use, but
/// the budget is shared and enforced at enqueue time, so a caller that
/// uses both cannot exceed it; multiplied by `SEGMENT_CAP` this keeps the
/// network total at 1 GiB rather than 2 GiB (unit 12 correction,
/// review 8139196744). Model-level bound, not measured RSS.
const fn switch_queue_payload_bound() -> usize {
    PORT_CAP * INBOX_CAP * FRAME_CAP
}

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
    /// A frame entered a multi-terminal port (unit 11) whose Ethernet
    /// source is not one of that port's registered terminal MACs.
    SenderNotRegistered,
    /// The port id is not registered.
    PortNotRegistered,
    /// `ingress_port` was called on a switch not built with the explicit
    /// unit 12 `with_port_delivery()` selection; the terminal-inbox path
    /// is unchanged and the port-level path is opt-in.
    PortDeliveryDisabled,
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
    /// Combined queue payload bound for this segment would be exceeded
    /// (shared terminal-inbox/port-FIFO budget); nothing was queued.
    DroppedPayloadBound,
    /// Frame longer than the model's finite frame bound (`FRAME_CAP`).
    DroppedOversize,
    /// Frame shorter than the Ethernet II header.
    DroppedMalformed,
}

/// Result of one unit 12 port-level ingress/forward. The standing
/// terminal-inbox `ForwardOutcome` is unchanged. `DeliveredLearned`
/// means a live FDB entry agreed with static ownership and was used as
/// the delivery basis. In port mode there is no static fallback: a
/// statically owned destination with no live agreeing FDB entry is
/// `DroppedUnlearned`, and the send does not create or refresh a learned
/// entry. Both carry the egress port, and the frame is queued once on
/// that port regardless of the number of terminal MACs behind it.
/// Explicit broadcast reports the number of recipient ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortForwardOutcome {
    /// Delivered to `to` through a live FDB entry that agrees with static
    /// ownership (unit 12).
    DeliveredLearned { to: u32 },
    /// Unicast destination accepted on several ports: a flooded unknown
    /// unicast (or a multiple-copy acceptance), not a single learned
    /// destination. `recipients` is the number of copies the core actually
    /// accepted; the caller must not re-derive or invent a single `to`.
    DeliveredFlooded { recipients: usize },
    /// Explicit broadcast (`with_port_delivery_and_broadcast`) copied the
    /// frame once to every other port of the segment, all-or-nothing
    /// against the finite per-port queue bounds.
    Broadcasted { recipients: usize },
    /// Multicast destination (group bit set, not the broadcast address):
    /// multicast delivery scope is not implemented.
    DroppedGroup,
    /// Destination MAC has no registered owner and no learned entry:
    /// unknown unicast is not delivered (unchanged policy).
    DroppedUnknown,
    /// Destination MAC has a static owner but no live FDB entry agreeing
    /// with it (unlearned or expired): port-mode unicast is not
    /// delivered and no learning is created by this send. Unit 12
    /// correction (review 8139196744) removes the old static fallback.
    DroppedUnlearned,
    /// Destination is the ingress port (including a different terminal
    /// behind it): foldback prevention.
    DroppedFoldback,
    /// Destination port queue is full (finite per-port bound).
    DroppedInboxFull,
    /// Combined queue payload bound for this segment would be exceeded
    /// (shared terminal-inbox/port-FIFO budget); nothing was queued.
    DroppedPayloadBound,
    /// Frame longer than the model's finite frame bound (`FRAME_CAP`).
    DroppedOversize,
    /// Frame shorter than the Ethernet II header.
    DroppedMalformed,
}

/// One registered Ethernet port and its terminals (unit 11).
///
/// The standing default (unit 1/2/6) is one terminal MAC per port with
/// one inbox: `register` creates this shape and still refuses a second
/// MAC on an existing port. The explicit `add_terminal` adds another
/// terminal to a port, which then keeps one inbox per terminal MAC so a
/// frame is delivered byte-exact to the destination terminal, not just
/// to the port. The terminal list is static registration ownership;
/// `FdbTable` remains the separate dynamic observation table.
struct PortEntry {
    macs: Vec<Mac>,
    inboxes: BTreeMap<Mac, VecDeque<Vec<u8>>>,
}

impl PortEntry {
    fn single(mac: Mac) -> Self {
        let mut inboxes = BTreeMap::new();
        inboxes.insert(mac, VecDeque::new());
        Self {
            macs: vec![mac],
            inboxes,
        }
    }

    fn contains_terminal(&self, mac: &Mac) -> bool {
        self.macs.contains(mac)
    }

    fn inbox(&self, mac: &Mac) -> Option<&VecDeque<Vec<u8>>> {
        self.inboxes.get(mac)
    }

    fn inbox_mut(&mut self, mac: &Mac) -> Option<&mut VecDeque<Vec<u8>>> {
        self.inboxes.get_mut(mac)
    }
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
/// By default (units 1/2/6) this table is observational only: nothing
/// consults an entry to decide forwarding. Unit 11 adds an explicit
/// dynamic-delivery selection (`with_dynamic_delivery`) that consults a
/// live entry first, but only when it agrees with the static registration
/// ownership; stale entries are refreshed to the static port and a
/// missing entry falls back to static ownership. It never introduces an
/// owner for an unregistered MAC, so the unknown-unicast drop stays.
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
    /// Finite observational learning table (unit 6). Default delivery
    /// does not consult it; `with_dynamic_delivery` (unit 11) consults
    /// live entries first with static ownership as the authority.
    fdb: FdbTable,
    /// Explicit model selection for dynamic FDB-first unicast delivery
    /// (unit 11). `false` on `new()`/`Default`: delivery stays on the
    /// static registration table exactly as in units 1/2/6.
    dynamic_delivery: bool,
    /// Unit 12 port-level receive FIFO: one queue per registered port,
    /// holding frames delivered to the Ethernet link side once per port
    /// regardless of the number of terminal MACs behind it. Same finite
    /// per-port bound (`INBOX_CAP`) as the standing terminal inboxes.
    port_queues: BTreeMap<u32, VecDeque<Vec<u8>>>,
    /// Explicit unit 12 selection for port-level ingress/receive.
    /// `false` on `new()`/`Default`: `ingress_port` is refused and the
    /// terminal-inbox path is the only one.
    port_delivery: bool,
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

    /// Explicit selection for unit 11: ordinary unicast forwarding
    /// consults the finite FDB first and uses a live entry that agrees
    /// with static registration ownership; a stale entry is refreshed to
    /// the static port and a missing entry falls back to static
    /// ownership. Static ownership remains authoritative for which port
    /// a terminal MAC belongs to and for the unknown-unicast drop. The
    /// default `new()`/`Default` switch keeps static-only delivery, so
    /// this selection is opt-in and does not change existing defaults.
    pub fn with_dynamic_delivery() -> Self {
        Self {
            dynamic_delivery: true,
            ..Self::default()
        }
    }

    /// Whether this switch was built with the explicit dynamic-FDB
    /// delivery selection (unit 11). `false` for `new()`/`Default`.
    pub fn dynamic_delivery_enabled(&self) -> bool {
        self.dynamic_delivery
    }

    /// Explicit unit 12 selection: normal unicast ingress from a
    /// registered terminal on an Ethernet-side port is delivered to the
    /// egress port's port-level receive FIFO once per port, not once per
    /// terminal behind it. Static registration ownership remains the
    /// authority for which port a terminal MAC belongs to; the FDB is
    /// consulted only when a live entry agrees with the static owner.
    /// The default `new()`/`Default` keeps the terminal-inbox path and
    /// refuses `ingress_port`.
    pub fn with_port_delivery() -> Self {
        Self {
            port_delivery: true,
            ..Self::default()
        }
    }

    /// Whether this switch was built with the explicit unit 12
    /// port-level delivery selection. `false` for `new()`/`Default`.
    pub fn port_delivery_enabled(&self) -> bool {
        self.port_delivery
    }

    /// Explicit unit 12 combination of port-level delivery and explicit
    /// broadcast: a broadcast ingress is queued once per other port
    /// (not per terminal behind the port), and ordinary unicast uses the
    /// port-level learned/static delivery above. The terminal-inbox
    /// broadcast path (`with_broadcast`) remains a separate explicit
    /// selection and is not changed by this constructor.
    pub fn with_port_delivery_and_broadcast() -> Self {
        Self {
            port_delivery: true,
            broadcast: true,
            ..Self::default()
        }
    }

    /// Register a port with one unicast endpoint MAC (the standing
    /// unit 1/2/6 contract): one port owns one MAC and one MAC belongs
    /// to one port; both are enforced so the known-unicast owner is
    /// always unambiguous. The explicit `add_terminal` is the separate
    /// operation that adds further terminal MACs to an existing port.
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
        // Finite terminal-table contract (AGENTS.md §8.1): the static
        // ownership/FDB is bounded per segment; a normal registration
        // beyond the bound is refused, never queued or silently
        // dropped. With one terminal per port this is the old
        // `ports.len() >= PORT_CAP` check.
        if self.terminal_count() >= PORT_CAP {
            return Err(L2Error::PortTableFull);
        }
        self.ports.insert(port, PortEntry::single(mac));
        self.mac_owners.insert(mac, port);
        // Unit 12: the port-level receive FIFO exists from registration
        // (empty) so ingress/receive never have to create queue state
        // mid-delivery; `unregister` removes it with the port.
        self.port_queues.insert(port, VecDeque::new());
        Ok(())
    }

    /// Explicitly add one normal terminal MAC behind an existing port
    /// (unit 11). The port then owns several terminals, each with its
    /// own inbox, while the static ownership table stays authoritative:
    /// the MAC must be unicast, not already owned, and the segment's
    /// total terminal count must stay within `PORT_CAP`. This does not
    /// change the `register` one-MAC-per-port contract; callers that
    /// need a multi-terminal port select it explicitly with this call.
    pub fn add_terminal(&mut self, port: u32, mac: Mac) -> Result<(), L2Error> {
        if mac[0] & 0x01 != 0 {
            return Err(L2Error::NotUnicastMac);
        }
        if !self.ports.contains_key(&port) {
            return Err(L2Error::PortNotRegistered);
        }
        if self.mac_owners.contains_key(&mac) {
            return Err(L2Error::MacAlreadyInUse);
        }
        if self.terminal_count() >= PORT_CAP {
            return Err(L2Error::PortTableFull);
        }
        if let Some(entry) = self.ports.get_mut(&port) {
            entry.macs.push(mac);
            entry.inboxes.insert(mac, VecDeque::new());
        }
        self.mac_owners.insert(mac, port);
        Ok(())
    }

    /// Normal leave: remove the port and all its terminal MAC bindings.
    /// Frames to those MACs are no longer delivered, and — including
    /// the case where the port still holds unreceived delivered frames
    /// in any terminal inbox — the whole port entry is released
    /// immediately: those pending frames are dropped with the entry,
    /// never handed to a later incarnation (a re-registration of the
    /// same port/MAC starts with an empty inbox). Every terminal's
    /// finite FDB learning entry is released in the same operation
    /// (unit 6/11), so a departed terminal leaves no stale window
    /// behind. Returns whether the port had been registered.
    pub fn unregister(&mut self, port: u32) -> bool {
        match self.ports.remove(&port) {
            Some(entry) => {
                for mac in &entry.macs {
                    self.mac_owners.remove(mac);
                    self.fdb.remove(mac);
                }
                // Unit 12: release any port-level receive FIFO with the
                // port entry; pending frames never leak to a later
                // incarnation of the same port id.
                self.port_queues.remove(&port);
                true
            }
            None => false,
        }
    }

    /// Whether the port is currently registered.
    pub fn is_registered(&self, port: u32) -> bool {
        self.ports.contains_key(&port)
    }

    /// Number of statically registered terminal MACs in this segment
    /// (unit 11: one for the standing single-terminal ports, more for
    /// explicit multi-terminal ports). Computed, never cached.
    pub fn terminal_count(&self) -> usize {
        self.ports.values().map(|entry| entry.macs.len()).sum()
    }

    /// The static terminal MACs of a port in registration order; empty
    /// when the port is not registered. This is registration ownership,
    /// not the dynamic FDB (unit 11).
    pub fn terminals(&self, port: u32) -> &[Mac] {
        self.ports
            .get(&port)
            .map(|entry| entry.macs.as_slice())
            .unwrap_or(&[])
    }

    /// Whether `mac` is a statically registered terminal on `port`.
    pub fn is_terminal(&self, port: u32, mac: Mac) -> bool {
        self.ports
            .get(&port)
            .is_some_and(|entry| entry.contains_terminal(&mac))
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
    ///
    /// Sender identity: the single registered terminal MAC for the
    /// standing default (the Ethernet source field is not re-parsed,
    /// units 1/2 contract). For an explicit multi-terminal port (unit
    /// 11), the source field must select one of that port's registered
    /// terminals; an unregistered source is rejected rather than
    /// trusted. The FDB observes the sender on the ordinary unicast
    /// path. Default delivery uses static registration ownership; with
    /// the explicit `with_dynamic_delivery()` selection it consults a
    /// live FDB entry first and uses it only when it agrees with the
    /// static owner, refreshing stale entries and falling back to static
    /// ownership otherwise. Unknown/group/flooding policy is unchanged.
    pub fn forward(&mut self, from: u32, frame: &[u8]) -> Result<ForwardOutcome, L2Error> {
        let sender_mac = {
            // Look up the ingress first (unchanged error order: an
            // unregistered port is PortNotRegistered even for a short
            // frame), then apply the length gates, then select the
            // sender. The block ends before any mutable use below.
            let entry = self.ports.get(&from).ok_or(L2Error::PortNotRegistered)?;
            if frame.len() < ETH_LEN {
                return Ok(ForwardOutcome::DroppedMalformed);
            }
            if frame.len() > FRAME_CAP {
                // Finite memory contract: an oversized frame is dropped
                // with a distinct outcome rather than copied into an
                // inbox.
                return Ok(ForwardOutcome::DroppedOversize);
            }
            if entry.macs.len() == 1 {
                // Standing default: the ingress port's registered MAC,
                // no source-field re-parse (units 1/2 contract).
                entry.macs[0]
            } else {
                // Unit 11 multi-terminal port: the Ethernet source must
                // be one of this port's registered terminals. This is
                // still a terminal managed by the model, not an
                // untrusted new identity; a foreign source is rejected.
                match frame[6..12].try_into() {
                    Ok(src) if entry.contains_terminal(&src) => src,
                    _ => return Err(L2Error::SenderNotRegistered),
                }
            }
        };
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
            // The scope is every terminal of every registered port of
            // this segment except the ingress port (foldback
            // prevention), the copy is byte-exact, and delivery is
            // all-or-nothing against the finite per-terminal inbox
            // bounds: if any recipient inbox is full the frame is
            // dropped for everyone rather than partially delivered.
            // Single-terminal ports yield the same recipient list and
            // count as before. A registered sender MAC is always
            // unicast (register/add_terminal reject group MACs), so
            // broadcast never collides with the foldback rule below.
            let recipients: Vec<(u32, Mac)> = self
                .ports
                .iter()
                .filter(|(port, _)| **port != from)
                .flat_map(|(port, entry)| entry.macs.iter().map(|mac| (*port, *mac)))
                .collect();
            for &(port, mac) in &recipients {
                let entry = self.ports.get(&port).ok_or(L2Error::PortNotRegistered)?;
                let inbox = entry.inbox(&mac).ok_or(L2Error::PortNotRegistered)?;
                if inbox.len() >= INBOX_CAP {
                    return Ok(ForwardOutcome::DroppedInboxFull);
                }
            }
            let count = recipients.len();
            if !self.shared_queue_room(frame.len().saturating_mul(count)) {
                return Ok(ForwardOutcome::DroppedPayloadBound);
            }
            for &(port, mac) in &recipients {
                if let Some(entry) = self.ports.get_mut(&port) {
                    if let Some(inbox) = entry.inbox_mut(&mac) {
                        inbox.push_back(frame.to_vec());
                    }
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
        // Unit 6/11 (finite FDB normal lifecycle): record or refresh one
        // learning entry for this ordinary unicast frame's sender.
        // Default (units 1/2/6) the sender identity is the ingress
        // port's registered MAC — the model never re-parses the
        // Ethernet source field, so no new trust source is introduced.
        // Unit 11 multi-terminal ports select the source among that
        // port's registered terminals; it is still a statically owned
        // terminal. This learning is observational by default; the
        // explicit dynamic-delivery selection below consults it first
        // only when it agrees with static ownership. The delivery
        // decision never widens the unknown-unicast drop: a learned MAC
        // always has a registered port/terminal, and its entry is
        // dropped when that port leaves.
        self.fdb.observe(sender_mac, from, self.now);
        if dst == sender_mac {
            // Never deliver a frame back to its ingress port. With a
            // multi-terminal port this also covers a different terminal
            // on the same port: the model does not deliver between
            // terminals of one Ethernet-side port.
            return Ok(ForwardOutcome::DroppedFoldback);
        }
        let to = if self.dynamic_delivery {
            // Unit 11: static registration ownership is authoritative
            // for which port a terminal MAC belongs to. The FDB is
            // consulted first: a live entry that agrees with the static
            // owner is used; a stale entry (e.g. after a re-registration
            // or before a leave is reflected) is refreshed to the static
            // port and never redirects traffic; a missing entry falls
            // back to static ownership. This is the first unit where
            // the dynamic table is consulted for normal known-unicast
            // delivery, while the default static-only path is intact.
            match self.mac_owners.get(&dst) {
                Some(&owner) => {
                    if owner == from {
                        return Ok(ForwardOutcome::DroppedFoldback);
                    }
                    match self.fdb.get(&dst) {
                        Some(entry) if entry.port == owner => entry.port,
                        Some(_) => {
                            self.fdb.observe(dst, owner, self.now);
                            owner
                        }
                        None => owner,
                    }
                }
                None => return Ok(ForwardOutcome::DroppedUnknown),
            }
        } else {
            // Default/static-only path (units 1/2/6): unchanged for
            // the standing one-terminal-per-port model. For a unit 11
            // multi-terminal port, a destination owned by the ingress
            // port is same-port foldback, not delivery.
            match self.mac_owners.get(&dst) {
                Some(&owner) => {
                    if owner == from {
                        return Ok(ForwardOutcome::DroppedFoldback);
                    }
                    owner
                }
                None => return Ok(ForwardOutcome::DroppedUnknown),
            }
        };
        // Deliver to the destination terminal's own inbox on `to`.
        // For a single-terminal port this is the same inbox as before;
        // for a multi-terminal port it is the per-terminal inbox, so
        // the frame reaches the destination terminal, not a sibling.
        if !self.shared_queue_room(frame.len()) {
            return Ok(ForwardOutcome::DroppedPayloadBound);
        }
        let entry = self.ports.get_mut(&to).ok_or(L2Error::PortNotRegistered)?;
        let inbox = entry.inbox_mut(&dst).ok_or(L2Error::PortNotRegistered)?;
        if inbox.len() >= INBOX_CAP {
            return Ok(ForwardOutcome::DroppedInboxFull);
        }
        inbox.push_back(frame.to_vec());
        Ok(ForwardOutcome::Delivered { to })
    }

    /// Pop the oldest delivered frame from the port's standing
    /// single-terminal inbox (unit 1/2/6 contract). `None` when the
    /// port is unregistered or that inbox is empty. For a multi-terminal
    /// port (unit 11) this returns `None` rather than mixing per-terminal
    /// streams; use `recv_terminal` for an explicit terminal.
    pub fn recv(&mut self, port: u32) -> Option<Vec<u8>> {
        let entry = self.ports.get_mut(&port)?;
        if entry.macs.len() != 1 {
            return None;
        }
        let mac = entry.macs[0];
        entry.inbox_mut(&mac)?.pop_front()
    }

    /// Pop the oldest delivered frame addressed to one terminal MAC on a
    /// port (unit 11). `None` when the port/terminal is not registered
    /// or that terminal's inbox is empty. This is the per-terminal
    /// receive counterpart of the static terminal ownership.
    pub fn recv_terminal(&mut self, port: u32, mac: Mac) -> Option<Vec<u8>> {
        let entry = self.ports.get_mut(&port)?;
        if !entry.contains_terminal(&mac) {
            return None;
        }
        entry.inbox_mut(&mac)?.pop_front()
    }

    /// Unit 12 port-level ingress: the Ethernet-link frame enters
    /// through `from`, whose source must be a terminal registered on
    /// that port (already managed). Ordinary unicast is learned from the
    /// actual source observation only; sending to a destination never
    /// writes the FDB. One frame is queued per egress port, regardless
    /// of the number of terminal MACs behind it. In this mode a
    /// statically owned destination without a live FDB entry agreeing
    /// with it is `DroppedUnlearned` (no static fallback); in the
    /// explicit port-delivery+BC combination the broadcast source is
    /// learned so an ARP-equivalent request can seed the reply. This is
    /// a separate contract from the terminal-inbox
    /// `forward`/`recv_terminal` path, which remains available and
    /// unchanged. Requires the explicit
    /// `with_port_delivery()`/`with_port_delivery_and_broadcast()`
    /// selection; otherwise `PortDeliveryDisabled`.
    pub fn ingress_port(&mut self, from: u32, frame: &[u8]) -> Result<PortForwardOutcome, L2Error> {
        if !self.port_delivery {
            return Err(L2Error::PortDeliveryDisabled);
        }
        let (sender_mac, dst) = {
            let entry = self.ports.get(&from).ok_or(L2Error::PortNotRegistered)?;
            if frame.len() < ETH_LEN {
                return Ok(PortForwardOutcome::DroppedMalformed);
            }
            if frame.len() > FRAME_CAP {
                return Ok(PortForwardOutcome::DroppedOversize);
            }
            // Port-level link ingress: the Ethernet source must be a
            // terminal registered on this port. Unlike the standing
            // single-terminal `forward` contract (which does not re-parse
            // the source), the link side is explicit and verifies the
            // source; no new trust source or unregistered terminal is
            // introduced.
            let sender: Mac = frame[6..12]
                .try_into()
                .map_err(|_| L2Error::SenderNotRegistered)?;
            if !entry.contains_terminal(&sender) {
                return Err(L2Error::SenderNotRegistered);
            }
            let mut dst = [0u8; 6];
            dst.copy_from_slice(&frame[0..6]);
            (sender, dst)
        };

        if dst == BROADCAST_MAC && self.broadcast {
            // One copy per egress port, not one per terminal behind the
            // port. All-or-nothing against the finite per-port queue
            // bound and the shared per-segment payload budget. In the
            // explicit port-delivery+BC combination the registered
            // source is learned so an ARP-equivalent request can seed
            // the reply's destination (unit 12 correction); the
            // terminal-inbox BC path (`with_broadcast()` without port
            // delivery) remains non-learning.
            self.fdb.observe(sender_mac, from, self.now);
            let recipients: Vec<u32> = self
                .ports
                .keys()
                .copied()
                .filter(|&port| port != from)
                .collect();
            let count = recipients.len();
            if !self.shared_queue_room(frame.len().saturating_mul(count)) {
                return Ok(PortForwardOutcome::DroppedPayloadBound);
            }
            for &port in &recipients {
                let queue = self
                    .port_queues
                    .get_mut(&port)
                    .ok_or(L2Error::PortNotRegistered)?;
                if queue.len() >= INBOX_CAP {
                    return Ok(PortForwardOutcome::DroppedInboxFull);
                }
            }
            for &port in &recipients {
                if let Some(queue) = self.port_queues.get_mut(&port) {
                    queue.push_back(frame.to_vec());
                }
            }
            return Ok(PortForwardOutcome::Broadcasted { recipients: count });
        }
        if dst[0] & 0x01 != 0 {
            // Group-addressed destination this switch does not deliver:
            // multicast always, and broadcast unless the explicit
            // port-level broadcast selection was made above.
            return Ok(PortForwardOutcome::DroppedGroup);
        }
        // Ordinary unicast: learn the actual source on ingress. This is
        // the only FDB write in the unit 12 path; a send to a destination
        // never updates last_seen (unit 12 review). Foldback and unknown
        // destinations still observed the source, as in the standing
        // unit 6 contract.
        self.fdb.observe(sender_mac, from, self.now);
        if dst == sender_mac {
            return Ok(PortForwardOutcome::DroppedFoldback);
        }
        let to = match self.mac_owners.get(&dst) {
            Some(&owner) => {
                if owner == from {
                    return Ok(PortForwardOutcome::DroppedFoldback);
                }
                // Unit 12 correction (review 8139196744): static
                // ownership is authoritative for the destination's
                // port, but the live FDB must agree and actually choose
                // the egress. A missing/stale/expired entry is not a
                // static fallback and is not learned by this send.
                match self.fdb.get(&dst) {
                    Some(entry) if entry.port == owner => owner,
                    _ => return Ok(PortForwardOutcome::DroppedUnlearned),
                }
            }
            None => return Ok(PortForwardOutcome::DroppedUnknown),
        };
        if !self.shared_queue_room(frame.len()) {
            return Ok(PortForwardOutcome::DroppedPayloadBound);
        }
        let queue = self
            .port_queues
            .get_mut(&to)
            .ok_or(L2Error::PortNotRegistered)?;
        if queue.len() >= INBOX_CAP {
            return Ok(PortForwardOutcome::DroppedInboxFull);
        }
        queue.push_back(frame.to_vec());
        Ok(PortForwardOutcome::DeliveredLearned { to })
    }

    /// Pop the oldest frame from a port's unit 12 port-level receive
    /// FIFO. `None` when the port is unregistered or the FIFO is empty.
    /// This is the port-level receive counterpart of `recv_terminal`; it
    /// does not mix terminal streams and is not a terminal inbox. The
    /// caller (terminal simulation) decides which registered terminal the
    /// frame is addressed to.
    pub fn recv_port(&mut self, port: u32) -> Option<Vec<u8>> {
        self.port_queues.get_mut(&port)?.pop_front()
    }

    /// Peek the oldest frame in a port's unit 12 port-level receive FIFO
    /// without consuming it. Returns `None` when the port is unregistered
    /// or the FIFO is empty. The clone is the same bytes `recv_port` would
    /// pop next; FIFO order, the per-port bound and the shared segment
    /// budget are unchanged. Read-only, for callers that must observe a
    /// queued frame before deciding to consume it (the product-side
    /// VXLAN link boundary, `src/vxlan_link.rs`).
    pub fn peek_port(&self, port: u32) -> Option<Vec<u8>> {
        self.port_queues.get(&port)?.front().cloned()
    }

    /// Peek the newest (tail) frame in a port's unit 12 port-level receive
    /// FIFO without consuming it. Returns `None` when the port is
    /// unregistered or the FIFO is empty. The clone is the same bytes
    /// `recv_port` would return eventually; FIFO order, the per-port bound
    /// and the shared segment budget are unchanged. Read-only, for callers
    /// that must identify the frame an ingress just queued when older
    /// frames are already queued (the product-side VXLAN link boundary,
    /// `src/vxlan_link.rs`).
    pub fn peek_last_port(&self, port: u32) -> Option<Vec<u8>> {
        self.port_queues.get(&port)?.back().cloned()
    }

    /// Number of frames currently held in a port's unit 12 port-level
    /// receive FIFO (0 when absent/empty). Same finite per-port bound as
    /// the terminal inboxes (`INBOX_CAP`).
    pub fn port_queued_frames(&self, port: u32) -> usize {
        self.port_queues.get(&port).map_or(0, |queue| queue.len())
    }

    /// Total bytes currently held in a port's unit 12 port-level receive
    /// FIFO (0 when absent/empty); per-frame bookkeeping is not counted.
    pub fn port_queued_bytes(&self, port: u32) -> usize {
        self.port_queues
            .get(&port)
            .map_or(0, |queue| queue.iter().map(|frame| frame.len()).sum())
    }

    // ---- minimal internal queue-resource counting (unit 4,
    // review 8126411735; unit 12 adds port-level FIFOs) ----
    //
    // Computed sums over the bounded terminal/port table (never
    // cached state, so they cannot drift). These make the model's
    // queue-resource occupancy an observable countable number for
    // normal use and release checks, WITHOUT any large allocation or
    // load test: each path is independently bounded by
    // SEGMENT_CAP × PORT_CAP × INBOX_CAP × FRAME_CAP
    // = 16 × 64 × 64 × 16,384 B = 1 GiB per `L2Network` (queue payload
    // only, per-frame bookkeeping excluded). The terminal-inbox path
    // and the unit 12 port-level path are each bounded by that network
    // total, but the two queue families also share one per-segment
    // budget (`switch_queue_payload_bound`, 64 MiB per segment with
    // current values) enforced at enqueue time, so using both cannot
    // double the combined network bound: `total_queued_payload_upper_bound`
    // stays 1 GiB. Each is a model-level bound, deliberately NOT a
    // measured RSS figure, and deliberately generous at this stage: the
    // practical byte budget is derived from real configuration (underlay
    // MTU, port counts) in the VXLAN integration unit, per
    // AGENTS.md §15.3/§17. Unit 11 keeps total terminals per segment
    // within PORT_CAP, so there are at most PORT_CAP terminal inboxes;
    // unit 12 keeps one queue per port, so at most PORT_CAP port queues.
    // Iterating at most PORT_CAP inboxes/queues keeps these
    // O(terminals × inbox / ports × queue) and bounded.

    /// Total number of frames currently held in all terminal inboxes and
    /// all unit 12 port-level receive FIFOs of this segment (unit 11
    /// counts every terminal of a multi-terminal port, not just the
    /// port's first MAC; unit 12 counts one queue entry per egress port,
    /// not per terminal behind it).
    pub fn queued_frames(&self) -> usize {
        let terminals: usize = self
            .ports
            .values()
            .map(|entry| entry.inboxes.values().map(|q| q.len()).sum::<usize>())
            .sum();
        let ports: usize = self.port_queues.values().map(|q| q.len()).sum();
        terminals + ports
    }

    /// Total queued frame bytes currently held in all terminal inboxes
    /// and all unit 12 port-level receive FIFOs of this segment (sum of
    /// stored frame lengths; bookkeeping memory per frame is not
    /// counted).
    pub fn queued_bytes(&self) -> usize {
        let terminals: usize = self
            .ports
            .values()
            .map(|entry| {
                entry
                    .inboxes
                    .values()
                    .map(|q| q.iter().map(|f| f.len()).sum::<usize>())
                    .sum::<usize>()
            })
            .sum();
        let ports: usize = self
            .port_queues
            .values()
            .map(|q| q.iter().map(|f| f.len()).sum::<usize>())
            .sum();
        terminals + ports
    }

    /// Whether `extra` bytes of new queue payload fit in this switch's
    /// shared per-segment budget. Computed from the existing queue
    /// contents (no cached counter), so it cannot drift; the terminal
    /// inbox and port FIFO families share one budget (unit 12 correction,
    /// review 8139196744).
    fn shared_queue_room(&self, extra: usize) -> bool {
        self.queued_bytes().saturating_add(extra) <= switch_queue_payload_bound()
    }
}

/// A bounded set of independent in-memory L2 segments (U4 unit 2).
///
/// Segments share nothing: port ids and MAC bindings are per-segment
/// namespaces, and a frame forwarded inside one segment can never
/// reach another. The segment count is bounded (`SEGMENT_CAP`), and
/// every segment carries the same finite contract (`PORT_CAP` ports,
/// `INBOX_CAP` frames per terminal inbox and per unit 12 port-level
/// queue, `FRAME_CAP` bytes per frame).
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

    /// Theoretical terminal-inbox path queue payload upper bound from the
    /// existing contract constants (unit 9): one frame per terminal
    /// inbox slot, `SEGMENT_CAP × PORT_CAP × INBOX_CAP × FRAME_CAP`
    /// (1 GiB with the current values). This is the existing
    /// terminal-path contract, a model bound, not measured RSS. Returns
    /// `None` only if the product would overflow `usize` (not reachable
    /// with the current constants).
    pub fn queued_payload_upper_bound() -> Option<usize> {
        SEGMENT_CAP
            .checked_mul(PORT_CAP)?
            .checked_mul(INBOX_CAP)?
            .checked_mul(FRAME_CAP)
    }

    /// Unit 12 port-level path bound: one frame per port-queue slot,
    /// independently `SEGMENT_CAP × PORT_CAP × INBOX_CAP × FRAME_CAP`
    /// (1 GiB with the current values), because each port has one queue
    /// and at most `PORT_CAP` ports per segment. Same finite per-port
    /// bound as the terminal inboxes; a model bound, not RSS.
    pub fn port_queued_payload_upper_bound() -> Option<usize> {
        SEGMENT_CAP
            .checked_mul(PORT_CAP)?
            .checked_mul(INBOX_CAP)?
            .checked_mul(FRAME_CAP)
    }

    /// Combined queue payload bound for the whole network:
    /// `switch_queue_payload_bound()` (64 MiB per segment) × `SEGMENT_CAP`
    /// (16) = 1 GiB with current values. The terminal-inbox and port FIFO
    /// paths share the per-segment budget and are enforced at enqueue
    /// time, so using both cannot produce the old 2 GiB sum; this is a
    /// model bound, not measured RSS. Returns `None` only if the product
    /// would overflow `usize`.
    pub fn total_queued_payload_upper_bound() -> Option<usize> {
        switch_queue_payload_bound().checked_mul(SEGMENT_CAP)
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
    const MAC_D: Mac = [0x02, 0, 0, 0, 0, 0x04];
    const MAC_E: Mac = [0x02, 0, 0, 0, 0, 0x05];
    const MAC_F: Mac = [0x02, 0, 0, 0, 0, 0x06];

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

    // ---- U4 unit 11 (review 8137838783): explicit multi-terminal ports
    // and the first dynamic-FDB delivery path ----
    //
    // Topology: port 1 has two normal terminal MACs (A, B), port 2 has
    // C. The switch is explicitly selected for dynamic delivery, and
    // every terminal is a statically registered terminal of the model.
    // Frames are ordinary unicast, fixed, and consumed per step; no
    // socket, VTEP/VXLAN, NIC/TUN, external target, abnormal input,
    // spoofing-as-a-feature, flooding, or multicast scope is involved.
    // The default new()/Default switch and its one-MAC register contract
    // are checked separately in the release/default test.

    /// Multi-terminal delivery: per-terminal byte-exact receive, FDB
    /// entries with the static ports, same-port foldback for a different
    /// terminal, unknown-unicast still dropped without creating an
    /// owner, and a normal FDB update without duplicate entries.
    #[test]
    fn l2_multi_mac_port_fdb_delivery_byte_exact_and_foldback() {
        let mut sw = EthernetSwitch::with_dynamic_delivery();
        assert!(sw.dynamic_delivery_enabled());
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.terminals(1), &[MAC_A, MAC_B]);
        assert_eq!(sw.terminal_count(), 3);
        assert!(sw.is_terminal(1, MAC_A));
        assert!(sw.is_terminal(1, MAC_B));
        assert!(!sw.is_terminal(1, MAC_C));

        // Warm-up: every terminal is observed as a sender so the FDB
        // has a live entry for all three before the exchange checks.
        // Each frame is consumed and released before the next step.
        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.forward(2, &c_to_a),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_A).as_deref(), Some(&c_to_a[..]));
        assert_eq!(sw.recv_terminal(1, MAC_B), None, "sibling inbox untouched");
        assert_eq!(sw.recv_terminal(2, MAC_C), None);

        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&a_to_c[..]));
        assert_eq!(sw.recv_terminal(1, MAC_A), None);

        let b_to_c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            sw.forward(1, &b_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&b_to_c[..]));
        assert_eq!(sw.recv_terminal(1, MAC_B), None);

        let c_to_b = eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            sw.forward(2, &c_to_b),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_B).as_deref(), Some(&c_to_b[..]));
        assert_eq!(sw.recv_terminal(1, MAC_A), None, "A inbox untouched");

        // One live FDB entry per terminal, at the static ports. Hits
        // count sender observations (including foldback/drop paths),
        // not delivery successes, per the unit 6 contract.
        assert_eq!(sw.fdb_entries(), 3);
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)), Some((1, 1)));
        assert_eq!(sw.fdb_entry(&MAC_B).map(|e| (e.port, e.hits)), Some((1, 1)));
        assert_eq!(sw.fdb_entry(&MAC_C).map(|e| (e.port, e.hits)), Some((2, 2)));

        // A multi-terminal port has no single-inbox view; per-terminal
        // receive is explicit and does not mix siblings.
        assert_eq!(sw.recv(1), None, "multi-terminal port has no single inbox");

        // A foreign source on a multi-terminal port is rejected, not
        // trusted and not learned: the source must be a terminal of the
        // ingress port.
        let foreign = eth_frame(MAC_C, [0x02, 0, 0, 0, 0, 0xEE], ETHERTYPE_IPV4, &[0x88; 46]);
        assert_eq!(sw.forward(1, &foreign), Err(L2Error::SenderNotRegistered));
        assert_eq!(sw.fdb_entries(), 3, "foreign source learns nothing");

        // Same-port terminal-to-terminal is foldback, not delivery:
        // A -> B on port 1 must not appear in either terminal inbox.
        let a_to_b = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(sw.forward(1, &a_to_b), Ok(ForwardOutcome::DroppedFoldback));
        assert_eq!(sw.recv_terminal(1, MAC_A), None);
        assert_eq!(sw.recv_terminal(1, MAC_B), None);
        assert_eq!(
            sw.fdb_entry(&MAC_A).map(|e| e.hits),
            Some(2),
            "sender observed"
        );

        // Unknown unicast is still dropped, and learning creates no
        // owner/entry for the unknown destination.
        let unknown = [0x02, 0, 0, 0, 0, 0xEE];
        let a_to_unknown = eth_frame(unknown, MAC_A, ETHERTYPE_IPV4, &[0x66; 46]);
        assert_eq!(
            sw.forward(1, &a_to_unknown),
            Ok(ForwardOutcome::DroppedUnknown)
        );
        assert_eq!(sw.fdb_entries(), 3, "unknown destination learns no entry");
        assert!(sw.fdb_entry(&unknown).is_none());
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| e.hits), Some(3));

        // A normal re-observation/update keeps delivery working and does
        // not duplicate the FDB entry: A -> C again.
        let a_to_c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x77; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c2),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)), Some((1, 4)));
        assert_eq!(sw.fdb_entries(), 3, "update does not duplicate");
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&a_to_c2[..]));
        assert_eq!(sw.recv_terminal(1, MAC_A), None);
    }

    /// FDB expiry boundary in a multi-terminal segment: entries live at
    /// 59s and expire exactly at 60s; expiry clears the dynamic entries
    /// but static ownership still delivers normal known unicast, and
    /// re-observation recreates the entry at the current virtual time
    /// with a fresh count instead of reviving a stale window.
    #[test]
    fn l2_multi_mac_fdb_expiry_static_fallback_and_relearn() {
        let mut sw = EthernetSwitch::with_dynamic_delivery();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));

        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.forward(2, &c_to_a),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_A).as_deref(), Some(&c_to_a[..]));
        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&a_to_c[..]));
        let b_to_c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            sw.forward(1, &b_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&b_to_c[..]));
        assert_eq!(sw.fdb_entries(), 3);

        // Boundary: 59s keeps every entry; exactly 60s expires all three.
        assert_eq!(sw.advance_time(59), 0, "59s keeps entries");
        assert_eq!(sw.fdb_entries(), 3);
        assert_eq!(sw.advance_time(1), 3, "60s boundary expires all");
        assert_eq!(sw.fdb_entries(), 0, "no entry survives the window");

        // Expiry clears the dynamic table, but static registration
        // still delivers a normal known unicast and learns the sender.
        let c_to_a2 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            sw.forward(2, &c_to_a2),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_A).as_deref(), Some(&c_to_a2[..]));
        assert_eq!(sw.fdb_entries(), 1, "only the sender C is re-learned");
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| (e.port, e.last_seen, e.hits)),
            Some((2, 60, 1))
        );

        // Re-observation of A recreates its entry at t=60 with a fresh
        // count; delivery to C uses the live FDB entry that agrees with
        // the static owner.
        let a_to_c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c2),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            sw.fdb_entry(&MAC_A).map(|e| (e.port, e.last_seen, e.hits)),
            Some((1, 60, 1))
        );
        assert_eq!(sw.fdb_entries(), 2, "C and A live; B not re-observed");
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&a_to_c2[..]));

        // B's expired entry is not revived; B re-observation creates a
        // fresh entry and delivery still works.
        let b_to_c2 = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x66; 46]);
        assert_eq!(
            sw.forward(1, &b_to_c2),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(
            sw.fdb_entry(&MAC_B).map(|e| (e.port, e.last_seen, e.hits)),
            Some((1, 60, 1))
        );
        assert_eq!(sw.fdb_entries(), 3);
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&b_to_c2[..]));

        // Advancing past the window expires all three again; static
        // delivery remains available for a fresh frame.
        assert_eq!(sw.advance_time(60), 3);
        assert_eq!(sw.fdb_entries(), 0);
        let c_to_b2 = eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &[0x77; 46]);
        assert_eq!(
            sw.forward(2, &c_to_b2),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_B).as_deref(), Some(&c_to_b2[..]));
        assert_eq!(
            sw.fdb_entries(),
            1,
            "sender C re-learned, destination static"
        );
    }

    /// Normal release of a multi-terminal port drops both terminals'
    /// pending frames and FDB entries while another port is untouched;
    /// re-registration starts empty and re-learns. Separately, the
    /// default new()/Default switch is static-only: register still
    /// enforces one MAC per port, single-MAC delivery is byte-exact,
    /// the source field is not re-parsed, and add_terminal is the
    /// explicit opt-in for a multi-terminal port.
    #[test]
    fn l2_multi_mac_release_and_static_default_contract() {
        let mut sw = EthernetSwitch::with_dynamic_delivery();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));

        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&a_to_c[..]));
        assert_eq!(sw.fdb_entries(), 1, "A sender observed");
        assert!(sw.fdb_entry(&MAC_A).is_some());
        assert!(sw.fdb_entry(&MAC_B).is_none());

        // Leave a second frame pending on the other port: releasing
        // port 1 must not touch it.
        let a_to_c_pending = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x12; 46]);
        assert_eq!(
            sw.forward(1, &a_to_c_pending),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.fdb_entries(), 1, "same A sender entry, no new terminal");

        assert!(sw.unregister(1));
        assert!(!sw.is_registered(1));
        assert!(sw.terminals(1).is_empty());
        assert!(
            sw.fdb_entry(&MAC_A).is_none(),
            "A FDB released with the port"
        );
        assert!(sw.fdb_entry(&MAC_B).is_none());
        assert_eq!(sw.fdb_entries(), 0);
        assert_eq!(sw.terminal_count(), 1, "only C remains");
        assert_eq!(
            sw.queued_frames(),
            1,
            "pending frame still queued on port 2"
        );
        assert_eq!(
            sw.recv_terminal(2, MAC_C).as_deref(),
            Some(&a_to_c_pending[..]),
            "the other port's pending frame is untouched"
        );
        assert_eq!(sw.queued_frames(), 0, "consumed, not released by the leave");
        assert_eq!(sw.recv_terminal(2, MAC_C), None, "no duplicate frame");

        // Re-registration starts clean: no stale A/B FDB entries, then
        // explicit terminals and normal dynamic delivery.
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.terminal_count(), 3);
        assert_eq!(sw.fdb_entries(), 0, "no stale FDB after re-registration");
        let b_to_c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.forward(1, &b_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(sw.fdb_entry(&MAC_B).map(|e| (e.port, e.hits)), Some((1, 1)));
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&b_to_c[..]));

        // Default/static-only contract.
        let mut def = EthernetSwitch::new();
        assert!(!def.dynamic_delivery_enabled());
        assert_eq!(def.register(1, MAC_A), Ok(()));
        assert_eq!(def.register(2, MAC_B), Ok(()));
        assert_eq!(def.register(3, MAC_C), Ok(()));
        assert_eq!(def.terminals(1), &[MAC_A]);
        assert_eq!(def.terminal_count(), 3);
        // register still enforces one MAC per port (the standing
        // contract); add_terminal is the explicit multi path.
        assert_eq!(def.register(1, MAC_B), Err(L2Error::PortAlreadyRegistered));

        // Default single-MAC delivery is byte-exact, including a
        // destination that has no FDB entry yet (static fallback is
        // the default path, not a dynamic selection).
        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            def.forward(3, &c_to_a),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(def.recv(1).as_deref(), Some(&c_to_a[..]));
        assert_eq!(def.recv(2), None);
        assert_eq!(def.fdb_entries(), 1, "default learning is observational");

        // Default single-MAC port does not re-parse the Ethernet source:
        // the ingress port's registered MAC is the sender identity, so
        // the source field MAC_B neither learns nor changes ownership.
        let spoofed = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            def.forward(1, &spoofed),
            Ok(ForwardOutcome::Delivered { to: 3 })
        );
        assert_eq!(
            def.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)),
            Some((1, 1))
        );
        assert!(
            def.fdb_entry(&MAC_B).is_none(),
            "default ignores the source field"
        );

        // Explicit multi-terminal opt-in on the default switch: A and B
        // share port 1, and delivery is still static-only (no dynamic
        // selection). B must first leave its old port (normal release)
        // to free its MAC; the new port owns it exclusively.
        assert!(def.unregister(2));
        assert_eq!(def.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(def.terminals(1), &[MAC_A, MAC_B]);
        let a_to_b = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(def.forward(1, &a_to_b), Ok(ForwardOutcome::DroppedFoldback));
        let c_to_b = eth_frame(MAC_B, MAC_C, ETHERTYPE_IPV4, &[0x66; 46]);
        assert_eq!(
            def.forward(3, &c_to_b),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(def.recv_terminal(1, MAC_B).as_deref(), Some(&c_to_b[..]));
        assert_eq!(def.recv_terminal(1, MAC_A), None, "sibling inbox untouched");
    }

    /// Finite terminal capacity: total terminals per segment (including
    /// multi-terminal ports) is bounded by PORT_CAP; a refused registration
    /// changes no counts or entries. register keeps the one-MAC-per-port
    /// contract even on a multi-terminal port; add_terminal is the
    /// explicit multi path. A 32-port x 2-terminal segment reaches the
    /// cap and delivers normally between ports, with same-port foldback.
    #[test]
    fn l2_multi_mac_terminal_capacity_and_register_contract() {
        let mut sw = EthernetSwitch::with_dynamic_delivery();
        for port in 1..=63u32 {
            sw.register(port, mac_of_port(port)).unwrap();
        }
        assert_eq!(sw.terminal_count(), 63);
        assert_eq!(sw.add_terminal(1, mac_of_port(64)), Ok(()));
        assert_eq!(sw.terminal_count(), 64);
        assert_eq!(
            sw.add_terminal(1, mac_of_port(65)),
            Err(L2Error::PortTableFull)
        );
        assert_eq!(sw.terminal_count(), 64, "refused add changes nothing");
        assert_eq!(sw.fdb_entries(), 0);
        // register refuses a second MAC on an existing port even when
        // that port is already multi-terminal; the explicit path is
        // add_terminal.
        assert_eq!(
            sw.register(1, mac_of_port(66)),
            Err(L2Error::PortAlreadyRegistered)
        );
        let group = [0x01, 0, 0, 0, 0, 0x01];
        assert_eq!(sw.add_terminal(2, group), Err(L2Error::NotUnicastMac));

        // 32 ports x 2 terminals = 64; the next add is refused. A
        // fresh switch keeps this capacity accounting independent.
        let mut multi = EthernetSwitch::with_dynamic_delivery();
        for port in 1..=32u32 {
            multi.register(port, mac_of_port(port)).unwrap();
            multi.add_terminal(port, mac_of_port(port + 100)).unwrap();
        }
        assert_eq!(multi.terminal_count(), 64);
        assert_eq!(
            multi.add_terminal(1, mac_of_port(200)),
            Err(L2Error::PortTableFull)
        );
        assert_eq!(multi.terminal_count(), 64);

        // Normal delivery between terminals on different ports, and
        // same-port foldback between the two terminals of port 1.
        let frame = eth_frame(mac_of_port(1), mac_of_port(102), ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            multi.forward(2, &frame),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(
            multi.recv_terminal(1, mac_of_port(1)).as_deref(),
            Some(&frame[..])
        );
        let same = eth_frame(mac_of_port(101), mac_of_port(1), ETHERTYPE_IPV4, &PAYLOAD_2);
        assert_eq!(multi.forward(1, &same), Ok(ForwardOutcome::DroppedFoldback));
        assert_eq!(multi.recv_terminal(1, mac_of_port(101)), None);
    }

    /// Explicit broadcast with a multi-terminal recipient port: the frame
    /// goes to every terminal on the other ports and not back to the
    /// ingress port; single-terminal counts/contents are unchanged.
    /// Broadcast remains a non-learning source. No new group/unknown
    /// scope, no abnormal input, no socket/VTEP/network.
    #[test]
    fn l2_multi_terminal_broadcast_explicit_selection() {
        let mut sw = EthernetSwitch::with_broadcast();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));

        let to_c = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.forward(1, &to_c),
            Ok(ForwardOutcome::Broadcasted { recipients: 1 })
        );
        assert_eq!(sw.recv_terminal(2, MAC_C).as_deref(), Some(&to_c[..]));
        assert_eq!(sw.recv_terminal(1, MAC_A), None, "no ingress foldback");
        assert_eq!(sw.recv_terminal(1, MAC_B), None, "no ingress foldback");

        let to_ab = eth_frame(BROADCAST_MAC, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        assert_eq!(
            sw.forward(2, &to_ab),
            Ok(ForwardOutcome::Broadcasted { recipients: 2 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_A).as_deref(), Some(&to_ab[..]));
        assert_eq!(sw.recv_terminal(1, MAC_B).as_deref(), Some(&to_ab[..]));
        assert_eq!(sw.recv_terminal(2, MAC_C), None, "no ingress foldback");

        // The broadcast path is not a learning source (unit 6 contract),
        // even with multi-terminal ports.
        assert_eq!(sw.fdb_entries(), 0, "broadcast is not a learning source");
    }

    // ---- U4 unit 12 (review 8138638728): port-level normal frame
    // delivery. One Ethernet-side port may own several terminal MACs;
    // unicast ingress queues one frame per egress port (not per terminal
    // behind it) in a per-port FIFO, with static registration ownership
    // authoritative and a live agreeing FDB entry as the learned basis.
    // In-memory, fixed frames, normal paths only: no socket/VTEP/
    // network/abnormal input. The terminal-inbox path remains a separate
    // contract and is unchanged.

    /// Port-level one-frame-per-port, bidirectional, FIFO order, sibling
    /// isolation, foldback, release/re-registration. Multi-terminal ports
    /// on both sides; the terminal inbox is explicitly not used by this
    /// path.
    #[test]
    fn l2_port_delivery_one_frame_per_port_bidirectional_and_fifo() {
        let mut sw = EthernetSwitch::with_port_delivery();
        assert!(sw.port_delivery_enabled());
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.add_terminal(2, MAC_D), Ok(()));
        assert_eq!(sw.register(3, MAC_E), Ok(()));
        assert_eq!(sw.terminal_count(), 5);

        // Warm-up: C -> A before A has sent anything is not learned, so
        // port mode drops it without a static fallback (but still learns
        // C); A -> C then delivers and learns A, after which C -> A is
        // deliverable. The A -> C frame is drained, then the FIFO below
        // starts from an empty port 2.
        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_a),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(sw.port_queued_bytes(1), 0);
        assert_eq!(sw.recv_port(1), None);
        assert_eq!(sw.fdb_entry(&MAC_C).map(|e| (e.port, e.hits)), Some((2, 1)));
        assert!(sw.fdb_entry(&MAC_A).is_none());

        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        // One frame on port 2, not one per terminal behind it (C/D).
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.port_queued_bytes(2), a_to_c.len());
        // The terminal-inbox path is separate: no C/D terminal inbox hit.
        assert_eq!(sw.recv_terminal(2, MAC_C), None);
        assert_eq!(sw.recv_terminal(2, MAC_D), None);
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| e.hits),
            Some(1),
            "sending to C does not update C's observation"
        );
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| (e.port, e.hits)), Some((1, 1)));
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c[..]));
        assert_eq!(sw.port_queued_frames(2), 0);

        // FIFO order on port 2: three A -> C frames drain in order.
        let a_to_c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x33; 46]);
        let a_to_c3 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x44; 46]);
        let a_to_c4 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_c2),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(
            sw.ingress_port(1, &a_to_c3),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(
            sw.ingress_port(1, &a_to_c4),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(sw.port_queued_frames(2), 3);
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c2[..]));
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c3[..]));
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c4[..]));
        assert_eq!(sw.port_queued_frames(2), 0);

        // Warm E -> C so E has a live entry; C -> E and D -> E are then
        // learned. Each is one frame on port 3.
        let e_to_c = eth_frame(MAC_C, MAC_E, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(
            sw.ingress_port(3, &e_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.recv_port(2).as_deref(), Some(&e_to_c[..]));

        let c_to_e = eth_frame(MAC_E, MAC_C, ETHERTYPE_IPV4, &[0x66; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_e),
            Ok(PortForwardOutcome::DeliveredLearned { to: 3 })
        );
        assert_eq!(sw.port_queued_frames(3), 1);
        assert_eq!(sw.recv_port(3).as_deref(), Some(&c_to_e[..]));

        let d_to_e = eth_frame(MAC_E, MAC_D, ETHERTYPE_IPV4, &[0x77; 46]);
        assert_eq!(
            sw.ingress_port(2, &d_to_e),
            Ok(PortForwardOutcome::DeliveredLearned { to: 3 })
        );
        assert_eq!(sw.port_queued_frames(3), 1, "replaced, not duplicated");
        assert_eq!(sw.recv_port(3).as_deref(), Some(&d_to_e[..]));

        // Same-port A -> B (port 1) is foldback, not a queue entry; the
        // terminal-inbox path is untouched by the port-level path.
        let a_to_b = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &[0x88; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_b),
            Ok(PortForwardOutcome::DroppedFoldback)
        );
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(sw.port_queued_frames(2), 0);
        assert_eq!(sw.port_queued_frames(3), 0);
        assert_eq!(sw.recv_terminal(1, MAC_B), None);

        // Release port 2: its queue/terminals/FDB clear; port 3's pending
        // queue is untouched. Re-registration starts empty and re-learns.
        let e_to_a = eth_frame(MAC_A, MAC_E, ETHERTYPE_IPV4, &[0x99; 46]);
        assert_eq!(
            sw.ingress_port(3, &e_to_a),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.port_queued_frames(1), 1);
        assert!(sw.unregister(2));
        assert_eq!(sw.port_queued_frames(2), 0);
        assert_eq!(sw.port_queued_frames(1), 1, "other port untouched");
        assert_eq!(sw.port_queued_frames(3), 0);
        assert_eq!(sw.queued_frames(), 1);
        assert_eq!(sw.terminal_count(), 3, "A/B on port 1 and E on port 3");
        assert!(sw.fdb_entry(&MAC_C).is_none());
        assert!(sw.fdb_entry(&MAC_D).is_none());
        assert!(sw.fdb_entry(&MAC_A).is_some(), "A entry survives on port 1");
        assert!(sw.fdb_entry(&MAC_E).is_some(), "E entry survives on port 3");

        // Re-register port 2: empty queue, then normal one-frame delivery
        // and learning of C.
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.add_terminal(2, MAC_D), Ok(()));
        assert!(
            sw.fdb_entry(&MAC_C).is_none(),
            "re-registration starts clean"
        );
        let c_to_e2 = eth_frame(MAC_E, MAC_C, ETHERTYPE_IPV4, &[0xAA; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_e2),
            Ok(PortForwardOutcome::DeliveredLearned { to: 3 })
        );
        assert_eq!(sw.port_queued_frames(3), 1);
        assert_eq!(sw.recv_port(3).as_deref(), Some(&c_to_e2[..]));
        assert_eq!(sw.fdb_entry(&MAC_C).map(|e| (e.port, e.hits)), Some((2, 1)));
    }

    /// Unit 12 learning/expiry (correction): live agreeing FDB entry is
    /// used; a send to the destination does not update its
    /// last_seen/hits; after the 60s window an unlearned destination is
    /// dropped without static fallback, and the next ingress observation
    /// re-learns so delivery resumes; unknown unicast remains
    /// non-delivered. In-memory, fixed frames, normal paths.
    #[test]
    fn l2_port_delivery_live_fdb_and_expiry_unlearned_relearn() {
        let mut sw = EthernetSwitch::with_port_delivery();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));

        // C -> A: C learned on ingress; A has no FDB entry, so port mode
        // drops it (no static fallback) and learns C. The frame is not
        // queued.
        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_a),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| (e.port, e.last_seen, e.hits)),
            Some((2, 0, 1))
        );
        assert!(sw.fdb_entry(&MAC_A).is_none());

        // A -> C: A learned; C live, so learned. The send to C must not
        // update C's last_seen/hits.
        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| (e.port, e.last_seen, e.hits)),
            Some((2, 0, 1)),
            "destination send does not refresh C"
        );
        assert_eq!(
            sw.fdb_entry(&MAC_A).map(|e| (e.port, e.last_seen, e.hits)),
            Some((1, 0, 1))
        );
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c[..]));

        // Expiry boundary: 59s keeps both, exactly 60s clears them.
        assert_eq!(sw.advance_time(59), 0, "59s keeps entries");
        assert_eq!(sw.fdb_entries(), 2);
        assert_eq!(sw.advance_time(1), 2, "60s boundary expires all");
        assert_eq!(sw.fdb_entries(), 0);

        // After expiry, C -> A2 re-learns C but A is unlearned: dropped,
        // not static, and A is not learned. The frame is not queued.
        let c_to_a2 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_a2),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| (e.port, e.last_seen, e.hits)),
            Some((2, 60, 1))
        );
        assert!(sw.fdb_entry(&MAC_A).is_none(), "drop does not learn A");

        // A -> C2 re-learns A and uses C's live entry (learned). The
        // send to C again must not update C.
        let a_to_c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_c2),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(
            sw.fdb_entry(&MAC_A).map(|e| (e.port, e.last_seen, e.hits)),
            Some((1, 60, 1))
        );
        assert_eq!(
            sw.fdb_entry(&MAC_C).map(|e| (e.port, e.last_seen, e.hits)),
            Some((2, 60, 1)),
            "C not updated by send"
        );
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c2[..]));

        // Unknown unicast is still non-delivered and learns no entry for
        // the unknown destination; the observed source A is updated.
        let unknown = [0x02, 0, 0, 0, 0, 0xEE];
        let a_to_unknown = eth_frame(unknown, MAC_A, ETHERTYPE_IPV4, &[0x55; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_unknown),
            Ok(PortForwardOutcome::DroppedUnknown)
        );
        assert!(sw.fdb_entry(&unknown).is_none());
        assert_eq!(
            sw.fdb_entry(&MAC_A).map(|e| e.hits),
            Some(2),
            "source observed"
        );
        assert_eq!(sw.fdb_entries(), 2, "A and C live only");
    }

    /// Unit 12 explicit broadcast + learning combination: a broadcast
    /// ingress is queued once per other port (not per terminal behind it)
    /// and is not a learning source; subsequent ordinary unicast uses the
    /// learned/static port-level delivery normally. In-memory, fixed
    /// frames, normal paths.
    #[test]
    fn l2_port_delivery_broadcast_learning_combination() {
        let mut sw = EthernetSwitch::with_port_delivery_and_broadcast();
        assert!(sw.port_delivery_enabled());
        assert!(sw.broadcast_enabled());
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.add_terminal(2, MAC_D), Ok(()));
        assert_eq!(sw.register(3, MAC_E), Ok(()));

        // Explicit broadcast from port 1: one copy on port 2 (C/D) and
        // one on port 3 (E), not one per terminal.
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.ingress_port(1, &bc),
            Ok(PortForwardOutcome::Broadcasted { recipients: 2 })
        );
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.port_queued_frames(3), 1);
        assert_eq!(sw.port_queued_frames(1), 0, "no ingress foldback");
        assert_eq!(
            sw.fdb_entries(),
            1,
            "port-mode BC learns the registered source (unit 12 correction)"
        );
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| e.port), Some(1));
        assert_eq!(
            sw.recv_terminal(2, MAC_C),
            None,
            "port-level, not terminal inbox"
        );
        assert_eq!(sw.recv_terminal(3, MAC_E), None);
        assert_eq!(sw.recv_port(2).as_deref(), Some(&bc[..]));
        assert_eq!(sw.recv_port(3).as_deref(), Some(&bc[..]));

        // Ordinary unicast after the broadcast: C -> E (E not learned:
        // dropped, no static fallback), then E -> C (E learned, C live:
        // learned), then C -> E (both learned). Each is one frame on the
        // egress port.
        let c_to_e = eth_frame(MAC_E, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_e),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        assert_eq!(sw.port_queued_frames(3), 0);
        assert_eq!(sw.fdb_entry(&MAC_C).map(|e| e.port), Some(2));

        let e_to_c = eth_frame(MAC_C, MAC_E, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.ingress_port(3, &e_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.recv_port(2).as_deref(), Some(&e_to_c[..]));

        let c_to_e2 = eth_frame(MAC_E, MAC_C, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            sw.ingress_port(2, &c_to_e2),
            Ok(PortForwardOutcome::DeliveredLearned { to: 3 })
        );
        assert_eq!(sw.port_queued_frames(3), 1);
        assert_eq!(sw.recv_port(3).as_deref(), Some(&c_to_e2[..]));
        assert_eq!(sw.fdb_entry(&MAC_E).map(|e| e.port), Some(3));
        assert_eq!(sw.fdb_entry(&MAC_C).map(|e| e.port), Some(2));
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| e.port), Some(1));
        assert_eq!(sw.fdb_entries(), 3);
    }

    /// Unit 12 release/default/old-path contract: a port-level FIFO is
    /// released with its port while other ports stay untouched; the
    /// terminal-inbox path remains available and unchanged on the same
    /// switch; the default `new()`/`Default` refuses the port-level path
    /// and keeps its static terminal contract; the explicit
    /// port-delivery+broadcast constructor sets both selections. In the
    /// port-delivery mode every unicast delivery is learned (no static
    /// fallback). In-memory, fixed frames, normal paths.
    #[test]
    fn l2_port_delivery_release_and_default_contract() {
        let mut sw = EthernetSwitch::with_port_delivery();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.register(3, MAC_E), Ok(()));

        // Old terminal-inbox path still works on the port-delivery switch:
        // C -> A via forward lands in A's terminal inbox, not port 1's
        // port-level FIFO.
        let c_to_a_old = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            sw.forward(2, &c_to_a_old),
            Ok(ForwardOutcome::Delivered { to: 1 })
        );
        assert_eq!(sw.recv_terminal(1, MAC_A).as_deref(), Some(&c_to_a_old[..]));
        assert_eq!(sw.port_queued_frames(1), 0);

        // Port-level path: A -> C queues once on port 2. Then E -> A
        // leaves port 1 pending. Release port 2: its queue/bindings/FDB
        // clear while port 1's pending queue is untouched.
        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x22; 46]);
        assert_eq!(
            sw.ingress_port(1, &a_to_c),
            // The old-path C -> A above already observed C, so this
            // destination is live (learned), not static fallback.
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(sw.port_queued_frames(2), 1);
        let e_to_a = eth_frame(MAC_A, MAC_E, ETHERTYPE_IPV4, &[0x33; 46]);
        assert_eq!(
            sw.ingress_port(3, &e_to_a),
            // A was learned as the source of the A -> C above, so this
            // destination is live (learned), not static fallback.
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.port_queued_frames(1), 1);
        assert!(sw.unregister(2));
        assert_eq!(sw.port_queued_frames(2), 0);
        assert_eq!(sw.port_queued_frames(1), 1, "port 1 pending untouched");
        assert_eq!(sw.port_queued_frames(3), 0);
        assert_eq!(sw.queued_frames(), 1);
        assert!(sw.fdb_entry(&MAC_C).is_none());
        assert!(sw.fdb_entry(&MAC_E).is_some());
        assert!(sw.fdb_entry(&MAC_A).is_some(), "A entry survives on port 1");

        // Default contract: port-level disabled and refused; terminal
        // static path intact; register still one MAC per port; default
        // broadcast is still non-delivery.
        let mut def = EthernetSwitch::new();
        assert!(!def.port_delivery_enabled());
        assert!(!def.broadcast_enabled());
        assert_eq!(
            def.ingress_port(1, &a_to_c),
            Err(L2Error::PortDeliveryDisabled)
        );
        assert_eq!(def.register(1, MAC_A), Ok(()));
        assert_eq!(def.register(2, MAC_C), Ok(()));
        assert_eq!(
            def.register(1, MAC_B),
            Err(L2Error::PortAlreadyRegistered),
            "standing one-MAC-per-port contract"
        );
        assert_eq!(def.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(
            def.add_terminal(1, MAC_C),
            Err(L2Error::MacAlreadyInUse),
            "C still belongs to port 2"
        );
        // Old terminal path on the default switch: B -> C via forward.
        let b_to_c = eth_frame(MAC_C, MAC_B, ETHERTYPE_IPV4, &[0x44; 46]);
        assert_eq!(
            def.forward(1, &b_to_c),
            Ok(ForwardOutcome::Delivered { to: 2 })
        );
        assert_eq!(def.recv(2).as_deref(), Some(&b_to_c[..]));
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(def.forward(1, &bc), Ok(ForwardOutcome::DroppedGroup));

        // Explicit combination sets both selections; port-delivery alone
        // does not enable broadcast.
        let both = EthernetSwitch::with_port_delivery_and_broadcast();
        assert!(both.port_delivery_enabled());
        assert!(both.broadcast_enabled());
        assert!(!EthernetSwitch::with_port_delivery().broadcast_enabled());
    }

    /// Unit 12 FIFO bound/order and network-level accounting: 64 normal
    /// unicast frames to one port fill the per-port FIFO in order, the
    /// 65th is dropped without partial delivery, draining restores
    /// acceptance, and `L2Network`/snapshot accounting includes the
    /// port-level queue. In-memory, fixed frames; this exercises the
    /// finite model limit, not performance or RSS.
    #[test]
    fn l2_port_delivery_fifo_bound_and_network_accounting() {
        let mut net = L2Network::new();
        net.add_segment_with(1, EthernetSwitch::with_port_delivery())
            .unwrap();
        {
            let sw = net.segment(1).unwrap();
            assert_eq!(sw.register(1, MAC_A), Ok(()));
            assert_eq!(sw.register(2, MAC_C), Ok(()));
        }

        // Warm-up: C -> A is unlearned first and dropped (no static
        // fallback), but the ingress observes C; A -> C then delivers
        // and learns A. Drain both directions before the FIFO fill.
        let warm_c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &[0x00; 46]);
        assert_eq!(
            net.segment(1).unwrap().ingress_port(2, &warm_c_to_a),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        let warm_a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x01; 46]);
        assert_eq!(
            net.segment(1).unwrap().ingress_port(1, &warm_a_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv_port(2).as_deref(),
            Some(&warm_a_to_c[..])
        );
        assert_eq!(net.segment(1).unwrap().port_queued_frames(2), 0);
        assert_eq!(
            net.segment(1).unwrap().ingress_port(2, &warm_c_to_a),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(
            net.segment(1).unwrap().recv_port(1).as_deref(),
            Some(&warm_c_to_a[..])
        );
        assert_eq!(net.segment(1).unwrap().port_queued_frames(1), 0);

        let mut frames: Vec<Vec<u8>> = Vec::new();
        for i in 0..64u8 {
            let frame = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[i; 46]);
            assert_eq!(
                net.segment(1).unwrap().ingress_port(1, &frame),
                Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
            );
            frames.push(frame);
        }
        assert_eq!(net.segment(1).unwrap().port_queued_frames(2), 64);
        assert_eq!(
            net.segment(1).unwrap().port_queued_bytes(2),
            frames.iter().map(|f| f.len()).sum::<usize>()
        );
        assert_eq!(net.segment(1).unwrap().queued_frames(), 64);
        assert_eq!(net.queued_frames(), 64);
        let snapshot = net.resource_snapshot();
        assert_eq!(snapshot.queued_frames, 64);
        assert_eq!(
            snapshot.queued_bytes,
            frames.iter().map(|f| f.len()).sum::<usize>()
        );

        // 65th normal frame: port queue full, dropped without partial
        // delivery; the source observation still happens (unit 6
        // contract), but no extra queue entry is created.
        let overflow = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0xEE; 46]);
        assert_eq!(
            net.segment(1).unwrap().ingress_port(1, &overflow),
            Ok(PortForwardOutcome::DroppedInboxFull)
        );
        assert_eq!(net.segment(1).unwrap().port_queued_frames(2), 64);
        assert_eq!(net.segment(1).unwrap().queued_frames(), 64);

        // Drain in FIFO order; then acceptance resumes.
        for expected in &frames {
            assert_eq!(
                net.segment(1).unwrap().recv_port(2).as_deref(),
                Some(&expected[..])
            );
        }
        assert_eq!(net.segment(1).unwrap().port_queued_frames(2), 0);
        assert_eq!(net.queued_frames(), 0);
        let resumed = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &[0x11; 46]);
        assert_eq!(
            net.segment(1).unwrap().ingress_port(1, &resumed),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        assert_eq!(net.segment(1).unwrap().port_queued_frames(2), 1);
        assert_eq!(
            net.segment(1).unwrap().recv_port(2).as_deref(),
            Some(&resumed[..])
        );

        // Finite bounds: each path's network bound is 1 GiB, but the
        // per-segment shared budget (64 MiB) × SEGMENT_CAP keeps the
        // combined network bound at 1 GiB, not 2 GiB (model-level,
        // not RSS).
        assert_eq!(L2Network::queued_payload_upper_bound(), Some(1 << 30));
        assert_eq!(L2Network::port_queued_payload_upper_bound(), Some(1 << 30));
        assert_eq!(L2Network::total_queued_payload_upper_bound(), Some(1 << 30));
        assert_eq!(
            switch_queue_payload_bound().checked_mul(SEGMENT_CAP),
            Some(1 << 30)
        );
    }

    /// Unit 12 correction (review 8139196744): explicit port-delivery +
    /// broadcast learns the registered broadcast source, so an
    /// ARP-equivalent request/reply resolves and then normal bidirectional
    /// data is delivered; after expiry an unlearned destination is
    /// dropped (no static fallback) and re-observation restores delivery.
    /// In-memory, fixed ARP frames, normal paths only.
    #[test]
    fn l2_port_delivery_arp_exchange_bidirectional_and_expiry() {
        let mut sw = EthernetSwitch::with_port_delivery_and_broadcast();
        assert_eq!(sw.register(1, MAC_A), Ok(()));
        assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
        assert_eq!(sw.register(2, MAC_C), Ok(()));
        assert_eq!(sw.register(3, MAC_E), Ok(()));

        let ip_a: [u8; 4] = [10, 0, 0, 1];
        let ip_c: [u8; 4] = [10, 0, 0, 2];
        let req_payload = arp_request_payload(MAC_A, ip_a, ip_c);
        let request = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_ARP, &req_payload);

        // ARP request: one copy per other port (port 2, port 3), not per
        // terminal behind port 1 (A/B), and A's source is learned.
        assert_eq!(
            sw.ingress_port(1, &request),
            Ok(PortForwardOutcome::Broadcasted { recipients: 2 })
        );
        assert_eq!(sw.fdb_entry(&MAC_A).map(|e| e.port), Some(1));
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.port_queued_frames(3), 1);
        assert_eq!(sw.port_queued_frames(1), 0, "no ingress foldback");
        assert_eq!(sw.recv_port(2).as_deref(), Some(&request[..]));
        assert_eq!(sw.recv_port(3).as_deref(), Some(&request[..]));

        // C replies to A: C is learned on ingress, A is live from the
        // broadcast, so the reply is delivered once to port 1 (not once
        // per terminal A/B).
        let reply = eth_frame(
            MAC_A,
            MAC_C,
            ETHERTYPE_ARP,
            &build_arp_reply(
                &parse_arp(&req_payload).expect("test ARP request parses"),
                MAC_C,
                ip_c,
            ),
        );
        assert_eq!(
            sw.ingress_port(2, &reply),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.port_queued_frames(1), 1);
        assert_eq!(sw.port_queued_frames(2), 0);
        assert_eq!(sw.recv_port(1).as_deref(), Some(&reply[..]));
        assert_eq!(sw.port_queued_frames(1), 0);

        // Normal bidirectional data is learned both ways.
        let a_to_c = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.ingress_port(1, &a_to_c),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        let c_to_a = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        assert_eq!(
            sw.ingress_port(2, &c_to_a),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.port_queued_frames(1), 1);
        assert_eq!(sw.port_queued_frames(2), 1);
        assert_eq!(sw.recv_port(1).as_deref(), Some(&c_to_a[..]));
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c[..]));
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(sw.port_queued_frames(2), 0);

        // Expiry: all entries clear. The first A -> C is unlearned and
        // dropped (C has no entry), but the ingress still observes A;
        // the following C -> A then delivers (C observed, A live), and
        // the next A -> C delivers. No static fallback is used on the
        // drop.
        assert_eq!(sw.advance_time(60), 2);
        assert_eq!(sw.fdb_entries(), 0);
        let a_to_c2 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
        assert_eq!(
            sw.ingress_port(1, &a_to_c2),
            Ok(PortForwardOutcome::DroppedUnlearned)
        );
        assert_eq!(sw.port_queued_frames(2), 0);
        let c_to_a2 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(
            sw.ingress_port(2, &c_to_a2),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.recv_port(1).as_deref(), Some(&c_to_a2[..]));
        assert_eq!(sw.port_queued_frames(1), 0);
        let a_to_c3 = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        assert_eq!(
            sw.ingress_port(1, &a_to_c3),
            Ok(PortForwardOutcome::DeliveredLearned { to: 2 })
        );
        let c_to_a3 = eth_frame(MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_3);
        assert_eq!(
            sw.ingress_port(2, &c_to_a3),
            Ok(PortForwardOutcome::DeliveredLearned { to: 1 })
        );
        assert_eq!(sw.recv_port(1).as_deref(), Some(&c_to_a3[..]));
        assert_eq!(sw.recv_port(2).as_deref(), Some(&a_to_c3[..]));
        assert_eq!(sw.port_queued_frames(1), 0);
        assert_eq!(sw.port_queued_frames(2), 0);
    }

    /// Unit 12 correction: broadcast source learning happens only in the
    /// explicit port-delivery+BC combination. The terminal-inbox BC path
    /// (`with_broadcast()` + `forward`) remains non-learning, and a
    /// port-only switch declines a broadcast without learning.
    #[test]
    fn l2_port_delivery_broadcast_learning_only_in_port_mode() {
        let bc = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);

        // Port delivery + BC: learns A on ingress, one copy per port.
        let mut port_bc = EthernetSwitch::with_port_delivery_and_broadcast();
        assert_eq!(port_bc.register(1, MAC_A), Ok(()));
        assert_eq!(port_bc.register(2, MAC_B), Ok(()));
        assert_eq!(
            port_bc.ingress_port(1, &bc),
            Ok(PortForwardOutcome::Broadcasted { recipients: 1 })
        );
        assert_eq!(port_bc.fdb_entry(&MAC_A).map(|e| e.port), Some(1));
        assert_eq!(port_bc.fdb_entries(), 1);

        // Terminal-inbox BC only: still delivers one copy per port but
        // does not learn (standing unit 6 contract).
        let mut term_bc = EthernetSwitch::with_broadcast();
        assert_eq!(term_bc.register(1, MAC_A), Ok(()));
        assert_eq!(term_bc.register(2, MAC_B), Ok(()));
        assert_eq!(
            term_bc.forward(1, &bc),
            Ok(ForwardOutcome::Broadcasted { recipients: 1 })
        );
        assert_eq!(term_bc.fdb_entries(), 0);

        // Port delivery without BC: broadcast is declined and not learned.
        let mut port_only = EthernetSwitch::with_port_delivery();
        assert_eq!(port_only.register(1, MAC_A), Ok(()));
        assert_eq!(port_only.register(2, MAC_B), Ok(()));
        assert_eq!(
            port_only.ingress_port(1, &bc),
            Ok(PortForwardOutcome::DroppedGroup)
        );
        assert_eq!(port_only.fdb_entries(), 0);
    }

    /// Test-only adapter: one VNI/segment/port pair. It encapsulates an
    /// inner Ethernet frame with the shipped `vxlan.rs` codec, decapsulates
    /// the underlay frame with the same codec, delivers the decoded inner
    /// frame through the corrected port-delivery model on the selected
    /// segment/port, takes exactly one port-level frame, and re-encapsulates
    /// it. No socket, VTEP, underlay network, or product wiring is involved.
    struct VniPortAdapter<'a> {
        net: &'a mut L2Network,
        vni: u32,
        segment: u32,
        ingress_port: u32,
        egress_port: u32,
    }

    impl<'a> VniPortAdapter<'a> {
        fn new(
            net: &'a mut L2Network,
            vni: u32,
            segment: u32,
            ingress_port: u32,
            egress_port: u32,
        ) -> Self {
            Self {
                net,
                vni,
                segment,
                ingress_port,
                egress_port,
            }
        }

        fn encapsulate(&self, inner: &[u8]) -> Vec<u8> {
            let dst: [u8; 6] = inner[0..6]
                .try_into()
                .expect("fixed test frame has a 6-byte dst MAC");
            let src: [u8; 6] = inner[6..12]
                .try_into()
                .expect("fixed test frame has a 6-byte src MAC");
            let ethertype = u16::from_be_bytes([inner[12], inner[13]]);
            build_packet(self.vni, src, dst, ethertype, &inner[14..])
        }

        fn decapsulate(&self, frame: &[u8]) -> Vec<u8> {
            let parsed = parse_packet(frame, self.vni)
                .unwrap_or_else(|e| panic!("test VXLAN parse failed: {e}"));
            eth_frame(
                parsed.dst_mac,
                parsed.src_mac,
                parsed.ethertype,
                &parsed.payload,
            )
        }

        fn advance(&mut self, delta_secs: u64) -> usize {
            self.net
                .segment(self.segment)
                .expect("test segment")
                .advance_time(delta_secs)
        }

        /// One underlay -> decap -> model ingress -> one port-level frame
        /// -> recap hop. Returns the ingress outcome and the delivered
        /// inner frame (None when not delivered). The egress queue must
        /// be clean before the hop and hold exactly one frame on delivery.
        fn send(&mut self, inner: &[u8]) -> (PortForwardOutcome, Option<Vec<u8>>) {
            let outer = self.encapsulate(inner);
            let decoded = self.decapsulate(&outer);
            assert_eq!(decoded, inner, "codec decap roundtrip");

            let (outcome, got, queued) = {
                let sw = self.net.segment(self.segment).expect("test segment");
                assert_eq!(
                    sw.port_queued_frames(self.egress_port),
                    0,
                    "egress queue clean before the hop"
                );
                let outcome = sw
                    .ingress_port(self.ingress_port, &decoded)
                    .expect("ingress_port");
                let queued = sw.port_queued_frames(self.egress_port);
                let got = sw.recv_port(self.egress_port);
                (outcome, got, queued)
            };

            match (&outcome, got) {
                (
                    PortForwardOutcome::DeliveredLearned { .. }
                    | PortForwardOutcome::Broadcasted { .. },
                    Some(frame),
                ) => {
                    assert_eq!(queued, 1, "one frame per egress port");
                    assert_eq!(frame, decoded, "port delivery byte-exact");
                    let recap = self.encapsulate(&frame);
                    assert_eq!(recap, outer, "recap byte-exact");
                    (outcome, Some(frame))
                }
                (_, None) => {
                    assert_eq!(queued, 0, "no frame queued when not delivered");
                    (outcome, None)
                }
                _ => panic!("unexpected queue content for {outcome:?}"),
            }
        }
    }

    /// Unit 12 correction + Phase 10a adapter: the shipped VXLAN codec
    /// (`build_packet`/`parse_packet`) wraps an inner Ethernet frame and
    /// moves it through the corrected explicit port-delivery model on one
    /// segment/port pair, then re-encapsulates it; a second VNI/segment
    /// proves VNI isolation. In-memory, fixed frames, no socket/VTEP/VNI
    /// routing; test-only adapter, not wired to the product data path.
    #[test]
    fn l2_vxlan_adapter_port_delivery_roundtrip_and_vni_isolation() {
        let mut net = L2Network::new();
        net.add_segment_with(100, EthernetSwitch::with_port_delivery_and_broadcast())
            .unwrap();
        net.add_segment_with(200, EthernetSwitch::with_port_delivery_and_broadcast())
            .unwrap();

        // Segment 100: port1 A/B, port2 C. Segment 200: port1 D/E,
        // port2 F.
        {
            let sw = net.segment(100).unwrap();
            assert_eq!(sw.register(1, MAC_A), Ok(()));
            assert_eq!(sw.add_terminal(1, MAC_B), Ok(()));
            assert_eq!(sw.register(2, MAC_C), Ok(()));
        }
        {
            let sw = net.segment(200).unwrap();
            assert_eq!(sw.register(1, MAC_D), Ok(()));
            assert_eq!(sw.add_terminal(1, MAC_E), Ok(()));
            assert_eq!(sw.register(2, MAC_F), Ok(()));
        }

        // --- VNI 100: ARP-equivalent request/reply, then A -> C data.
        {
            let ip_a: [u8; 4] = [10, 0, 0, 1];
            let ip_c: [u8; 4] = [10, 0, 0, 2];
            let req = eth_frame(
                BROADCAST_MAC,
                MAC_A,
                ETHERTYPE_ARP,
                &arp_request_payload(MAC_A, ip_a, ip_c),
            );
            let (out, got) = VniPortAdapter::new(&mut net, 100, 100, 1, 2).send(&req);
            assert_eq!(out, PortForwardOutcome::Broadcasted { recipients: 1 });
            assert_eq!(got.as_deref(), Some(&req[..]));
            let reply = eth_frame(
                MAC_A,
                MAC_C,
                ETHERTYPE_ARP,
                &build_arp_reply(
                    &parse_arp(&arp_request_payload(MAC_A, ip_a, ip_c)).expect("test ARP parses"),
                    MAC_C,
                    ip_c,
                ),
            );
            let (out, got) = VniPortAdapter::new(&mut net, 100, 100, 2, 1).send(&reply);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 1 });
            assert_eq!(got.as_deref(), Some(&reply[..]));
            let data = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            let (out, got) = VniPortAdapter::new(&mut net, 100, 100, 1, 2).send(&data);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 2 });
            assert_eq!(got.as_deref(), Some(&data[..]));
        }

        // VNI 100 delivered nothing into segment 200.
        {
            let sw = net.segment(200).unwrap();
            assert_eq!(sw.port_queued_frames(2), 0);
            assert_eq!(sw.recv_port(2), None);
        }

        // --- VNI 200: its own ARP exchange and data, isolated from 100.
        {
            let ip_d: [u8; 4] = [10, 1, 0, 1];
            let ip_f: [u8; 4] = [10, 1, 0, 2];
            let req = eth_frame(
                BROADCAST_MAC,
                MAC_D,
                ETHERTYPE_ARP,
                &arp_request_payload(MAC_D, ip_d, ip_f),
            );
            let (out, got) = VniPortAdapter::new(&mut net, 200, 200, 1, 2).send(&req);
            assert_eq!(out, PortForwardOutcome::Broadcasted { recipients: 1 });
            assert_eq!(got.as_deref(), Some(&req[..]));
            let reply = eth_frame(
                MAC_D,
                MAC_F,
                ETHERTYPE_ARP,
                &build_arp_reply(
                    &parse_arp(&arp_request_payload(MAC_D, ip_d, ip_f)).expect("test ARP parses"),
                    MAC_F,
                    ip_f,
                ),
            );
            let (out, got) = VniPortAdapter::new(&mut net, 200, 200, 2, 1).send(&reply);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 1 });
            assert_eq!(got.as_deref(), Some(&reply[..]));
            let data = eth_frame(MAC_F, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
            let (out, got) = VniPortAdapter::new(&mut net, 200, 200, 1, 2).send(&data);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 2 });
            assert_eq!(got.as_deref(), Some(&data[..]));
        }

        // Neither segment leaked into the other; both queues drained.
        {
            let sw100 = net.segment(100).unwrap();
            assert_eq!(sw100.port_queued_frames(2), 0);
            assert_eq!(sw100.recv_port(2), None);
            let sw200 = net.segment(200).unwrap();
            assert_eq!(sw200.port_queued_frames(2), 0);
            assert_eq!(sw200.recv_port(2), None);
        }

        // --- Expiry in one VNI/segment only: 100 drops a new A -> C,
        // while 200 still delivers D -> F.
        {
            let mut ad100 = VniPortAdapter::new(&mut net, 100, 100, 1, 2);
            assert_eq!(ad100.advance(60), 2, "A and C entries expire");
            let stale = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            let (out, got) = ad100.send(&stale);
            assert_eq!(out, PortForwardOutcome::DroppedUnlearned);
            assert_eq!(got, None);
        }
        {
            let mut ad200 = VniPortAdapter::new(&mut net, 200, 200, 1, 2);
            let data = eth_frame(MAC_F, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_3);
            let (out, got) = ad200.send(&data);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 2 });
            assert_eq!(got.as_deref(), Some(&data[..]));
        }

        // --- Re-warm 100 and deliver again, still isolated from 200.
        {
            let ip_a: [u8; 4] = [10, 0, 0, 1];
            let ip_c: [u8; 4] = [10, 0, 0, 2];
            let req = eth_frame(
                BROADCAST_MAC,
                MAC_A,
                ETHERTYPE_ARP,
                &arp_request_payload(MAC_A, ip_a, ip_c),
            );
            let (out, _) = VniPortAdapter::new(&mut net, 100, 100, 1, 2).send(&req);
            assert_eq!(out, PortForwardOutcome::Broadcasted { recipients: 1 });
            let reply = eth_frame(
                MAC_A,
                MAC_C,
                ETHERTYPE_ARP,
                &build_arp_reply(
                    &parse_arp(&arp_request_payload(MAC_A, ip_a, ip_c)).expect("test ARP parses"),
                    MAC_C,
                    ip_c,
                ),
            );
            let (out, _) = VniPortAdapter::new(&mut net, 100, 100, 2, 1).send(&reply);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 1 });
            let data = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            let (out, got) = VniPortAdapter::new(&mut net, 100, 100, 1, 2).send(&data);
            assert_eq!(out, PortForwardOutcome::DeliveredLearned { to: 2 });
            assert_eq!(got.as_deref(), Some(&data[..]));
        }
        {
            let sw100 = net.segment(100).unwrap();
            assert_eq!(sw100.port_queued_frames(2), 0);
            let sw200 = net.segment(200).unwrap();
            assert_eq!(sw200.port_queued_frames(2), 0);
        }
    }

    /// Unit 13 (review 8139915064): the product-side, non-test
    /// VNI -> segment -> two-port link boundary (`src/vxlan_link.rs`)
    /// reuses the shipped VXLAN codec and the corrected port-delivery
    /// model. Two VNIs/segments (100: A/B on port1, C on port2; 200:
    /// D/E on port1, F on port2) run ARP-equivalent request/reply and
    /// bidirectional data with byte-exact recaps, VNI isolation, one
    /// expiry/re-warm, and a normal port detach/re-attach plus whole-link
    /// leave. In-memory fixed frames only: no socket, VTEP, NIC/TUN, or
    /// product path.
    #[test]
    fn l2_vxlan_link_bridge_product_boundary_and_disconnect() {
        use crate::vxlan_link::{BridgeError, VniLinkBridge, VniLinkSpec};

        let mut bridge = VniLinkBridge::new(&[
            VniLinkSpec {
                vni: 100,
                segment: 100,
                link_ports: vec![1, 2],
            },
            VniLinkSpec {
                vni: 200,
                segment: 200,
                // Bridge-global port ids: this 2-port link uses 3/4 so no
                // port is shared with the 100 link (the new 3-port fixture
                // uses 1/2/3 and 4/5).
                link_ports: vec![3, 4],
            },
        ])
        .expect("bridge builds");
        assert_eq!(bridge.link_count(), 2);
        assert_eq!(bridge.segment_count(), 2);

        // Segment 100: port1 A/B, port2 C. Segment 200: port3 D/E, port4 F.
        bridge.register_port(100, 1, MAC_A).expect("A");
        bridge.add_terminal(100, 1, MAC_B).expect("B");
        bridge.register_port(100, 2, MAC_C).expect("C");
        bridge.register_port(200, 3, MAC_D).expect("D");
        bridge.add_terminal(200, 3, MAC_E).expect("E");
        bridge.register_port(200, 4, MAC_F).expect("F");

        // 2-port helper: the other link port is the only egress.
        let send_other = |bridge: &mut VniLinkBridge,
                          vni: u32,
                          ingress: u32|
         -> Result<Option<Vec<u8>>, BridgeError> {
            let spec = bridge.link_spec(vni).expect("link exists");
            let egress = if spec.link_ports[0] == ingress {
                spec.link_ports[1]
            } else if spec.link_ports[1] == ingress {
                spec.link_ports[0]
            } else {
                return Err(BridgeError::NotALinkPort);
            };
            bridge.send(vni, egress)
        };

        let ip_a: [u8; 4] = [10, 0, 0, 1];
        let ip_c: [u8; 4] = [10, 0, 0, 2];
        let ip_d: [u8; 4] = [10, 1, 0, 1];
        let ip_f: [u8; 4] = [10, 1, 0, 2];

        // Test fixture builders: (inner Ethernet frame, outer VXLAN frame).
        let arp_req = |vni: u32, src: Mac, src_ip: [u8; 4], dst_ip: [u8; 4]| {
            let inner = eth_frame(
                BROADCAST_MAC,
                src,
                ETHERTYPE_ARP,
                &arp_request_payload(src, src_ip, dst_ip),
            );
            let outer = build_packet(vni, src, BROADCAST_MAC, ETHERTYPE_ARP, &inner[14..]);
            (inner, outer)
        };
        let arp_reply =
            |vni: u32, target: Mac, target_ip: [u8; 4], requester: Mac, requester_ip: [u8; 4]| {
                let inner = eth_frame(
                    target,
                    requester,
                    ETHERTYPE_ARP,
                    &build_arp_reply(
                        &parse_arp(&arp_request_payload(requester, requester_ip, target_ip))
                            .expect("test ARP parses"),
                        target,
                        target_ip,
                    ),
                );
                let outer = build_packet(vni, requester, target, ETHERTYPE_ARP, &inner[14..]);
                (inner, outer)
            };
        let data = |vni: u32, dst: Mac, src: Mac, payload: &[u8]| {
            let inner = eth_frame(dst, src, ETHERTYPE_IPV4, payload);
            (inner, build_packet(vni, src, dst, ETHERTYPE_IPV4, payload))
        };

        // --- VNI 100: ARP-equivalent A -> C broadcast, reply C -> A, data A -> C.
        let (req_inner, req_outer) = arp_req(100, MAC_A, ip_a, ip_c);
        let in_req = bridge.receive(100, 1, &req_outer).expect("arp request");
        assert_eq!(
            in_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 1 }
        );
        assert_eq!(in_req.inner.as_deref(), Some(&req_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 1)
                .expect("send")
                .expect("recap"),
            req_outer
        );

        let (reply_inner, reply_outer) = arp_reply(100, MAC_A, ip_a, MAC_C, ip_c);
        let in_reply = bridge.receive(100, 2, &reply_outer).expect("arp reply");
        assert_eq!(
            in_reply.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_reply.inner.as_deref(), Some(&reply_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            reply_outer
        );

        let (data_inner, data_outer) = data(100, MAC_C, MAC_A, &PAYLOAD);
        let in_data = bridge.receive(100, 1, &data_outer).expect("data A->C");
        assert_eq!(
            in_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 2 }
        );
        assert_eq!(in_data.inner.as_deref(), Some(&data_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 1)
                .expect("send")
                .expect("recap"),
            data_outer
        );

        // VNI 100 delivered nothing into segment 200 (no queued frame).
        assert_eq!(bridge.segment_queued_frames(200).expect("queued 200"), 0);

        // --- VNI 200: its own exchange, isolated from 100.
        let (req200_inner, req200_outer) = arp_req(200, MAC_D, ip_d, ip_f);
        let in_req200 = bridge
            .receive(200, 3, &req200_outer)
            .expect("arp request 200");
        assert_eq!(
            in_req200.outcome,
            PortForwardOutcome::Broadcasted { recipients: 1 }
        );
        assert_eq!(in_req200.inner.as_deref(), Some(&req200_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 200, 3)
                .expect("send")
                .expect("recap"),
            req200_outer
        );

        let (reply200_inner, reply200_outer) = arp_reply(200, MAC_D, ip_d, MAC_F, ip_f);
        let in_reply200 = bridge
            .receive(200, 4, &reply200_outer)
            .expect("arp reply 200");
        assert_eq!(
            in_reply200.outcome,
            PortForwardOutcome::DeliveredLearned { to: 3 }
        );
        assert_eq!(in_reply200.inner.as_deref(), Some(&reply200_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 200, 4)
                .expect("send")
                .expect("recap"),
            reply200_outer
        );

        let (data200_inner, data200_outer) = data(200, MAC_F, MAC_D, &PAYLOAD_2);
        let in_data200 = bridge.receive(200, 3, &data200_outer).expect("data D->F");
        assert_eq!(
            in_data200.outcome,
            PortForwardOutcome::DeliveredLearned { to: 4 }
        );
        assert_eq!(in_data200.inner.as_deref(), Some(&data200_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 200, 3)
                .expect("send")
                .expect("recap"),
            data200_outer
        );

        // 100 still delivers and 200 did not leak into it.
        let (again_inner, again_outer) = data(100, MAC_A, MAC_C, &PAYLOAD_3);
        let in_again = bridge
            .receive(100, 2, &again_outer)
            .expect("data 100 again (C->A)");
        assert_eq!(
            in_again.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_again.inner.as_deref(), Some(&again_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            again_outer
        );

        // --- Time: every terminal here is an explicitly static management entry,
        // so advancing the shared clock 60s expires nothing (management
        // entries do not age). The clock is still single and shared: the
        // advance must not affect link isolation.
        assert_eq!(bridge.advance(60).expect("advance"), 0);

        // 100 still delivers after the advance; 200 did not leak into it.
        let (after_inner, after_outer) = data(100, MAC_A, MAC_C, &PAYLOAD_3);
        let in_after = bridge
            .receive(100, 2, &after_outer)
            .expect("data 100 after time (C->A)");
        assert_eq!(
            in_after.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_after.inner.as_deref(), Some(&after_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            after_outer
        );

        // 200 still delivers and 100 did not leak into it.
        let (after200_inner, after200_outer) = data(200, MAC_F, MAC_D, &PAYLOAD_3);
        let in_after200 = bridge
            .receive(200, 3, &after200_outer)
            .expect("data 200 after time (D->F)");
        assert_eq!(
            in_after200.outcome,
            PortForwardOutcome::DeliveredLearned { to: 4 }
        );
        assert_eq!(in_after200.inner.as_deref(), Some(&after200_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 200, 3)
                .expect("send")
                .expect("recap"),
            after200_outer
        );

        // --- Re-warm 100 and deliver again, still isolated from 200.
        let (rewarm_req_inner, rewarm_req_outer) = arp_req(100, MAC_A, ip_a, ip_c);
        let in_rewarm_req = bridge
            .receive(100, 1, &rewarm_req_outer)
            .expect("rewarm arp");
        assert_eq!(
            in_rewarm_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 1 }
        );
        assert_eq!(in_rewarm_req.inner.as_deref(), Some(&rewarm_req_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 1)
                .expect("send")
                .expect("recap"),
            rewarm_req_outer
        );

        let (rewarm_reply_inner, rewarm_reply_outer) = arp_reply(100, MAC_A, ip_a, MAC_C, ip_c);
        let in_rewarm_reply = bridge
            .receive(100, 2, &rewarm_reply_outer)
            .expect("rewarm reply");
        assert_eq!(
            in_rewarm_reply.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(
            in_rewarm_reply.inner.as_deref(),
            Some(&rewarm_reply_inner[..])
        );
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            rewarm_reply_outer
        );

        let (rewarm_data_inner, rewarm_data_outer) = data(100, MAC_A, MAC_C, &PAYLOAD);
        let in_rewarm_data = bridge
            .receive(100, 2, &rewarm_data_outer)
            .expect("rewarm data (C->A)");
        assert_eq!(
            in_rewarm_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(
            in_rewarm_data.inner.as_deref(),
            Some(&rewarm_data_inner[..])
        );
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            rewarm_data_outer
        );

        // --- Normal detach of port2 (C) on 100: terminals/FDB/port FIFO
        // release; a frame from C is no longer accepted and A -> C is not
        // delivered. Re-attaching C re-learns and delivers again.
        bridge.detach_port(100, 2).expect("detach port2");
        assert_eq!(bridge.segment_queued_frames(100).expect("queued"), 0);
        let gone_from_c_outer = data(100, MAC_A, MAC_C, &PAYLOAD).1;
        assert!(matches!(
            bridge.receive(100, 2, &gone_from_c_outer),
            Err(BridgeError::PortNotRegistered)
        ));
        let gone_to_c_outer = data(100, MAC_C, MAC_A, &PAYLOAD_2).1;
        let in_gone = bridge
            .receive(100, 1, &gone_to_c_outer)
            .expect("A->C after detach");
        assert_eq!(in_gone.outcome, PortForwardOutcome::DroppedUnknown);
        assert_eq!(in_gone.inner, None);

        bridge.register_port(100, 2, MAC_C).expect("re-attach C");
        let (rearp_inner, rearp_outer) = arp_req(100, MAC_A, ip_a, ip_c);
        let in_rearp = bridge.receive(100, 1, &rearp_outer).expect("re-attach arp");
        assert_eq!(
            in_rearp.outcome,
            PortForwardOutcome::Broadcasted { recipients: 1 }
        );
        assert_eq!(in_rearp.inner.as_deref(), Some(&rearp_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 1)
                .expect("send")
                .expect("recap"),
            rearp_outer
        );

        let (re_data_inner, re_data_outer) = data(100, MAC_A, MAC_C, &PAYLOAD);
        let in_re_data = bridge
            .receive(100, 2, &re_data_outer)
            .expect("re-attach data");
        assert_eq!(
            in_re_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_re_data.inner.as_deref(), Some(&re_data_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            re_data_outer
        );

        // --- Normal leave of the whole 200 link: 100 keeps working.
        bridge.remove_link(200).expect("remove 200");
        assert_eq!(bridge.link_count(), 1);
        assert_eq!(bridge.segment_count(), 1);
        let (final_inner, final_outer) = data(100, MAC_A, MAC_C, &PAYLOAD_3);
        let in_final = bridge
            .receive(100, 2, &final_outer)
            .expect("final 100 (C->A)");
        assert_eq!(
            in_final.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_final.inner.as_deref(), Some(&final_inner[..]));
        assert_eq!(
            send_other(&mut bridge, 100, 2)
                .expect("send")
                .expect("recap"),
            final_outer
        );
    }

    /// Unit 14 (review 8140481647): the product-side bridge grows from a
    /// fixed two-port point-to-point link to a finite multi-port segment.
    /// VNI 100 has three Ethernet ports (port1 A/B, port2 C, port3 D) and
    /// VNI 200 has two (port4 E, port5 F). Normal ARP-equivalent request
    /// / reply and bidirectional data run with one copy per egress port;
    /// a unicast burst is queued and drained in FIFO order from the named
    /// egress port; a wrong-port send is idle; detach/reattach releases
    /// queues/FDB and re-learns; VNI isolation and whole-link leave are
    /// checked. In-memory fixed frames only: no socket, VTEP, NIC/TUN, or
    /// product path.
    #[test]
    fn l2_vxlan_link_bridge_multi_port_continuous_fifo_and_detach() {
        use crate::vxlan_link::{BridgeError, VniLinkBridge, VniLinkSpec};

        let mut bridge = VniLinkBridge::new(&[
            VniLinkSpec {
                vni: 100,
                segment: 100,
                link_ports: vec![1, 2, 3],
            },
            VniLinkSpec {
                vni: 200,
                segment: 200,
                link_ports: vec![4, 5],
            },
        ])
        .expect("bridge builds");
        assert_eq!(bridge.link_count(), 2);
        assert_eq!(bridge.segment_count(), 2);

        // Segment 100: port1 A/B, port2 C, port3 D. Segment 200: port4 E, port5 F.
        bridge.register_port(100, 1, MAC_A).expect("A");
        bridge.add_terminal(100, 1, MAC_B).expect("B");
        bridge.register_port(100, 2, MAC_C).expect("C");
        bridge.register_port(100, 3, MAC_D).expect("D");
        bridge.register_port(200, 4, MAC_E).expect("E");
        bridge.register_port(200, 5, MAC_F).expect("F");

        let ip_a: [u8; 4] = [10, 0, 0, 1];
        let ip_c: [u8; 4] = [10, 0, 0, 2];
        let ip_d: [u8; 4] = [10, 0, 0, 3];
        let ip_e: [u8; 4] = [10, 0, 1, 1];
        let ip_f: [u8; 4] = [10, 0, 1, 2];

        let arp_req = |vni: u32, src: Mac, src_ip: [u8; 4], dst_ip: [u8; 4]| {
            let inner = eth_frame(
                BROADCAST_MAC,
                src,
                ETHERTYPE_ARP,
                &arp_request_payload(src, src_ip, dst_ip),
            );
            let outer = build_packet(vni, src, BROADCAST_MAC, ETHERTYPE_ARP, &inner[14..]);
            (inner, outer)
        };
        let arp_reply =
            |vni: u32, target: Mac, target_ip: [u8; 4], requester: Mac, requester_ip: [u8; 4]| {
                let inner = eth_frame(
                    target,
                    requester,
                    ETHERTYPE_ARP,
                    &build_arp_reply(
                        &parse_arp(&arp_request_payload(requester, requester_ip, target_ip))
                            .expect("test ARP parses"),
                        target,
                        target_ip,
                    ),
                );
                let outer = build_packet(vni, requester, target, ETHERTYPE_ARP, &inner[14..]);
                (inner, outer)
            };
        let data = |vni: u32, dst: Mac, src: Mac, payload: &[u8]| {
            let inner = eth_frame(dst, src, ETHERTYPE_IPV4, payload);
            (inner, build_packet(vni, src, dst, ETHERTYPE_IPV4, payload))
        };

        // --- VNI 100: ARP A -> D broadcast, reply D -> A, data A -> D.
        // The broadcast is one copy on port2 and one on port3, not one per
        // terminal behind port1 (B does not add a copy).
        let (req_inner, req_outer) = arp_req(100, MAC_A, ip_a, ip_d);
        let in_req = bridge.receive(100, 1, &req_outer).expect("arp A->D");
        assert_eq!(
            in_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_req.egress_ports, vec![2, 3]);
        assert_eq!(in_req.inner.as_deref(), Some(&req_inner[..]));
        assert_eq!(bridge.port_queued_frames(100, 2).expect("p2"), 1);
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3"), 1);
        assert_eq!(
            bridge.send(100, 2).expect("send p2").expect("recap"),
            req_outer
        );
        assert_eq!(
            bridge.send(100, 3).expect("send p3").expect("recap"),
            req_outer
        );
        assert_eq!(bridge.send(100, 2).expect("send p2 idle"), None);
        assert_eq!(bridge.send(100, 3).expect("send p3 idle"), None);
        assert_eq!(bridge.segment_queued_frames(100).expect("queued"), 0);

        let (reply_inner, reply_outer) = arp_reply(100, MAC_A, ip_a, MAC_D, ip_d);
        let in_reply = bridge
            .receive(100, 3, &reply_outer)
            .expect("arp reply D->A");
        assert_eq!(
            in_reply.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_reply.egress_ports, vec![1]);
        assert_eq!(in_reply.inner.as_deref(), Some(&reply_inner[..]));
        assert_eq!(
            bridge.send(100, 1).expect("send reply").expect("recap"),
            reply_outer
        );

        let (data_inner, data_outer) = data(100, MAC_D, MAC_A, &PAYLOAD);
        let in_data = bridge.receive(100, 1, &data_outer).expect("data A->D");
        assert_eq!(
            in_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 3 }
        );
        assert_eq!(in_data.egress_ports, vec![3]);
        assert_eq!(in_data.inner.as_deref(), Some(&data_inner[..]));
        assert_eq!(
            bridge.send(100, 3).expect("send data").expect("recap"),
            data_outer
        );

        // --- Continuous FIFO: three unicast frames on port3, then drain in
        // order. Each receive identifies the frame it queued (the tail) even
        // while earlier frames are still queued; a wrong-port send is idle.
        let f1 = data(100, MAC_D, MAC_A, &PAYLOAD_2);
        let f2 = data(100, MAC_D, MAC_A, &PAYLOAD_3);
        let f3 = data(100, MAC_D, MAC_A, &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(
            bridge.receive(100, 1, &f1.1).expect("fifo 1").egress_ports,
            vec![3]
        );
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3"), 1);
        assert_eq!(
            bridge.receive(100, 1, &f2.1).expect("fifo 2").egress_ports,
            vec![3]
        );
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3"), 2);
        assert_eq!(
            bridge.receive(100, 1, &f3.1).expect("fifo 3").egress_ports,
            vec![3]
        );
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3"), 3);
        assert_eq!(bridge.segment_queued_frames(100).expect("seg"), 3);

        assert_eq!(bridge.send(100, 1).expect("send p1 idle"), None);
        assert_eq!(bridge.send(100, 2).expect("send p2 idle"), None);
        assert_eq!(bridge.send(100, 3).expect("fifo f1").expect("recap"), f1.1);
        assert_eq!(bridge.send(100, 3).expect("fifo f2").expect("recap"), f2.1);
        assert_eq!(bridge.send(100, 3).expect("fifo f3").expect("recap"), f3.1);
        assert_eq!(bridge.send(100, 3).expect("fifo idle"), None);
        assert_eq!(bridge.segment_queued_frames(100).expect("queued"), 0);

        // B behind port1 broadcasts to D: still two copies (port2/port3),
        // not one per terminal behind port1.
        let (b_req_inner, b_req_outer) = arp_req(100, MAC_B, [10, 0, 0, 4], ip_d);
        let in_b = bridge.receive(100, 1, &b_req_outer).expect("arp B->D");
        assert_eq!(
            in_b.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_b.egress_ports, vec![2, 3]);
        assert_eq!(in_b.inner.as_deref(), Some(&b_req_inner[..]));
        assert_eq!(
            bridge.send(100, 2).expect("send b p2").expect("recap"),
            b_req_outer
        );
        assert_eq!(
            bridge.send(100, 3).expect("send b p3").expect("recap"),
            b_req_outer
        );

        // --- Detach port3 (D) while a frame is queued on its FIFO: the
        // queue, D's terminal/FDB entries and its port state release
        // together; A -> D is not delivered and a frame from D is rejected.
        let pending = data(100, MAC_D, MAC_A, &PAYLOAD);
        assert_eq!(
            bridge
                .receive(100, 1, &pending.1)
                .expect("pending")
                .egress_ports,
            vec![3]
        );
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3"), 1);
        bridge.detach_port(100, 3).expect("detach port3");
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3 gone"), 0);
        assert_eq!(bridge.segment_queued_frames(100).expect("seg"), 0);
        let gone_to_d = data(100, MAC_D, MAC_A, &PAYLOAD_2).1;
        let in_gone = bridge
            .receive(100, 1, &gone_to_d)
            .expect("A->D after detach");
        // The detached port 3 held D's only FDB entry, so A->D is now an
        // unknown unicast; the remaining port 2 is flood-enabled and accepts
        // exactly one copy. The replaced model's static-ownership drop is
        // not carried over (review 8279388547 C).
        assert_eq!(
            in_gone.outcome,
            PortForwardOutcome::DeliveredFlooded { recipients: 1 }
        );
        assert_eq!(in_gone.egress_ports, vec![2]);
        assert_eq!(
            in_gone.inner.as_deref(),
            Some(&data(100, MAC_D, MAC_A, &PAYLOAD_2).0[..])
        );
        assert_eq!(bridge.port_queued_frames(100, 3).expect("p3 gone"), 0);
        assert!(matches!(
            bridge.receive(100, 3, &data(100, MAC_A, MAC_D, &PAYLOAD).1),
            Err(BridgeError::PortNotRegistered)
        ));

        // Re-attach D; D ingresses a frame to re-establish its FDB entry,
        // then A -> D delivers again.
        bridge.register_port(100, 3, MAC_D).expect("re-attach D");
        let (d_req_inner, d_req_outer) = arp_req(100, MAC_D, ip_d, ip_a);
        let in_d_req = bridge.receive(100, 3, &d_req_outer).expect("D re-arp");
        assert_eq!(
            in_d_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_d_req.egress_ports, vec![1, 2]);
        assert_eq!(in_d_req.inner.as_deref(), Some(&d_req_inner[..]));
        assert_eq!(
            bridge.send(100, 1).expect("send d p1").expect("recap"),
            d_req_outer
        );
        // Drain p2: it may hold a stale copy queued before the detach. The
        // re-ARP copy must be present and the last frame drained from p2.
        let mut p2_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = bridge.send(100, 2).expect("send d p2") {
            p2_frames.push(frame);
        }
        assert!(
            p2_frames.contains(&d_req_outer),
            "p2 must carry the D re-ARP copy"
        );
        assert_eq!(
            p2_frames.last(),
            Some(&d_req_outer),
            "re-ARP copy is the last p2 frame"
        );
        let (re_data_inner, re_data_outer) = data(100, MAC_D, MAC_A, &PAYLOAD);
        let in_re_data = bridge
            .receive(100, 1, &re_data_outer)
            .expect("A->D after relearn");
        assert_eq!(
            in_re_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 3 }
        );
        assert_eq!(in_re_data.egress_ports, vec![3]);
        assert_eq!(in_re_data.inner.as_deref(), Some(&re_data_inner[..]));
        assert_eq!(
            bridge.send(100, 3).expect("send re data").expect("recap"),
            re_data_outer
        );

        // Detach port2 (C) with no pending frames; C's only FDB entry was on
        // port2, so A->C is now an unknown unicast and port3 is flood-enabled
        // with exactly one accepted copy. The detach contract (queue/terminal/
        // FDB release for port2) is checked below; re-attach and C re-learning
        // restore delivery.
        assert_eq!(bridge.port_queued_frames(100, 2).expect("p2"), 0);
        bridge.detach_port(100, 2).expect("detach port2");
        let gone_to_c = data(100, MAC_C, MAC_A, &PAYLOAD_2).1;
        let in_gone_c = bridge
            .receive(100, 1, &gone_to_c)
            .expect("A->C after detach");
        assert_eq!(
            in_gone_c.outcome,
            PortForwardOutcome::DeliveredFlooded { recipients: 1 }
        );
        assert_eq!(in_gone_c.egress_ports, vec![3]);
        assert!(matches!(
            bridge.receive(100, 2, &gone_to_c),
            Err(BridgeError::PortNotRegistered)
        ));
        bridge.register_port(100, 2, MAC_C).expect("re-attach C");
        let (c_req_inner, c_req_outer) = arp_req(100, MAC_C, ip_c, ip_a);
        let in_c_req = bridge.receive(100, 2, &c_req_outer).expect("C re-arp");
        assert_eq!(
            in_c_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_c_req.egress_ports, vec![1, 3]);
        assert_eq!(in_c_req.inner.as_deref(), Some(&c_req_inner[..]));
        // Drain p1: it may hold a stale C->A data frame queued before the
        // re-attach. The re-ARP copy must be present and the last frame.
        let mut p1_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = bridge.send(100, 1).expect("send c p1") {
            p1_frames.push(frame);
        }
        assert!(
            p1_frames.contains(&c_req_outer),
            "p1 must carry the C re-ARP copy"
        );
        assert_eq!(
            p1_frames.last(),
            Some(&c_req_outer),
            "re-ARP copy is the last p1 frame"
        );
        // Drain p3: it may hold stale copies from before the detach. The
        // re-ARP copy must be present and the last frame drained.
        let mut p3_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = bridge.send(100, 3).expect("send c p3") {
            p3_frames.push(frame);
        }
        assert!(
            p3_frames.contains(&c_req_outer),
            "p3 must carry the C re-ARP copy"
        );
        assert_eq!(
            p3_frames.last(),
            Some(&c_req_outer),
            "re-ARP copy is the last p3 frame"
        );
        let (re_c_inner, re_c_outer) = data(100, MAC_C, MAC_A, &PAYLOAD);
        let in_re_c = bridge
            .receive(100, 1, &re_c_outer)
            .expect("A->C after relearn");
        assert_eq!(
            in_re_c.outcome,
            PortForwardOutcome::DeliveredLearned { to: 2 }
        );
        assert_eq!(in_re_c.egress_ports, vec![2]);
        assert_eq!(in_re_c.inner.as_deref(), Some(&re_c_inner[..]));
        assert_eq!(
            bridge.send(100, 2).expect("send re c").expect("recap"),
            re_c_outer
        );

        // --- VNI 200: its own two-port exchange, isolated from 100.
        let (req200_inner, req200_outer) = arp_req(200, MAC_E, ip_e, ip_f);
        let in_req200 = bridge.receive(200, 4, &req200_outer).expect("arp E->F");
        assert_eq!(
            in_req200.outcome,
            PortForwardOutcome::Broadcasted { recipients: 1 }
        );
        assert_eq!(in_req200.egress_ports, vec![5]);
        assert_eq!(in_req200.inner.as_deref(), Some(&req200_inner[..]));
        assert_eq!(
            bridge.send(200, 5).expect("send 200").expect("recap"),
            req200_outer
        );

        let (reply200_inner, reply200_outer) = arp_reply(200, MAC_E, ip_e, MAC_F, ip_f);
        let in_reply200 = bridge
            .receive(200, 5, &reply200_outer)
            .expect("arp reply F->E");
        assert_eq!(
            in_reply200.outcome,
            PortForwardOutcome::DeliveredLearned { to: 4 }
        );
        assert_eq!(in_reply200.egress_ports, vec![4]);
        assert_eq!(in_reply200.inner.as_deref(), Some(&reply200_inner[..]));
        assert_eq!(
            bridge.send(200, 4).expect("send 200 reply").expect("recap"),
            reply200_outer
        );

        let (data200_inner, data200_outer) = data(200, MAC_F, MAC_E, &PAYLOAD_2);
        let in_data200 = bridge.receive(200, 4, &data200_outer).expect("data E->F");
        assert_eq!(
            in_data200.outcome,
            PortForwardOutcome::DeliveredLearned { to: 5 }
        );
        assert_eq!(in_data200.egress_ports, vec![5]);
        assert_eq!(in_data200.inner.as_deref(), Some(&data200_inner[..]));
        assert_eq!(
            bridge.send(200, 5).expect("send 200 data").expect("recap"),
            data200_outer
        );

        assert_eq!(bridge.segment_queued_frames(100).expect("100 idle"), 0);
        assert_eq!(bridge.segment_queued_frames(200).expect("200 idle"), 0);

        // --- Normal leave of the whole 200 link: 100 keeps working and
        // its port ids are unchanged; 200 is gone.
        bridge.remove_link(200).expect("remove 200");
        assert_eq!(bridge.link_count(), 1);
        assert_eq!(bridge.segment_count(), 1);
        let (final_inner, final_outer) = data(100, MAC_C, MAC_A, &PAYLOAD_3);
        let in_final = bridge.receive(100, 1, &final_outer).expect("final A->C");
        assert_eq!(
            in_final.outcome,
            PortForwardOutcome::DeliveredLearned { to: 2 }
        );
        assert_eq!(in_final.egress_ports, vec![2]);
        assert_eq!(in_final.inner.as_deref(), Some(&final_inner[..]));
        assert_eq!(
            bridge.send(100, 2).expect("send final").expect("recap"),
            final_outer
        );
        assert!(matches!(
            bridge.detach_port(200, 5),
            Err(BridgeError::UnknownVni)
        ));
        assert_eq!(
            bridge.link_spec(100).expect("100 spec").link_ports,
            vec![1, 2, 3]
        );
    }

    /// Unit 15 (review 8140983062): the product-side Ethernet/VXLAN
    /// boundary (`LinkBoundary` with explicit per-port roles) combines
    /// ordinary local Ethernet ports and fixed managed VXLAN ports in one
    /// L2 segment. VNI 100: port1 Ethernet (A/B), port2 Ethernet (C),
    /// port3 VXLAN (D); VNI 200: port4 VXLAN (E), port5 Ethernet (F).
    /// Checks plain-Ethernet and VXLAN ingress/egress in both directions,
    /// continuous FIFO drain, role coverage/mismatch, the bridge's explicit
    /// port table, detach/re-attach for both roles, and VNI isolation.
    /// In-memory fixed frames only: no socket, VTEP, NIC/TUN, or product
    /// path.
    #[test]
    fn l2_vxlan_link_boundary_mixed_ethernet_and_vxlans_ports() {
        use crate::l2::PORT_CAP;
        use crate::vxlan_link::{BridgeError, LinkBoundary, PortRole, VniLinkBridge, VniLinkSpec};

        // The link port cap is the L2 per-segment cap; a larger link is a
        // configuration error, not a silent table overflow.
        let huge_ports: Vec<u32> = (0..=(PORT_CAP as u32)).collect();
        assert!(matches!(
            VniLinkBridge::new(&[VniLinkSpec {
                vni: 300,
                segment: 300,
                link_ports: huge_ports,
            }]),
            Err(BridgeError::TooManyPorts)
        ));

        let mut bridge = VniLinkBridge::new(&[
            VniLinkSpec {
                vni: 100,
                segment: 100,
                link_ports: vec![1, 2, 3],
            },
            VniLinkSpec {
                vni: 200,
                segment: 200,
                link_ports: vec![4, 5],
            },
        ])
        .expect("bridge builds");
        assert_eq!(bridge.link_count(), 2);
        assert_eq!(bridge.segment_count(), 2);

        // VNI 100: port1 A/B (Ethernet), port2 C (Ethernet),
        // port3 D (VXLAN). VNI 200: port4 E (VXLAN), port5 F (Ethernet).
        bridge.register_port(100, 1, MAC_A).expect("A");
        bridge.add_terminal(100, 1, MAC_B).expect("B");
        bridge.register_port(100, 2, MAC_C).expect("C");
        bridge.register_port(100, 3, MAC_D).expect("D");
        bridge.register_port(200, 4, MAC_E).expect("E");
        bridge.register_port(200, 5, MAC_F).expect("F");

        // The bridge port table is explicit: non-link ports are refused by
        // registration, terminals, detach, and ingress (no implicit table).
        assert!(matches!(
            bridge.register_port(100, 9, MAC_F),
            Err(BridgeError::NotALinkPort)
        ));
        assert!(matches!(
            bridge.add_terminal(100, 9, MAC_F),
            Err(BridgeError::NotALinkPort)
        ));
        assert!(matches!(
            bridge.detach_port(100, 9),
            Err(BridgeError::NotALinkPort)
        ));
        let non_link_outer = build_packet(100, MAC_A, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        assert!(matches!(
            bridge.receive(100, 9, &non_link_outer),
            Err(BridgeError::NotALinkPort)
        ));

        let ip_a: [u8; 4] = [10, 0, 0, 1];
        let ip_c: [u8; 4] = [10, 0, 0, 2];
        let ip_d: [u8; 4] = [10, 0, 0, 3];
        let ip_e: [u8; 4] = [10, 0, 1, 1];
        let ip_f: [u8; 4] = [10, 0, 1, 2];

        let arp_pair = |vni: u32, src: Mac, src_ip: [u8; 4], dst_ip: [u8; 4]| {
            let payload = arp_request_payload(src, src_ip, dst_ip);
            let inner = eth_frame(BROADCAST_MAC, src, ETHERTYPE_ARP, &payload);
            let outer = build_packet(vni, src, BROADCAST_MAC, ETHERTYPE_ARP, &payload);
            (inner, outer)
        };
        let arp_reply_pair =
            |vni: u32, target: Mac, target_ip: [u8; 4], requester: Mac, requester_ip: [u8; 4]| {
                let inner = eth_frame(
                    target,
                    requester,
                    ETHERTYPE_ARP,
                    &build_arp_reply(
                        &parse_arp(&arp_request_payload(requester, requester_ip, target_ip))
                            .expect("test ARP parses"),
                        target,
                        target_ip,
                    ),
                );
                let outer = build_packet(vni, requester, target, ETHERTYPE_ARP, &inner[14..]);
                (inner, outer)
            };
        let data_pair = |vni: u32, dst: Mac, src: Mac, payload: &[u8]| {
            let inner = eth_frame(dst, src, ETHERTYPE_IPV4, payload);
            let outer = build_packet(vni, src, dst, ETHERTYPE_IPV4, payload);
            (inner, outer)
        };

        // Role coverage must be complete; missing/duplicate/extra roles are
        // configuration errors, not implicit defaults.
        assert!(matches!(
            LinkBoundary::new(
                &mut bridge,
                100,
                &[(1, PortRole::Ethernet), (2, PortRole::Ethernet)]
            ),
            Err(BridgeError::RoleCoverage)
        ));
        assert!(matches!(
            LinkBoundary::new(
                &mut bridge,
                100,
                &[
                    (1, PortRole::Ethernet),
                    (2, PortRole::Ethernet),
                    (2, PortRole::Vxlans),
                    (3, PortRole::Vxlans),
                ]
            ),
            Err(BridgeError::RoleCoverage)
        ));
        assert!(matches!(
            LinkBoundary::new(
                &mut bridge,
                100,
                &[
                    (1, PortRole::Ethernet),
                    (2, PortRole::Ethernet),
                    (3, PortRole::Vxlans),
                    (9, PortRole::Ethernet),
                ]
            ),
            Err(BridgeError::NotALinkPort)
        ));

        let mut b100 = LinkBoundary::new(
            &mut bridge,
            100,
            &[
                (1, PortRole::Ethernet),
                (2, PortRole::Ethernet),
                (3, PortRole::Vxlans),
            ],
        )
        .expect("VNI 100 boundary");

        // A role mismatch is an error, never a silent conversion: plain
        // Ethernet ingress on a VXLAN port, and Ethernet egress on a VXLAN
        // port, are refused.
        let (_, req_outer_probe) = arp_pair(100, MAC_A, ip_a, ip_c);
        assert!(matches!(
            b100.receive_ethernet(3, &eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD)),
            Err(BridgeError::RoleMismatch)
        ));
        assert!(matches!(
            b100.receive_vxlans(1, &req_outer_probe),
            Err(BridgeError::RoleMismatch)
        ));
        assert!(matches!(
            b100.send_ethernet(3),
            Err(BridgeError::RoleMismatch)
        ));

        // --- VNI 100: Ethernet ingress A -> C broadcast, one copy on the
        // Ethernet egress port2 and one on the VXLAN egress port3.
        let (req_inner, req_outer) = arp_pair(100, MAC_A, ip_a, ip_c);
        let in_req = b100
            .receive_ethernet(1, &req_inner)
            .expect("A->C Ethernet broadcast");
        assert_eq!(
            in_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_req.egress_ports, vec![2, 3]);
        assert_eq!(in_req.inner.as_deref(), Some(&req_inner[..]));
        assert_eq!(b100.port_queued_frames(2).expect("p2"), 1);
        assert_eq!(b100.port_queued_frames(3).expect("p3"), 1);
        // Ethernet egress returns the plain frame; VXLAN egress returns the
        // exact underlay encoding.
        assert_eq!(
            b100.send_ethernet(2).expect("send p2 eth"),
            Some(req_inner.clone())
        );
        assert_eq!(
            b100.send_vxlans(3).expect("send p3 vxlan"),
            Some(req_outer.clone())
        );
        assert_eq!(b100.send_ethernet(2).expect("p2 idle"), None);
        assert_eq!(b100.send_vxlans(3).expect("p3 idle"), None);
        assert_eq!(b100.segment_queued_frames().expect("q"), 0);

        // --- D (VXLAN ingress) -> A (Ethernet egress): ARP reply.
        let (reply_inner, reply_outer) = arp_reply_pair(100, MAC_A, ip_a, MAC_D, ip_d);
        let in_reply = b100.receive_vxlans(3, &reply_outer).expect("D->A reply");
        assert_eq!(
            in_reply.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_reply.egress_ports, vec![1]);
        assert_eq!(in_reply.inner.as_deref(), Some(&reply_inner[..]));
        assert_eq!(
            b100.send_ethernet(1).expect("send reply eth"),
            Some(reply_inner.clone())
        );

        // --- A (Ethernet ingress) -> D (VXLAN egress): data, exact outer.
        let (data_inner, data_outer) = data_pair(100, MAC_D, MAC_A, &PAYLOAD);
        let in_data = b100.receive_ethernet(1, &data_inner).expect("A->D data");
        assert_eq!(
            in_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 3 }
        );
        assert_eq!(in_data.egress_ports, vec![3]);
        assert_eq!(
            b100.send_vxlans(3).expect("send data vxlan"),
            Some(data_outer.clone())
        );

        // --- D (VXLAN ingress) -> A (Ethernet egress): data, plain inner.
        let (data2_inner, data2_outer) = data_pair(100, MAC_A, MAC_D, &PAYLOAD_2);
        let in_data2 = b100.receive_vxlans(3, &data2_outer).expect("D->A data");
        assert_eq!(
            in_data2.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        );
        assert_eq!(in_data2.egress_ports, vec![1]);
        assert_eq!(
            b100.send_ethernet(1).expect("send data2 eth"),
            Some(data2_inner.clone())
        );

        // --- Continuous FIFO on both directions, drained in order without a
        // whole-segment idle requirement.
        let f1 = data_pair(100, MAC_D, MAC_A, &PAYLOAD_2);
        let f2 = data_pair(100, MAC_D, MAC_A, &PAYLOAD_3);
        let f3 = data_pair(100, MAC_D, MAC_A, &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(
            b100.receive_ethernet(1, &f1.0).expect("f1").egress_ports,
            vec![3]
        );
        assert_eq!(b100.port_queued_frames(3).expect("p3"), 1);
        assert_eq!(
            b100.receive_ethernet(1, &f2.0).expect("f2").egress_ports,
            vec![3]
        );
        assert_eq!(b100.port_queued_frames(3).expect("p3"), 2);
        assert_eq!(
            b100.receive_ethernet(1, &f3.0).expect("f3").egress_ports,
            vec![3]
        );
        assert_eq!(b100.port_queued_frames(3).expect("p3"), 3);
        assert_eq!(b100.send_vxlans(3).expect("f1"), Some(f1.1));
        assert_eq!(b100.send_vxlans(3).expect("f2"), Some(f2.1));
        assert_eq!(b100.send_vxlans(3).expect("f3"), Some(f3.1));
        assert_eq!(b100.send_vxlans(3).expect("fifo idle"), None);

        let g1 = data_pair(100, MAC_A, MAC_D, &PAYLOAD_2);
        let g2 = data_pair(100, MAC_A, MAC_D, &PAYLOAD_3);
        let g3 = data_pair(100, MAC_A, MAC_D, &[0x44, 0x55, 0x66, 0x77]);
        assert_eq!(
            b100.receive_vxlans(3, &g1.1).expect("g1").egress_ports,
            vec![1]
        );
        assert_eq!(b100.port_queued_frames(1).expect("p1"), 1);
        assert_eq!(
            b100.receive_vxlans(3, &g2.1).expect("g2").egress_ports,
            vec![1]
        );
        assert_eq!(b100.port_queued_frames(1).expect("p1"), 2);
        assert_eq!(
            b100.receive_vxlans(3, &g3.1).expect("g3").egress_ports,
            vec![1]
        );
        assert_eq!(b100.port_queued_frames(1).expect("p1"), 3);
        assert_eq!(b100.send_ethernet(1).expect("g1"), Some(g1.0));
        assert_eq!(b100.send_ethernet(1).expect("g2"), Some(g2.0));
        assert_eq!(b100.send_ethernet(1).expect("g3"), Some(g3.0));
        assert_eq!(b100.send_ethernet(1).expect("g idle"), None);

        assert_eq!(b100.segment_queued_frames().expect("100 idle"), 0);
        drop(b100);

        // VNI 200 is untouched by the VNI 100 exchange.
        assert_eq!(bridge.segment_queued_frames(100).expect("100 idle2"), 0);
        assert_eq!(bridge.segment_queued_frames(200).expect("200 idle"), 0);

        // --- VNI 200: VXLAN ingress E -> Ethernet egress F, and Ethernet
        // ingress F -> VXLAN egress E, isolated from VNI 100.
        let mut b200 = LinkBoundary::new(
            &mut bridge,
            200,
            &[(4, PortRole::Vxlans), (5, PortRole::Ethernet)],
        )
        .expect("VNI 200 boundary");
        // Learn both directions with a normal ARP exchange before unicast
        // data (the port-delivery model has no static fallback).
        let (e_req_inner, e_req_outer) = arp_pair(200, MAC_E, ip_e, ip_f);
        let in_e_req = b200.receive_vxlans(4, &e_req_outer).expect("E->F ARP");
        assert_eq!(in_e_req.egress_ports, vec![5]);
        assert_eq!(
            b200.send_ethernet(5).expect("send e req eth"),
            Some(e_req_inner)
        );

        let (e_reply_inner, e_reply_outer) = arp_reply_pair(200, MAC_E, ip_e, MAC_F, ip_f);
        let in_e_reply = b200
            .receive_ethernet(5, &e_reply_inner)
            .expect("F->E ARP reply");
        assert_eq!(in_e_reply.egress_ports, vec![4]);
        assert_eq!(
            b200.send_vxlans(4).expect("send e reply vxlan"),
            Some(e_reply_outer)
        );

        let (e_inner, e_outer) = data_pair(200, MAC_F, MAC_E, &PAYLOAD_3);
        let in_e = b200.receive_vxlans(4, &e_outer).expect("E->F");
        assert_eq!(in_e.egress_ports, vec![5]);
        assert_eq!(b200.send_ethernet(5).expect("send e eth"), Some(e_inner));

        let (f_inner, f_outer) = data_pair(200, MAC_E, MAC_F, &PAYLOAD);
        let in_f = b200.receive_ethernet(5, &f_inner).expect("F->E");
        assert_eq!(in_f.egress_ports, vec![4]);
        assert_eq!(b200.send_vxlans(4).expect("send f vxlan"), Some(f_outer));

        assert_eq!(b200.segment_queued_frames().expect("200 idle"), 0);
        drop(b200);
        assert_eq!(
            bridge.segment_queued_frames(100).expect("100 still idle"),
            0
        );
        assert_eq!(
            bridge.segment_queued_frames(200).expect("200 still idle"),
            0
        );

        // --- Detach/re-attach for both roles on VNI 100. A detached port's
        // queued frame, terminals, ownership and FDB entry release together;
        // after re-registration the endpoint re-learns and delivery returns.
        let mut b100b = LinkBoundary::new(
            &mut bridge,
            100,
            &[
                (1, PortRole::Ethernet),
                (2, PortRole::Ethernet),
                (3, PortRole::Vxlans),
            ],
        )
        .expect("VNI 100 boundary re-attach");

        // VXLAN port3 detach with a queued frame.
        let pending = data_pair(100, MAC_D, MAC_A, &PAYLOAD);
        assert_eq!(
            b100b
                .receive_ethernet(1, &pending.0)
                .expect("pending vxlan")
                .egress_ports,
            vec![3]
        );
        assert_eq!(b100b.port_queued_frames(3).expect("p3"), 1);
        b100b.detach_port(3).expect("detach port3");
        assert_eq!(b100b.port_queued_frames(3).expect("p3 gone"), 0);
        assert_eq!(b100b.segment_queued_frames().expect("seg"), 0);
        let gone_to_d = data_pair(100, MAC_D, MAC_A, &PAYLOAD_2).0;
        let in_gone = b100b
            .receive_ethernet(1, &gone_to_d)
            .expect("A->D after detach");
        // The detached port 3 held D's only FDB entry, so A->D is now an
        // unknown unicast; the remaining port 2 is flood-enabled and accepts
        // exactly one copy. The replaced model's static-ownership drop is
        // not carried over (review 8279388547 C).
        assert_eq!(
            in_gone.outcome,
            PortForwardOutcome::DeliveredFlooded { recipients: 1 }
        );
        assert_eq!(in_gone.egress_ports, vec![2]);
        assert_eq!(in_gone.inner.as_deref(), Some(&gone_to_d[..]));
        assert_eq!(b100b.port_queued_frames(3).expect("p3 gone"), 0);
        assert!(matches!(
            b100b.receive_vxlans(3, &data_pair(100, MAC_A, MAC_D, &PAYLOAD).1),
            Err(BridgeError::PortNotRegistered)
        ));
        b100b.register_port(3, MAC_D).expect("re-attach D");
        let (d_req_inner, d_req_outer) = arp_pair(100, MAC_D, ip_d, ip_a);
        let in_d_req = b100b.receive_vxlans(3, &d_req_outer).expect("D re-arp");
        assert_eq!(
            in_d_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_d_req.egress_ports, vec![1, 2]);
        assert_eq!(in_d_req.inner.as_deref(), Some(&d_req_inner[..]));
        assert_eq!(
            b100b.send_ethernet(1).expect("send d p1 eth"),
            Some(d_req_inner.clone())
        );
        // Drain p2: it may hold a stale copy queued before the detach. The
        // re-ARP copy must be present and the last frame drained from p2.
        let mut p2_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = b100b.send_ethernet(2).expect("send d p2 eth") {
            p2_frames.push(frame);
        }
        assert!(
            p2_frames.contains(&d_req_inner),
            "p2 must carry the D re-ARP copy"
        );
        assert_eq!(
            p2_frames.last(),
            Some(&d_req_inner),
            "re-ARP copy is the last p2 frame"
        );
        let (re_data_inner, re_data_outer) = data_pair(100, MAC_D, MAC_A, &PAYLOAD);
        let in_re_data = b100b
            .receive_ethernet(1, &re_data_inner)
            .expect("A->D after relearn");
        assert_eq!(
            in_re_data.outcome,
            PortForwardOutcome::DeliveredLearned { to: 3 }
        );
        assert_eq!(in_re_data.egress_ports, vec![3]);
        assert_eq!(
            b100b.send_vxlans(3).expect("send re data"),
            Some(re_data_outer)
        );

        // Ethernet port2 detach with a queued frame. First let C ingress
        // once so A has a live FDB entry for C (port delivery has no
        // static fallback), then queue A -> C on port2 and detach it.
        let (c_learn_inner, c_learn_outer) = arp_pair(100, MAC_C, ip_c, ip_a);
        assert_eq!(
            b100b
                .receive_ethernet(2, &c_learn_inner)
                .expect("C learn")
                .egress_ports,
            vec![1, 3]
        );
        assert_eq!(
            b100b.send_ethernet(1).expect("send c learn p1"),
            Some(c_learn_inner.clone())
        );
        assert_eq!(
            b100b.send_vxlans(3).expect("send c learn p3"),
            Some(c_learn_outer)
        );
        let pending_c = data_pair(100, MAC_C, MAC_A, &PAYLOAD_3);
        assert_eq!(
            b100b
                .receive_ethernet(1, &pending_c.0)
                .expect("pending eth")
                .egress_ports,
            vec![2]
        );
        assert_eq!(b100b.port_queued_frames(2).expect("p2"), 1);
        b100b.detach_port(2).expect("detach port2");
        assert_eq!(b100b.port_queued_frames(2).expect("p2 gone"), 0);
        assert_eq!(b100b.segment_queued_frames().expect("seg2"), 0);
        let gone_to_c = data_pair(100, MAC_C, MAC_A, &PAYLOAD).0;
        // C's only FDB entry was on the detached port 2, so A->C is now an
        // unknown unicast; port 3 is flood-enabled and accepts exactly one
        // copy. The detach contract (queue/terminal/FDB release for port2)
        // was checked above, and re-attach restores delivery after C
        // re-learns.
        assert_eq!(
            b100b
                .receive_ethernet(1, &gone_to_c)
                .expect("A->C after detach")
                .outcome,
            PortForwardOutcome::DeliveredFlooded { recipients: 1 }
        );
        b100b.register_port(2, MAC_C).expect("re-attach C");
        let (c_req_inner, c_req_outer) = arp_pair(100, MAC_C, ip_c, ip_a);
        let in_c_req = b100b
            .receive_ethernet(2, &c_req_inner)
            .expect("C re-arp eth");
        assert_eq!(
            in_c_req.outcome,
            PortForwardOutcome::Broadcasted { recipients: 2 }
        );
        assert_eq!(in_c_req.egress_ports, vec![1, 3]);
        assert_eq!(in_c_req.inner.as_deref(), Some(&c_req_inner[..]));
        // Drain p1: it may hold a stale frame queued before the re-attach.
        // The re-ARP copy must be present and the last frame drained.
        let mut p1_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = b100b.send_ethernet(1).expect("send c p1 eth") {
            p1_frames.push(frame);
        }
        assert!(
            p1_frames.contains(&c_req_inner),
            "p1 must carry the C re-ARP copy"
        );
        assert_eq!(
            p1_frames.last(),
            Some(&c_req_inner),
            "re-ARP copy is the last p1 frame"
        );
        // Drain p3 (VXLAN): it may hold stale copies from before the
        // re-attach. The re-ARP copy must be present and the last frame.
        let mut p3_frames: Vec<Vec<u8>> = Vec::new();
        while let Some(frame) = b100b.send_vxlans(3).expect("send c p3 vxlan") {
            p3_frames.push(frame);
        }
        assert!(
            p3_frames.contains(&c_req_outer),
            "p3 must carry the C re-ARP copy"
        );
        assert_eq!(
            p3_frames.last(),
            Some(&c_req_outer),
            "re-ARP copy is the last p3 frame"
        );
        let re_c_inner = data_pair(100, MAC_C, MAC_A, &PAYLOAD).0;
        let in_re_c = b100b
            .receive_ethernet(1, &re_c_inner)
            .expect("A->C after relearn");
        assert_eq!(
            in_re_c.outcome,
            PortForwardOutcome::DeliveredLearned { to: 2 }
        );
        assert_eq!(in_re_c.egress_ports, vec![2]);
        assert_eq!(
            b100b.send_ethernet(2).expect("send re c eth"),
            Some(re_c_inner.clone())
        );

        assert_eq!(b100b.segment_queued_frames().expect("final idle"), 0);
        drop(b100b);
    }
}
