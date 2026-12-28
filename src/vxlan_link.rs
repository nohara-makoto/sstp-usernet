//! Product-side, non-socket data boundary: the shipped RFC 7348 VXLAN
//! codec (`crate::vxlan`) and the explicit port-delivery L2 model
//! (`crate::l2`), Phase 10a / AGENTS.md §15.3.
//!
//! The boundary is deliberately narrow and explicit:
//!
//! * one VNI maps to one L2 segment and one two-or-more-port link
//!   ([`VniLinkSpec`]); the correspondence is declared once and never
//!   chosen per call. Port ids are bridge-global: a port belongs to one
//!   link/segment, so the same physical port cannot be silently
//!   reinterpreted in another VNI. A link may not exceed the L2
//!   per-segment port cap (`l2::PORT_CAP`), and every bridge operation
//!   that names a port (`register_port`, `add_terminal`, `detach_port`,
//!   `receive`, `port_queued_frames`, `send`) must use a port present
//!   in that link's explicit table.
//! * input boundary [`VniLinkBridge::receive`]: one ordinary underlay
//!   frame -> VXLAN decap with the shipped codec -> inner Ethernet
//!   injection on the link's ingress port -> the copies the switch queued
//!   on the egress ports (verified, one per egress port, tail frames;
//!   existing per-port queues are not required to be empty);
//! * output boundary [`VniLinkBridge::send`]: pop exactly one frame from a
//!   named egress port and re-encapsulate it with the same VNI. Frames
//!   drain in FIFO order, so continuous reception can be sent one copy
//!   per port without a whole-segment idle requirement.
//! * [`LinkBoundary`] / [`PortRole`] make the ordinary local Ethernet
//!   ingress/egress path and the fixed managed VXLAN ingress/egress path
//!   explicit per port within one segment. A plain Ethernet frame enters
//!   through an Ethernet port and leaves through an Ethernet port (plain
//!   bytes) or a VXLAN port (re-encapsulated with the link VNI); a VXLAN
//!   frame enters through a VXLAN port and leaves through either. The
//!   same L2 model, terminal ownership, learning, finite FIFOs and shared
//!   payload budget are reused; no second delivery path or codec is added.
//!
//! No socket, VTEP, underlay network, TUN/TAP, router, or NAT is involved;
//! `src/router.rs` and `src/usernet.rs` stay unwired. Intra-link
//! (same-port) frames are out of scope: the port-level contract delivers
//! between ports only. The finite per-port FIFOs and the shared per-segment
//! payload budget are the only queue constraints; a non-empty segment is
//! not an error by itself.
//!
//! Switches are built with the explicit `with_port_delivery_and_broadcast()`
//! selection, so ARP-equivalent broadcasts learn their source and
//! unlearned/expired unicast is not delivered (the unit 12 correction).
//! Other switches, the default non-broadcast/static contracts, and every
//! configuration default are untouched.

use std::collections::{BTreeMap, BTreeSet};

use crate::l2::{EthernetSwitch, L2Error, L2Network, Mac, PortForwardOutcome, PORT_CAP};
use crate::vxlan::{build_packet, parse_packet, ParsedPacket, ETH_LEN};

/// One explicit VNI -> segment -> multi-port link mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VniLinkSpec {
    /// VNI carried in the VXLAN header (RFC 7348).
    pub vni: u32,
    /// L2 segment id the inner Ethernet frames are switched in.
    pub segment: u32,
    /// The link's Ethernet port ids (two or more, distinct, unique
    /// across the whole bridge, and at most [`PORT_CAP`]). A frame
    /// arriving on one is injected there; the switch queues one copy on
    /// each other port it forwards to. Same-port (intra-link) frames are
    /// out of scope.
    pub link_ports: Vec<u32>,
}

/// Errors of the explicit boundary. All are configuration/protocol
/// violations or invariant checks; none is a silent fallback to another
/// delivery mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    /// `new` was given no link.
    EmptySpecs,
    /// Two links share a VNI.
    DuplicateVni,
    /// Two links share a segment id.
    DuplicateSegment,
    /// A link has fewer than two ports, a repeated port, or an empty list.
    InvalidLinkPorts,
    /// A link has more ports than the L2 per-segment port cap.
    TooManyPorts,
    /// A port id appears in more than one link/segment.
    DuplicatePort,
    /// The VNI is not in the explicit link table.
    UnknownVni,
    /// The segment disappeared (defensive; the bridge owns it).
    SegmentMissing,
    /// The link port is not registered.
    PortNotRegistered,
    /// The port is not one of the link's ports (the port table is the
    /// explicit configuration; no other port is silently accepted).
    NotALinkPort,
    /// Port roles do not cover the link's ports exactly once (missing,
    /// duplicated, or extra role entries).
    RoleCoverage,
    /// The operation's role does not match the port's role (for example
    /// plain Ethernet ingress/egress on a VXLAN port).
    RoleMismatch,
    /// The VXLAN payload could not be decoded (wrong VNI, truncated, or an
    /// unsupported inner ethertype). Never reported as delivery.
    Decap,
    /// The switch state contradicted the forwarding outcome (invariant
    /// violation). Never reported as delivery.
    Invariant,
    /// A queued frame was shorter than the Ethernet II header.
    InnerTooShort,
    /// The underlying L2 model rejected a registration or ingress.
    L2(L2Error),
}

