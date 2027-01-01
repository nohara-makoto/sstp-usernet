//! Port policy for the selected OpenBSD `if_veb.c` (blob
//! `18124359ad8f1c69e42560c77c05dc89f0a062a0`) port/forward core.
//!
//! ISC 2-Clause License
//!
//! Copyright (c) 2021 David Gwynne
//!
//! Permission to use, copy, modify, and/or distribute this software for any
//! purpose with or without fee is hereby granted, provided that the above
//! copyright notice and this permission notice appear in all copies.
//!
//! THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
//! WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
//! MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
//! ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//! WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
//! ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
//! OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//!
//! Derived from `sys/net/if_veb.c` in the OpenBSD source tree. The port
//! policy below is a user-space, neutral-segment Rust port; the original
//! kernel ifnet/mbuf/SMR/PF/BPF/offload code is not part of this unit.
//!
//! This module is the U4-R4 port policy layer for the selected OpenBSD
//! `if_veb.c` port/forward core: PVLAN/protected-domain filtering, per-port
//! input/output rules, LOCKED, non-IP blocking, learning
//! enable/disable, source allow-lists, and per-port counters. Frames are
//! neutral Ethernet II frames: no VLAN tag parsing, stripping, or rewriting
//! happens here. VLAN/PVID tag conversion and a VID-aware FDB key are
//! deferred to a later unit (see docs/V0_2_0_FDB_PORT.md §8); the port's
//! PVID is used only for PVLAN/protected policy, and tagged 802.1Q frames
//! are refused fail-closed until that unit lands.
//!
//! All delivery goes through the single `Core` enqueue implementation
//! (`Core::enqueue_to` -> `Core::send_egress`): this module only resolves
//! the egress port candidates and applies per-port policy, then hands the
//! original frame to Core. It no longer builds per-port copies or has a
//! second forwarding path.
//!
//! The C functions mapped here are `veb_port_input` (C 1186-1429),
//! `veb_transmit` (C 1057-1153), `veb_broadcast` (C 936-1054),
//! `veb_pvlan_filter` (C 882-914), `veb_rule_list_test`
//! (C 735-764), and `veb_vid_map_filter` (C 665-681, vid-map/tag
//! conversion deferred). PF/BPF, vport passthrough, spans, and kernel
//! ifnet/mbuf constructs are deliberately not part of this user-space
//! policy unit; see `docs/V0_2_0_FDB_PORT.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::l2_core::{
    Core, CoreError, ForwardOutcome, IngressOutcome, Mac, PortHandle, PortId, SegmentId,
};

const VLAN_8021Q: u16 = 0x8100;
const ETHERTYPE_IP: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;
const ETHERTYPE_REVARP: u16 = 0x8035;
const ETHERTYPE_IPV6: u16 = 0x86DD;
const PVID_MIN: u16 = 1;
const PVID_MAX: u16 = 4094;

const ARP_REQUEST: u16 = 0x0001;
const ARP_REPLY: u16 = 0x0002;
const ARP_REVREQUEST: u16 = 0x0003;
const ARP_REVREPLY: u16 = 0x0004;

const ETH_HEADER_LEN: usize = 14;
const ARP_LEN: usize = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PvlanKind {
    Primary,
    Isolated,
    Community,
}

#[derive(Debug, Clone, Copy)]
struct Pvlan {
    primary: u16,
    kind: PvlanKind,
}

impl Pvlan {
    const fn primary(vid: u16) -> Self {
        Self {
            primary: vid,
            kind: PvlanKind::Primary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAction {
    Pass,
    Block,
}

#[derive(Debug, Clone, Default)]
pub struct ArpRule {
    pub arp: bool,
    pub rarp: bool,
    pub op: Option<u16>,
    pub sha: Option<Mac>,
    pub tha: Option<Mac>,
    pub spa: Option<[u8; 4]>,
    pub tpa: Option<[u8; 4]>,
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub action: RuleAction,
    pub src: Option<Mac>,
    pub dst: Option<Mac>,
    pub vid: Option<u16>,
    pub arp: ArpRule,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            action: RuleAction::Pass,
            src: None,
            dst: None,
            vid: None,
            arp: ArpRule::default(),
        }
    }
}

impl Rule {
    pub fn new(
        action: RuleAction,
        src: Option<Mac>,
        dst: Option<Mac>,
        vid: Option<u16>,
        arp: ArpRule,
    ) -> Self {
        Self {
            action,
            src,
            dst,
            vid,
            arp,
        }
    }

    pub fn block_src(mac: Mac) -> Self {
        Self::new(RuleAction::Block, Some(mac), None, None, ArpRule::default())
    }

    pub fn block_dst(mac: Mac) -> Self {
        Self::new(RuleAction::Block, None, Some(mac), None, ArpRule::default())
    }

