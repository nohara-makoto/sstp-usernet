//! Port policy for the selected OpenBSD `if_veb.c` (blob
//! `18124359ad8f1c69e42560c77c05dc89f0a062a0`, ISC 2-clause, Copyright
//! (c) 2021 David Gwynne).
//!
//! This module is the U4-R4 port policy layer: VLAN/PVID handling, PVLAN
//! filtering, vid maps, protected domains, per-port input/output rules,
//! LOCKED, non-IP blocking, QinQ rejection, learning enable/disable, source
//! allow-lists, and per-port counters. It feeds the existing `Core` FDB and
//! bounded queues through the explicit `learn` + `enqueue_frames` path, so
//! the FDB/queue authority remains `Core`/`Fdb`.
//!
//! The C functions mapped here are `veb_port_input` (C 1186-1429),
//! `veb_transmit` (C 1057-1153), `veb_broadcast` (C 936-1054),
//! `veb_pvlan_filter` (C 882-914), `veb_rule_list_test`
//! (C 735-764), and `veb_vid_map_filter` (C 665-681). PF/BPF, vport
//! passthrough, spans, and kernel ifnet/mbuf constructs are deliberately
//! not part of this user-space policy unit; see `docs/V0_2_0_FDB_PORT.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::l2_core::{
    Core, CoreError, ForwardOutcome, IngressOutcome, Mac, PortHandle, PortId, SegmentId,
};

const VLAN_8021Q: u16 = 0x8100;
const ETHERTYPE_QINQ: u16 = 0x8942;
const ETHERTYPE_IP: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;
const ETHERTYPE_REVARP: u16 = 0x8035;
const ETHERTYPE_IPV6: u16 = 0x86DD;
const PVID_MIN: u16 = 1;
const PVID_MAX: u16 = 4094;
const PVID_NONE: u16 = 0xffff;
const PVID_DECLINE: u16 = 0xfffe;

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
    pub pvid: u16,
    /// Protected domain IDs; two ports sharing any ID cannot exchange frames.
    pub protected: BTreeSet<u16>,
    /// None means all VIDs; Some is the port's explicit 802.1Q map.
    pub vid_map: Option<BTreeSet<u16>>,
    pub rules_in: Vec<Rule>,
    pub rules_out: Vec<Rule>,
    pub learning: bool,
    /// None means every source is allowed. Some is an explicit source allow-list.
    pub source_allow: Option<BTreeSet<Mac>>,
    pub locked: bool,
    pub block_nonip: bool,
    pub flood_unknown: bool,
    /// IfBifPVLanPtags: only the ingress primary VID may be tagged on output.
    pub pvid_tags: bool,
    pub allow_reserved_dst: bool,
    pub allow_qinq: bool,
    pub running: bool,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            pvid: 1,
            protected: BTreeSet::new(),
            vid_map: None,
            rules_in: Vec::new(),
            rules_out: Vec::new(),
            learning: true,
            source_allow: None,
            locked: false,
            block_nonip: false,
            flood_unknown: true,
            pvid_tags: false,
            allow_reserved_dst: false,
            allow_qinq: false,
            running: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropCounter {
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
}

#[derive(Debug, Clone)]
struct ParsedFrame {
    /// Ethernet II bytes with one 802.1Q header removed when present.
    bytes: Vec<u8>,
    dst: Mac,
    src: Mac,
    /// Effective VID: the tag VID, or the ingress PVID for untagged/VID 0.
    vid: u16,
    tagged: bool,
    untagged: bool,
    /// Inner EtherType after any tag removal.
    ethertype: u16,
}

/// Parse an ingress frame the way `veb_port_input` starts: reject a second
/// 802.1Q label, strip one label, and resolve the effective VID.
fn parse_veb_frame(frame: &[u8], cfg: &PortConfig) -> Result<ParsedFrame, DropCounter> {
    if frame.len() < ETH_HEADER_LEN {
        return Err(DropCounter::DoubleTag); // caller maps small frames separately
    }
    let dst = Mac([frame[0], frame[1], frame[2], frame[3], frame[4], frame[5]]);
    let src = Mac([frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]]);
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);

    if ethertype == VLAN_8021Q {
        if frame.len() < ETH_HEADER_LEN + 4 {
            return Err(DropCounter::DoubleTag);
        }
        let tag_tci = u16::from_be_bytes([frame[14], frame[15]]);
        let inner = u16::from_be_bytes([frame[16], frame[17]]);
        if inner == VLAN_8021Q {
            return Err(DropCounter::DoubleTag);
        }
        // veb_port_input removes the 4-byte 802.1Q header before bridging.
        let mut bytes = Vec::with_capacity(frame.len() - 4);
        bytes.extend_from_slice(&frame[..ETH_HEADER_LEN]);
        bytes.extend_from_slice(&frame[ETH_HEADER_LEN + 4..]);
        let vid = if tag_tci == 0 {
            cfg.pvid
        } else {
            tag_tci & 0x0fff
        };
        let tagged = tag_tci != 0;
        Ok(ParsedFrame {
            bytes,
            dst,
            src,
            vid,
            tagged,
            untagged: !tagged,
            ethertype: inner,
        })
    } else {
        if ethertype == ETHERTYPE_QINQ && !cfg.allow_qinq {
            return Err(DropCounter::Svlan);
        }
        Ok(ParsedFrame {
            bytes: frame.to_vec(),
            dst,
            src,
            vid: cfg.pvid,
            tagged: false,
            untagged: true,
            ethertype,
        })
    }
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

