//! Product-side, non-socket data boundary: the shipped RFC 7348 VXLAN
//! codec (`crate::vxlan`) and the explicit port-delivery L2 model built on
//! the connector-independent `crate::l2_core` (Phase 10a / AGENTS.md §15.3).
//!
//! The boundary is deliberately narrow and explicit:
//!
//! * one VNI maps to one L2 segment and one two-or-more-port link
//!   ([`VniLinkSpec`]); the correspondence is declared once and never
//!   chosen per call. Port ids are bridge-global: a port belongs to one
//!   link/segment, so the same physical port cannot be silently
//!   reinterpreted in another VNI. A link may not exceed the L2
//!   per-segment port cap (`l2::PORT_CAP`), and every bridge operation
//!   that names a port (`attach_port`, `register_port`, `add_terminal`,
//!   `detach_port`, `receive`, `port_queued_frames`, `send`) must use a
//!   port present in that link's explicit table.
//! * The bridge owns one [`Core`] per bridge (all links share its finite
//!   policy/clock/queue budgets) and is the only caller of the core's
//!   ingress/dequeue paths. The core is the sole FDB/source policy/learning/
//!   move/flood/queue/expire authority: the adapter never scans the FDB,
//!   never re-derives an egress candidate, and never uses
//!   `static_macs`/`is_registered` per frame. After an ingress the adapter
//!   uses the core's reported `egress_ports` (accepted copies) as the
//!   delivery basis; `send`/`send_ethernet` pops the real per-port queue and
//!   re-encapsulates exactly that frame.
//! * input boundary [`VniLinkBridge::receive`]: one ordinary underlay
//!   frame -> generic VXLAN decap (raw inner Ethernet, any EtherType) ->
//!   core ingress on the link's ingress port -> the copies the core accepted
//!   on egress ports (reported, one per port, in ascending port-id order;
//!   existing per-port queues are not required to be empty).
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
//!   same core, terminal/static ownership, learning, finite FIFOs and shared
//!   payload budget are reused; no second delivery path or codec is added.
//!
//! Ports are attached explicitly (`attach_port`) without a MAC: a plain
//! attached port learns sources dynamically. Explicit static terminals are
//! added separately (`register_port`/`add_terminal` = attach + static pin,
//! or `add_static`); a static pin is never overwritten by dynamic learning
//! and is not required for a port to forward. `set_block_nonip`,
//! `set_source_allow` and the core policy setters are the management API for
//! the per-port policy; they are never invoked per frame by the adapter.
//!
//! No socket, VTEP, underlay network, TUN/TAP, router, or NAT is involved;
//! `src/router.rs` and `src/usernet.rs` stay unwired. Intra-link
//! (same-port) frames are out of scope: the port-level contract delivers
//! between ports only. The finite per-port FIFOs and the shared per-bridge
//! payload budget are the only queue constraints; a non-empty segment is
//! not an error by itself.
//!
//! Switches are built with the core's default port policy (learning on,
//! unknown-unicast flooding on, PVID 1, running), which is the Core's
//! dynamic-FDB model: after a source is learned (or statically pinned) its
//! unicast is delivered, and group-addressed frames are flooded to every
//! other running port of the segment. The old static-ownership
//! "unlearned unicast is not delivered" rule belonged to the replaced
//! `crate::l2` switch and is not carried over. Other switches, the default
//! non-broadcast/static contracts of `crate::l2`, and every configuration
//! default are untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::l2::{Mac, PortForwardOutcome, PORT_CAP};
use crate::l2_core::{
    Core, CoreError, IngressDecision, Policy, PortHandle, PortId, SegmentId, VirtualClock,
};
use crate::vxlan::{parse_eth_vxlan, try_build_packet, ETH_LEN};