    pub fn block_vid(vid: u16) -> Self {
        Self::new(RuleAction::Block, None, None, Some(vid), ArpRule::default())
    }
}

#[derive(Debug, Clone)]
pub struct PortConfig {
    /// Neutral-port VID used for PVLAN/protected policy only. Frames are
    /// not tagged or rewritten; VLAN tag conversion is deferred.
    pub pvid: u16,
    /// Protected domain IDs; two ports sharing any ID cannot exchange frames.
    pub protected: BTreeSet<u16>,
    pub rules_in: Vec<Rule>,
    pub rules_out: Vec<Rule>,
    pub learning: bool,
    /// None means every source is allowed. Some is an explicit source allow-list.
    pub source_allow: Option<BTreeSet<Mac>>,
    pub locked: bool,
    pub block_nonip: bool,
    pub flood_unknown: bool,
    pub allow_reserved_dst: bool,
    pub running: bool,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            pvid: 1,
            protected: BTreeSet::new(),
            rules_in: Vec::new(),
            rules_out: Vec::new(),
            learning: true,
            source_allow: None,
            locked: false,
            block_nonip: false,
            flood_unknown: true,
            allow_reserved_dst: false,
            running: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropCounter {
    FrameTooSmall,
    TaggedUnsupported,
    DoubleTag,
    TaggedFilterIn,
    UntaggedNone,
    PvidDecline,
    PpvptagsIn,
    Locked,
    PortDown,
    BlockNonipIn,
    Svlan,
    RuleIn,
    ReservedDst,
    SourceDenied,
    InvalidSource,
    Hairpin,
    Protected,
    Pvlan,
    PvptagsOut,
    TaggedFilterOut,
    RuleOut,
    BlockNonipOut,
    UnknownNoFlood,
}

impl DropCounter {
    fn bump(self, counters: &mut PortCounters) {
        match self {
            DropCounter::FrameTooSmall => counters.frame_too_small += 1,
            DropCounter::TaggedUnsupported => counters.tagged_unsupported += 1,
            DropCounter::DoubleTag => counters.double_tag += 1,
            DropCounter::TaggedFilterIn => counters.tagged_filter_in += 1,
            DropCounter::UntaggedNone => counters.untagged_none += 1,
            DropCounter::PvidDecline => counters.pvid_decline += 1,
            DropCounter::PpvptagsIn => counters.pvptags_in += 1,
            DropCounter::Locked => counters.locked += 1,
            DropCounter::PortDown => counters.port_down += 1,
            DropCounter::BlockNonipIn => counters.blocknonip_in += 1,
            DropCounter::Svlan => counters.svlan += 1,
            DropCounter::RuleIn => counters.rule_in += 1,
            DropCounter::ReservedDst => counters.reserved_dst += 1,
            DropCounter::SourceDenied => counters.source_denied += 1,
            DropCounter::InvalidSource => counters.invalid_source += 1,
            DropCounter::Hairpin => counters.hairpin += 1,
            DropCounter::Protected => counters.protected += 1,
            DropCounter::Pvlan => counters.pvlan += 1,
            DropCounter::PvptagsOut => counters.pvptags_out += 1,
            DropCounter::TaggedFilterOut => counters.tagged_filter_out += 1,
            DropCounter::RuleOut => counters.rule_out += 1,
            DropCounter::BlockNonipOut => counters.blocknonip_out += 1,
            DropCounter::UnknownNoFlood => counters.unknown_no_flood += 1,
        }
    }
}

impl PortCounters {
    fn bump(&mut self, counter: DropCounter) {
        counter.bump(self);
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PortCounters {
    pub frame_too_small: u64,
    pub tagged_unsupported: u64,
    pub double_tag: u64,
    pub tagged_filter_in: u64,
    pub untagged_none: u64,
    pub pvid_decline: u64,
    pub pvptags_in: u64,
    pub locked: u64,
    pub port_down: u64,
    pub blocknonip_in: u64,
    pub svlan: u64,
    pub rule_in: u64,
    pub reserved_dst: u64,
    pub source_denied: u64,
    pub invalid_source: u64,
    pub hairpin: u64,
    pub protected: u64,
    pub pvlan: u64,
    pub pvptags_out: u64,
    pub tagged_filter_out: u64,
    pub rule_out: u64,
    pub blocknonip_out: u64,
    pub unknown_no_flood: u64,
}

#[derive(Debug, Clone)]
struct PortState {
    config: PortConfig,
    counters: PortCounters,
    generation: u64,
}

#[derive(Debug, Clone, Copy)]
struct ParsedFrame {
    dst: Mac,
    src: Mac,
    /// Effective VID: the port PVID for neutral frames. Tagged frames are
    /// rejected before this point; VLAN tag conversion is deferred.
    vid: u16,
    ethertype: u16,
}

/// Parse one ingress Ethernet II frame for the neutral path. A single
/// 802.1Q tag is not converted or stripped here: it is refused
/// fail-closed until the deferred VLAN unit provides the VID-aware FDB
/// and access/trunk contract.
fn parse_veb_frame(frame: &[u8], cfg: &PortConfig) -> Result<ParsedFrame, DropCounter> {
    if frame.len() < ETH_HEADER_LEN {
        return Err(DropCounter::FrameTooSmall);
    }
    let dst = Mac([frame[0], frame[1], frame[2], frame[3], frame[4], frame[5]]);
    let src = Mac([frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]]);
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    if ethertype == VLAN_8021Q {
        return Err(DropCounter::TaggedUnsupported);
    }
    Ok(ParsedFrame {
        dst,
        src,
        vid: cfg.pvid,
        ethertype,
    })
}

fn is_ip_like(ethertype: u16) -> bool {
    matches!(
        ethertype,
        ETHERTYPE_IP | ETHERTYPE_ARP | ETHERTYPE_REVARP | ETHERTYPE_IPV6
    )
}

#[derive(Debug, Clone, Copy)]
struct ArpFields {
    op: u16,
    sha: Mac,
    tha: Mac,
    spa: [u8; 4],
    tpa: [u8; 4],
}

fn parse_arp(raw: &[u8], ethertype: u16) -> Option<ArpFields> {
    if ethertype != ETHERTYPE_ARP || raw.len() < ETH_HEADER_LEN + ARP_LEN {
        return None;
    }
    let p = ETH_HEADER_LEN;
    let hrd = u16::from_be_bytes([raw[p], raw[p + 1]]);
    let prot = u16::from_be_bytes([raw[p + 2], raw[p + 3]]);
    let hln = raw[p + 4];
    let pln = raw[p + 5];
    let op = u16::from_be_bytes([raw[p + 6], raw[p + 7]]);
    if hrd != 1 || prot != ETHERTYPE_IP || hln != 6 || pln != 4 {
        return None;
    }
    let sha = Mac([
        raw[p + 8],
        raw[p + 9],
        raw[p + 10],
        raw[p + 11],
        raw[p + 12],
        raw[p + 13],
    ]);
    let tha = Mac([
        raw[p + 14],
        raw[p + 15],
        raw[p + 16],
        raw[p + 17],
        raw[p + 18],
        raw[p + 19],
    ]);
    let mut spa = [0u8; 4];
    spa.copy_from_slice(&raw[p + 20..p + 24]);
    let mut tpa = [0u8; 4];
    tpa.copy_from_slice(&raw[p + 24..p + 28]);
    Some(ArpFields {
        op,
        sha,
        tha,
        spa,
        tpa,
    })
}

fn rule_matches(
    rule: &Rule,
    frame: &ParsedFrame,
    raw: &[u8],
    src: Mac,
    dst: Mac,
    vid: u16,
) -> bool {
    let arp = if rule.arp.arp || rule.arp.rarp {
        if frame.ethertype != ETHERTYPE_ARP {
            return false;
        }
        match parse_arp(raw, frame.ethertype) {
            Some(arp) => Some(arp),
            None => return false,
        }
    } else {
        None
    };
    if let Some(arp) = arp {
        if rule.arp.arp && arp.op != ARP_REQUEST && arp.op != ARP_REPLY {
            return false;
        }
        if rule.arp.rarp && arp.op != ARP_REVREQUEST && arp.op != ARP_REVREPLY {
            return false;
        }
        if let Some(op) = rule.arp.op {
            if arp.op != op {
                return false;
            }
        }
        if let Some(sha) = rule.arp.sha {
            if sha != arp.sha {
                return false;
            }
        }
        if let Some(tha) = rule.arp.tha {
            if tha != arp.tha {
                return false;
            }
        }
        if let Some(spa) = rule.arp.spa {
            if spa != arp.spa {
                return false;
            }
        }
        if let Some(tpa) = rule.arp.tpa {
            if tpa != arp.tpa {
                return false;
            }
        }
    }
    if let Some(rule_src) = rule.src {
        if rule_src != src {
            return false;
        }
    }
    if let Some(rule_dst) = rule.dst {
        if rule_dst != dst {
            return false;
        }
    }
    if let Some(rule_vid) = rule.vid {
        if rule_vid != vid {
            return false;
        }
    }
    true
}

fn rule_block(
    rules: &[Rule],
    frame: &ParsedFrame,
    raw: &[u8],
    src: Mac,
    dst: Mac,
    vid: u16,
) -> bool {
    for rule in rules {
        if rule_matches(rule, frame, raw, src, dst, vid) {
            return rule.action == RuleAction::Block;
        }
    }
    false
}

fn pvlan_filter(ingress: Pvlan, ingress_original: u16, dest_vid: u16, dest: Pvlan) -> bool {
    if ingress.primary != dest.primary {
        return true;
    }
    match ingress.kind {
        PvlanKind::Primary => false,
        PvlanKind::Community => {
            // C falls through from Community to Isolated after the same-VID
            // and primary-destination checks; return true for a drop.
            !(ingress_original == dest_vid || ingress.primary == dest_vid)
        }
        PvlanKind::Isolated => ingress.primary != dest_vid,
    }
}

/// Result of one veb ingress policy decision.
#[derive(Debug, Clone)]
pub struct VebIngress {
    /// None when learning is disabled or the frame was dropped before learning.
    pub learning: Option<IngressOutcome>,
    pub forward: ForwardOutcome,
    /// Some for an ingress drop or a unicast whose only egress port was
    /// policy-dropped; per-port drops on a successful flood remain in the
    /// counters and are reflected in `forward.dropped_copies`.
    pub dropped: Option<DropCounter>,
}

pub struct Veb {
    core: Core,
    segment: SegmentId,
    ports: BTreeMap<PortId, PortState>,
    pvlans: BTreeMap<u16, Pvlan>,
}

impl Veb {
    pub fn new(
        policy: crate::l2_core::Policy,
        clock: Arc<dyn crate::l2_core::Clock>,
        segment: SegmentId,
    ) -> Result<Self, CoreError> {
        let mut core = Core::new(policy, clock)?;
        core.add_segment(segment)?;
        Ok(Self {
            core,
            segment,
            ports: BTreeMap::new(),
            pvlans: BTreeMap::new(),
        })
    }

