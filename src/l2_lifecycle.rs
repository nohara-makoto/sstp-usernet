//! Persistent L2 lifecycle owner (Phase 10a, unit 16, review 8141480242).
//!
//! One explicit managed configuration (VNI -> segment -> link ports plus one
//! fixed role per port) is held by a single owner for the lifetime of a
//! server run. The experimental/internal `[l2_lifecycle]` TOML table is the
//! only config source; it describes in-memory VNI/segment/port-role entries
//! only. `[network.vxlan]` is the L3 uplink and must not be mistaken for this
//! boundary. Default disabled (`None`); no config -> nothing generated.
//!
//! The owner adds no socket, listener, VTEP, TUN/TAP, router/NAT, or external
//! I/O. Registration, detach, and teardown reuse the existing
//! [`VniLinkBridge`] contracts (port FIFO, terminals, FDB, segment removal)
//! and release all queued frames/FDB entries through those paths.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::vxlan_link::{BridgeError, LinkBoundary, LinkIn, PortRole, VniLinkBridge, VniLinkSpec};

/// Explicit internal managed configuration for one L2 lifecycle.
///
/// Not part of the SSTP product TOML schema: the experimental/internal
/// `[l2_lifecycle]` section is the config surface and is resolved into this
/// spec by `config::resolve_l2_lifecycle`; `check-config`/`init` never build
/// it. Absent means disabled. Product `[network.vxlan]` (L3) is
/// intentionally not converted into this spec.
#[derive(Debug, Clone)]
pub struct L2LifecycleSpec {
    links: Vec<VniLinkSpec>,
    roles: BTreeMap<u32, BTreeMap<u32, PortRole>>,
    /// Explicit administrator-allowed terminal MACs per (VNI, port), in
    /// configuration order. Empty for a port means it is not registered and
    /// not delivered (existing behavior). These are static initial
    /// registrations, distinct from dynamic FDB learning.
    terminals: BTreeMap<(u32, u32), Vec<crate::l2::Mac>>,
    /// Explicitly attached ports without a static terminal (a VXLAN peer
    /// that must learn dynamically and stay authorized). A port with no
    /// terminal entry is not attached at all in the old structure; this set
    /// is the explicit attachment contract for such ports. It must name a
    /// link port and never enables an undeclared port.
    attachments: BTreeSet<(u32, u32)>,
}

impl L2LifecycleSpec {
    /// Build and validate the explicit link/port-role table.
    ///
    /// Rejects empty links, a VNI without exact role coverage (missing or
    /// extra port entries), and duplicates/conflicts/port caps that the
    /// bridge rejects. Validation happens before any segment exists.
    pub fn new(
        links: Vec<VniLinkSpec>,
        roles: BTreeMap<u32, BTreeMap<u32, PortRole>>,
    ) -> Result<Self, L2LifecycleError> {
        Self::new_with_terminals(links, roles, BTreeMap::new())
    }

    /// Build and validate the explicit link/port-role table plus explicit
    /// initial terminal MACs per port.
    ///
    /// Rejects the same conditions as [`L2LifecycleSpec::new`], plus a
    /// terminal for a VNI/port that is not in the link table. MAC validity,
    /// ownership/uniqueness and the port cap are enforced by the existing
    /// bridge registration when the owner is built (fail closed); the spec
    /// only checks table references so a config error is reported before any
    /// owner exists.
    pub fn new_with_terminals(
        links: Vec<VniLinkSpec>,
        roles: BTreeMap<u32, BTreeMap<u32, PortRole>>,
        terminals: BTreeMap<(u32, u32), Vec<crate::l2::Mac>>,
    ) -> Result<Self, L2LifecycleError> {
        Self::new_with_terminals_and_attachments(links, roles, terminals, BTreeSet::new())
    }

    /// Build and validate the explicit link/port-role table, initial terminal
    /// MACs per port, and explicitly attached ports without a static terminal.
    ///
    /// [`L2LifecycleSpec::new_with_terminals`] is the no-extra-attachments
    /// form. Attachments must name a declared link port; they are attached
    /// before any terminal registration and do not create static FDB pins.
    pub fn new_with_terminals_and_attachments(
        links: Vec<VniLinkSpec>,
        roles: BTreeMap<u32, BTreeMap<u32, PortRole>>,
        terminals: BTreeMap<(u32, u32), Vec<crate::l2::Mac>>,
        attachments: BTreeSet<(u32, u32)>,
    ) -> Result<Self, L2LifecycleError> {
        if links.is_empty() {
            return Err(L2LifecycleError::Empty);
        }
        for spec in &links {
            let link_roles = roles.get(&spec.vni).ok_or(L2LifecycleError::RoleCoverage)?;
            // Equal length plus every link port present implies no extras.
            if link_roles.len() != spec.link_ports.len()
                || spec
                    .link_ports
                    .iter()
                    .any(|port| !link_roles.contains_key(port))
            {
                return Err(L2LifecycleError::RoleCoverage);
            }
        }
        // A role entry for a VNI with no link would be retained by the owner
        // forever (unit-16 defect): reject the surplus instead of keeping it.
        let link_vnis: BTreeSet<u32> = links.iter().map(|spec| spec.vni).collect();
        if roles.keys().any(|vni| !link_vnis.contains(vni)) {
            return Err(L2LifecycleError::SurplusVni);
        }
        // Every terminal must name a declared VNI/port; reject at build time
        // (no owner/partial registration) instead of failing later.
        for (vni, port) in terminals.keys() {
            let known = links
                .iter()
                .find(|spec| spec.vni == *vni)
                .map(|spec| spec.link_ports.contains(port))
                .unwrap_or(false);
            if !known {
                return Err(L2LifecycleError::UnknownTerminalPort);
            }
        }
        // Every explicit attachment must name a declared link port; an
        // undeclared port must never be attached implicitly.
        for (vni, port) in &attachments {
            let known = links
                .iter()
                .find(|spec| spec.vni == *vni)
                .map(|spec| spec.link_ports.contains(port))
                .unwrap_or(false);
            if !known {
                return Err(L2LifecycleError::UnknownAttachmentPort);
            }
        }
        // Validate the bridge table (duplicate VNI/segment/port, caps) before
        // the owner is constructed; the temporary bridge is dropped.
        let bridge = VniLinkBridge::new(&links).map_err(L2LifecycleError::Bridge)?;
        drop(bridge);
        Ok(Self {
            links,
            roles,
            terminals,
            attachments,
        })
    }

