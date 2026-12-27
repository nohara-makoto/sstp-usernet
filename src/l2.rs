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
//! Unit 3 (review 8126137613) adds normal broadcast delivery: a frame
//! addressed to `ff:ff:ff:ff:ff:ff` is delivered byte-exact to every
//! registered port of the same segment except the ingress port
//! (foldback prevention), all-or-nothing against the finite per-port
//! inbox bounds. Multicast (any other group-bit MAC), unknown-unicast
//! flooding and dynamic MAC learning remain out of scope and keep
//! their standing drop outcomes — only the broadcast form of group
//! delivery is implemented in the model.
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
/// group-addressed form this model implements (unit 3): every
/// registered port of the same segment except the ingress port.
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
    /// Broadcast (`ff:ff:ff:ff:ff:ff`) delivery: the frame was copied
    /// byte-exact to every registered port of the segment except the
    /// ingress port (unit 3). `recipients` counts the delivered ports.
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
#[derive(Default)]
pub struct EthernetSwitch {
    ports: BTreeMap<u32, PortEntry>,
    mac_owners: BTreeMap<Mac, u32>,
}

impl EthernetSwitch {
    pub fn new() -> Self {
        Self::default()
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
    /// MAC are no longer delivered, and a later registration of the
    /// same port/MAC starts with an empty inbox (no stale frames from
    /// the previous incarnation). Returns whether the port had been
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
        if dst == BROADCAST_MAC {
            // Normal broadcast delivery (unit 3, review 8126137613):
            // the one group-addressed form this model delivers. The
            // scope is exactly the registered ports of this segment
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
            // Multicast (broadcast was handled above): delivery scope
            // other than broadcast stays out of the model's scope.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vxlan::{ETHERTYPE_ARP, ETHERTYPE_IPV4};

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
        // Multicast destination (group bit, not the broadcast address):
        // multicast delivery scope stays out of the model's scope
        // (unit 3 delivers broadcast only).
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

    // ---- U4 unit 3 (review 8126137613): normal broadcast delivery ----

    #[test]
    fn l2_broadcast_normal_delivery_three_ports() {
        let mut sw = EthernetSwitch::new();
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
}