    pub fn add_port(&mut self, port: PortId, config: PortConfig) -> Result<PortHandle, CoreError> {
        if !(PVID_MIN..=PVID_MAX).contains(&config.pvid) {
            return Err(CoreError::InvalidPolicy);
        }
        let handle = self.core.add_port(port, self.segment)?;
        self.ports.insert(
            port,
            PortState {
                config,
                counters: PortCounters::default(),
                generation: handle.generation(),
            },
        );
        Ok(handle)
    }

    pub fn remove_port(&mut self, handle: PortHandle) -> Result<(), CoreError> {
        // Validate the current generation and the Core entry before touching
        // either table. A stale handle must not remove the current config of
        // a reused port id.
        let state = self
            .ports
            .get(&handle.port())
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation() {
            return Err(CoreError::StaleHandle);
        }
        self.core.remove_port(handle)?;
        self.ports.remove(&handle.port());
        Ok(())
    }

    pub fn dequeue(
        &mut self,
        handle: PortHandle,
    ) -> Result<Option<crate::l2_core::QueuedFrame>, CoreError> {
        self.core.dequeue(handle)
    }

    pub fn lookup(&self, mac: Mac) -> Option<PortId> {
        self.core.lookup(self.segment, mac).map(|entry| entry.port)
    }

    pub fn counters(&self, port: PortId) -> Option<PortCounters> {
        self.ports.get(&port).map(|state| state.counters)
    }

    /// Static management operations routed through the same Core/FDB the
    /// port policy uses. Handles must be current; a stale handle is
    /// rejected before any entry is changed.
    pub fn add_static(&mut self, handle: PortHandle, mac: Mac) -> Result<(), CoreError> {
        self.core.add_static(handle, self.segment, mac)
    }

    pub fn remove_static(&mut self, handle: PortHandle, mac: Mac) -> Result<bool, CoreError> {
        self.core.remove_static(handle, self.segment, mac)
    }

    pub fn remove_dynamic(&mut self, handle: PortHandle, mac: Mac) -> Result<bool, CoreError> {
        self.core.remove_dynamic(handle, self.segment, mac)
    }

    pub fn flush_dynamic(&mut self, handle: PortHandle) -> Result<u32, CoreError> {
        self.core.flush_dynamic(handle)
    }

    pub fn expire(&mut self) -> usize {
        self.core.expire()
    }

    pub fn set_pvid(&mut self, port: PortId, pvid: u16) -> Result<(), CoreError> {
        if !(PVID_MIN..=PVID_MAX).contains(&pvid) {
            return Err(CoreError::InvalidPolicy);
        }
        let state = self.ports.get_mut(&port).ok_or(CoreError::PortNotFound)?;
        state.config.pvid = pvid;
        Ok(())
    }

    pub fn set_rule_in(&mut self, port: PortId, rule: Rule) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.rules_in.push(rule);
        }
    }