/// Result of the input boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkIn {
    /// The port-forwarding outcome of the ingress port.
    pub outcome: PortForwardOutcome,
    /// The inner Ethernet frame the ingress queued (the same bytes on every
    /// egress port), or `None` when the switch dropped it. Not consumed;
    /// `send` pops the actual queue FIFO.
    pub inner: Option<Vec<u8>>,
    /// The egress ports that received a copy (one per port; broadcast is
    /// every registered non-ingress port). Empty when nothing was queued.
    pub egress_ports: Vec<u32>,
}

/// Explicit VNI/segment/link-port table over the in-memory L2 model.
///
/// The bridge owns the segments and the switches; it does not perform any
/// I/O and does not choose ports per call. Registration helpers attach
/// normal terminals to link ports, and detach/remove release them with
/// their FDB entries and port FIFOs (the existing L2 contracts). All
/// port-bearing operations are constrained to the link's explicit port
/// table: a port that is not in that table is a configuration error
/// (`NotALinkPort`), never an implicit registration or delivery.
pub struct VniLinkBridge {
    network: L2Network,
    links: BTreeMap<u32, VniLinkSpec>,
}

impl VniLinkBridge {
    /// Build the explicit link table and one port-delivery+BC switch per
    /// segment. Duplicate VNI/segment ids, a link with fewer than two
    /// ports, a link exceeding the L2 port cap, a repeated port within a
    /// link, and a port id shared by two links are rejected before any
    /// segment is inserted.
    pub fn new(specs: &[VniLinkSpec]) -> Result<Self, BridgeError> {
        if specs.is_empty() {
            return Err(BridgeError::EmptySpecs);
        }
        let mut links = BTreeMap::new();
        let mut segments = BTreeSet::new();
        let mut ports = BTreeSet::new();
        for spec in specs {
            if links.contains_key(&spec.vni) {
                return Err(BridgeError::DuplicateVni);
            }
            if !segments.insert(spec.segment) {
                return Err(BridgeError::DuplicateSegment);
            }
            if spec.link_ports.len() < 2 {
                return Err(BridgeError::InvalidLinkPorts);
            }
            if spec.link_ports.len() > PORT_CAP {
                return Err(BridgeError::TooManyPorts);
            }
            let mut seen = BTreeSet::new();
            for &port in &spec.link_ports {
                if !seen.insert(port) {
                    return Err(BridgeError::InvalidLinkPorts);
                }
                if !ports.insert(port) {
                    return Err(BridgeError::DuplicatePort);
                }
            }
            links.insert(spec.vni, spec.clone());
        }
        let mut network = L2Network::new();
        for spec in links.values() {
            network
                .add_segment_with(
                    spec.segment,
                    EthernetSwitch::with_port_delivery_and_broadcast(),
                )
                .map_err(BridgeError::L2)?;
        }
        Ok(Self { network, links })
    }

    /// The explicit mapping for a VNI, if present.
    pub fn link_spec(&self, vni: u32) -> Option<VniLinkSpec> {
        self.links.get(&vni).cloned()
    }

    /// Number of explicit links.
    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Snapshot of the explicit link table (read-only, cloned).
    pub fn link_specs(&self) -> Vec<VniLinkSpec> {
        self.links.values().cloned().collect()
    }

    /// Number of L2 segments (one per link).
    pub fn segment_count(&self) -> usize {
        self.network.segment_count()
    }