/// One explicit VNI -> segment -> multi-port link mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VniLinkSpec {
    /// VNI carried in the VXLAN header (RFC 7348, 24-bit: 1..=0x00FF_FFFF).
    pub vni: u32,
    /// L2 segment id the inner Ethernet frames are switched in (non-zero).
    pub segment: u32,
    /// The link's Ethernet port ids (two or more, distinct, unique
    /// across the whole bridge, and at most [`PORT_CAP`]). A frame
    /// arriving on one is injected there; the core queues one copy on
    /// each egress port it forwards to. Same-port (intra-link) frames are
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
    /// The VNI is outside the 24-bit RFC 7348 range (1..=0x00FF_FFFF);
    /// accepting it would truncate/alias the header.
    InvalidVni,
    /// The segment id is zero (the core rejects segment 0).
    InvalidSegment,
    /// The VNI is not in the explicit link table.
    UnknownVni,
    /// The segment disappeared (defensive; the bridge owns it).
    SegmentMissing,
    /// The link port is not attached to the core.
    PortNotRegistered,
    /// The port is not one of the link's ports (the port table is the
    /// explicit configuration; no other port is silently accepted).
    NotALinkPort,
    /// The port is already attached to this link.
    PortAlreadyAttached,
    /// Port roles do not cover the link's ports exactly once (missing,
    /// duplicated, or extra role entries).
    RoleCoverage,
    /// The operation's role does not match the port's role (for example
    /// plain Ethernet ingress/egress on a VXLAN port).
    RoleMismatch,
    /// The VXLAN payload could not be decoded (wrong VNI, truncated, or an
    /// inner frame shorter than the Ethernet II header). Never reported as
    /// delivery.
    Decap,
    /// The core rejected the operation (finite policy, stale handle,
    /// static conflict, and so on). Never a silent fallback.
    Core(CoreError),
    /// A queued frame was shorter than the Ethernet II header.
    InnerTooShort,
}

/// Result of the input boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkIn {
    /// The port-forwarding summary of the ingress: one learned unicast
    /// destination, a group flood to the reported recipients, or the drop
    /// reason. The authoritative per-copy result is
    /// [`LinkIn::egress_ports`] plus the core's counts exposed through the
    /// decision at the call site.
    pub outcome: PortForwardOutcome,
    /// The inner Ethernet frame the ingress queued (the same bytes on every
    /// egress port), or `None` when the core dropped it. Not consumed;
    /// `send` pops the actual queue FIFO.
    pub inner: Option<Vec<u8>>,
    /// The egress ports that accepted a copy (one per port; empty when
    /// nothing was queued). Reported by the core in ascending port-id
    /// order; the adapter does not recompute this list.
    pub egress_ports: Vec<u32>,
}

/// Explicit VNI/segment/link-port table over the in-memory L2 core.
///
/// The bridge owns the core, the segments and the current port handles; it
/// does not perform any I/O and does not choose ports per call. The
/// explicit attach/registration helpers attach ports to the link's segment
/// and add optional static terminal pins; detach/remove release them with
/// their FDB entries and port queues (the core's generation-tagged handles
/// make a stale handle an error, never a reuse). All port-bearing
/// operations are constrained to the link's explicit port table: a port
/// that is not in that table is a configuration error (`NotALinkPort`),
/// never an implicit registration or delivery.
pub struct VniLinkBridge {
    core: Core,
    clock: Arc<VirtualClock>,
    links: BTreeMap<u32, LinkState>,
}

/// One explicit link's core segment and current port handles.
struct LinkState {
    spec: VniLinkSpec,
    segment: SegmentId,
    ports: BTreeMap<u32, PortHandle>,
}

/// Finite, explicit core policy for the bridge. No product default is
/// hidden: every bound is written here and enforced by the core before any
/// allocation. `max_frame_len` is the largest Ethernet II frame (header
/// included) accepted, preserving the replaced model's 16 KiB frame bound;
/// larger frames are rejected by the core before allocation. The dynamic
/// FDB observation window is 60 s, matching the replaced model.
fn bridge_policy() -> Policy {
    Policy {
        max_segments: 256,
        max_ports: 1024,
        max_ports_per_segment: None,
        max_rules_per_port: 16,
        max_source_macs_per_port: 256,
        max_protected_domains_per_port: 8,
        max_fdb: 8192,
        max_macs_per_port: Some(256),
        max_fdb_per_segment: None,
        dynamic_timeout: 60,
        max_frame_len: 16 * 1024,
        per_port_max_frames: 256,
        per_port_max_bytes: 256 * 1024,
        global_max_frames: 4096,
        global_max_bytes: 4 * 1024 * 1024,
    }
}