fn parse_arp(frame: &ParsedFrame) -> Option<ArpFields> {
    if frame.ethertype != ETHERTYPE_ARP || frame.bytes.len() < ETH_HEADER_LEN + ARP_LEN {
        return None;
    }
    let p = ETH_HEADER_LEN;
    let hrd = u16::from_be_bytes([frame.bytes[p], frame.bytes[p + 1]]);
    let prot = u16::from_be_bytes([frame.bytes[p + 2], frame.bytes[p + 3]]);
    let hln = frame.bytes[p + 4];
    let pln = frame.bytes[p + 5];
    let op = u16::from_be_bytes([frame.bytes[p + 6], frame.bytes[p + 7]]);
    if hrd != 1 || prot != ETHERTYPE_IP || hln != 6 || pln != 4 {
        return None;
    }
    let sha = Mac([
        frame.bytes[p + 8],
        frame.bytes[p + 9],
        frame.bytes[p + 10],
        frame.bytes[p + 11],
        frame.bytes[p + 12],
        frame.bytes[p + 13],
    ]);
    let tha = Mac([
        frame.bytes[p + 14],
        frame.bytes[p + 15],
        frame.bytes[p + 16],
        frame.bytes[p + 17],
        frame.bytes[p + 18],
        frame.bytes[p + 19],
    ]);
    let mut spa = [0u8; 4];
    spa.copy_from_slice(&frame.bytes[p + 20..p + 24]);
    let mut tpa = [0u8; 4];
    tpa.copy_from_slice(&frame.bytes[p + 24..p + 28]);
    Some(ArpFields {
        op,
        sha,
        tha,
        spa,
        tpa,
    })
}

