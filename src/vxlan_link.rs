//! Product-side, non-socket data boundary: the shipped RFC 7348 VXLAN
//! codec (`crate::vxlan`) and the explicit port-delivery L2 model
//! (`crate::l2`), Phase 10a / AGENTS.md §15.3.
//!
//! The boundary is deliberately narrow and explicit:
//!
//! * one VNI maps to one L2 segment and one two-port point-to-point link
//!   ([`VniLinkSpec`]); the correspondence is declared once and never
//!   chosen per call;
//! * input boundary [`VniLinkBridge::receive`]: one ordinary underlay
//!   frame -> VXLAN decap with the shipped codec -> inner Ethernet
//!   injection on the link's ingress port -> the frame the switch queued
//!   on the egress port (peeked, not consumed);
//! * output boundary [`VniLinkBridge::send`]: pop exactly one queued frame
//!   and re-encapsulate it with the same VNI using the shipped codec.
//!
//! No socket, VTEP, underlay network, TUN/TAP, router, or NAT is involved;
//! `src/router.rs` and `src/usernet.rs` stay unwired. Intra-link
//! (same-port) frames are out of scope: the port-level contract delivers
//! between ports only. The segment must be idle between hops so that one
//! frame per link is observable; a non-empty segment is
//! [`BridgeError::EgressBusy`].
//!
//! Switches are built with the explicit `with_port_delivery_and_broadcast()`
//! selection, so ARP-equivalent broadcasts learn their source and
//! unlearned/expired unicast is not delivered (the unit 12 correction).
//! Other switches, the default non-broadcast/static contracts, and every
//! configuration default are untouched.

use std::collections::{BTreeMap, BTreeSet};

use crate::l2::{EthernetSwitch, L2Error, L2Network, Mac, PortForwardOutcome};
use crate::vxlan::{build_packet, parse_packet, ParsedPacket, ETH_LEN};

/// One explicit VNI -> segment -> two-port link mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VniLinkSpec {
    /// VNI carried in the VXLAN header (RFC 7348).
    pub vni: u32,
    /// L2 segment id the inner Ethernet frames are switched in.
    pub segment: u32,
    /// The link's two port ids (order not significant). A frame arriving on
    /// one is injected there and the copy the switch queues on the other
    /// link port is the link output. Same-port (intra-link) frames are out
    /// of scope.
    pub link_ports: [u32; 2],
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
    /// A link's two ports are identical.
    SamePortPair,
    /// The VNI is not in the explicit link table.
    UnknownVni,
    /// The segment disappeared (defensive; the bridge owns it).
    SegmentMissing,
    /// The link port is not registered.
    PortNotRegistered,
    /// The ingress port is not one of the link's two ports.
    NotALinkPort,
    /// The segment/link already holds a frame or other queued data; one
    /// frame per hop is the contract, so the next hop must wait for
    /// [`VniLinkBridge::send`].
    EgressBusy,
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
    /// The inner Ethernet frame the switch queued on the egress port, or
    /// `None` when the switch dropped it. Peeked, not consumed; the same
    /// bytes `send` will re-encapsulate.
    pub inner: Option<Vec<u8>>,
}

/// Explicit VNI/segment/link-port table over the in-memory L2 model.
///
/// The bridge owns the segments and the switches; it does not perform any
/// I/O and does not choose ports per call. Registration helpers attach
/// normal terminals to link ports, and detach/remove release them with
/// their FDB entries and port FIFOs (the existing L2 contracts).
pub struct VniLinkBridge {
    network: L2Network,
    links: BTreeMap<u32, VniLinkSpec>,
}

impl VniLinkBridge {
    /// Build the explicit link table and one port-delivery+BC switch per
    /// segment. Duplicate VNI/segment ids and a same-port link are
    /// rejected before any segment is inserted.
    pub fn new(specs: &[VniLinkSpec]) -> Result<Self, BridgeError> {
        if specs.is_empty() {
            return Err(BridgeError::EmptySpecs);
        }
        let mut links = BTreeMap::new();
        let mut segments = BTreeSet::new();
        for spec in specs {
            if links.contains_key(&spec.vni) {
                return Err(BridgeError::DuplicateVni);
            }
            if !segments.insert(spec.segment) {
                return Err(BridgeError::DuplicateSegment);
            }
            if spec.link_ports[0] == spec.link_ports[1] {
                return Err(BridgeError::SamePortPair);
            }
            links.insert(spec.vni, *spec);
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
        self.links.get(&vni).copied()
    }

    /// Number of explicit links.
    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Number of L2 segments (one per link).
    pub fn segment_count(&self) -> usize {
        self.network.segment_count()
    }

    /// Frames currently queued in the link's segment (terminal inboxes and
    /// port FIFOs combined). The boundary requires an idle segment between
    /// hops; this observes that invariant.
    pub fn segment_queued_frames(&mut self, vni: u32) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        Ok(self.segment_mut(spec)?.queued_frames())
    }