    /// The explicitly attached ports without a static terminal, in sorted
    /// order. The owner attaches these before terminal registration; a port
    /// with terminals is attached by its registration instead.
    pub fn attachments(&self) -> &BTreeSet<(u32, u32)> {
        &self.attachments
    }

    /// The explicit initial terminal MACs per (VNI, port), in config order.
    /// Empty for a port means it is not registered and not delivered.
    pub fn terminals(&self) -> &BTreeMap<(u32, u32), Vec<crate::l2::Mac>> {
        &self.terminals
    }

    /// The explicit links, in table order.
    pub fn links(&self) -> &[VniLinkSpec] {
        &self.links
    }
}

/// Errors of the explicit L2 lifecycle construction. All are configuration
/// violations or invariant checks; none is a silent fallback to another mode.
#[derive(Debug)]
pub enum L2LifecycleError {
    /// The spec has no links.
    Empty,
    /// A link's port roles do not cover exactly its explicit ports once.
    RoleCoverage,
    /// The role table contains a VNI with no link entry (surplus), which the
    /// owner would retain forever.
    SurplusVni,
    /// A terminal MAC entry references a VNI/port that is not in the link
    /// table; rejected when the spec is built so no partial owner exists.
    UnknownTerminalPort,
    /// An explicit attachment references a VNI/port that is not in the link
    /// table; rejected when the spec is built so no partial owner exists.
    UnknownAttachmentPort,
    /// The VNI is not in the explicit link table.
    UnknownVni,
    /// The bridge rejected the link table (duplicate VNI/segment/port, too
    /// many ports, and so on).
    Bridge(BridgeError),
}

impl fmt::Display for L2LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            L2LifecycleError::Empty => f.write_str("L2 lifecycle spec has no links"),
            L2LifecycleError::RoleCoverage => {
                f.write_str("L2 lifecycle port roles do not cover a link's ports exactly once")
            }
            L2LifecycleError::SurplusVni => {
                f.write_str("L2 lifecycle role table contains a VNI with no link entry")
            }
            L2LifecycleError::UnknownTerminalPort => {
                f.write_str("L2 lifecycle terminal references an unknown VNI/port")
            }
            L2LifecycleError::UnknownAttachmentPort => {
                f.write_str("L2 lifecycle attachment references an unknown VNI/port")
            }
            L2LifecycleError::Bridge(e) => write!(f, "L2 link table rejected: {e:?}"),
            L2LifecycleError::UnknownVni => {
                f.write_str("L2 lifecycle VNI is not in the explicit table")
            }
        }
    }
}

impl std::error::Error for L2LifecycleError {}

/// Result of closing an L2 lifecycle: how much was released through the
/// existing bridge teardown paths, and the invariant check that no segment
/// remains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct L2LifecycleRelease {
    /// Links successfully removed.
    pub links_removed: usize,
    /// Segments still present after teardown (must be 0 for a full close).
    pub segments_remaining: usize,
    /// Frames queued in the segments before teardown (all released with the
    /// ports/segments; this is an observation, not a post-close count).
    pub queued_frames_released: usize,
}

/// Persistent owner of one explicit L2 lifecycle. Holds the bridge and the
/// fixed per-port role map together; the role table is never chosen per call
/// and is never rebuilt from the other layer's configuration.
pub struct L2Lifecycle {
    bridge: VniLinkBridge,
    roles: BTreeMap<u32, BTreeMap<u32, PortRole>>,
}

impl L2Lifecycle {
    /// Build the owner from an already validated spec (constructor validates
    /// before any segment exists).
    pub fn new(spec: L2LifecycleSpec) -> Result<Self, L2LifecycleError> {
        let bridge = VniLinkBridge::new(&spec.links).map_err(L2LifecycleError::Bridge)?;
        Ok(Self {
            bridge,
            roles: spec.roles,
        })
    }

