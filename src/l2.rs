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
//! Deliberately NOT in this unit (mapping tracked in
//! docs/V0_2_0_U4_INTERNAL_L2.md): dynamic MAC learning, FDB caps and
//! expiry, VNI-scoped forwarding (VXLAN integration), unknown-unicast
//! flooding, and broadcast/multicast delivery scope. Group-addressed
//! and unknown frames are dropped with a distinct outcome so a later
//! unit changes observable behavior, not a silent default.

use std::collections::{BTreeMap, VecDeque};

use crate::vxlan::ETH_LEN;

/// Per-port inbox bound: a slow endpoint cannot grow the switch without
/// limit (AGENTS.md §8.1 finite-resource rule).
const INBOX_CAP: usize = 64;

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
}

/// Result of one forwarding attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardOutcome {
    /// Delivered byte-exact to the single registered owner port.
    Delivered { to: u32 },
    /// Destination MAC has no registered owner. Unknown-unicast
    /// flooding is NOT implemented in this unit.
    DroppedUnknown,
    /// Destination is the sending port itself: foldback prevention.
    DroppedFoldback,
    /// Broadcast/multicast destination: group delivery scope is NOT
    /// implemented in this unit.
    DroppedGroup,
    /// Destination inbox full (finite per-port bound).
    DroppedInboxFull,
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
        // Ethernet II header: dst [0..6], src [6..12], ethertype
        // [12..14] — byte-level, as in the existing `vxlan.rs` codec.
        let mut dst = [0u8; 6];
        dst.copy_from_slice(&frame[0..6]);
        if dst[0] & 0x01 != 0 {
            // Includes broadcast: group delivery scope is a later unit.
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
        // Broadcast destination: group scope is a later unit.
        let bc = eth_frame([0xFF; 6], MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &bc), Ok(ForwardOutcome::DroppedGroup));
        // Unknown unicast (no registered owner).
        let unknown = eth_frame(MAC_C, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        assert_eq!(sw.forward(1, &unknown), Ok(ForwardOutcome::DroppedUnknown));
        // Sender must be a registered port.
        assert_eq!(sw.forward(9, &bc), Err(L2Error::PortNotRegistered));
        // Frame shorter than the Ethernet II header.
        assert_eq!(
            sw.forward(1, &[0u8; 10]),
            Ok(ForwardOutcome::DroppedMalformed)
        );
        // Nothing was delivered through any of the drop outcomes above.
        assert_eq!(sw.recv(1), None);
        assert_eq!(sw.recv(2), None);
    }
}