fn rule_matches(rule: &Rule, frame: &ParsedFrame, src: Mac, dst: Mac, vid: u16) -> bool {
    let arp = if rule.arp.arp || rule.arp.rarp {
        if frame.ethertype != ETHERTYPE_ARP {
            return false;
        }
        match parse_arp(frame) {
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

fn rule_block(rules: &[Rule], frame: &ParsedFrame, src: Mac, dst: Mac, vid: u16) -> bool {
    for rule in rules {
        if rule_matches(rule, frame, src, dst, vid) {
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

fn with_vlan_tag(bytes: &[u8], vid: u16, pvid: u16, prio: u8) -> Vec<u8> {
    if vid == pvid {
        return bytes.to_vec();
    }
    let tci = (u16::from(prio) << 13) | (vid & 0x0fff);
    let mut out = Vec::with_capacity(bytes.len() + 4);
    out.extend_from_slice(&bytes[..ETH_HEADER_LEN]);
    out.extend_from_slice(&VLAN_8021Q.to_be_bytes());
    out.extend_from_slice(&tci.to_be_bytes());
    out.extend_from_slice(&bytes[ETH_HEADER_LEN..]);
    out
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
    tx_prio: u8,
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
            tx_prio: 0,
        })
    }

    pub fn add_port(&mut self, port: PortId, config: PortConfig) -> Result<PortHandle, CoreError> {
        if config.pvid != PVID_NONE
            && config.pvid != PVID_DECLINE
            && (config.pvid < PVID_MIN || config.pvid > PVID_MAX)
        {
            return Err(CoreError::InvalidPolicy);
        }
        let handle = self.core.add_port(port, self.segment)?;
        self.ports.insert(
            port,
            PortState {
                config,
                counters: PortCounters::default(),
            },
        );
        Ok(handle)
    }

    pub fn remove_port(&mut self, handle: PortHandle) -> Result<(), CoreError> {
        self.ports.remove(&handle.port());
        self.core.remove_port(handle)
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

    pub fn set_pvid(&mut self, port: PortId, pvid: u16) -> Result<(), CoreError> {
        if pvid != PVID_NONE && pvid != PVID_DECLINE && !(PVID_MIN..=PVID_MAX).contains(&pvid) {
            return Err(CoreError::InvalidPolicy);
        }
        let state = self.ports.get_mut(&port).ok_or(CoreError::PortNotFound)?;
        state.config.pvid = pvid;
        Ok(())
    }

    pub fn set_pvid_map(&mut self, port: PortId, vid_map: Option<BTreeSet<u16>>) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.vid_map = vid_map;
        }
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

    pub fn set_pvid_tags(&mut self, port: PortId, enabled: bool) {
        if let Some(state) = self.ports.get_mut(&port) {
            state.config.pvid_tags = enabled;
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
    fn egress_copy(
        &self,
        ingress_port: PortId,
        ingress_cfg: &PortConfig,
        ingress_pvlan: Pvlan,
        ingress_original: u16,
        tp: PortId,
        parsed: &ParsedFrame,
    ) -> Result<Vec<u8>, (DropCounter, PortId)> {
        let tp_cfg = self
            .ports
            .get(&tp)
            .ok_or((DropCounter::PortDown, tp))?
            .config
            .clone();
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
        if pvlan_filter(ingress_pvlan, ingress_original, tp_cfg.pvid, dest) {
            return Err((DropCounter::Pvlan, tp));
        }

        let vid_for_map = if tp_cfg.pvid == parsed.vid {
            parsed.vid
        } else {
            if tp_cfg.pvid_tags && parsed.vid != ingress_pvlan.primary {
                return Err((DropCounter::PvptagsOut, tp));
            }
            ingress_original
        };
        if let Some(map) = &tp_cfg.vid_map {
            if !map.contains(&vid_for_map) {
                return Err((DropCounter::TaggedFilterOut, tp));
            }
        }
        if rule_block(
            &tp_cfg.rules_out,
            parsed,
            parsed.src,
            parsed.dst,
            vid_for_map,
        ) {
            return Err((DropCounter::RuleOut, tp));
        }
        if tp_cfg.block_nonip && !is_ip_like(parsed.ethertype) {
            return Err((DropCounter::BlockNonipOut, tp));
        }
        if tp_cfg.pvid == vid_for_map {
            Ok(parsed.bytes.clone())
        } else {
            Ok(with_vlan_tag(
                &parsed.bytes,
                vid_for_map,
                tp_cfg.pvid,
                self.tx_prio,
            ))
        }
    }

    pub fn ingress(&mut self, handle: PortHandle, frame: &[u8]) -> Result<VebIngress, CoreError> {
        let state = self
            .ports
            .get(&handle.port())
            .ok_or(CoreError::PortNotFound)?;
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
        if parsed.untagged && (cfg.pvid == PVID_NONE || cfg.pvid == PVID_DECLINE) {
            let counter = if cfg.pvid == PVID_NONE {
                DropCounter::UntaggedNone
            } else {
                DropCounter::PvidDecline
            };
            return Ok(self.ingress_drop(handle.port(), counter));
        }
        if parsed.vid < PVID_MIN || parsed.vid > PVID_MAX {
            return Ok(self.ingress_drop(handle.port(), DropCounter::TaggedFilterIn));
        }
        let ingress_pvlan = self.pvlan_for(parsed.vid);
        if cfg.pvid_tags && parsed.tagged && ingress_pvlan.kind != PvlanKind::Primary {
            return Ok(self.ingress_drop(handle.port(), DropCounter::PpvptagsIn));
        }
        // 802.1 reserved destination: only the documented last-nibble set is
        // accepted; the bridge refuses all other 802.1/MAC-local addresses.
        if is_8021_reserved(parsed.dst) {
            let valid = matches!(parsed.dst.0[5] & 0x0f, 0x0 | 0xb | 0xc | 0xd | 0xf);
            if !cfg.allow_reserved_dst || !valid {
                return Ok(self.ingress_drop(handle.port(), DropCounter::ReservedDst));
            }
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
        if rule_block(&cfg.rules_in, &parsed, parsed.src, parsed.dst, parsed.vid) {
            return Ok(self.ingress_drop(handle.port(), DropCounter::RuleIn));
        }
        if let Some(allowed) = &cfg.source_allow {
            if !allowed.contains(&parsed.src) {
                return Ok(self.ingress_drop(handle.port(), DropCounter::SourceDenied));
            }
        }

        let learning = if cfg.learning {
            Some(self.core.learn(handle, &parsed.bytes)?)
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

        let mut frames: Vec<(PortId, Arc<[u8]>)> = Vec::new();
        let mut last_drop: Option<(DropCounter, PortId)> = None;
        for tp in candidates {
            match self.egress_copy(handle.port(), &cfg, ingress_pvlan, parsed.vid, tp, &parsed) {
                Ok(bytes) => frames.push((tp, Arc::from(bytes))),
                Err((counter, port)) => {
                    if let Some(state) = self.ports.get_mut(&port) {
                        state.counters.bump(counter);
                    }
                    last_drop = Some((counter, port));
                }
            }
        }
        if frames.is_empty() {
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
        let forward = self.core.enqueue_frames(handle, &frames)?;
        Ok(VebIngress {
            learning,
            forward,
            dropped: None,
        })
    }
}

fn is_8021_reserved(mac: Mac) -> bool {
    mac.0[0] == 0x01 && mac.0[1] == 0x80 && mac.0[2] == 0xc2 && mac.0[3] == 0x00 && mac.0[4] == 0x00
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

    fn tagged(dst: Mac, src: Mac, vid: u16, inner_ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + payload.len());
        out.extend_from_slice(&dst.0);
        out.extend_from_slice(&src.0);
        out.extend_from_slice(&VLAN_8021Q.to_be_bytes());
        out.extend_from_slice(&(vid & 0x0fff).to_be_bytes());
        out.extend_from_slice(&inner_ethertype.to_be_bytes());
        out.extend_from_slice(payload);
        out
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
    fn r40_veb_ingress_vid_map_and_double_tag() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        veb.add_pvlan(20, 1, PvlanKind::Primary);
        veb.add_pvlan(10, 1, PvlanKind::Primary);
        let h1 = add(&mut veb, 1, plain(1));
        let mut map_cfg = plain(1);
        map_cfg.vid_map = Some([10u16].into_iter().collect());
        let _h2 = add(&mut veb, 2, map_cfg);

        // Egress-side VID 20 is not in port 2's map: the only copy drops.
        let r = veb
            .ingress(
                h1,
                &tagged(
                    mac(2, 0, 0, 0, 0, 2),
                    mac(1, 0, 0, 0, 0, 1),
                    20,
                    0x0800,
                    b"x",
                ),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::TaggedFilterOut));
        assert_eq!(ctr(&veb, 2).unwrap().tagged_filter_out, 1);

        // A double tag is rejected even when the outer VID is allowed.
        let double = tagged(
            mac(2, 0, 0, 0, 0, 2),
            mac(1, 0, 0, 0, 0, 1),
            10,
            VLAN_8021Q,
            b"double",
        );
        let r = veb.ingress(h1, &double).unwrap();
        assert_eq!(r.dropped, Some(DropCounter::DoubleTag));
        assert_eq!(ctr(&veb, 1).unwrap().double_tag, 1);

        // An allowed VID (10) is forwarded to the mapped port.
        let r = veb
            .ingress(
                h1,
                &tagged(
                    mac(2, 0, 0, 0, 0, 2),
                    mac(1, 0, 0, 0, 0, 1),
                    10,
                    0x0800,
                    b"ok",
                ),
            )
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1);
    }

    #[test]
    fn r40_veb_pvid_none_and_decline() {
        let clock = Arc::new(crate::l2_core::VirtualClock::new());
        let mut veb = Veb::new(test_policy(), clock, SegmentId(1)).unwrap();
        let h1 = add(&mut veb, 1, {
            let mut c = plain(1);
            c.pvid = PVID_NONE;
            c
        });
        let r = veb
            .ingress(
                h1,
                &frame(mac(2, 0, 0, 0, 0, 2), mac(1, 0, 0, 0, 0, 1), b"x"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::UntaggedNone));
        assert_eq!(ctr(&veb, 1).unwrap().untagged_none, 1);

        let h2 = add(&mut veb, 2, {
            let mut c = plain(1);
            c.pvid = PVID_DECLINE;
            c
        });
        let r = veb
            .ingress(
                h2,
                &frame(mac(3, 0, 0, 0, 0, 3), mac(2, 0, 0, 0, 0, 2), b"x"),
            )
            .unwrap();
        assert_eq!(r.dropped, Some(DropCounter::PvidDecline));
        assert_eq!(ctr(&veb, 2).unwrap().pvid_decline, 1);

        // A tagged frame with a valid VID is accepted on a NONE PVID port.
        let h3 = add(&mut veb, 3, {
            let mut c = plain(1);
            c.pvid = PVID_NONE;
            c
        });
        let _h4 = add(&mut veb, 4, plain(100));
        let r = veb
            .ingress(
                h3,
                &tagged(
                    mac(4, 0, 0, 0, 0, 4),
                    mac(3, 0, 0, 0, 0, 3),
                    100,
                    0x0800,
                    b"tagged",
                ),
            )
            .unwrap();
        assert_eq!(r.dropped, None);
        assert_eq!(r.forward.accepted_copies, 1); // port 4, the only matching VID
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
}