    pub fn set_rule_out(&mut self, port: PortId, rule: Rule) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.rules_out.push(rule);
        }
    }

    pub fn set_locked(&mut self, port: PortId, locked: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.locked = locked;
        }
    }

    pub fn set_block_nonip(&mut self, port: PortId, enabled: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.block_nonip = enabled;
        }
    }

    pub fn set_flood_unknown(&mut self, port: PortId, enabled: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.flood_unknown = enabled;
        }
    }

    pub fn set_learning(&mut self, port: PortId, enabled: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.learning = enabled;
        }
    }

    pub fn set_source_allow(&mut self, port: PortId, allowed: Option<BTreeSet<Mac>>) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.source_allow = allowed;
        }
    }

    pub fn set_running(&mut self, port: PortId, running: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.running = running;
        }
    }

    pub fn add_pvlan(&mut self, vid: u16, primary: u16, kind: PvlanKind) {
        self.pvlans.insert(vid, Pvlan { primary, kind });
    }

    fn pvlan_for(&self, vid: u16) -> Pvlan {
        self.pvlans
            .get(&vid)
            .copied()
            .unwrap_or_else(|| Pvlan::primary(vid))
    }

    fn ingress_drop(&mut self, port: PortId, counter: DropCounter) -> VebIngress {
        if let Some(state) = self.ports.get_mut(&port) {
            state.counters.bump(counter);
        }
        VebIngress {
            learning: None,
            forward: ForwardOutcome {
                no_egress: true,
                ..ForwardOutcome::default()
            },
            dropped: Some(counter),
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Per-port egress policy check without building a copy. Returns the
    /// drop counter/port for this candidate, or `Ok` when the original
    /// frame may be shared and queued to this port. Policy is checked
    /// before any queue admission; Core::send_egress then admits each
    /// allowed copy immediately with one shared Arc.
    fn egress_check(
        &self,
        ingress_port: PortId,
        ingress_cfg: &PortConfig,
        ingress_pvlan: Pvlan,
        tp: PortId,
        parsed: &ParsedFrame,
        raw: &[u8],
    ) -> Result<(), (DropCounter, PortId)> {
        let tp_state = self.ports.get(&tp).ok_or((DropCounter::PortDown, tp))?;
        let tp_cfg = &tp_state.config;
        if ingress_port == tp {
            return Err((DropCounter::Hairpin, tp));
        }
        if !tp_cfg.running {
            return Err((DropCounter::PortDown, tp));
        }
        if ingress_cfg
            .protected
            .iter()
            .any(|domain| tp_cfg.protected.contains(domain))
        {
            return Err((DropCounter::Protected, tp));
        }
        let dest = self.pvlan_for(tp_cfg.pvid);
        // Neutral frames carry the ingress port PVID as their effective VID;
        // VLAN tag conversion is deferred, so this is the policy VID only.
        if pvlan_filter(ingress_pvlan, ingress_cfg.pvid, tp_cfg.pvid, dest) {
            return Err((DropCounter::Pvlan, tp));
        }
        if rule_block(
            &tp_cfg.rules_out,
            parsed,
            raw,
            parsed.src,
            parsed.dst,
            parsed.vid,
        ) {
            return Err((DropCounter::RuleOut, tp));
        }
        if tp_cfg.block_nonip && !is_ip_like(parsed.ethertype) {
            return Err((DropCounter::BlockNonipOut, tp));
        }
        Ok(())
    }

    pub fn ingress(&mut self, handle: PortHandle, frame: &[u8]) -> Result<VebIngress, CoreError> {
        let state = self
            .ports
            .get(&handle.port())
            .ok_or(CoreError::PortNotFound)?;
        if state.generation != handle.generation() {
            return Err(CoreError::StaleHandle);
        }
        let cfg = state.config.clone();
        if !cfg.running {
            return Ok(self.ingress_drop(handle.port(), DropCounter::PortDown));
        }
        if frame.len() < crate::l2_core::ETH_LEN {
            return Err(CoreError::FrameTooSmall);
        }
        if frame.len() > self.core.policy().max_frame_len {
            return Err(CoreError::FrameTooLarge);
        }
        let parsed = match parse_veb_frame(frame, &cfg) {
            Ok(parsed) => parsed,
            Err(counter) => return Ok(self.ingress_drop(handle.port(), counter)),
        };
        if parsed.src.is_zero() || parsed.src.is_group() {
            return Ok(self.ingress_drop(handle.port(), DropCounter::InvalidSource));
        }
        let ingress_pvlan = self.pvlan_for(cfg.pvid);
        // 802.1 reserved destination: 01:80:c2:00:00:00-0f is refused unless
        // the administrator explicitly allows it. The last octet is part of
        // the range, not just the first five octets.
        if is_8021_reserved(parsed.dst) && !cfg.allow_reserved_dst {
            return Ok(self.ingress_drop(handle.port(), DropCounter::ReservedDst));
        }
        if cfg.locked {
            match self.core.lookup(self.segment, parsed.src) {
                Some(entry) if entry.port == handle.port() => {}
                _ => return Ok(self.ingress_drop(handle.port(), DropCounter::Locked)),
            }
        }
        if cfg.block_nonip && !is_ip_like(parsed.ethertype) {
            return Ok(self.ingress_drop(handle.port(), DropCounter::BlockNonipIn));
        }
        if rule_block(
            &cfg.rules_in,
            &parsed,
            frame,
            parsed.src,
            parsed.dst,
            parsed.vid,
        ) {
            return Ok(self.ingress_drop(handle.port(), DropCounter::RuleIn));
        }
        if let Some(allowed) = &cfg.source_allow {
            if !allowed.contains(&parsed.src) {
                return Ok(self.ingress_drop(handle.port(), DropCounter::SourceDenied));
            }
        }

        let learning = if cfg.learning {
            Some(self.core.learn(handle, frame)?)
        } else {
            None
        };

        let candidates: Vec<PortId> = if parsed.dst.is_group() {
            self.ports
                .keys()
                .copied()
                .filter(|port| {
                    *port != handle.port()
                        && self
                            .ports
                            .get(port)
                            .map(|s| s.config.running)
                            .unwrap_or(false)
                })
                .collect()
        } else if let Some(entry) = self.core.lookup(self.segment, parsed.dst) {
            if entry.port == handle.port() {
                return Ok(self.ingress_drop(handle.port(), DropCounter::Hairpin));
            }
            vec![entry.port]
        } else {
            let flood: Vec<PortId> = self
                .ports
                .keys()
                .copied()
                .filter(|port| {
                    *port != handle.port()
                        && self
                            .ports
                            .get(port)
                            .map(|s| s.config.running)
                            .unwrap_or(false)
                        && self
                            .ports
                            .get(port)
                            .map(|s| s.config.flood_unknown)
                            .unwrap_or(false)
                })
                .collect();
            if flood.is_empty() {
                return Ok(self.ingress_drop(handle.port(), DropCounter::UnknownNoFlood));
            }
            flood
        };

        let mut egress: Vec<PortId> = Vec::new();
        let mut last_drop: Option<(DropCounter, PortId)> = None;
        for tp in candidates {
            match self.egress_check(handle.port(), &cfg, ingress_pvlan, tp, &parsed, frame) {
                Ok(()) => egress.push(tp),
                Err((counter, port)) => {
                    if let Some(state) = self.ports.get_mut(&port) {
                        state.counters.bump(counter);
                    }
                    last_drop = Some((counter, port));
                }
            }
        }
        if egress.is_empty() {
            let counter = last_drop
                .map(|(counter, _)| counter)
                .unwrap_or(DropCounter::UnknownNoFlood);
            let forward = ForwardOutcome {
                no_egress: true,
                ..ForwardOutcome::default()
            };
            return Ok(VebIngress {
                learning,
                forward,
                dropped: Some(counter),
            });
        }
        // Single Core enqueue path: one shared Arc per frame, per-copy queue
        // admission inside Core::send_egress. No per-port frames/clones here.
        let forward = self.core.enqueue_to(handle, frame, &egress)?;
        Ok(VebIngress {
            learning,
            forward,
            dropped: None,
        })
    }
}

fn is_8021_reserved(mac: Mac) -> bool {
    // 01:80:c2:00:00:00 - 01:80:c2:00:00:0f. The last octet is part of the
    // range; checking only the first five octets would reject all 256.
    mac.0[..5] == [0x01, 0x80, 0xc2, 0x00, 0x00] && mac.0[5] <= 0x0f
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::l2_core::Policy;
    use std::sync::Arc;

    fn mac(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8) -> Mac {
        // Test helpers use the first octet as a small index; force unicast
        // (LSB 0) except for the explicit broadcast 0xff. `raw_mac` is for
        // addresses whose actual first octet matters (802.1 reserved).
        let a = if a == 0xff { 0xff } else { (a << 1) | 0x02 };
        Mac([a, b, c, d, e, f])
    }

    fn raw_mac(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8) -> Mac {
        Mac([a, b, c, d, e, f])
    }

    fn eth(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(14 + payload.len());
        out.extend_from_slice(&dst.0);
        out.extend_from_slice(&src.0);
        out.extend_from_slice(&ethertype.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn frame(dst: Mac, src: Mac, payload: &[u8]) -> Vec<u8> {
        eth(dst, src, 0x0800, payload)
    }

    fn test_policy() -> Policy {
        Policy {
            max_segments: 4,
            max_ports: 8,
            max_ports_per_segment: None,
            max_fdb: 256,
            max_macs_per_port: None,
            max_fdb_per_segment: None,
            dynamic_timeout: 60,
            max_frame_len: 1514,
            per_port_max_frames: 64,
            per_port_max_bytes: 65536,
            global_max_frames: 256,
            global_max_bytes: 1 << 20,
        }
    }

    fn add(veb: &mut Veb, port: u32, cfg: PortConfig) -> PortHandle {
        veb.add_port(PortId(port), cfg).unwrap()
    }

    fn plain(pvid: u16) -> PortConfig {
        PortConfig {
            pvid,
            ..PortConfig::default()
        }
    }

    fn ctr(veb: &Veb, n: u32) -> Option<PortCounters> {
        veb.counters(PortId(n))
    }

    #[test]
    fn r40_veb_learn_known_unicast_and_flood() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h3 = add(&mut veb, 3, plain(1));

        // Learn port 2 by flooding from it to an unknown destination.
        let learn = veb
            .ingress(
                h2,
                &frame(mac(3, 0, 0, 0, 0, 9), mac(2, 0, 0, 0, 0, 2), b"learn"),
            )
            .unwrap();
        assert_eq!(learn.forward.accepted_copies, 2); // 1 and 3
        assert_eq!(veb.lookup(mac(2, 0, 0, 0, 0, 2)), Some(PortId(2)));

        // Drain the flood copies so the next assertions are unambiguous.
        assert!(veb.dequeue(h1).unwrap().is_some());
        assert!(veb.dequeue(h3).unwrap().is_some());

        // Known unicast: exactly one copy to the owning port.
        let data = veb
            .ingress(
                h1,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"data"),
            )
            .unwrap();
        assert_eq!(data.forward.accepted_copies, 1);
        assert_eq!(data.forward.egress_ports, 1);
        let out = veb.dequeue(h2).unwrap().expect("egress on 2");
        assert_eq!(&out.frame[14..], b"data");
        assert!(veb.dequeue(h3).unwrap().is_none());
    }

    #[test]
    fn r42_veb_tagged_frame_refused_fail_closed() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));

        // A tagged frame is not silently converted: fail closed with a
        // dedicated counter and no enqueue.
        let mut tagged = eth(
            mac(2, 0, 0, 0, 0, 2),
            mac(1, 0, 0, 0, 0, 1),
            VLAN_8021Q,
            b"",
        );
        tagged.extend_from_slice(&10u16.to_be_bytes());
        tagged.extend_from_slice(&0x0800u16.to_be_bytes());
        tagged.extend_from_slice(b"tagged");
        let r = veb.ingress(h1, &tagged).unwrap();
        assert_eq!(r.dropped, Some(DropCounter::TaggedUnsupported));
        assert_eq!(r.forward.accepted_copies, 0);
        assert_eq!(ctr(&veb, 1).unwrap().tagged_unsupported, 1);
        assert!(veb.dequeue(h2).unwrap().is_none());

        // Normal Ethernet frames are unaffected by the deferral.
        let ok = veb
            .ingress(
                h1,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"ok"),
            )
            .unwrap();
        assert_eq!(ok.dropped, None);
        assert_eq!(ok.forward.accepted_copies, 1);
        let _ = h2;
    }

    #[test]
    fn r42_veb_pvid_range_and_stale_handle() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1a = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));

        // PVID is a policy VID, not a tag mode: 0/0xfffe/0xffff are invalid.
        assert!(veb.set_pvid(PortId(1), 0).is_err());
        assert!(veb.set_pvid(PortId(1), 0xfffe).is_err());
        assert!(veb.set_pvid(PortId(1), 0xffff).is_err());
        assert!(veb.set_pvid(PortId(1), PVID_MAX).is_ok());
        assert!(veb.set_pvid(PortId(1), 1).is_ok());

        // A stale handle must not remove the current port config or ingress
        // with the old generation, even with learning disabled.
        assert!(veb.remove_port(h1a).is_ok());
        let h1b = add(&mut veb, 1, plain(1));
        assert!(matches!(veb.remove_port(h1a), Err(CoreError::StaleHandle)));
        assert!(veb.remove_port(h1b).is_ok());

        // Old handle is rejected before policy; the re-added port still works
        // with its own current handle.
        let h1c = add(&mut veb, 1, plain(1));
        let r = veb.ingress(
            h1a,
            &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"old"),
        );
        assert!(r.is_err());
        let ok = veb
            .ingress(
                h1c,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"new"),
            )
            .unwrap();
        assert_eq!(ok.dropped, None);
        assert_eq!(ok.forward.accepted_copies, 1);
        assert!(veb.dequeue(h2).unwrap().is_some());
        let _ = h1b;
    }

    #[test]
    fn r40_veb_pvlan_primary_isolated_and_other_primary() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        veb.add_pvlan(101, 100, PvlanKind::Isolated);
        veb.add_pvlan(200, 300, PvlanKind::Isolated);
        let h1 = add(&mut veb, 1, plain(100));
        let h2 = add(&mut veb, 2, plain(101));
        let h3 = add(&mut veb, 3, plain(100));
        let h4 = add(&mut veb, 4, plain(200));

        // Learn the primary 100 port 3; isolated 101 is allowed to receive
        // from the primary, isolated 200 is dropped.
        veb.ingress(
            h3,
            &frame(mac(9, 0, 0, 0, 0, 9), mac(3, 0, 0, 0, 0, 3), b"learn"),
        )
        .unwrap();
        assert!(veb.dequeue(h1).unwrap().is_some());
        assert!(veb.dequeue(h2).unwrap().is_some());
        assert!(veb.dequeue(h4).unwrap().is_none());

        // Isolated 101 -> primary 100 is allowed.
        let r = veb
            .ingress(
                h2,
                &frame(
                    mac(3, 0, 0, 0, 0, 3),
                    mac(2, 0, 0, 0, 0, 2),
                    b"iso-to-primary",
                ),
            )
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);

        // Isolated 200 -> primary 100 crosses PVLAN primaries: drop.
        let r = veb
            .ingress(
                h4,
                &frame(mac(3, 0, 0, 0, 0, 3), mac(4, 0, 0, 0, 0, 4), b"cross-pvlan"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::Pvlan));
        assert_eq!(ctr(&veb, 4).unwrap().pvlan, 1);
        let _ = h1;
    }

    #[test]
    fn r40_veb_protected_domain_and_rules() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let mut c1 = plain(1);
        c1.protected.insert(7);
        let mut c2 = plain(1);
        c2.protected.insert(7);
        let h1 = add(&mut veb, 1, c1);
        let h2 = add(&mut veb, 2, c2);
        let h3 = add(&mut veb, 3, plain(1));

        // Learn 2 on port 2 (egress to 1/3; 1 is protected but the ingress
        // port 2 is not, so the copy to 1 is allowed by the C rule).
        veb.ingress(
            h2,
            &frame(mac(9, 0, 0, 0, 0, 9), mac(2, 0, 0, 0, 0, 2), b"learn"),
        )
        .unwrap();
        assert!(veb.dequeue(h3).unwrap().is_some());

        // 1 and 2 share a protected domain: unicast 1 -> 2 is dropped.
        let r = veb
            .ingress(
                h1,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"protected"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::Protected));
        assert_eq!(ctr(&veb, 2).unwrap().protected, 1);

        // An output rule on 2 blocks the destination.
        let mut c4 = plain(1);
        c4.rules_out.push(Rule::block_dst(mac(3, 0, 0, 0, 0, 3)));
        let h4 = add(&mut veb, 4, c4);
        let _ = h4;
        let r = veb
            .ingress(
                h2,
                &frame(mac(3, 0, 0, 0, 0, 3), mac(2, 0, 0, 0, 0, 2), b"ruleout"),
            )
            .unwrap();
        // Port 2 has no rule; this tests the separate rule on a different port.
        assert_eq!(r.dropped, None);

        // Ingress rule on port 4 blocks source 2.
        let mut c5 = plain(1);
        c5.rules_in.push(Rule::block_src(mac(2, 0, 0, 0, 0, 2)));
        let h5 = add(&mut veb, 5, c5);
        let _ = h5;
        let r = veb
            .ingress(
                h5,
                &frame(mac(9, 0, 0, 0, 0, 9), mac(2, 0, 0, 0, 0, 2), b"rulein"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::RuleIn));
        assert_eq!(ctr(&veb, 5).unwrap().rule_in, 1);
        let _ = h3;
    }

    #[test]
    fn r40_veb_locked_and_learning_off_and_source_allow() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h3 = add(&mut veb, 3, plain(1));

        // Learn 2 and 3 while port 2 is still unlocked.
        veb.ingress(
            h2,
            &frame(mac(9, 0, 0, 0, 0, 9), mac(2, 0, 0, 0, 0, 2), b"learn2"),
        )
        .unwrap();
        veb.ingress(
            h3,
            &frame(mac(9, 0, 0, 0, 0, 9), mac(3, 0, 0, 0, 0, 3), b"learn3"),
        )
        .unwrap();
        assert_eq!(veb.lookup(mac(2, 0, 0, 0, 0, 2)), Some(PortId(2)));
        assert_eq!(veb.lookup(mac(3, 0, 0, 0, 0, 3)), Some(PortId(3)));

        // Lock port 2: a foreign source (learned on 3) is rejected, while the
        // port's own learned source is still accepted.
        veb.set_locked(PortId(2), true);
        let r = veb
            .ingress(
                h2,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(3, 0, 0, 0, 0, 3), b"locked"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::Locked));
        assert_eq!(ctr(&veb, 2).unwrap().locked, 1);

        let r = veb
            .ingress(
                h2,
                &frame(mac(9, 0, 0, 0, 0, 9), mac(2, 0, 0, 0, 0, 2), b"ok"),
            )
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 2); // 1 and 3

        // Learning disabled: the frame still forwards but is not learned.
        let mut c4 = plain(1);
        c4.learning = false;
        let h4 = add(&mut veb, 4, c4);
        let r = veb
            .ingress(
                h4,
                &frame(mac(9, 0, 0, 0, 0, 9), mac(4, 0, 0, 0, 0, 4), b"nolrn"),
            )
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(veb.lookup(mac(4, 0, 0, 0, 0, 4)), None);

        // Source allow-list on port 5.
        let mut allowed = BTreeSet::new();
        allowed.insert(mac(9, 0, 0, 0, 0, 9));
        let mut c5 = plain(1);
        c5.source_allow = Some(allowed);
        let h5 = add(&mut veb, 5, c5);
        let r = veb
            .ingress(
                h5,
                &frame(mac(9, 0, 0, 0, 0, 9), mac(6, 0, 0, 0, 0, 6), b"denied"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::SourceDenied));
        assert_eq!(ctr(&veb, 5).unwrap().source_denied, 1);
        let _ = h1;
    }

    fn queue_policy() -> Policy {
        let mut p = test_policy();
        p.per_port_max_frames = 1;
        p.global_max_frames = 2;
        p
    }

    #[test]
    fn r40_veb_broadcast_floods_and_queue_limit() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(queue_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let _h2 = add(&mut veb, 2, plain(1));
        let _h3 = add(&mut veb, 3, plain(1));
        let broadcast = mac(0xff, 0xff, 0xff, 0xff, 0xff, 0xff);

        let r = veb
            .ingress(h1, &frame(broadcast, mac(1, 0, 0, 0, 0, 1), b"bc"))
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 2);
        // The queues are now full; a second broadcast must drop every copy
        // without waking the whole core.
        let r = veb
            .ingress(h1, &frame(broadcast, mac(1, 0, 0, 0, 0, 1), b"bc2"))
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 0);
        assert_eq!(r.forward.dropped_copies, 2);
        assert!(r.forward.all_copies_dropped);
        assert_eq!(r.dropped, None); // per-port drops are visible in the counters
        let _ = h1;
    }

    #[test]
    fn r40_veb_reserved_dst_and_nonip_block() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let mut c3 = plain(1);
        c3.block_nonip = true;
        let h3 = add(&mut veb, 3, c3);

        let reserved = raw_mac(0x01, 0x80, 0xc2, 0x00, 0x00, 0x01);
        let r = veb
            .ingress(h1, &frame(reserved, mac(1, 0, 0, 0, 0, 1), b"reserved"))
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::ReservedDst));

        // Learn 3 on port 3 with an IP-like frame, then send a non-IP frame
        // to it: the egress port's BLOCKNONIP must drop the only copy.
        veb.ingress(
            h3,
            &frame(mac(9, 0, 0, 0, 0, 9), mac(3, 0, 0, 0, 0, 3), b"learn-ip"),
        )
        .unwrap();
        assert!(veb.dequeue(h2).unwrap().is_some());
        let r = veb
            .ingress(
                h1,
                &eth(
                    mac(3, 0, 0, 0, 0, 3),
                    mac(1, 0, 0, 0, 0, 1),
                    0x1234,
                    b"nonip",
                ),
            )
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 0);
        assert_eq!(r.dropped, Some(DropCounter::BlockNonipOut));
        assert_eq!(ctr(&veb, 3).unwrap().blocknonip_out, 1);
        let _ = h3;
    }

    #[test]
    fn r42_veb_reserved_last_octet_range() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h1mac = mac(1, 0, 0, 0, 0, 1);

        // 01:80:c2:00:00:10 is outside the reserved range and must forward
        // to its learned port (this failed with the old five-octet check).
        let ten = raw_mac(0x01, 0x80, 0xc2, 0x00, 0x00, 0x10);
        veb.ingress(h2, &frame(h1mac, ten, b"learn-ten")).unwrap();
        let r = veb.ingress(h1, &frame(ten, h1mac, b"data")).unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);
        let out = veb.dequeue(h2).unwrap().expect("ten egress");
        assert_eq!(&out.frame[14..], b"data");

        // 01:80:c2:00:00:0f is still inside the reserved range.
        let zero_f = raw_mac(0x01, 0x80, 0xc2, 0x00, 0x00, 0x0f);
        let r = veb.ingress(h1, &frame(zero_f, h1mac, b"reserved")).unwrap();
        assert_eq!(r.dropped, Some(DropCounter::ReservedDst));
        assert_eq!(ctr(&veb, 1).unwrap().reserved_dst, 1);
        let _ = h2;
    }

    #[test]
    fn r42_veb_queue_partial_other_port_delivers() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(queue_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h3 = add(&mut veb, 3, plain(1));
        let h1mac = mac(1, 0, 0, 0, 0, 1);
        let h2mac = mac(2, 0, 0, 0, 0, 2);
        let h3mac = mac(3, 0, 0, 0, 0, 3);
        let broadcast = mac(0xff, 0xff, 0xff, 0xff, 0xff, 0xff);

        // Learn 2 on h2 (flood fills/drains h1/h3), then drain.
        veb.ingress(h2, &frame(h3mac, h2mac, b"learn")).unwrap();
        assert!(veb.dequeue(h1).unwrap().is_some());
        assert!(veb.dequeue(h3).unwrap().is_some());

        // Fill h2's single-frame queue with a known unicast.
        let r = veb.ingress(h1, &frame(h2mac, h1mac, b"fill")).unwrap();
        assert_eq!(r.forward.accepted_copies, 1);

        // Broadcast: h2's queue is full, h3 must still receive its copy.
        let r = veb.ingress(h1, &frame(broadcast, h1mac, b"bc2")).unwrap();
        assert_eq!(r.forward.accepted_copies, 1);
        assert_eq!(r.forward.dropped_copies, 1);
        assert!(!r.forward.all_copies_dropped);
        let out = veb.dequeue(h3).unwrap().expect("h3 copy");
        assert_eq!(&out.frame[14..], b"bc2");
        // h2 still holds the old fill frame; the broadcast was not appended.
        assert_eq!(&veb.dequeue(h2).unwrap().unwrap().frame[14..], b"fill");
        assert!(veb.dequeue(h2).unwrap().is_none());
        let _ = (h1, h2mac);
    }

    #[test]
    fn r42_veb_static_and_expire_through_veb() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock.clone(), SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h3 = add(&mut veb, 3, plain(1));
        let h2mac = mac(2, 0, 0, 0, 0, 2);
        let static_mac = mac(9, 0, 0, 0, 0, 9);
        veb.add_static(h2, mac(5, 0, 0, 0, 0, 5)).unwrap();

        veb.add_static(h1, static_mac).unwrap();
        assert_eq!(veb.lookup(static_mac), Some(PortId(1)));

        // Static pin forwards without learning on the ingress port.
        let r = veb
            .ingress(h2, &frame(static_mac, h2mac, b"static"))
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h1).unwrap().is_some());

        // Remove through Veb, then the same destination floods normally.
        assert!(veb.remove_static(h1, static_mac).unwrap());
        let r = veb
            .ingress(h2, &frame(static_mac, h2mac, b"flood"))
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 2); // h1 and h3

        // Dynamic expiry via Veb::expire, with a static pin surviving.
        veb.add_static(h3, mac(7, 0, 0, 0, 0, 7)).unwrap();
        veb.ingress(
            h3,
            &frame(mac(1, 0, 0, 0, 0, 1), mac(8, 0, 0, 0, 0, 8), b"dyn"),
        )
        .unwrap();
        assert_eq!(veb.lookup(mac(8, 0, 0, 0, 0, 8)), Some(PortId(3)));
        clock.advance(61);
        // Both dynamic entries (h2mac from the post-removal flood and
        // mac8) are past the 60s timeout; the static mac7 survives.
        assert_eq!(veb.expire(), 2);
        assert_eq!(veb.lookup(mac(8, 0, 0, 0, 0, 8)), None);
        assert_eq!(veb.lookup(mac(2, 0, 0, 0, 0, 2)), None);
        assert_eq!(veb.lookup(mac(7, 0, 0, 0, 0, 7)), Some(PortId(3)));

        // Stale static removal uses the old generation and changes nothing.
        assert!(veb.remove_port(h1).is_ok());
        let h1b = add(&mut veb, 1, plain(1));
        assert!(matches!(
            veb.remove_static(h1, static_mac),
            Err(CoreError::StaleHandle)
        ));
        assert!(veb.remove_static(h3, mac(7, 0, 0, 0, 0, 7)).is_ok());
        // The re-added port is still current and usable after the stale
        // static-removal attempt.
        while veb.dequeue(h2).unwrap().is_some() {}
        let ok = veb
            .ingress(
                h1b,
                &frame(mac(5, 0, 0, 0, 0, 5), mac(1, 0, 0, 0, 0, 1), b"current"),
            )
            .unwrap();
        assert_eq!(ok.dropped, None);
        assert_eq!(ok.forward.accepted_copies, 1);
        let out = veb.dequeue(h2).unwrap().expect("current static egress");
        assert_eq!(&out.frame[14..], b"current");
    }

    #[test]
    fn r42_veb_locked_prelearning_static_learning_off() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h1mac = mac(1, 0, 0, 0, 0, 1);
        let static_src = mac(10, 0, 0, 0, 0, 10);
        let dynamic_src = mac(11, 0, 0, 0, 0, 11);
        let foreign_src = mac(12, 0, 0, 0, 0, 12);

        // Static and dynamic entries pre-exist on the locked port.
        veb.add_static(h2, static_src).unwrap();
        veb.ingress(h2, &frame(h1mac, dynamic_src, b"prelearn"))
            .unwrap();

        veb.set_locked(PortId(2), true);
        veb.set_learning(PortId(2), false);

        // LEARNING off but LOCKED with a same-port static/dynamic entry:
        // the frame is accepted and forwarded, but not re-learned.
        let r = veb
            .ingress(h2, &frame(h1mac, static_src, b"static-locked"))
            .unwrap();
        assert_eq!(r.dropped, None);
        assert!(r.learning.is_none());
        assert_eq!(r.forward.accepted_copies, 1);
        let r = veb
            .ingress(h2, &frame(h1mac, dynamic_src, b"dyn-locked"))
            .unwrap();
        assert_eq!(r.dropped, None);
        assert!(r.learning.is_none());
        assert_eq!(r.forward.accepted_copies, 1);

        // A foreign source is still rejected even with learning off.
        let r = veb
            .ingress(h2, &frame(h1mac, foreign_src, b"foreign"))
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::Locked));
        let _ = h1;
    }

    #[test]
    fn r42_veb_source_allow_vs_static_pin() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let mut h2cfg = plain(1);
        h2cfg.learning = false;
        let h2 = add(&mut veb, 2, h2cfg);
        let src = mac(20, 0, 0, 0, 0, 20);
        let dst = mac(21, 0, 0, 0, 0, 21);

        // Static destination pin on h2 (learning off) is authoritative.
        veb.add_static(h2, dst).unwrap();
        let mut allowed = BTreeSet::new();
        allowed.insert(src);
        veb.set_source_allow(PortId(1), Some(allowed.clone()));

        let r = veb
            .ingress(h1, &frame(dst, src, b"allowed-static"))
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h2).unwrap().is_some());

        // Source policy is independent of the static pin: denying the source
        // drops even though the destination is statically pinned.
        allowed.clear();
        allowed.insert(mac(22, 0, 0, 0, 0, 22));
        veb.set_source_allow(PortId(1), Some(allowed));
        let r = veb.ingress(h1, &frame(dst, src, b"denied-static")).unwrap();
        assert_eq!(r.dropped, Some(DropCounter::SourceDenied));
        assert_eq!(ctr(&veb, 1).unwrap().source_denied, 1);
    }

    #[test]
    fn r42_veb_unknown_flood_flag_known_still_delivers() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h3 = add(&mut veb, 3, plain(1));
        let h1mac = mac(1, 0, 0, 0, 0, 1);
        let h2mac = mac(2, 0, 0, 0, 0, 2);
        let h3mac = mac(3, 0, 0, 0, 0, 3);
        let unknown = mac(30, 0, 0, 0, 0, 30);
        let broadcast = mac(0xff, 0xff, 0xff, 0xff, 0xff, 0xff);

        veb.ingress(h2, &frame(h3mac, h2mac, b"learn")).unwrap();
        assert!(veb.dequeue(h1).unwrap().is_some());
        assert!(veb.dequeue(h3).unwrap().is_some());

        veb.set_flood_unknown(PortId(2), false);

        // Known unicast still delivers even with flood_unknown=false.
        let r = veb.ingress(h1, &frame(h2mac, h1mac, b"known")).unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h2).unwrap().is_some());

        // Unknown unicast uses only flood-enabled ports (h3; h2 excluded).
        let r = veb.ingress(h1, &frame(unknown, h1mac, b"unknown")).unwrap();
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h3).unwrap().is_some());
        assert!(veb.dequeue(h2).unwrap().is_none());

        // Broadcast ignores flood_unknown and still reaches h2.
        let r = veb.ingress(h1, &frame(broadcast, h1mac, b"bc")).unwrap();
        assert_eq!(r.forward.accepted_copies, 2);
        assert!(veb.dequeue(h2).unwrap().is_some());
        assert!(veb.dequeue(h3).unwrap().is_some());
    }

    #[test]
    fn r42_veb_static_plus_dynamic_multi_mac_port() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, plain(1));
        let h2 = add(&mut veb, 2, plain(1));
        let h1mac = mac(1, 0, 0, 0, 0, 1);
        let static_mac = mac(40, 0, 0, 0, 0, 40);
        let dynamic_mac = mac(41, 0, 0, 0, 0, 41);

        veb.add_static(h2, static_mac).unwrap();
        // Learn a second MAC on the same port alongside the static pin.
        veb.ingress(h2, &frame(h1mac, dynamic_mac, b"multi"))
            .unwrap();

        let r = veb
            .ingress(h1, &frame(static_mac, h1mac, b"to-static"))
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h2).unwrap().is_some());
        let r = veb
            .ingress(h1, &frame(dynamic_mac, h1mac, b"to-dynamic"))
            .unwrap();
        assert_eq!(r.forward.accepted_copies, 1);
        assert!(veb.dequeue(h2).unwrap().is_some());
        let _ = h1;
    }
}