    /// The owner is enabled when it exists; `None` means disabled/no config.
    pub fn is_enabled(&self) -> bool {
        true
    }

    /// Number of explicit links (VNI/segment/port-table entries).
    pub fn link_count(&self) -> usize {
        self.bridge.link_count()
    }

    /// Number of L2 segments (one per link).
    pub fn segment_count(&self) -> usize {
        self.bridge.segment_count()
    }

    /// The explicit mapping for a VNI, if present.
    pub fn link_spec(&self, vni: u32) -> Option<VniLinkSpec> {
        self.bridge.link_spec(vni)
    }

    /// Read-only snapshot of all explicit links (unit 24 runtime adapter).
    pub fn link_specs(&self) -> Vec<VniLinkSpec> {
        self.bridge.link_specs()
    }

    /// The fixed role of a link port, if it belongs to this lifecycle.
    pub fn role(&self, vni: u32, port: u32) -> Option<PortRole> {
        self.roles.get(&vni).and_then(|map| map.get(&port)).copied()
    }

    /// A per-call boundary view over this owner's persistent bridge and role
    /// table. The owner, not the call, supplies the roles and the mapping.
    fn boundary(&mut self, vni: u32) -> Result<LinkBoundary<'_>, L2LifecycleError> {
        if self.bridge.link_spec(vni).is_none() {
            return Err(L2LifecycleError::UnknownVni);
        }
        let link_roles = self.roles.get(&vni).ok_or(L2LifecycleError::RoleCoverage)?;
        let roles: Vec<(u32, PortRole)> = link_roles.iter().map(|(&p, &r)| (p, r)).collect();
        LinkBoundary::new(&mut self.bridge, vni, &roles).map_err(L2LifecycleError::Bridge)
    }

    /// Ingress from an ordinary local Ethernet link on an Ethernet port.
    pub fn receive_ethernet(
        &mut self,
        vni: u32,
        ingress_port: u32,
        frame: &[u8],
    ) -> Result<LinkIn, L2LifecycleError> {
        self.boundary(vni)?
            .receive_ethernet(ingress_port, frame)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Ingress from the fixed managed VXLAN underlay on a VXLAN port.
    pub fn receive_vxlans(
        &mut self,
        vni: u32,
        ingress_port: u32,
        outer: &[u8],
    ) -> Result<LinkIn, L2LifecycleError> {
        self.boundary(vni)?
            .receive_vxlans(ingress_port, outer)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Egress to an ordinary local Ethernet link: pop one plain frame.
    pub fn send_ethernet(
        &mut self,
        vni: u32,
        egress_port: u32,
    ) -> Result<Option<Vec<u8>>, L2LifecycleError> {
        self.boundary(vni)?
            .send_ethernet(egress_port)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Egress to the fixed managed VXLAN underlay: pop one frame and
    /// re-encapsulate it with the link VNI.
    pub fn send_vxlans(
        &mut self,
        vni: u32,
        egress_port: u32,
    ) -> Result<Option<Vec<u8>>, L2LifecycleError> {
        self.boundary(vni)?
            .send_vxlans(egress_port)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Register a terminal behind a link port (existing bridge contract).
    pub fn register_port(
        &mut self,
        vni: u32,
        port: u32,
        mac: crate::l2::Mac,
    ) -> Result<(), L2LifecycleError> {
        self.bridge
            .register_port(vni, port, mac)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Add a terminal behind an already registered link port.
    pub fn add_terminal(
        &mut self,
        vni: u32,
        port: u32,
        mac: crate::l2::Mac,
    ) -> Result<(), L2LifecycleError> {
        self.bridge
            .add_terminal(vni, port, mac)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Attach a link port without a static terminal entry: the port learns
    /// source MACs dynamically and has no static delivery pin. Use this for
    /// learning-only ports; explicit terminals that must be reachable without
    /// a prior frame use `register_port`/`add_terminal` instead.
    pub fn attach_port(&mut self, vni: u32, port: u32) -> Result<(), L2LifecycleError> {
        self.bridge
            .attach_port(vni, port)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Normal leave of one link port, releasing terminals, ownership, FDB
    /// entries and the port FIFO together (existing `unregister` contract).
    pub fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), L2LifecycleError> {
        self.bridge
            .detach_port(vni, port)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Normal leave of the whole link: removes the segment and mapping and
    /// drops the fixed role entry, so a removed VNI no longer answers
    /// `role`/`link_spec` and cannot linger in the role table. Other links
    /// and their roles are untouched.
    pub fn remove_link(&mut self, vni: u32) -> Result<(), L2LifecycleError> {
        self.bridge
            .remove_link(vni)
            .map_err(L2LifecycleError::Bridge)?;
        // Keep the role table aligned with the bridge's link table (unit-16
        // defect): the removed VNI must not keep answering with a stale role.
        self.roles.remove(&vni);
        Ok(())
    }

    /// Advance the whole lifecycle's shared virtual time once and expire FDB
    /// entries across every link; returns the total expired entries. Drivers
    /// call this once per elapsed interval, never once per VNI (per-VNI calls
    /// would age entries out early).
    pub fn advance(&mut self, delta_secs: u64) -> Result<usize, L2LifecycleError> {
        self.bridge
            .advance(delta_secs)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Frames queued in the link's segment (terminals + port FIFOs).
    pub fn segment_queued_frames(&mut self, vni: u32) -> Result<usize, L2LifecycleError> {
        self.bridge
            .segment_queued_frames(vni)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Frames queued on one link port's unit-12 port FIFO.
    pub fn port_queued_frames(&mut self, vni: u32, port: u32) -> Result<usize, L2LifecycleError> {
        self.bridge
            .port_queued_frames(vni, port)
            .map_err(L2LifecycleError::Bridge)
    }

    /// Release every link/port through the existing detach/remove paths and
    /// report what was released plus the invariant that no segment remains.
    /// Consumes the owner; there is no way to use a closed lifecycle.
    pub fn close(mut self) -> L2LifecycleRelease {
        let specs = self.bridge.link_specs();
        let queued_before: usize = specs
            .iter()
            .map(|spec| self.bridge.segment_queued_frames(spec.vni).unwrap_or(0))
            .sum();
        let mut links_removed = 0usize;
        for spec in &specs {
            for &port in &spec.link_ports {
                // Release the port FIFO/terminals/FDB first (existing
                // unregister contract), then drop the segment (existing
                // remove_segment contract).
                let _ = self.detach_port(spec.vni, port);
            }
            if self.remove_link(spec.vni).is_ok() {
                links_removed += 1;
            }
        }
        let segments_remaining = self.bridge.segment_count();
        L2LifecycleRelease {
            links_removed,
            segments_remaining,
            queued_frames_released: queued_before,
        }
    }
}

/// Owner of an optional L2 lifecycle for one server run.
///
/// `None` spec = default disabled (nothing generated, no bridge/socket).
/// `Some(spec)` builds exactly one owner and fails closed on an invalid
/// explicit spec; the caller must not retry with another mode.
pub struct L2Owner {
    lifecycle: Option<L2Lifecycle>,
}

impl L2Owner {
    pub fn new(spec: Option<L2LifecycleSpec>) -> Result<Self, L2LifecycleError> {
        let Some(spec) = spec else {
            return Ok(Self { lifecycle: None });
        };
        let terminals = spec.terminals().clone();
        let attachments: Vec<(u32, u32)> = spec
            .attachments()
            .iter()
            .copied()
            // A port with terminals is attached by its registration; only
            // static-free ports need the explicit attachment here.
            .filter(|(vni, port)| !terminals.contains_key(&(*vni, *port)))
            .collect();
        let mut lifecycle = L2Lifecycle::new(spec)?;
        for (vni, port) in attachments {
            lifecycle.attach_port(vni, port)?;
        }
        for ((vni, port), macs) in &terminals {
            for (index, mac) in macs.iter().enumerate() {
                let result = if index == 0 {
                    lifecycle.register_port(*vni, *port, *mac)
                } else {
                    lifecycle.add_terminal(*vni, *port, *mac)
                };
                // Fail closed: drop the partial lifecycle (no sockets) and
                // surface the configuration error.
                result?;
            }
        }
        Ok(Self {
            lifecycle: Some(lifecycle),
        })
    }

    /// Whether this run holds an explicit L2 lifecycle.
    pub fn is_enabled(&self) -> bool {
        self.lifecycle.is_some()
    }

    /// The owned lifecycle, if enabled.
    pub fn lifecycle(&self) -> Option<&L2Lifecycle> {
        self.lifecycle.as_ref()
    }

    /// The owned lifecycle mutably, if enabled (tests/lifecycle setup).
    pub fn lifecycle_mut(&mut self) -> Option<&mut L2Lifecycle> {
        self.lifecycle.as_mut()
    }

    /// Release the lifecycle (if any) through the existing teardown paths.
    /// Returns `None` when disabled or already closed.
    pub fn close(&mut self) -> Option<L2LifecycleRelease> {
        self.lifecycle.take().map(|lifecycle| lifecycle.close())
    }
}

/// Build the optional lifecycle owner for one server run.
///
/// `None` = default disabled (no bridge/socket/task); `Some(spec)` builds
/// exactly one owner or fails closed. `run_on_managed` uses this with
/// `cfg.l2_lifecycle_spec`, which the experimental `[l2_lifecycle]` TOML
/// table resolves (or `None` when absent); a test may also pass a spec
/// directly.
pub fn owner_for_run(spec: Option<L2LifecycleSpec>) -> Result<L2Owner, String> {
    L2Owner::new(spec).map_err(|e| format!("l2 lifecycle: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::l2::{Mac, PortForwardOutcome};
    use crate::vxlan::{build_packet, parse_packet, ETHERTYPE_IPV4, ETH_LEN};

    const MAC_A: Mac = [0x02, 0, 0, 0, 0, 0x01];
    const MAC_B: Mac = [0x02, 0, 0, 0, 0, 0x02];
    const MAC_D: Mac = [0x02, 0, 0, 0, 0, 0x04];
    const BROADCAST_MAC: Mac = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

    /// Fixed 46-byte payload: header + payload = 60 bytes (the usual
    /// minimum Ethernet II frame size). Contents are arbitrary fixed bytes;
    /// no inner-packet validity is implied or checked at L2.
    const PAYLOAD: [u8; 46] = [0x5A; 46];
    const PAYLOAD_2: [u8; 46] = [0xA5; 46];
    const PAYLOAD_3: [u8; 46] = [0x3C; 46];

    fn eth_frame(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(ETH_LEN + payload.len());
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&src);
        frame.extend_from_slice(&ethertype.to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn spec_mixed(vni: u32, roles: &[(u32, PortRole)]) -> L2LifecycleSpec {
        let link = VniLinkSpec {
            vni,
            segment: vni,
            link_ports: roles.iter().map(|(port, _)| *port).collect(),
        };
        let mut per_port = BTreeMap::new();
        for &(port, role) in roles {
            per_port.insert(port, role);
        }
        let mut roles = BTreeMap::new();
        roles.insert(vni, per_port);
        L2LifecycleSpec::new(vec![link], roles).expect("valid explicit spec")
    }

    fn inner_bytes(parsed: &crate::vxlan::ParsedPacket) -> Vec<u8> {
        let mut out = Vec::with_capacity(ETH_LEN + parsed.payload.len());
        out.extend_from_slice(&parsed.dst_mac);
        out.extend_from_slice(&parsed.src_mac);
        out.extend_from_slice(&parsed.ethertype.to_be_bytes());
        out.extend_from_slice(&parsed.payload);
        out
    }

    // Unit 16 (review 8141480242): default is disabled and an enabled L3
    // `[network.vxlan]` config must not create an L2 lifecycle owner. In-memory
    // config resolution only: no socket, listener, or external I/O.
    #[test]
    fn l2_lifecycle_default_disabled_and_l3_config_does_not_create_it() {
        let mut owner = L2Owner::new(None).expect("disabled default");
        assert!(!owner.is_enabled());
        assert!(owner.close().is_none());

        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-l2life-{}-{}", std::process::id(), id));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        let cfg_toml = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true

[network.vxlan]
enabled = true
bind = "0.0.0.0:4789"
peer = "192.0.2.20:4789"
vni = 100
link_cidr = "172.31.255.0/30"
local_ip = "172.31.255.1"
local_mac = "02:00:00:00:00:01"
gateway_ip = "172.31.255.2"
gateway_mac = "02:00:00:00:00:02"
routes = ["10.20.0.0/16"]
underlay_mtu = 1500
"#;
        std::fs::write(&path, cfg_toml).expect("write config");
        let resolved = crate::config::ResolvedConfig::load(&path).expect("config resolves");
        assert!(resolved.vxlan.is_some(), "L3 uplink is present");
        assert!(
            resolved.l2_lifecycle_spec.is_none(),
            "L3 config must not be interpreted as an L2 lifecycle"
        );
        let owner = L2Owner::new(resolved.l2_lifecycle_spec.clone()).expect("owner from None");
        assert!(!owner.is_enabled());
    }

    // Unit 16: one explicit owner holds the link/role table and carries
    // Ethernet<->Ethernet, Ethernet<->VXLAN, and VXLAN<->Ethernet normal
    // traffic with one copy per egress port, byte exact, FIFO drained. No
    // socket/VTEP/NIC/TUN/product data path.
    #[test]
    fn l2_lifecycle_explicit_owner_mixed_roles_data_pass() {
        let mut owner = L2Owner::new(Some(spec_mixed(
            100,
            &[
                (1, PortRole::Ethernet),
                (2, PortRole::Ethernet),
                (3, PortRole::Vxlans),
            ],
        )))
        .expect("explicit owner");
        assert!(owner.is_enabled());
        {
            let l2 = owner.lifecycle_mut().expect("one owner");
            assert_eq!(l2.link_count(), 1);
            assert_eq!(l2.segment_count(), 1);
            assert_eq!(l2.role(100, 1), Some(PortRole::Ethernet));
            assert_eq!(l2.role(100, 3), Some(PortRole::Vxlans));
            l2.register_port(100, 1, MAC_A).expect("A");
            l2.register_port(100, 2, MAC_B).expect("B");
            l2.register_port(100, 3, MAC_D).expect("D");

            // Learn the ports with a normal broadcast first (port-delivery
            // forwards via live FDB, not ownership), then B->A unicast to
            // learn B before the A->B data exchange.
            let bc0 = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_bc0 = l2.receive_ethernet(100, 1, &bc0).expect("bc0");
            assert_eq!(in_bc0.egress_ports, vec![2, 3]);
            let _ = l2.send_ethernet(100, 2).expect("drain bc0 eth");
            let _ = l2.send_vxlans(100, 3).expect("drain bc0 vxlans");
            let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_learn = l2.receive_ethernet(100, 2, &learn).expect("learn");
            assert_eq!(in_learn.egress_ports, vec![1]);
            let _ = l2.send_ethernet(100, 1).expect("drain learn");

            // Ethernet A -> Ethernet B: one unicast, byte exact.
            let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            let in1 = l2.receive_ethernet(100, 1, &frame).expect("ingress eth");
            assert!(matches!(
                in1.outcome,
                PortForwardOutcome::DeliveredLearned { to: 2 }
            ));
            assert_eq!(in1.egress_ports, vec![2]);
            assert_eq!(
                l2.send_ethernet(100, 2).expect("egress eth"),
                Some(frame.clone())
            );

            // Ethernet broadcast: one copy per other registered port
            // (not per terminal behind a port).
            let bcast = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
            let in2 = l2.receive_ethernet(100, 1, &bcast).expect("ingress bc");
            assert_eq!(in2.egress_ports, vec![2, 3]);
            assert_eq!(
                l2.send_ethernet(100, 2).expect("egress bc eth"),
                Some(bcast.clone())
            );
            let recap = l2
                .send_vxlans(100, 3)
                .expect("egress bc vxlans")
                .expect("recap");
            let parsed = parse_packet(&recap, 100).expect("parse recap");
            assert_eq!(inner_bytes(&parsed), bcast);

            // VXLAN D -> Ethernet B (reverse direction; B is behind port2).
            let outer = build_packet(100, MAC_D, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in3 = l2.receive_vxlans(100, 3, &outer).expect("ingress vxlans");
            assert_eq!(in3.egress_ports, vec![2]);
            let expected = eth_frame(MAC_B, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_3);
            assert_eq!(
                l2.send_ethernet(100, 2).expect("egress reverse"),
                Some(expected)
            );

            assert_eq!(l2.segment_queued_frames(100).expect("queued"), 0);
            assert_eq!(l2.port_queued_frames(100, 2).expect("port q"), 0);
        }
    }

    // Unit 16: normal detach with a queued frame releases the port FIFO,
    // terminal, and FDB (no stale delivery), and close releases the remaining
    // link/segment; the release report leaves no segment. In-memory only.
    #[test]
    fn l2_lifecycle_detach_release_and_close_frees_queues() {
        // Detach while a frame is queued on port2.
        let mut owner = L2Owner::new(Some(spec_mixed(
            200,
            &[(1, PortRole::Ethernet), (2, PortRole::Ethernet)],
        )))
        .expect("owner");
        {
            let l2 = owner.lifecycle_mut().expect("owner");
            l2.register_port(200, 1, MAC_A).expect("A");
            l2.register_port(200, 2, MAC_B).expect("B");
            // Learn the ports with a normal broadcast, then B->A unicast
            // (live FDB) before the queued A->B frame.
            let bc0 = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_bc0 = l2.receive_ethernet(200, 1, &bc0).expect("bc0");
            assert_eq!(in_bc0.egress_ports, vec![2]);
            let _ = l2.send_ethernet(200, 2).expect("drain bc0");
            let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_learn = l2.receive_ethernet(200, 2, &learn).expect("learn");
            assert_eq!(in_learn.egress_ports, vec![1]);
            let _ = l2.send_ethernet(200, 1).expect("drain learn");
            let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            let in1 = l2.receive_ethernet(200, 1, &frame).expect("ingress");
            assert_eq!(in1.egress_ports, vec![2]);
            assert_eq!(l2.port_queued_frames(200, 2).expect("q"), 1);

            l2.detach_port(200, 2).expect("detach");
            assert_eq!(l2.port_queued_frames(200, 2).expect("q"), 0);
            let after = l2
                .receive_ethernet(200, 1, &frame)
                .expect("ingress after detach");
            assert!(matches!(after.outcome, PortForwardOutcome::DroppedUnknown));
            assert!(after.inner.is_none());
            assert_eq!(l2.segment_queued_frames(200).expect("q"), 0);
        }
        let rel = owner.close().expect("enabled");
        assert_eq!(rel.links_removed, 1);
        assert_eq!(rel.segments_remaining, 0);
        assert_eq!(rel.queued_frames_released, 0);
        assert!(!owner.is_enabled());
        assert!(owner.close().is_none());

        // Close while a frame is still queued: release reports it and no
        // segment remains.
        let mut owner = L2Owner::new(Some(spec_mixed(
            300,
            &[(1, PortRole::Ethernet), (2, PortRole::Ethernet)],
        )))
        .expect("owner");
        {
            let l2 = owner.lifecycle_mut().expect("owner");
            l2.register_port(300, 1, MAC_A).expect("A");
            l2.register_port(300, 2, MAC_B).expect("B");
            // Learn the ports (broadcast, then B->A unicast) before the
            // queued A->B frame, as in the detach case.
            let bc0 = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_bc0 = l2.receive_ethernet(300, 1, &bc0).expect("bc0");
            assert_eq!(in_bc0.egress_ports, vec![2]);
            let _ = l2.send_ethernet(300, 2).expect("drain bc0");
            let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_learn = l2.receive_ethernet(300, 2, &learn).expect("learn");
            assert_eq!(in_learn.egress_ports, vec![1]);
            let _ = l2.send_ethernet(300, 1).expect("drain learn");
            let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            l2.receive_ethernet(300, 1, &frame).expect("ingress");
            assert_eq!(l2.segment_queued_frames(300).expect("q"), 1);
        }
        let rel = owner.close().expect("enabled");
        assert_eq!(rel.links_removed, 1);
        assert_eq!(rel.segments_remaining, 0);
        assert_eq!(rel.queued_frames_released, 1);
        assert!(!owner.is_enabled());
    }

    // Unit 16: an explicit spec that is not exactly valid fails closed
    // (no owner, no fallback). Invalid link tables and role coverage are
    // rejected before any segment exists.
    #[test]
    fn l2_lifecycle_invalid_spec_fails_closed() {
        assert!(matches!(
            L2LifecycleSpec::new(vec![], BTreeMap::new()),
            Err(L2LifecycleError::Empty)
        ));

        // Missing role for one explicit port.
        let link = VniLinkSpec {
            vni: 100,
            segment: 100,
            link_ports: vec![1, 2],
        };
        let mut per_port = BTreeMap::new();
        per_port.insert(1, PortRole::Ethernet);
        let mut roles = BTreeMap::new();
        roles.insert(100, per_port);
        assert!(matches!(
            L2LifecycleSpec::new(vec![link.clone()], roles),
            Err(L2LifecycleError::RoleCoverage)
        ));

        // Duplicate VNI across links (same role table otherwise): the bridge
        // must reject before the owner exists.
        let link_dup1 = VniLinkSpec {
            vni: 100,
            segment: 100,
            link_ports: vec![1, 2],
        };
        let link_dup2 = VniLinkSpec {
            vni: 100,
            segment: 101,
            link_ports: vec![1, 2],
        };
        let mut per_port = BTreeMap::new();
        per_port.insert(1, PortRole::Ethernet);
        per_port.insert(2, PortRole::Ethernet);
        let mut roles = BTreeMap::new();
        roles.insert(100, per_port);
        assert!(matches!(
            L2LifecycleSpec::new(vec![link_dup1.clone(), link_dup2.clone()], roles.clone()),
            Err(L2LifecycleError::Bridge(BridgeError::DuplicateVni))
        ));

        // L2Owner fails closed on an invalid spec and never substitutes a
        // default/bridge-only mode.
        let invalid = L2LifecycleSpec {
            links: vec![link_dup1, link_dup2],
            roles,
            terminals: BTreeMap::new(),
            attachments: BTreeSet::new(),
        };
        assert!(L2Owner::new(Some(invalid)).is_err());
        assert!(!L2Owner::new(None).expect("disabled").is_enabled());
    }

    // Unit 16: the exact run-path helper is disabled for None and builds one
    // owner for an explicit spec; teardown leaves no segment.
    #[test]
    fn l2_lifecycle_run_owner_none_disabled_explicit_ok() {
        assert!(!owner_for_run(None).expect("disabled").is_enabled());
        let mut owner = owner_for_run(Some(spec_mixed(
            400,
            &[(1, PortRole::Ethernet), (2, PortRole::Ethernet)],
        )))
        .expect("explicit run owner");
        assert!(owner.is_enabled());
        let rel = owner.close().expect("enabled");
        assert_eq!(rel.links_removed, 1);
        assert_eq!(rel.segments_remaining, 0);
    }

    /// Base config for the experimental L2 lifecycle fixtures: in-memory
    /// entries only, no socket/listener/VTEP/TUN/external I/O.
    fn l2_lifecycle_config_toml(l2_block: &str) -> String {
        format!(
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true
{l2_block}"#
        )
    }

    const L2_LIFECYCLE_TWO_VNI: &str = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"

[[l2_lifecycle.links]]
vni = 200
segment = 200
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 4
role = "vxlans"
"#;

    // Unit 23 (review 8146130672): the actual config loader turns the
    // experimental `[l2_lifecycle]` table into the run's L2 owner, and the
    // in-memory Ethernet/VXLAN paths run through it for two VNIs with byte
    // exact traffic, VNI separation, remove_link role cleanup, and a full
    // close with no segment left. No socket/listener/VTEP/TUN/external I/O.
    #[test]
    fn l2_lifecycle_config_two_vni_round_trip_separation_remove_link_close() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-l2cfg-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, l2_lifecycle_config_toml(L2_LIFECYCLE_TWO_VNI))
            .expect("write config");
        let resolved = crate::config::ResolvedConfig::load(&path).expect("config resolves");
        let spec = resolved
            .l2_lifecycle_spec
            .expect("explicit [l2_lifecycle] spec");
        assert_eq!(spec.links().len(), 2);
        let mut owner = owner_for_run(Some(spec)).expect("owner from config");
        assert!(owner.is_enabled());

        const MAC_C: Mac = [0x02, 0, 0, 0, 0, 0x03];
        {
            let l2 = owner.lifecycle_mut().expect("one owner");
            assert_eq!(l2.link_count(), 2);
            assert_eq!(l2.segment_count(), 2);
            assert_eq!(l2.role(100, 1), Some(PortRole::Ethernet));
            assert_eq!(l2.role(200, 4), Some(PortRole::Vxlans));

            // VNI 100: Ethernet A (port 1) -> Ethernet B (port 2), byte exact.
            l2.register_port(100, 1, MAC_A).expect("A");
            l2.register_port(100, 2, MAC_B).expect("B");
            let bc0 = eth_frame(BROADCAST_MAC, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_bc0 = l2.receive_ethernet(100, 1, &bc0).expect("bc0");
            assert_eq!(in_bc0.egress_ports, vec![2]);
            let _ = l2.send_ethernet(100, 2).expect("drain bc0");
            let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_3);
            let in_learn = l2.receive_ethernet(100, 2, &learn).expect("learn");
            assert_eq!(in_learn.egress_ports, vec![1]);
            let _ = l2.send_ethernet(100, 1).expect("drain learn");

            let frame = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
            let in1 = l2.receive_ethernet(100, 1, &frame).expect("ingress 100");
            assert_eq!(in1.egress_ports, vec![2]);
            assert_eq!(
                l2.send_ethernet(100, 2).expect("egress 100"),
                Some(frame.clone())
            );

            // VNI 200: Ethernet C (port 3) -> VXLAN port 4 (re-encapsulated).
            l2.register_port(200, 3, MAC_C).expect("C");
            l2.register_port(200, 4, MAC_D).expect("D");
            let bc1 = eth_frame(BROADCAST_MAC, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
            let in_bc1 = l2.receive_ethernet(200, 3, &bc1).expect("bc1");
            assert_eq!(in_bc1.egress_ports, vec![4]);
            let recap = l2
                .send_vxlans(200, 4)
                .expect("egress 200 vxlans")
                .expect("recap");
            let parsed = parse_packet(&recap, 200).expect("parse recap");
            assert_eq!(inner_bytes(&parsed), bc1);
            assert_eq!(l2.segment_queued_frames(100).expect("100 q"), 0);

            // VNI 200: VXLAN port 4 -> Ethernet C (decapsulated).
            let outer = build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
            let in2 = l2
                .receive_vxlans(200, 4, &outer)
                .expect("ingress 200 vxlans");
            assert_eq!(in2.egress_ports, vec![3]);
            let expected = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD_2);
            assert_eq!(
                l2.send_ethernet(200, 3).expect("egress 200 eth"),
                Some(expected)
            );

            // Separation: no frame left in either segment or the VXLAN port.
            assert_eq!(l2.segment_queued_frames(100).expect("100 q"), 0);
            assert_eq!(l2.segment_queued_frames(200).expect("200 q"), 0);
            assert_eq!(l2.port_queued_frames(200, 4).expect("port q"), 0);
        }

        // Remove VNI 100: its role entries must be gone (unit-16 defect), the
        // bridge loses the link, and VNI 200 keeps working.
        {
            let l2 = owner.lifecycle_mut().expect("owner");
            l2.remove_link(100).expect("remove 100");
            assert_eq!(l2.link_count(), 1);
            assert_eq!(l2.segment_count(), 1);
            assert_eq!(l2.role(100, 1), None, "removed VNI must have no role");
            assert_eq!(l2.role(100, 2), None, "removed VNI must have no role");
            assert!(matches!(
                l2.remove_link(100),
                Err(L2LifecycleError::Bridge(BridgeError::UnknownVni))
            ));
            // VNI 200 continues: a fresh broadcast still egresses only port 4.
            let bc2 = eth_frame(BROADCAST_MAC, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
            let in_bc2 = l2.receive_ethernet(200, 3, &bc2).expect("bc2 after remove");
            assert_eq!(in_bc2.egress_ports, vec![4]);
            let _ = l2.send_vxlans(200, 4).expect("drain bc2");
            // VNI 100 is gone from the bridge: its queue is not reachable,
            // while VNI 200 is drained and empty (no cross-VNI leakage).
            assert!(matches!(
                l2.segment_queued_frames(100),
                Err(L2LifecycleError::Bridge(BridgeError::UnknownVni))
            ));
            assert_eq!(l2.segment_queued_frames(200).expect("200 q"), 0);
        }

        // Full close: the remaining link is released, no segment remains, and
        // the owner is consumed (no second close).
        let rel = owner.close().expect("enabled");
        assert_eq!(rel.links_removed, 1);
        assert_eq!(rel.segments_remaining, 0);
        assert!(!owner.is_enabled());
        assert!(owner.close().is_none());
    }

    // Unit 23: a role entry for a VNI with no link is rejected at spec build
    // (it would be retained by the owner forever), and an explicitly
    // configured but empty `[l2_lifecycle]` table is a config error rather
    // than a silent fallback to disabled.
    #[test]
    fn l2_lifecycle_spec_rejects_surplus_vni_and_empty_table() {
        let link = VniLinkSpec {
            vni: 100,
            segment: 100,
            link_ports: vec![1, 2],
        };
        let mut per_port = BTreeMap::new();
        per_port.insert(1, PortRole::Ethernet);
        per_port.insert(2, PortRole::Ethernet);
        let mut roles = BTreeMap::new();
        roles.insert(100, per_port);
        let mut extra = BTreeMap::new();
        extra.insert(7, PortRole::Ethernet);
        roles.insert(200, extra);
        assert!(matches!(
            L2LifecycleSpec::new(vec![link], roles),
            Err(L2LifecycleError::SurplusVni)
        ));

        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-l2empty-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            l2_lifecycle_config_toml("[l2_lifecycle]\nlinks = []\n"),
        )
        .expect("write config");
        assert!(
            crate::config::ResolvedConfig::load(&path).is_err(),
            "empty explicit L2 table must fail closed"
        );
    }
}