    /// Frames currently queued in the link's segment (terminal inboxes and
    /// port FIFOs combined). This is an observation for teardown/tests; the
    /// boundary does not require an idle segment between hops.
    pub fn segment_queued_frames(&mut self, vni: u32) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        Ok(self.segment_mut(&spec)?.queued_frames())
    }

    /// Frames currently queued on one link port's unit 12 port FIFO (0 when
    /// the port is unregistered or idle). Per-port counterpart of
    /// [`VniLinkBridge::segment_queued_frames`]; no whole-segment idle is
    /// required. The port must be in the link's explicit table.
    pub fn port_queued_frames(&mut self, vni: u32, port: u32) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        Ok(self.segment_mut(&spec)?.port_queued_frames(port))
    }

    /// Advance the link's segment virtual time and return the number of FDB
    /// entries that expired (existing `EthernetSwitch::advance_time`).
    pub fn advance(&mut self, vni: u32, delta_secs: u64) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        Ok(self.segment_mut(&spec)?.advance_time(delta_secs))
    }

    /// Register the first terminal MAC behind a link port
    /// (`EthernetSwitch::register`: one port/one MAC for the static
    /// ownership table). The port must be in the link's explicit table.
    pub fn register_port(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        self.segment_mut(&spec)?
            .register(port, mac)
            .map_err(BridgeError::L2)
    }

    /// Add another normal terminal MAC behind an already registered link
    /// port (`EthernetSwitch::add_terminal`, unit 11). The port must be in
    /// the link's explicit table and already registered.
    pub fn add_terminal(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        self.segment_mut(&spec)?
            .add_terminal(port, mac)
            .map_err(BridgeError::L2)
    }

    /// Normal leave of one link port: releases its terminals, static
    /// ownership, FDB entries and the port FIFO together, so no stale
    /// frame or learning entry survives (existing `unregister` contract).
    /// The port must be in the link's explicit table.
    pub fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        let sw = self.segment_mut(&spec)?;
        if sw.unregister(port) {
            Ok(())
        } else {
            Err(BridgeError::PortNotRegistered)
        }
    }

    /// Normal leave of the whole link: removes the segment (all ports,
    /// terminals, FDB entries and port FIFOs) and the explicit mapping.
    /// Other links are untouched.
    pub fn remove_link(&mut self, vni: u32) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        if !self.network.remove_segment(spec.segment) {
            return Err(BridgeError::SegmentMissing);
        }
        self.links.remove(&vni);
        Ok(())
    }

    /// Input boundary: one ordinary underlay frame for `vni`.
    ///
    /// `ingress_port` must be one of the link's ports. The frame is
    /// decapsulated with the shipped VXLAN codec, injected on that port by
    /// the corrected port-delivery model, and the copies the switch queued
    /// on the egress ports are verified (one per egress port, tail frame
    /// byte-exact). Existing per-port queues are not required to be empty,
    /// so ordinary continuous frames can be queued and drained in FIFO
    /// order with [`VniLinkBridge::send`]; only the finite per-port bounds
    /// and the shared segment budget apply. `inner` is the frame queued by
    /// this ingress (the same bytes on every egress port), `None` when the
    /// switch dropped it; `egress_ports` identifies the copies for the
    /// output boundary. A drop is never reported as a delivery and no
    /// frame is fabricated. A port outside the link's explicit table is
    /// `NotALinkPort` before any decapsulation or queueing.
    pub fn receive(
        &mut self,
        vni: u32,
        ingress_port: u32,
        outer: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&ingress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let parsed = parse_packet(outer, spec.vni).map_err(|_| BridgeError::Decap)?;
        let inner = inner_ethernet(&parsed);
        self.receive_inner(vni, ingress_port, &inner)
    }

    /// Ingress with an already-decapsulated ordinary Ethernet frame; the
    /// shared body of [`VniLinkBridge::receive`] and the Ethernet side of
    /// [`LinkBoundary::receive_ethernet`]. The frame is injected on the
    /// link's ingress port with the same verification and queue accounting
    /// as the VXLAN ingress.
    fn receive_inner(
        &mut self,
        vni: u32,
        ingress_port: u32,
        inner: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&ingress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let sw = self.segment_mut(&spec)?;
        let before_total = sw.queued_frames();
        let before_ports: BTreeMap<u32, usize> = spec
            .link_ports
            .iter()
            .map(|&port| (port, sw.port_queued_frames(port)))
            .collect();

        let outcome = sw
            .ingress_port(ingress_port, inner)
            .map_err(BridgeError::L2)?;

        let egress_ports: Vec<u32> = match &outcome {
            PortForwardOutcome::DeliveredLearned { to } => vec![*to],
            PortForwardOutcome::Broadcasted { .. } => spec
                .link_ports
                .iter()
                .copied()
                .filter(|&port| port != ingress_port && sw.is_registered(port))
                .collect(),
            _ => Vec::new(),
        };
        let delivered = !egress_ports.is_empty();

        if delivered {
            for &port in &egress_ports {
                let before = before_ports.get(&port).copied().unwrap_or(0);
                if sw.port_queued_frames(port) != before + 1
                    || sw.peek_last_port(port).as_deref() != Some(inner)
                {
                    return Err(BridgeError::Invariant);
                }
            }
        }
        if sw.queued_frames() != before_total + egress_ports.len() {
            return Err(BridgeError::Invariant);
        }

        Ok(LinkIn {
            outcome,
            inner: if delivered {
                Some(inner.to_vec())
            } else {
                None
            },
            egress_ports,
        })
    }

    /// Output boundary: pop exactly one frame queued on `egress_port` and
    /// re-encapsulate it with the same VNI. `None` when that port's FIFO
    /// is idle; the caller uses the `egress_ports` reported by
    /// [`VniLinkBridge::receive`] to choose the port. Frames drain in FIFO
    /// order, so continuous reception can be sent one copy per port without
    /// a whole-segment idle requirement. The port must be in the link's
    /// explicit table.
    pub fn send(&mut self, vni: u32, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&egress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let frame = self.recv_inner(vni, egress_port)?;
        match frame {
            Some(frame) => encapsulate(spec.vni, &frame)
                .map(Some)
                .ok_or(BridgeError::InnerTooShort),
            None => Ok(None),
        }
    }

    /// Pop exactly one plain Ethernet frame from `egress_port` without
    /// re-encapsulation; the body shared with [`VniLinkBridge::send`] and
    /// the Ethernet egress side of [`LinkBoundary::send_ethernet`].
    /// `None` when the FIFO is idle.
    fn recv_inner(&mut self, vni: u32, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&egress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let sw = self.segment_mut(&spec)?;
        if !sw.is_registered(egress_port) {
            return Err(BridgeError::PortNotRegistered);
        }
        if sw.port_queued_frames(egress_port) == 0 {
            return Ok(None);
        }
        sw.recv_port(egress_port)
            .ok_or(BridgeError::Invariant)
            .map(Some)
    }

    fn lookup(&self, vni: u32) -> Result<VniLinkSpec, BridgeError> {
        self.links.get(&vni).cloned().ok_or(BridgeError::UnknownVni)
    }

    fn segment_mut(&mut self, spec: &VniLinkSpec) -> Result<&mut EthernetSwitch, BridgeError> {
        self.network
            .segment(spec.segment)
            .ok_or(BridgeError::SegmentMissing)
    }
}

