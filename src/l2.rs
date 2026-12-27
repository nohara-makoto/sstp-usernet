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
//! dynamic MAC learning remain out of scope and keep their standing
//! drop outcomes — only the broadcast form of group delivery is
//! implemented, and only under explicit selection.
//!
//! Deliberately NOT in this unit (mapping tracked in
//! docs/V0_2_0_U4_INTERNAL_L2.md): dynamic MAC learning, FDB caps and
//! expiry, VNI-scoped forwarding (VXLAN integration), unknown-unicast
//! flooding, and multicast delivery scope. Frames in those classes are
//! dropped with a distinct outcome so a later unit changes observable
//! behavior, not a silent default.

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
    /// with an empty inbox). Returns whether the port had been
    /// registered.
    pub fn unregister(&mut self, port: u32) -> bool {
        match self.ports.remove(&port) {
            Some(entry) => {
                self.mac_owners.remove(&entry.mac);
                true
            }
            None => false,
        }
    }

    /// Whether the port is currently registered.
    pub fn is_registered(&self, port: u32) -> bool {
        self.ports.contains_key(&port)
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

impl L2Network {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a new empty segment. Normal lifecycle entry at the segment
    /// level; a re-added id starts empty (no stale ports or frames).
    pub fn add_segment(&mut self, id: u32) -> Result<(), L2Error> {
        if self.segments.contains_key(&id) {
            return Err(L2Error::SegmentAlreadyExists);
        }
        if self.segments.len() >= SEGMENT_CAP {
            return Err(L2Error::SegmentTableFull);
        }
        self.segments.insert(id, EthernetSwitch::new());
        Ok(())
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vxlan::{build_arp_reply, parse_arp, ETHERTYPE_ARP, ETHERTYPE_IPV4};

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
}