impl VniLinkBridge {
    /// Build the explicit link table, one segment and one port per link
    /// port on the bridge's single core. Duplicate VNI/segment ids, a VNI
    /// outside the 24-bit range, a zero segment, a link with fewer than two
    /// ports, a link exceeding the L2 port cap, a repeated port within a
    /// link, and a port id shared by two links are rejected before any
    /// segment/port is inserted.
    pub fn new(specs: &[VniLinkSpec]) -> Result<Self, BridgeError> {
        if specs.is_empty() {
            return Err(BridgeError::EmptySpecs);
        }
        let mut spec_map: BTreeMap<u32, VniLinkSpec> = BTreeMap::new();
        let mut links: BTreeMap<u32, LinkState> = BTreeMap::new();
        let mut segments = BTreeSet::new();
        let mut ports = BTreeSet::new();
        for spec in specs {
            if spec.vni == 0 || spec.vni > 0x00FF_FFFF {
                return Err(BridgeError::InvalidVni);
            }
            if spec.segment == 0 {
                return Err(BridgeError::InvalidSegment);
            }
            if spec_map.contains_key(&spec.vni) {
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
            spec_map.insert(spec.vni, spec.clone());
        }

        let clock = Arc::new(VirtualClock::new());
        let mut core = Core::new(bridge_policy(), clock.clone()).map_err(BridgeError::Core)?;
        for spec in spec_map.values() {
            core.add_segment(SegmentId(spec.segment))
                .map_err(BridgeError::Core)?;
            // Ports are not attached here: attachment is explicit
            // (attach_port/register_port) so a link can declare its port
            // table without creating live core ports or static terminals.
            links.insert(
                spec.vni,
                LinkState {
                    spec: spec.clone(),
                    segment: SegmentId(spec.segment),
                    ports: BTreeMap::new(),
                },
            );
        }
        Ok(Self { core, clock, links })
    }

    /// Attach one port of `vni` to the link's segment without a MAC
    /// registration. The port is usable immediately: it learns dynamic
    /// sources and forwards known/group traffic. Returns
    /// [`BridgeError::PortAlreadyAttached`] if the port is already attached
    /// and [`BridgeError::NotALinkPort`] if the port is not in the link's
    /// explicit table. This is the explicit attach API required by R5; no
    /// static terminal is created.
    pub fn attach_port(&mut self, vni: u32, port: u32) -> Result<(), BridgeError> {
        let state = self.links.get_mut(&vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        if state.ports.contains_key(&port) {
            return Err(BridgeError::PortAlreadyAttached);
        }
        let handle = self
            .core
            .add_port(PortId(port), state.segment)
            .map_err(BridgeError::Core)?;
        state.ports.insert(port, handle);
        Ok(())
    }

    /// The explicit mapping for a VNI, if present.
    pub fn link_spec(&self, vni: u32) -> Option<VniLinkSpec> {
        self.links.get(&vni).map(|state| state.spec.clone())
    }

    /// Number of explicit links.
    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Snapshot of the explicit link table (read-only, cloned).
    pub fn link_specs(&self) -> Vec<VniLinkSpec> {
        self.links
            .values()
            .map(|state| state.spec.clone())
            .collect()
    }

    /// Number of L2 segments (one per link).
    pub fn segment_count(&self) -> usize {
        self.core.snapshot().segments as usize
    }

    /// Frames currently queued in the link's segment (the link's port FIFOs
    /// combined). This is a management/teardown observation; the boundary
    /// does not require an idle segment between hops and never reads this
    /// per frame.
    pub fn segment_queued_frames(&mut self, vni: u32) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        Ok(link_port_queue_frames(&self.core, &spec))
    }

    /// Frames currently queued on one link port's queue (0 when the port is
    /// not attached or idle). Per-port counterpart of
    /// [`VniLinkBridge::segment_queued_frames`]; a management observation.
    /// The port must be in the link's explicit table.
    pub fn port_queued_frames(&mut self, vni: u32, port: u32) -> Result<usize, BridgeError> {
        let spec = self.lookup(vni)?;
        if !spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        Ok(self
            .core
            .snapshot()
            .port_queue_frames
            .get(&PortId(port))
            .copied()
            .unwrap_or(0) as usize)
    }

    /// Advance the bridge's single virtual clock and expire FDB entries.
    /// The clock is shared by every link (one clock/expire per the R5
    /// boundary), so this advances all links and returns the total number
    /// of expired entries across the bridge, not a per-link count. Used by
    /// management/lifecycle callers; delivery never reads the clock.
    pub fn advance(&mut self, vni: u32, delta_secs: u64) -> Result<usize, BridgeError> {
        let _spec = self.lookup(vni)?;
        self.clock.advance(delta_secs);
        Ok(self.core.expire())
    }

    /// Explicitly attach a port and add one static terminal MAC behind it
    /// (`attach_port` + core static entry). This is the explicit
    /// administrator-configured terminal path: static pins are never
    /// overwritten by dynamic learning. A port need not be static to learn
    /// or forward; use [`VniLinkBridge::attach_port`] for that. The port
    /// must be in the link's explicit table; a MAC owned by another port
    /// or a group/zero MAC is rejected by the core.
    pub fn register_port(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.attach_port(vni, port)?;
        self.add_static(vni, port, mac)
    }

    /// Add another explicit static terminal MAC behind an attached port.
    /// Unlike the old switch, this does not create a per-terminal inbox:
    /// the core keeps one queue per port and one static FDB entry per MAC.
    /// The port must be attached (use `attach_port` first) and in the
    /// link's explicit table.
    pub fn add_terminal(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.add_static(vni, port, mac)
    }

    /// Add one static terminal MAC to an attached port of `vni`. Returns
    /// [`BridgeError::PortNotRegistered`] when the port is not attached.
    pub fn add_static(&mut self, vni: u32, port: u32, mac: Mac) -> Result<(), BridgeError> {
        let state = self.links.get_mut(&vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = *state
            .ports
            .get(&port)
            .ok_or(BridgeError::PortNotRegistered)?;
        self.core
            .add_static(handle, crate::l2_core::Mac(mac))
            .map_err(BridgeError::Core)
    }

    /// Remove one static terminal MAC from an attached port, keeping the
    /// port and its dynamic entries. Returns `Ok(false)` when the MAC is
    /// not a static entry of that port. Management only.
    pub fn remove_static(&mut self, vni: u32, port: u32, mac: Mac) -> Result<bool, BridgeError> {
        let state = self.links.get_mut(&vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = *state
            .ports
            .get(&port)
            .ok_or(BridgeError::PortNotRegistered)?;
        let removed = self
            .core
            .remove_static(handle, crate::l2_core::Mac(mac))
            .map_err(BridgeError::Core)?;
        Ok(removed)
    }

    /// Enable/disable per-port non-IP blocking (`block_nonip`) on an attached
    /// port. Management API used by tests/adapter configuration; never called
    /// per frame by the bridge itself.
    pub fn set_block_nonip(
        &mut self,
        vni: u32,
        port: u32,
        enabled: bool,
    ) -> Result<(), BridgeError> {
        let handle = self.current_handle(vni, port)?;
        self.core
            .set_block_nonip(handle, enabled)
            .map_err(BridgeError::Core)
    }

    /// Replace an attached port's explicit source allow-list (`None` clears
    /// it). Management only; an empty list denies every source.
    pub fn set_source_allow(
        &mut self,
        vni: u32,
        port: u32,
        allowed: Option<Vec<Mac>>,
    ) -> Result<(), BridgeError> {
        let handle = self.current_handle(vni, port)?;
        let set = allowed.map(|macs| macs.into_iter().map(crate::l2_core::Mac).collect());
        self.core
            .set_source_allow(handle, set)
            .map_err(BridgeError::Core)
    }

    /// Enable/disable dynamic learning on an attached port. Management
    /// only; the bridge never changes it per frame.
    pub fn set_learning(&mut self, vni: u32, port: u32, enabled: bool) -> Result<(), BridgeError> {
        let handle = self.current_handle(vni, port)?;
        self.core
            .set_learning(handle, enabled)
            .map_err(BridgeError::Core)
    }

    /// Enable/disable unknown-unicast flooding on an attached port.
    /// Management only.
    pub fn set_flood_unknown(
        &mut self,
        vni: u32,
        port: u32,
        enabled: bool,
    ) -> Result<(), BridgeError> {
        let handle = self.current_handle(vni, port)?;
        self.core
            .set_flood_unknown(handle, enabled)
            .map_err(BridgeError::Core)
    }

    /// Normal leave of one link port: removes the core port (reclaiming its
    /// static/dynamic FDB entries and queue) and its handle, so a stale
    /// handle is rejected and a reused port id starts a new generation.
    /// The port must be in the link's explicit table and attached.
    pub fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), BridgeError> {
        let state = self.links.get_mut(&vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = state
            .ports
            .remove(&port)
            .ok_or(BridgeError::PortNotRegistered)?;
        self.core.remove_port(handle).map_err(BridgeError::Core)?;
        Ok(())
    }

    /// Normal leave of the whole link: removes the segment (ports, static/
    /// dynamic FDB entries and port queues) and the explicit mapping.
    /// Other links are untouched.
    pub fn remove_link(&mut self, vni: u32) -> Result<(), BridgeError> {
        let spec = self.lookup(vni)?;
        self.core
            .remove_segment(SegmentId(spec.segment))
            .map_err(BridgeError::Core)?;
        self.links.remove(&vni);
        Ok(())
    }

    /// Input boundary: one ordinary underlay frame for `vni`.
    ///
    /// `ingress_port` must be one of the link's ports and attached. The
    /// frame is decapsulated with the shipped generic codec (raw inner
    /// Ethernet, any EtherType; the IPv4/ARP-only L3 parser is not used on
    /// this boundary), injected on that port through the core's single
    /// ingress path, and the ports the core accepted are reported (one per
    /// port, ascending id). `inner` is the frame the core queued (the same
    /// bytes on every egress port), `None` when the core dropped it;
    /// `egress_ports` identifies the copies for the output boundary. A drop
    /// is never reported as a delivery and no frame is fabricated. The
    /// adapter does not re-derive egress candidates or re-read the FDB; the
    /// reported list is the delivery basis. A port outside the link's
    /// explicit table is `NotALinkPort` before any decapsulation or
    /// queueing; an unattached link port is `PortNotRegistered`.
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
        let parsed = parse_eth_vxlan(outer, spec.vni).map_err(|_| BridgeError::Decap)?;
        self.receive_inner(vni, ingress_port, parsed.frame)
    }

    /// Ingress with an already-decapsulated ordinary Ethernet frame; the
    /// shared body of [`VniLinkBridge::receive`] and the Ethernet side of
    /// [`LinkBoundary::receive_ethernet`]. The frame is injected on the
    /// link's ingress port through the core's single ingress path with the
    /// same reported delivery basis.
    fn receive_inner(
        &mut self,
        vni: u32,
        ingress_port: u32,
        inner: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        let state = self.link(vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&ingress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = *state
            .ports
            .get(&ingress_port)
            .ok_or(BridgeError::PortNotRegistered)?;
        let decision = self
            .core
            .ingress(handle, inner)
            .map_err(BridgeError::Core)?;
        Ok(LinkIn {
            outcome: outcome_summary(&decision, inner),
            inner: if decision.egress_ports.is_empty() {
                None
            } else {
                Some(inner.to_vec())
            },
            egress_ports: decision.egress_ports,
        })
    }

    /// Output boundary: pop exactly one frame queued on `egress_port` and
    /// re-encapsulate it with the same VNI. `None` when that port's queue
    /// is idle; the caller uses the `egress_ports` reported by
    /// [`VniLinkBridge::receive`] to choose the port. Frames drain in FIFO
    /// order, so continuous reception can be sent one copy per port without
    /// a whole-segment idle requirement. The port must be in the link's
    /// explicit table and attached. The dequeued frame, not a recomputed
    /// candidate, is what gets encapsulated.
    pub fn send(&mut self, vni: u32, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        let state = self.link(vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&egress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = *state
            .ports
            .get(&egress_port)
            .ok_or(BridgeError::PortNotRegistered)?;
        let vni = state.spec.vni;
        let frame = self.core.dequeue(handle).map_err(BridgeError::Core)?;
        match frame {
            Some(frame) => encapsulate_inner(vni, &frame.frame)
                .map(Some)
                .ok_or(BridgeError::InnerTooShort),
            None => Ok(None),
        }
    }

    /// Pop exactly one plain Ethernet frame from `egress_port` without
    /// re-encapsulation; the body shared with [`VniLinkBridge::send`] and
    /// the Ethernet egress side of [`LinkBoundary::send_ethernet`].
    /// `None` when the queue is idle.
    fn recv_inner(&mut self, vni: u32, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        let state = self.link(vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&egress_port) {
            return Err(BridgeError::NotALinkPort);
        }
        let handle = *state
            .ports
            .get(&egress_port)
            .ok_or(BridgeError::PortNotRegistered)?;
        match self.core.dequeue(handle).map_err(BridgeError::Core)? {
            Some(frame) => Ok(Some(frame.frame.to_vec())),
            None => Ok(None),
        }
    }

    fn current_handle(&mut self, vni: u32, port: u32) -> Result<PortHandle, BridgeError> {
        let state = self.links.get_mut(&vni).ok_or(BridgeError::UnknownVni)?;
        if !state.spec.link_ports.contains(&port) {
            return Err(BridgeError::NotALinkPort);
        }
        state
            .ports
            .get(&port)
            .copied()
            .ok_or(BridgeError::PortNotRegistered)
    }

    fn lookup(&self, vni: u32) -> Result<VniLinkSpec, BridgeError> {
        self.links
            .get(&vni)
            .map(|state| state.spec.clone())
            .ok_or(BridgeError::UnknownVni)
    }

    fn link(&self, vni: u32) -> Option<&LinkState> {
        self.links.get(&vni)
    }
}

/// Management observation: sum the per-port queue counts of one link's
/// attached ports from a single core snapshot. Not used per frame.
fn link_port_queue_frames(core: &Core, spec: &VniLinkSpec) -> usize {
    let snapshot = core.snapshot();
    spec.link_ports
        .iter()
        .map(|port| {
            snapshot
                .port_queue_frames
                .get(&crate::l2_core::PortId(*port))
                .copied()
                .unwrap_or(0) as usize
        })
        .sum()
}

/// Summary mapping from the core's per-copy decision to the boundary's
/// [`PortForwardOutcome`]. The decision's `egress_ports` is the delivery
/// basis; this only classifies the frame (group vs unicast) and whether any
/// copy was accepted, without recomputing candidates or destinations.
fn outcome_summary(decision: &IngressDecision, inner: &[u8]) -> PortForwardOutcome {
    if decision.forward.hairpin_dropped {
        return PortForwardOutcome::DroppedFoldback;
    }
    if decision.forward.accepted_copies == 0 {
        return if decision.forward.egress_ports > 0 {
            // Policy allowed copies but every one was refused by a finite
            // queue bound (or a per-port limit).
            PortForwardOutcome::DroppedInboxFull
        } else if decision.dropped == Some(crate::veb_policy::DropCounter::Hairpin) {
            PortForwardOutcome::DroppedFoldback
        } else {
            PortForwardOutcome::DroppedUnknown
        };
    }
    if is_group_dst(inner) {
        PortForwardOutcome::Broadcasted {
            recipients: decision.forward.egress_ports as usize,
        }
    } else if decision.egress_ports.len() == 1 {
        PortForwardOutcome::DeliveredLearned {
            to: decision.egress_ports[0],
        }
    } else {
        // Unicast with multiple accepted copies is not produced by the core;
        // report the first accepted port rather than inventing a destination.
        PortForwardOutcome::DeliveredLearned {
            to: decision.egress_ports[0],
        }
    }
}

/// Group/multicast destination bit of an Ethernet frame (frame >= 14 bytes
/// is guaranteed by the core ingress path).
fn is_group_dst(frame: &[u8]) -> bool {
    frame.first().is_some_and(|first| first & 0x01 != 0)
}

/// Re-encapsulate an inner Ethernet frame with the checked 24-bit VNI path.
/// `None` when the frame is shorter than the Ethernet II header; the VNI is
/// already validated by the link table, so this only guards the helper.
fn encapsulate_inner(vni: u32, frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < ETH_LEN {
        return None;
    }
    let dst: [u8; 6] = frame[0..6].try_into().ok()?;
    let src: [u8; 6] = frame[6..12].try_into().ok()?;
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    try_build_packet(vni, src, dst, ethertype, &frame[14..])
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
/// The boundary owns the per-port role assignment (every link port exactly
/// one role) and validates every ingress/egress operation against it. It
/// does not add a socket, VTEP, TUN/NIC, or a new L2/L3 path: it delegates
/// to the same [`VniLinkBridge`] (one core) and the shipped VXLAN codec. A
/// plain Ethernet frame enters through an Ethernet port and leaves through
/// an Ethernet port (plain bytes) or a VXLAN port (re-encapsulated with the
/// link VNI); a VXLAN frame enters through a VXLAN port and leaves through
/// either. Role mismatches are errors, never silent conversions. Link
/// removal/detach still goes through the bridge's port table, and no
/// unregistered MAC is accepted or trusted here beyond the core's own
/// explicit attach/static management.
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
    /// The frame is plain Ethernet bytes (no VXLAN header), passed to the
    /// core unchanged; the core owns parsing/learning/forwarding.
    pub fn receive_ethernet(
        &mut self,
        ingress_port: u32,
        frame: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        self.require_role(ingress_port, PortRole::Ethernet)?;
        self.bridge.receive_inner(self.vni(), ingress_port, frame)
    }

    /// Ingress from the fixed managed VXLAN underlay on a VXLAN port.
    /// The frame is an RFC 7348 encapsulated frame for this link's VNI,
    /// decapsulated by the shipped generic codec into raw inner Ethernet
    /// before the core ingress.
    pub fn receive_vxlans(
        &mut self,
        ingress_port: u32,
        outer: &[u8],
    ) -> Result<LinkIn, BridgeError> {
        self.require_role(ingress_port, PortRole::Vxlans)?;
        self.bridge.receive(self.vni(), ingress_port, outer)
    }

    /// Egress to an ordinary local Ethernet link: pop one plain Ethernet
    /// frame from the port queue. `None` when idle.
    pub fn send_ethernet(&mut self, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        self.require_role(egress_port, PortRole::Ethernet)?;
        self.bridge.recv_inner(self.vni(), egress_port)
    }

    /// Egress to the fixed managed VXLAN underlay: pop one frame from the
    /// port queue and re-encapsulate it with this link's VNI (checked
    /// 24-bit path). `None` when idle.
    pub fn send_vxlans(&mut self, egress_port: u32) -> Result<Option<Vec<u8>>, BridgeError> {
        self.require_role(egress_port, PortRole::Vxlans)?;
        self.bridge.send(self.vni(), egress_port)
    }

    /// Attach a port without a MAC (dynamic learning) or add a static
    /// terminal behind it. Role-independent: a port is a link port before
    /// its role is used for ingress/egress.
    pub fn attach_port(&mut self, port: u32) -> Result<(), BridgeError> {
        self.bridge.attach_port(self.spec.vni, port)
    }

    /// Register a static terminal behind an attached link port (attach +
    /// static pin). Same table constraint as the bridge.
    pub fn register_port(&mut self, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.bridge.register_port(self.spec.vni, port, mac)
    }

    /// Add another static terminal behind an attached link port.
    pub fn add_terminal(&mut self, port: u32, mac: Mac) -> Result<(), BridgeError> {
        self.bridge.add_terminal(self.spec.vni, port, mac)
    }

    /// Normal leave of one link port, releasing its static/dynamic FDB
    /// entries and port FIFO together (core detach with generation check).
    pub fn detach_port(&mut self, port: u32) -> Result<(), BridgeError> {
        self.bridge.detach_port(self.spec.vni, port)
    }

    /// Frames currently queued in this boundary's segment (management
    /// observation; no whole-segment idle requirement).
    pub fn segment_queued_frames(&mut self) -> Result<usize, BridgeError> {
        self.bridge.segment_queued_frames(self.spec.vni)
    }

    /// Frames currently queued on one link port's queue (0 when detached or
    /// idle).
    pub fn port_queued_frames(&mut self, port: u32) -> Result<usize, BridgeError> {
        self.bridge.port_queued_frames(self.spec.vni, port)
    }
}

#[cfg(test)]
mod core_boundary_tests {
    use super::*;

    fn eth_frame(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&src);
        frame.extend_from_slice(&ethertype.to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn vxlan_outer(vni: u32, inner: &[u8]) -> Vec<u8> {
        // RFC 7348: flags(1)=0x08, reserved(3), VNI(3), reserved(1).
        let mut outer = vec![
            0x08,
            0,
            0,
            (vni >> 16) as u8,
            (vni >> 8) as u8,
            vni as u8,
            0,
            0,
        ];
        outer.extend_from_slice(inner);
        outer
    }

    fn mac(n: u8) -> [u8; 6] {
        [0x02, 0, 0, 0, 0, n]
    }

    // C(1): a fixed VXLAN port needs no pre-registered MAC; unknown sources
    // learn, reverse known unicast is unicast, unknown unicast floods via the
    // real Core queue, and VNI 1/65537 with identical MACs stay isolated.
    #[test]
    fn core_bridge_vni_separation_unknown_learning_reverse_flood() {
        let specs = [
            VniLinkSpec {
                vni: 1,
                segment: 1,
                link_ports: vec![1, 2],
            },
            VniLinkSpec {
                vni: 65537,
                segment: 2,
                link_ports: vec![3, 4],
            },
        ];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        // Attach without static MACs: explicit attach, learning-only.
        bridge.attach_port(1, 1).expect("attach 1/1");
        bridge.attach_port(1, 2).expect("attach 1/2");
        bridge.attach_port(65537, 3).expect("attach 65537/3");
        bridge.attach_port(65537, 4).expect("attach 65537/4");

        let (x, y) = (mac(9), mac(10));

        // X->Y is unknown on both sides: it floods to the other port and
        // learns X as the source; Y is not learned as a destination.
        let x_to_y = eth_frame(y, x, 0x0800, &[1, 2, 3]);
        let in1 = bridge.receive_inner(1, 1, &x_to_y).expect("x->y vni1");
        assert_eq!(in1.egress_ports, vec![2]);
        assert_eq!(in1.inner.as_deref(), Some(&x_to_y[..]));
        assert_eq!(
            bridge.recv_inner(1, 2).expect("drain vni1 p2"),
            Some(x_to_y.clone())
        );
        assert_eq!(bridge.port_queued_frames(1, 2).expect("q1p2"), 0);

        // Y->X from port 2: X is learned on port 1, so this is known
        // unicast to port 1 only (not a flood back to port 2).
        let y_to_x = eth_frame(x, y, 0x0800, &[4, 5]);
        let in2 = bridge.receive_inner(1, 2, &y_to_x).expect("y->x vni1");
        assert_eq!(in2.egress_ports, vec![1]);
        assert_eq!(
            bridge.recv_inner(1, 1).expect("drain vni1 p1"),
            Some(y_to_x.clone())
        );

        // VNI 65537 with identical MACs: X/Y are not learned there, so the
        // same X->Y floods to port 4 and does not leak into VNI 1.
        let x_to_y2 = eth_frame(y, x, 0x0800, &[6, 7]);
        let in3 = bridge
            .receive_inner(65537, 3, &x_to_y2)
            .expect("x->y vni65537");
        assert_eq!(in3.egress_ports, vec![4]);
        assert_eq!(
            bridge.recv_inner(65537, 4).expect("drain vni65537 p4"),
            Some(x_to_y2.clone())
        );
        assert_eq!(bridge.port_queued_frames(1, 2).expect("q1p2 idle"), 0);
        assert_eq!(bridge.port_queued_frames(1, 1).expect("q1p1 idle"), 0);
    }

    // C(3): untagged IPv6 (0x86dd) and non-IP (0x88b8) are byte-exact
    // through the real Core queue with block_nonip off, and dropped with it
    // on, while IP-like traffic still works.
    #[test]
    fn core_bridge_block_nonip_ipv6_and_nonip_on_off() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        bridge.attach_port(1, 1).expect("attach 1");
        bridge.attach_port(1, 2).expect("attach 2");

        let (a, b) = (mac(1), mac(2));
        let ipv6 = |last: u8| {
            eth_frame(
                b,
                a,
                0x86dd,
                &[0x20, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, last],
            )
        };
        let nonip = eth_frame(b, a, 0x88b8, &[1, 2, 3, 4]);

        // block_nonip off: both are forwarded byte-exact.
        let off6 = bridge.receive_inner(1, 1, &ipv6(1)).expect("ipv6 off");
        assert_eq!(off6.egress_ports, vec![2]);
        assert_eq!(bridge.recv_inner(1, 2).expect("ipv6 out"), Some(ipv6(1)));
        let offn = bridge.receive_inner(1, 1, &nonip).expect("nonip off");
        assert_eq!(offn.egress_ports, vec![2]);
        assert_eq!(
            bridge.recv_inner(1, 2).expect("nonip out"),
            Some(nonip.clone())
        );

        // block_nonip on: non-IP is dropped (no egress/no fabricated frame),
        // IP-like IPv6 still forwards.
        bridge.set_block_nonip(1, 1, true).expect("block nonip on");
        let onn = bridge
            .receive_inner(1, 1, &nonip)
            .expect("nonip on receive");
        assert_eq!(onn.egress_ports, Vec::<u32>::new());
        assert_eq!(onn.inner, None);
        assert_eq!(bridge.recv_inner(1, 2).expect("idle p2 after drop"), None);
        let on6 = bridge.receive_inner(1, 1, &ipv6(2)).expect("ipv6 on");
        assert_eq!(on6.egress_ports, vec![2]);
        assert_eq!(bridge.recv_inner(1, 2).expect("ipv6 on out"), Some(ipv6(2)));
    }

    // C(2)/B: role and VNI mismatches fail closed; the legacy builder's
    // VNI range is not changed.
    #[test]
    fn core_bridge_role_and_vni_mismatch_fail_closed() {
        let specs = [
            VniLinkSpec {
                vni: 1,
                segment: 1,
                link_ports: vec![1, 2],
            },
            VniLinkSpec {
                vni: 65537,
                segment: 2,
                link_ports: vec![3, 4],
            },
        ];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        bridge.attach_port(1, 1).expect("attach 1/1");
        bridge.attach_port(1, 2).expect("attach 1/2");
        bridge.attach_port(65537, 3).expect("attach 65537/3");
        bridge.attach_port(65537, 4).expect("attach 65537/4");

        let inner = eth_frame(mac(2), mac(1), 0x0800, &[9]);
        let outer1 = vxlan_outer(1, &inner);

        // Ethernet port must not receive a VXLAN outer; VXLAN port must not
        // receive a plain Ethernet frame.
        let mut b1 = LinkBoundary::new(
            &mut bridge,
            1,
            &[(1, PortRole::Ethernet), (2, PortRole::Vxlans)],
        )
        .expect("boundary 1");
        assert!(matches!(
            b1.receive_ethernet(2, &inner),
            Err(BridgeError::RoleMismatch)
        ));
        assert!(matches!(
            b1.receive_vxlans(1, &outer1),
            Err(BridgeError::RoleMismatch)
        ));
        // A VXLAN port receiving a plain Ethernet frame fails decapsulation
        // closed (not a silent pass-through).
        assert!(b1.receive_vxlans(2, &inner).is_err());
        drop(b1);

        // VNI mismatch: a VNI 1 outer on the VNI 65537 link is rejected by
        // the decap check instead of being aliased.
        let mut b2 = LinkBoundary::new(
            &mut bridge,
            65537,
            &[(3, PortRole::Ethernet), (4, PortRole::Vxlans)],
        )
        .expect("boundary 2");
        assert!(matches!(
            b2.receive_vxlans(4, &outer1),
            Err(BridgeError::Decap)
        ));
        drop(b2);

        // The bridge itself rejects a wrong-VNI outer before any queue.
        assert!(matches!(
            bridge.receive(65537, 4, &outer1),
            Err(BridgeError::Decap)
        ));
    }
}