    /// Advance the link's segment virtual time and return the number of FDB
    /// entries that expired (existing `EthernetSwitch::advance_time`).
    pub fn advance(&mut self, vni: u32, delta_secs: u64) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        Ok(self.segment_mut(spec)?.advance_time(delta_secs))
    }

    /// Register the first terminal MAC behind a link port
    /// (`EthernetSwitch::register`: one port/one MAC for the static
    /// ownership table).
    pub fn register_port(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        self.segment_mut(spec)?
            .register(port, mac)
            .map_err(BridgeError::L2)
    }

    /// Add another normal terminal MAC behind an already registered link
    /// port (`EthernetSwitch::add_terminal`, unit 11).
    pub fn add_terminal(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        self.segment_mut(spec)?
            .add_terminal(port, mac)
            .map_err(BridgeError::L2)
    }

    /// Normal leave of one link port: releases its terminals, static
    /// ownership, FDB entries and the port FIFO together, so no stale
    /// frame or learning entry survives (existing `unregister` contract).
    pub fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        let sw = self.segment_mut(spec)?;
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
    /// `ingress_port` must be one of the link's two ports. The frame is
    /// decapsulated with the shipped VXLAN codec, injected on that port by
    /// the corrected port-delivery model, and the frame queued on the other
    /// link port is returned (peeked, not consumed). `inner` is `None`
    /// when the switch dropped the frame; a drop outcome is never reported
    /// as a delivery and no frame is fabricated.
    pub fn receive(
        &mut self,
        vni: u32,
        ingress_port: u32,
        outer: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        let spec = self.lookup(vni)?;
        let egress = Self::egress_for(spec, ingress_port)?;
        let sw = self.segment_mut(spec)?;
        if sw.queued_frames() != 0 {
            return Err(BridgeError::EgressBusy);
        }
        let parsed = parse_packet(outer, spec.vni).map_err(|_| BridgeError::InnerTooShort)?;
        let inner = inner_ethernet(&parsed);
        let outcome = sw
            .ingress_port(ingress_port, &inner)
            .map_err(BridgeError::L2)?;
        let queued = sw.peek_port(egress);
        let delivered = matches!(
            outcome,
            PortForwardOutcome::DeliveredLearned { .. } | PortForwardOutcome::Broadcasted { .. }
        );
        if delivered != queued.is_some() {
            return Err(BridgeError::Invariant);
        }
        // A two-port link: every queued frame must be on the egress port.
        if sw.queued_frames() != sw.port_queued_frames(egress) {
            return Err(BridgeError::Invariant);
        }
        Ok(LinkIn {
            outcome,
            inner: queued,
        })
    }

    /// Output boundary: pop exactly one frame queued on the link and
    /// re-encapsulate it with the same VNI. `None` when the link is idle;
    /// the caller calls `receive` again after a successful `send`.
    pub fn send(&mut self, vni: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        let spec = self.lookup(vni)?;
        let sw = self.segment_mut(spec)?;
        let total = sw.queued_frames();
        if total == 0 {
            return Ok(None);
        }
        if total != 1 {
            return Err(BridgeError::EgressBusy);
        }
        let on_a = sw.port_queued_frames(spec.link_ports[0]);
        let on_b = sw.port_queued_frames(spec.link_ports[1]);
        if on_a + on_b != 1 {
            return Err(BridgeError::Invariant);
        }
        let port = if on_a == 1 {
            spec.link_ports[0]
        } else {
            spec.link_ports[1]
        };
        let frame = sw.recv_port(port).ok_or(BridgeError::Invariant)?;
        encapsulate(spec.vni, &frame)
            .map(Some)
            .ok_or(BridgeError::InnerTooShort)
    }

    fn lookup(&self, vni: u32) -> Result<VniLinkSpec, BridgeError> {
        self.links.get(&vni).copied().ok_or(BridgeError::UnknownVni)
    }

    fn segment_mut(&mut self, spec: VniLinkSpec) -> Result<&mut EthernetSwitch, BridgeError> {
        self.network
            .segment(spec.segment)
            .ok_or(BridgeError::SegmentMissing)
    }

    fn egress_for(spec: VniLinkSpec, ingress_port: u32) -> Result<u32, BridgeError> {
        if ingress_port == spec.link_ports[0] {
            Ok(spec.link_ports[1])
        } else if ingress_port == spec.link_ports[1] {
            Ok(spec.link_ports[0])
        } else {
            Err(BridgeError::NotALinkPort)
        }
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