/// Role of one link port at the Ethernet/VXLAN boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortRole {
    /// Ordinary local Ethernet link: plain Ethernet bytes cross the
    /// boundary; no VXLAN header is added or removed.
    Ethernet,
    /// Fixed managed VXLAN link: the underlay side uses RFC 7348
    /// encapsulation with the link's VNI.
    Vxlans,
}

/// Explicit Ethernet-vs-VXLAN boundary for one link.
///
/// The boundary owns a complete per-port role assignment (every link port
/// exactly one role) and validates every ingress/egress operation against
/// it. It does not add a socket, VTEP, TUN/NIC, or a new L2/L3 path: it
/// delegates to the same [`VniLinkBridge`] L2 model and shipped VXLAN
/// codec. A plain Ethernet frame enters through an Ethernet port and leaves
/// through an Ethernet port (plain bytes) or a VXLAN port (re-encapsulated
/// with the link VNI); a VXLAN frame enters through a VXLAN port and
/// leaves through either. Role mismatches are errors, never silent
/// conversions. Link removal/detach still goes through the bridge's port
/// table, and no unregistered MAC is accepted or trusted here.
pub struct LinkBoundary<'a> {
    bridge: &'a mut VniLinkBridge,
    spec: VniLinkSpec,
    roles: BTreeMap<u32, PortRole>,
}

impl<'a> LinkBoundary<'a> {
    /// Build the boundary for `vni` with an explicit role for every one of
    /// its link ports. Missing, duplicated, or extra (non-link) roles are
    /// rejected; every link port must be assigned exactly one role.
    pub fn new(
        bridge: &'a mut VniLinkBridge,
        vni: u32,
        roles: &[(u32, PortRole)],
    ) -> Result<Self, BridgeError> {
        let spec = bridge.link_spec(vni).ok_or(BridgeError::UnknownVni)?;
        let mut map = BTreeMap::new();
        for &(port, role) in roles {
            if !spec.link_ports.contains(&port) {
                return Err(BridgeError::NotALinkPort);
            }
            if map.insert(port, role).is_some() {
                return Err(BridgeError::RoleCoverage);
            }
        }
        if map.len() != spec.link_ports.len()
            || spec.link_ports.iter().any(|port| !map.contains_key(port))
        {
            return Err(BridgeError::RoleCoverage);
        }
        Ok(Self {
            bridge,
            spec,
            roles: map,
        })
    }

