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
    Core, CoreError, DstClass, IngressDecision, Policy, PortHandle, PortId, SegmentId, VirtualClock,
};
use crate::vxlan::parse_eth_vxlan;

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
    /// Core's one-shot destination classification for this frame, or `None`
    /// when it was rejected before classification.
    pub dst_class: Option<DstClass>,
    /// Copies the core refused because a finite port queue was full.
    /// This is a Core-side count, distinct from runtime pending/channel
    /// drops and from bridge configuration errors.
    pub core_dropped_copies: u32,
    /// True when the core accepted no copy at all (policy denial, no
    /// egress, or every copy refused by a finite queue). Core-side only.
    pub core_not_forwarded: bool,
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
/// larger frames are rejected by the core before any allocation. The dynamic
/// FDB observation window is 60 s, matching the replaced model.
///
/// The per-port dynamic MAC limit is deliberately absent (`None`): a generic
/// authorized VXLAN port learns the normal OpenBSD-derived global finite FDB
/// (8192 entries) without a per-port cap. A per-port limit is a separate,
/// explicit port-security policy (static source allow-list / explicit limit
/// API) and must not be re-introduced as a uniform default on generic ports.
fn bridge_policy() -> Policy {
    Policy {
        max_segments: 256,
        max_ports: 1024,
        max_ports_per_segment: None,
        max_rules_per_port: 16,
        max_source_macs_per_port: 256,
        max_protected_domains_per_port: 8,
        max_fdb: 8192,
        max_macs_per_port: None,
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

    /// Whether a link port is currently attached (management helper used by
    /// transactional registration/rollback; not a per-frame path).
    fn is_attached(&self, vni: u32, port: u32) -> bool {
        self.links
            .get(&vni)
            .map(|state| state.ports.contains_key(&port))
            .unwrap_or(false)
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

    /// Frames currently queued on one link port's queue (0 when attached or
    /// idle). Per-port counterpart of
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

    /// Test-only snapshot of the core (FDB/static/dynamic counts and per-port
    /// dynamic MAC counts) for policy and expiry assertions.
    #[cfg(test)]
    fn debug_snapshot(&self) -> crate::l2_core::Snapshot {
        self.core.snapshot()
    }

    /// Advance the bridge's single virtual clock and expire FDB entries once.
    /// The clock is shared by every link, so one call advances the whole
    /// bridge (not a per-VNI slice) and returns the total number of expired
    /// entries across the bridge. Drivers must call this once per elapsed
    /// interval; calling it per VNI would add the interval once per link and
    /// age entries out early. Used by management/lifecycle callers; delivery
    /// never reads the clock.
    pub fn advance(&mut self, delta_secs: u64) -> Result<usize, BridgeError> {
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
        let was_attached = self.is_attached(vni, port);
        if !was_attached {
            self.attach_port(vni, port)?;
        }
        match self.add_static(vni, port, mac) {
            Ok(()) => Ok(()),
            Err(err) => {
                if !was_attached {
                    // Roll back the attach we just created so a failed static
                    // registration cannot leave a learning port behind.
                    let _ = self.detach_port(vni, port);
                }
                Err(err)
            }
        }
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
            dst_class: decision.dst_class,
            core_dropped_copies: decision.forward.dropped_copies,
            core_not_forwarded: decision.forward.accepted_copies == 0,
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
/// basis; this only classifies the frame using the core's one-shot
/// `dst_class` and reports the actual accepted copy count, without
/// recomputing candidates or destinations.
fn outcome_summary(decision: &IngressDecision, _inner: &[u8]) -> PortForwardOutcome {
    let accepted = decision.forward.accepted_copies;
    if accepted == 0 {
        if decision.forward.hairpin_dropped
            || matches!(
                decision.dropped,
                Some(crate::veb_policy::DropCounter::Hairpin)
            )
        {
            return PortForwardOutcome::DroppedFoldback;
        }
        if decision.forward.egress_ports > 0 {
            // Policy allowed copies but every one was refused by a finite
            // queue bound (or a per-port limit).
            return PortForwardOutcome::DroppedInboxFull;
        }
        return match decision.dropped {
            Some(crate::veb_policy::DropCounter::Hairpin) => PortForwardOutcome::DroppedFoldback,
            _ => PortForwardOutcome::DroppedUnknown,
        };
    }
    // The core already classified the destination and counted the actual
    // accepted copies; neither the frame nor a second FDB lookup decides
    // this. A one-copy unknown unicast is a flood, not a learned unicast.
    match decision.dst_class.unwrap_or(DstClass::UnknownUnicast) {
        DstClass::Group => PortForwardOutcome::Broadcasted {
            recipients: accepted as usize,
        },
        DstClass::KnownUnicast => {
            if decision.egress_ports.len() == 1 {
                PortForwardOutcome::DeliveredLearned {
                    to: decision.egress_ports[0],
                }
            } else {
                PortForwardOutcome::DeliveredFlooded {
                    recipients: accepted as usize,
                }
            }
        }
        DstClass::UnknownUnicast => PortForwardOutcome::DeliveredFlooded {
            recipients: accepted as usize,
        },
    }
}

/// Re-encapsulate an inner Ethernet frame with the checked 24-bit VNI path.
/// `None` when the frame is shorter than the Ethernet II header; the VNI is
/// already validated by the link table, so this only guards the helper.
/// Delegates to the single generic implementation in `vxlan.rs` (header +
/// verbatim inner copy) so both encapsulation paths share one code path and
/// cannot drift.
fn encapsulate_inner(vni: u32, frame: &[u8]) -> Option<Vec<u8>> {
    crate::vxlan::encapsulate_eth_vxlan(vni, frame)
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
        // RFC 7348 header: flags(1)=0x08, reserved(3), VNI(3), reserved(1),
        // then the inner Ethernet frame. Use the production header builder so
        // the test cannot drift (an earlier local copy placed the VNI one
        // byte early and only passed negative decap tests).
        let mut outer = Vec::with_capacity(8 + inner.len());
        outer.extend_from_slice(&crate::vxlan::vxlan_header(vni));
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

    fn mac_u16(n: u16) -> [u8; 6] {
        [0x02, 0, 0, (n >> 8) as u8, n as u8, 0]
    }

    // B3: register_port is transactional for a port it attaches itself: if
    // the static registration fails, the attach is rolled back and the port
    // is not left as an implicit learning port. A pre-existing attachment
    // is not detached by a failed static add.
    #[test]
    fn core_bridge_register_port_failure_rolls_back_new_attach() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");

        // Fresh attach by register_port, then a static conflict (MAC owned
        // by port 1) must fail and leave port 2 unattached.
        bridge
            .register_port(1, 1, mac(1))
            .expect("static on port 1");
        let err = bridge.register_port(1, 2, mac(1));
        assert!(
            matches!(err, Err(BridgeError::Core(_))),
            "static conflict must fail: {err:?}"
        );
        assert!(
            matches!(bridge.attach_port(1, 2), Ok(())),
            "failed register_port must roll back the attach it created"
        );
        let snap = bridge.debug_snapshot();
        assert_eq!(snap.static_entries, 1, "only port 1 has a static pin");
        assert_eq!(
            snap.dynamic_macs_per_port.get(&crate::l2_core::PortId(2)),
            Some(&0),
            "rolled-back port has no static/dynamic entry"
        );
        bridge.detach_port(1, 2).expect("detach test port");

        // Pre-existing attachment: a failed static add must not detach it.
        bridge.attach_port(1, 2).expect("attach 1/2");
        let err = bridge.register_port(1, 2, mac(1));
        assert!(matches!(err, Err(BridgeError::Core(_))), "conflict fails");
        assert!(
            matches!(
                bridge.attach_port(1, 2),
                Err(BridgeError::PortAlreadyAttached)
            ),
            "a pre-existing attach survives a failed static add"
        );
        bridge.detach_port(1, 2).expect("detach 1/2");
    }

    // B2: the generic trunk has no uniform per-port dynamic MAC cap (review
    // 8284799896 B2). One VXLAN port can hold 512 learned MACs inside the
    // global finite FDB (8192), and reverse known unicast still works after
    // the bulk learning. No large load; the queue is drained per frame.
    #[test]
    fn core_bridge_generic_port_has_no_uniform_macs_per_port_cap() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2, 3],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        bridge.attach_port(1, 1).expect("attach eth");
        bridge.attach_port(1, 2).expect("attach vxlans");
        // Third idle port: the reverse unicast must be a single known
        // egress, not a flood, and the static source must not trigger a
        // FDB move (review 8289251789 B).
        bridge.attach_port(1, 3).expect("attach idle eth");
        bridge
            .register_port(1, 1, mac(0xEE))
            .expect("static dst on eth");

        const N: u32 = 512;
        for i in 1..=N {
            let src = mac_u16(i as u16);
            let inner = eth_frame(mac(0xEE), src, 0x0800, &[i as u8]);
            let outer = vxlan_outer(1, &inner);
            let in2 = bridge.receive(1, 2, &outer).expect("ingress vxlan");
            assert_eq!(in2.egress_ports, vec![1], "frame {i} egress eth");
            assert_eq!(
                bridge.recv_inner(1, 1).expect("drain eth"),
                Some(inner),
                "frame {i} byte-exact"
            );
        }
        let snap = bridge.debug_snapshot();
        assert_eq!(
            snap.dynamic_macs_per_port.get(&crate::l2_core::PortId(2)),
            Some(&N),
            "VXLAN port holds all {N} learned MACs (no 256 per-port cap)"
        );
        assert_eq!(snap.static_entries, 1, "one static dst");
        assert_eq!(
            snap.fdb_entries,
            N + 1,
            "global finite FDB holds 512+static"
        );

        // Reverse known unicast after the bulk learning: static Ethernet
        // source on port 1 -> a MAC learned on port 2. Port 3 is idle, so
        // the exact egress [2] proves a known single unicast with no move
        // of the destination and no flood.
        let back = eth_frame(mac_u16(100), mac(0xEE), 0x0800, &[0x5A]);
        let in1 = bridge.receive_inner(1, 1, &back).expect("reverse ingress");
        assert_eq!(
            in1.egress_ports,
            vec![2],
            "reverse known unicast is a single egress"
        );
        assert_eq!(
            bridge
                .debug_snapshot()
                .dynamic_macs_per_port
                .get(&crate::l2_core::PortId(1)),
            Some(&0),
            "static source must not move/create a dynamic entry on port 1"
        );
        assert_eq!(bridge.recv_inner(1, 2).expect("drain vxlan"), Some(back));
    }

    // C/B4: a unicast destination flooded to several ports must be reported
    // as DeliveredFlooded with the actual accepted copy count, not as a
    // single DeliveredLearned{to} (review 8284799896 B4).
    #[test]
    fn core_bridge_reports_flooded_unicast_accurately() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2, 3],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        for port in 1..=3 {
            bridge.attach_port(1, port).expect("attach");
        }
        let frame = eth_frame(mac(99), mac(1), 0x0800, &[7]);
        let in1 = bridge.receive_inner(1, 1, &frame).expect("ingress");
        assert_eq!(in1.egress_ports, vec![2, 3]);
        assert!(
            matches!(
                in1.outcome,
                PortForwardOutcome::DeliveredFlooded { recipients: 2 }
            ),
            "flooded unicast must report 2 recipients, got {:?}",
            in1.outcome
        );
        assert_eq!(
            bridge.recv_inner(1, 2).expect("drain 2"),
            Some(frame.clone())
        );
        assert_eq!(bridge.recv_inner(1, 3).expect("drain 3"), Some(frame));
        assert!(bridge.recv_inner(1, 2).expect("idle 2").is_none());
        assert!(bridge.recv_inner(1, 3).expect("idle 3").is_none());
    }

    // B1: one bridge-wide advance advances the shared clock once and expires
    // exactly the dynamic entries; a static pin survives 61 s.
    #[test]
    fn core_bridge_advance_once_keeps_static_and_expires_dynamic() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        bridge.attach_port(1, 1).expect("attach 1");
        bridge.attach_port(1, 2).expect("attach 2");
        bridge.register_port(1, 1, mac(1)).expect("static pin on 1");

        // Learn mac(2) dynamically on port 2 via a frame to the static pin.
        let learn = eth_frame(mac(1), mac(2), 0x0800, &[9]);
        let in2 = bridge.receive_inner(1, 2, &learn).expect("learn ingress");
        assert_eq!(in2.egress_ports, vec![1]);
        assert_eq!(
            bridge
                .debug_snapshot()
                .dynamic_macs_per_port
                .get(&crate::l2_core::PortId(2)),
            Some(&1),
            "mac(2) learned on port 2"
        );

        // 59 s is before the boundary; the next second reaches 60 s and
        // expires the entry. Static remains.
        let at59 = bridge.advance(59).expect("advance 59");
        assert_eq!(at59, 0, "59 s is still before the boundary");
        assert_eq!(
            bridge.debug_snapshot().dynamic_entries,
            1,
            "dynamic entry still live at 59 s"
        );
        let expired = bridge.advance(1).expect("advance 1");
        assert_eq!(expired, 1, "entry expires at the 60 s boundary");
        let snap = bridge.debug_snapshot();
        assert_eq!(snap.static_entries, 1, "static pin survived");
        assert_eq!(snap.dynamic_entries, 0, "dynamic entry expired");
        assert_eq!(snap.fdb_entries, 1, "only the static pin remains");
    }

    // C: partial queue fullness drops one port only while another port
    // accepts, with the real accepted/dropped basis (review
    // 8284799896 C). Port 2's per-port queue is filled to its finite bound;
    // a later frame to it is policy-allowed but queue-full, while a frame to
    // port 1's static pin is delivered on the other port.
    #[test]
    fn core_bridge_partial_queue_full_drops_one_port_only() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2, 3],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        for port in 1..=3 {
            bridge.attach_port(1, port).expect("attach");
        }
        bridge
            .register_port(1, 1, mac(0xE1))
            .expect("static E1 on 1");
        bridge
            .register_port(1, 2, mac(0xE2))
            .expect("static E2 on 2");

        // Fill port 2's per-port queue (256) without draining it.
        for i in 0..256u32 {
            let inner = eth_frame(mac(0xE2), mac_u16(0x1000 + i as u16), 0x0800, &[i as u8]);
            let in1 = bridge.receive_inner(1, 1, &inner).expect("fill ingress");
            assert_eq!(in1.egress_ports, vec![2], "fill {i} -> port 2");
        }
        assert_eq!(
            bridge.port_queued_frames(1, 2).expect("q2"),
            256,
            "port 2 queue full"
        );

        // A frame to the full port 2 is refused: the boundary reports no
        // accepted copies, and the outcome must say queue-full explicitly
        // (not unknown/policy), while a frame to port 1's static pin is
        // delivered on the other port.
        let drop = eth_frame(mac(0xE2), mac(0xE3), 0x0800, &[0xAA]);
        let in3 = bridge.receive_inner(1, 3, &drop).expect("drop ingress");
        assert!(
            in3.egress_ports.is_empty(),
            "no copy accepted on the full port, got {:?}",
            in3.egress_ports
        );
        assert!(
            matches!(in3.outcome, PortForwardOutcome::DroppedInboxFull),
            "queue-full must be explicit, got {:?}",
            in3.outcome
        );
        assert_eq!(
            bridge.port_queued_frames(1, 2).expect("q2b"),
            256,
            "no extra copy queued on the full port"
        );

        let ok = eth_frame(mac(0xE1), mac(0xE3), 0x0800, &[0xBB]);
        let in3b = bridge.receive_inner(1, 3, &ok).expect("ok ingress");
        assert_eq!(in3b.egress_ports, vec![1]);
        assert!(matches!(
            in3b.outcome,
            PortForwardOutcome::DeliveredLearned { to: 1 }
        ));
        assert_eq!(bridge.recv_inner(1, 1).expect("drain 1"), Some(ok));
    }

    // B: one flood frame split across a full and an empty port in the same
    // ingress, with the actual accepted/dropped copies and the core's one-shot
    // classification. The earlier fixture used separate known frames, so it
    // did not prove a same-flood partial accept/drop.
    #[test]
    fn core_bridge_same_flood_partial_accept_drop_and_classification() {
        let specs = [VniLinkSpec {
            vni: 1,
            segment: 1,
            link_ports: vec![1, 2, 3],
        }];
        let mut bridge = VniLinkBridge::new(&specs).expect("bridge");
        for port in 1..=3 {
            bridge.attach_port(1, port).expect("attach");
        }
        bridge
            .register_port(1, 1, mac(0xE1))
            .expect("static E1 on 1");
        bridge
            .register_port(1, 2, mac(0xE2))
            .expect("static E2 on 2");
        bridge
            .register_port(1, 3, mac(0xE3))
            .expect("static E3 on 3");

        // Fill port 2's per-port queue (256) with known unicast frames;
        // port 3 stays empty.
        for i in 0..256u32 {
            let inner = eth_frame(mac(0xE2), mac(0xE1), 0x0800, &[i as u8]);
            let in1 = bridge.receive_inner(1, 1, &inner).expect("fill ingress");
            assert_eq!(in1.egress_ports, vec![2], "fill {i} -> port 2");
            assert_eq!(in1.core_dropped_copies, 0, "fill {i} no drop");
        }
        assert_eq!(bridge.port_queued_frames(1, 2).expect("q2"), 256);

        // One unknown unicast flood: port 2 full (drop), port 3 empty
        // (accept). Same frame, same ingress.
        let flood = eth_frame(mac(0xEA), mac(0xFA), 0x0800, &[0x11]);
        let in2 = bridge.receive_inner(1, 1, &flood).expect("flood ingress");
        assert_eq!(in2.egress_ports, vec![3], "only the empty port accepts");
        assert_eq!(in2.core_dropped_copies, 1, "one queue-full copy refused");
        assert!(!in2.core_not_forwarded, "one copy was accepted");
        assert_eq!(in2.dst_class, Some(DstClass::UnknownUnicast));
        assert!(
            matches!(
                in2.outcome,
                PortForwardOutcome::DeliveredFlooded { recipients: 1 }
            ),
            "one-copy unknown unicast must not be DeliveredLearned, got {:?}",
            in2.outcome
        );

        // One broadcast on the same setup: group, actual accepted count 1
        // (not the policy-allowed 2), still one queue-full drop.
        let bc = eth_frame([0xff; 6], mac(0xFA), 0x0800, &[0x22]);
        let in3 = bridge.receive_inner(1, 1, &bc).expect("bc ingress");
        assert_eq!(in3.egress_ports, vec![3]);
        assert_eq!(in3.core_dropped_copies, 1);
        assert_eq!(in3.dst_class, Some(DstClass::Group));
        assert!(
            matches!(
                in3.outcome,
                PortForwardOutcome::Broadcasted { recipients: 1 }
            ),
            "broadcast recipients must be actual accepted copies, got {:?}",
            in3.outcome
        );

        // Dequeue exact: port 3 received the flood then the broadcast, in
        // order; port 2's queue is untouched.
        assert_eq!(bridge.recv_inner(1, 3).expect("drain flood"), Some(flood));
        assert_eq!(bridge.recv_inner(1, 3).expect("drain bc"), Some(bc));
        assert_eq!(bridge.port_queued_frames(1, 2).expect("q2b"), 256);
        assert_eq!(bridge.port_queued_frames(1, 3).expect("q3b"), 0);

        // Fill port 3 as well, then one flood to both full ports: no copy
        // accepted, two queue-full copies counted, explicit drop.
        for i in 0..256u32 {
            let inner = eth_frame(mac(0xE3), mac(0xE1), 0x0800, &[i as u8]);
            let in1 = bridge.receive_inner(1, 1, &inner).expect("fill3 ingress");
            assert_eq!(in1.egress_ports, vec![3], "fill3 {i} -> port 3");
        }
        assert_eq!(bridge.port_queued_frames(1, 3).expect("q3"), 256);
        let all_full = eth_frame(mac(0xEA), mac(0xFA), 0x0800, &[0x33]);
        let in4 = bridge
            .receive_inner(1, 1, &all_full)
            .expect("all full ingress");
        assert!(in4.egress_ports.is_empty(), "both ports full");
        assert_eq!(in4.core_dropped_copies, 2, "two queue-full copies");
        assert!(in4.core_not_forwarded, "no copy accepted");
        assert_eq!(in4.dst_class, Some(DstClass::UnknownUnicast));
        assert!(
            matches!(in4.outcome, PortForwardOutcome::DroppedInboxFull),
            "got {:?}",
            in4.outcome
        );
        assert_eq!(bridge.port_queued_frames(1, 2).expect("q2c"), 256);
        assert_eq!(bridge.port_queued_frames(1, 3).expect("q3c"), 256);
    }
}