    /// The VNI of this boundary.
    pub fn vni(&self) -> u32 {
        self.spec.vni
    }

    /// The link ports of this boundary, in explicit spec order.
    pub fn link_ports(&self) -> &[u32] {
        &self.spec.link_ports
    }

    /// The role of a link port, if it is part of this boundary.
    pub fn role(&self, port: u32) -> Option<PortRole> {
        self.roles.get(&port).copied()
    }

    fn require_role(&self, port: u32, want: PortRole) -> Result<(), BridgeError> {
        match self.roles.get(&port) {
            Some(actual) if *actual == want => Ok(()),
            Some(_) => Err(BridgeError::RoleMismatch),
            None => Err(BridgeError::NotALinkPort),
        }
    }

    /// Ingress from an ordinary local Ethernet link on an Ethernet port.
    /// The frame is plain Ethernet bytes (no VXLAN header).
    pub fn receive_ethernet(
        &mut self,
        ingress_port: u32,
        frame: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        self.require_role(ingress_port, PortRole::Ethernet)?;
        self.bridge.receive_inner(self.vni(), ingress_port, frame)
    }

    /// Ingress from the fixed managed VXLAN underlay on a VXLAN port.
    /// The frame is an RFC 7348 encapsulated frame for this link's VNI.
    pub fn receive_vxlans(
        &mut self,
        ingress_port: u32,
        outer: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        self.require_role(ingress_port, PortRole::Vxlans)?;
        self.bridge.receive(self.vni(), ingress_port, outer)
    }

    /// Egress to an ordinary local Ethernet link: pop one plain Ethernet
    /// frame from the port FIFO. `None` when idle.
    pub fn send_ethernet(&mut self, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        self.require_role(egress_port, PortRole::Ethernet)?;
        self.bridge.recv_inner(self.vni(), egress_port)
    }

    /// Egress to the fixed managed VXLAN underlay: pop one frame and
    /// re-encapsulate it with this link's VNI. `None` when idle.
    pub fn send_vxlans(&mut self, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        self.require_role(egress_port, PortRole::Vxlans)?;
        self.bridge.send(self.vni(), egress_port)
    }

    /// Register a terminal behind a link port (same table constraint as
    /// the bridge). Role-independent: a port is a link port before its
    /// role is used for ingress/egress.
    pub fn register_port(&mut self, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.bridge.register_port(self.spec.vni, port, mac)
    }

    /// Add a terminal behind an already registered link port.
    pub fn add_terminal(&mut self, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.bridge.add_terminal(self.spec.vni, port, mac)
    }

    /// Normal leave of one link port, releasing terminals, ownership, FDB
    /// entries and the port FIFO together (existing `unregister` contract).
    pub fn detach_port(&mut self, port: u32) -> Result<(), BridgeError> {
        self.bridge.detach_port(self.spec.vni, port)
    }

    /// Frames currently queued in this boundary's segment (combined
    /// observation; no whole-segment idle requirement).
    pub fn segment_queued_frames(&mut self) -> Result<usize, BridgeError> {
        self.bridge.segment_queued_frames(self.spec.vni)
    }

    /// Frames currently queued on one link port's port FIFO (0 when
    /// unregistered/idle).
    pub fn port_queued_frames(&mut self, port: u32) -> Result<usize, BridgeError> {
        self.bridge.port_queued_frames(self.spec.vni, port)
    }
}

/// Rebuild the inner Ethernet II frame from the parsed VXLAN payload
/// (the codec is not reinvented; only the fixed 14-byte header is
/// reassembled from the parsed MACs/EtherType).
fn inner_ethernet(parsed: &ParsedPacket) -> Vec<u8> {
    let mut out = Vec::with_capacity(ETH_LEN + parsed.payload.len());
    out.extend_from_slice(&parsed.dst_mac);
    out.extend_from_slice(&parsed.src_mac);
    out.extend_from_slice(&parsed.ethertype.to_be_bytes());
    out.extend_from_slice(&parsed.payload);
    out
}

/// Re-encapsulate an inner Ethernet frame with the shipped codec. `None`
/// when the frame is shorter than the Ethernet II header.
fn encapsulate(vni: u32, frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < ETH_LEN {
        return None;
    }
    let dst: [u8; 6] = frame[0..6].try_into().ok()?;
    let src: [u8; 6] = frame[6..12].try_into().ok()?;
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    Some(build_packet(vni, src, dst, ethertype, &frame[14..]))
}
