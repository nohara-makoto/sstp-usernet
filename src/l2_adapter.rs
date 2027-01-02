//! IPv4 ↔ Ethernet adapter for one explicitly configured L2 port/segment.
//!
//! First unit of review 8303019492 C: an independent adapter core plus
//! fixtures, before any real PPP/L3 Router → port wiring. The pure L2 Core
//! (`l2`/`l2_core`) keeps its OpenBSD-faithful model untouched; this module
//! only translates one segment's Ethernet frames to/from IPv4 and enforces
//! the boundary policy: authorized sources, same-segment destinations, a
//! finite ARP/neighbour table, and clean detach (stale bindings/pending ARP
//! requests never survive a generation change). It is not wired into
//! `serve()` yet; the real path still needs the Router/session/IPAM boundary
//! and a live port handle, and the report must say "core/fixture only, not
//! wired".
//!
//! This is not a generic IP stack or Router reimplementation: IPv4 headers
//! are checked with smoltcp's wire API (already a dependency) only for the
//! boundary checks (version/IHL, total length, checksum, TTL), and ARP uses
//! the existing `vxlan` codec. No new dependencies, no TUN/raw sockets, no
//! protocol/auth handling.

use std::collections::HashMap;
use std::net::Ipv4Addr;

use netstack_smoltcp::smoltcp::wire::Ipv4Packet;

use crate::vxlan::{parse_arp, ETHERTYPE_ARP, ETHERTYPE_IPV4};

pub const ETH_HEADER_LEN: usize = 14;
/// Standard Ethernet maximum frame (1500-byte payload + 14-byte header).
pub const MAX_ETHERNET_FRAME: usize = 1514;
pub const MAX_IPV4_FRAME: usize = MAX_ETHERNET_FRAME - ETH_HEADER_LEN;

pub type Mac = [u8; 6];

pub const BROADCAST_MAC: Mac = [0xff; 6];

/// One explicitly configured L2 segment/port as seen by the adapter.
#[derive(Clone, Debug)]
pub struct AdapterConfig {
    /// MAC of the adapter/router interface on this segment.
    pub link_mac: Mac,
    /// Router (gateway) address on this segment; ARP replies must target it.
    pub router_ip: Ipv4Addr,
    /// Router's own address in the VPN subnet; it never sources egress.
    pub router_vpn_ip: Ipv4Addr,
    /// Router MAC on this segment.
    pub router_mac: Mac,
    /// Segment network address and prefix. Only this subnet is in-segment.
    pub subnet: Ipv4Addr,
    pub prefix: u8,
    /// VPN (router) subnet that may be the destination of reverse traffic.
    /// Keeps the link segment and the VPN pool distinct.
    pub vpn_subnet: Ipv4Addr,
    pub vpn_prefix: u8,
    /// Routed prefix reachable through this segment (beyond `gateway_ip`).
    /// `None` disables the routed (off-link) path.
    pub remote_prefix: Option<(Ipv4Addr, u8)>,
    /// On-link next hop for `remote_prefix`; its MAC is learned by ARP.
    pub gateway_ip: Ipv4Addr,
    /// Finite neighbour table bound.
    pub max_neighbors: usize,
    /// Neighbour entry lifetime in virtual seconds.
    pub neighbor_ttl: u64,
    /// Finite outstanding ARP request bound.
    pub max_pending_arp: usize,
    /// Outstanding ARP request lifetime in virtual seconds.
    pub arp_ttl: u64,
}

impl AdapterConfig {
    pub fn in_subnet(&self, ip: Ipv4Addr) -> bool {
        in_subnet(ip, self.subnet, self.prefix)
    }
}

fn mask(prefix: u8) -> u32 {
    if prefix >= 32 {
        u32::MAX
    } else if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

pub fn in_subnet(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    if prefix > 32 {
        return false;
    }
    u32::from(ip) & mask(prefix) == u32::from(network) & mask(prefix)
}

fn mac_bytes(bytes: &[u8]) -> Option<Mac> {
    let arr: Mac = match bytes.try_into() {
        Ok(a) => a,
        Err(_) => return None,
    };
    Some(arr)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    FrameTooLarge,
    BadHeader,
    BadChecksum,
    TtlZero,
    SourceOffSegment,
    SourceUnauthorized,
    SourceIsRouter,
    DestinationOffSegment,
    NeighborUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    BadEthertype,
    NotOurDestination,
    BadArp,
    BadIpv4,
    BadChecksum,
    TtlZero,
    SourceOffSegment,
    SourceUnauthorized,
    SourceIsRouter,
    SourceMacMismatch,
    DestinationOffSegment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArpError {
    OffSegment,
    IsRouter,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearnResult {
    Learned,
    Conflict,
    Full,
}

/// Outcome of decoding one Ethernet frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded {
    /// An accepted IPv4 packet, trimmed to its total length (no padding).
    Ipv4(Vec<u8>),
    /// A well-formed ARP frame. `accepted` says whether it passed the
    /// source/segment policy; `learned` is the new binding, if any.
    Arp(ArpInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpInfo {
    pub is_reply: bool,
    pub accepted: bool,
    pub learned: Option<(Ipv4Addr, Mac)>,
    pub full: bool,
}

/// Finite ARP/neighbour state for one adapter generation.
///
/// Neighbours are learned only from ARP replies that answer a request this
/// adapter issued (`note_arp_request`), and only for authorized in-segment
/// sources. ARP requests never create bindings, so an unsolicited request
/// cannot poison the table. Ingress IPv4 from an authorized source whose MAC
/// conflicts with a known binding is dropped.
pub struct AdapterState {
    cfg: AdapterConfig,
    neighbors: HashMap<Ipv4Addr, (Mac, u64)>,
    requested: HashMap<Ipv4Addr, u64>,
    generation: u64,
}

impl AdapterState {
    pub fn new(cfg: AdapterConfig) -> Self {
        Self {
            cfg,
            neighbors: HashMap::new(),
            requested: HashMap::new(),
            generation: 1,
        }
    }

    pub fn config(&self) -> &AdapterConfig {
        &self.cfg
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn neighbor_count(&self) -> usize {
        self.neighbors.len()
    }

    pub fn pending_count(&self) -> usize {
        self.requested.len()
    }

    /// Record an outbound ARP request for an in-segment destination. The
    /// caller sends the request on the link; a reply is only learned if it
    /// matches this pending entry and the router/target fields.
    pub fn note_arp_request(&mut self, ip: Ipv4Addr, now: u64) -> Result<(), ArpError> {
        if ip == self.cfg.router_ip {
            return Err(ArpError::IsRouter);
        }
        let resolvable = self.cfg.in_subnet(ip)
            || match self.cfg.remote_prefix {
                Some((net, prefix)) => in_subnet(ip, net, prefix),
                None => false,
            };
        if !resolvable {
            return Err(ArpError::OffSegment);
        }
        if self.requested.contains_key(&ip) {
            return Ok(());
        }
        if self.requested.len() >= self.cfg.max_pending_arp {
            return Err(ArpError::Full);
        }
        self.requested.insert(ip, now);
        Ok(())
    }

    pub fn lookup(&self, ip: Ipv4Addr, now: u64) -> Option<Mac> {
        let (mac, seen) = self.neighbors.get(&ip)?;
        if now.saturating_sub(*seen) >= self.cfg.neighbor_ttl {
            return None;
        }
        Some(*mac)
    }

    pub fn expire(&mut self, now: u64) -> usize {
        let before = self.neighbors.len() + self.requested.len();
        self.neighbors
            .retain(|_, (_, seen)| now.saturating_sub(*seen) < self.cfg.neighbor_ttl);
        self.requested
            .retain(|_, seen| now.saturating_sub(*seen) < self.cfg.arp_ttl);
        before - self.neighbors.len() - self.requested.len()
    }

    /// Clean detach for a new session/IP generation: drop all bindings and
    /// pending requests and bump the generation. A stale reply from the old
    /// generation has no pending entry and cannot be learned.
    pub fn detach(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.neighbors.clear();
        self.requested.clear();
    }

    fn learn(&mut self, ip: Ipv4Addr, mac: Mac, now: u64) -> LearnResult {
        match self.neighbors.get(&ip) {
            Some((existing, _)) if *existing == mac => {
                self.neighbors.insert(ip, (mac, now));
                LearnResult::Learned
            }
            Some(_) => LearnResult::Conflict,
            None => {
                if self.neighbors.len() >= self.cfg.max_neighbors {
                    LearnResult::Full
                } else {
                    self.neighbors.insert(ip, (mac, now));
                    LearnResult::Learned
                }
            }
        }
    }
}

/// Build one Ethernet/IPv4 frame for an in-segment destination.
///
/// The source must be authorized and in-segment; the destination must be the
/// router or an in-segment address with a live neighbour entry. A missing
/// neighbour returns `NeighborUnknown` (the caller issues an ARP request via
/// `note_arp_request`); no frame is produced.
pub fn encode_ipv4(
    state: &mut AdapterState,
    packet: &[u8],
    allowed_sources: &[Ipv4Addr],
    now: u64,
) -> Result<Vec<u8>, EncodeError> {
    if packet.len() > MAX_IPV4_FRAME {
        return Err(EncodeError::FrameTooLarge);
    }
    let ip = Ipv4Packet::new_checked(packet).map_err(|_| EncodeError::BadHeader)?;
    if ip.version() != 4 || ip.header_len() < 20 {
        return Err(EncodeError::BadHeader);
    }
    let total = ip.total_len() as usize;
    // The router already decremented TTL for the Vxlan route; the adapter
    // must not alter the packet, only frame it. Exact total length and
    // non-forwardable fragments are rejected here (single boundary).
    if total != packet.len() || total < 20 {
        return Err(EncodeError::BadHeader);
    }
    if ip.more_frags() || ip.frag_offset() != 0 {
        return Err(EncodeError::BadHeader);
    }
    if !ip.verify_checksum() {
        return Err(EncodeError::BadChecksum);
    }
    if packet[8] == 0 {
        return Err(EncodeError::TtlZero);
    }
    let src = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
    if src == state.cfg.router_ip || src == state.cfg.router_vpn_ip {
        return Err(EncodeError::SourceIsRouter);
    }
    // Routed mode: the source is a remote-prefix peer (never the router's
    // own link or VPN address); the destination is another remote-prefix
    // host behind the on-link gateway. Link-only mode keeps the historical
    // same-segment contract plus the authorized-source list for fixtures.
    let routed = state.cfg.remote_prefix.is_some();
    if routed {
        if src == state.cfg.router_vpn_ip || src == state.cfg.router_ip {
            return Err(EncodeError::SourceIsRouter);
        }
        match state.cfg.remote_prefix {
            Some((net, prefix)) if in_subnet(src, net, prefix) => {}
            _ => return Err(EncodeError::SourceOffSegment),
        }
    } else {
        if !state.cfg.in_subnet(src) {
            return Err(EncodeError::SourceOffSegment);
        }
        if !allowed_sources.contains(&src) {
            return Err(EncodeError::SourceUnauthorized);
        }
    }
    // Destination: the router itself (on-link, fixed router MAC) or, in routed
    // mode, a host in the remote prefix behind the on-link gateway. Other
    // link destinations are not routed by this adapter (fail closed).
    let dst_mac = if dst == state.cfg.router_ip {
        state.cfg.router_mac
    } else if routed {
        match state.cfg.remote_prefix {
            Some((net, prefix)) if in_subnet(dst, net, prefix) => {
                let gw = state.cfg.gateway_ip;
                if gw == state.cfg.router_ip || !state.cfg.in_subnet(gw) {
                    return Err(EncodeError::DestinationOffSegment);
                }
                // The next hop is the gateway; the frame's destination MAC is
                // the gateway's, learned by ARP. A missing entry makes the
                // caller issue an ARP request and hold the packet.
                state.lookup(gw, now).ok_or(EncodeError::NeighborUnknown)?
            }
            _ => return Err(EncodeError::DestinationOffSegment),
        }
    } else if state.cfg.in_subnet(dst) {
        state.lookup(dst, now).ok_or(EncodeError::NeighborUnknown)?
    } else {
        return Err(EncodeError::DestinationOffSegment);
    };

    let mut out = Vec::with_capacity(ETH_HEADER_LEN + packet.len());
    out.extend_from_slice(&dst_mac);
    out.extend_from_slice(&state.cfg.link_mac);
    out.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    out.extend_from_slice(packet);
    Ok(out)
}

/// Build an ARP request payload (Ethernet/IPv4, op=1) for `target_ip`.
///
/// The caller wraps it in a broadcast Ethernet frame with `link_mac` as the
/// sender. Only the gateway/next hop is requested by the actor (remote hosts
/// are reached through it), so this stays one on-link resolution.
pub fn build_arp_request(sender_mac: Mac, sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Vec<u8> {
    let mut v = Vec::with_capacity(28);
    v.extend_from_slice(&1u16.to_be_bytes()); // Ethernet
    v.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    v.extend_from_slice(&[6, 4]);
    v.extend_from_slice(&1u16.to_be_bytes()); // request
    v.extend_from_slice(&sender_mac);
    v.extend_from_slice(&sender_ip.octets());
    v.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // target MAC unresolved
    v.extend_from_slice(&target_ip.octets());
    v
}

/// Decode one Ethernet frame on this segment.
///
/// IPv4 frames addressed to the adapter are checked (checksum, exact total
/// length, version/IHL, fragments, TTL, remote-only source, in-segment VPN
/// destination) and returned trimmed to the IPv4 total length. ARP frames are
/// policy-checked and may learn a binding from a reply to a pending request;
/// requests never learn.
pub fn decode_ethernet(
    state: &mut AdapterState,
    frame: &[u8],
    allowed_sources: &[Ipv4Addr],
    now: u64,
) -> Result<Decoded, DecodeError> {
    if frame.len() > MAX_ETHERNET_FRAME || frame.len() < ETH_HEADER_LEN {
        return Err(DecodeError::TooShort);
    }
    let dst_mac =
        mac_bytes(frame.get(0..6).ok_or(DecodeError::TooShort)?).ok_or(DecodeError::TooShort)?;
    let src_mac =
        mac_bytes(frame.get(6..12).ok_or(DecodeError::TooShort)?).ok_or(DecodeError::TooShort)?;
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    let payload = frame.get(ETH_HEADER_LEN..).ok_or(DecodeError::TooShort)?;

    match ethertype {
        ETHERTYPE_ARP => {
            if dst_mac != BROADCAST_MAC && dst_mac != state.cfg.link_mac {
                return Err(DecodeError::NotOurDestination);
            }
            let arp = parse_arp(payload).map_err(|_| DecodeError::BadArp)?;
            let sender_ip = Ipv4Addr::from(arp.sender_ip);
            let target_ip = Ipv4Addr::from(arp.target_ip);
            // Routed (remote-prefix) sources and link-subnet peers are valid
            // ARP participants; the router's own address never sources ARP.
            // Link-only mode keeps the authorized-source list for ARP peers.
            let routed = state.cfg.remote_prefix.is_some();
            let sender_allowed = sender_ip != state.cfg.router_ip
                && if routed {
                    state.cfg.in_subnet(sender_ip)
                        || match state.cfg.remote_prefix {
                            Some((net, prefix)) => in_subnet(sender_ip, net, prefix),
                            None => false,
                        }
                } else {
                    state.cfg.in_subnet(sender_ip) && allowed_sources.contains(&sender_ip)
                };
            match arp.opcode {
                1 => {
                    // A request itself never creates a binding (a spoofer can
                    // send any sender tuple). The actor resolves the gateway with
                    // its own request and learns only from the matching reply.
                    Ok(Decoded::Arp(ArpInfo {
                        is_reply: false,
                        accepted: sender_allowed,
                        learned: None,
                        full: false,
                    }))
                }
                2 => {
                    // A reply is learned only when it is unicast to us, answers
                    // a pending request for the sender, and targets the
                    // router/link address that sent the request.
                    if dst_mac != state.cfg.link_mac || !sender_allowed {
                        return Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: false,
                            learned: None,
                            full: false,
                        }));
                    }
                    let Some(requested_at) = state.requested.get(&sender_ip).copied() else {
                        return Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: false,
                            learned: None,
                            full: false,
                        }));
                    };
                    if now.saturating_sub(requested_at) >= state.cfg.arp_ttl {
                        state.requested.remove(&sender_ip);
                        return Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: false,
                            learned: None,
                            full: false,
                        }));
                    }
                    if arp.target_mac != state.cfg.link_mac || target_ip != state.cfg.router_ip {
                        return Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: false,
                            learned: None,
                            full: false,
                        }));
                    }
                    match state.learn(sender_ip, arp.sender_mac, now) {
                        LearnResult::Learned => {
                            state.requested.remove(&sender_ip);
                            Ok(Decoded::Arp(ArpInfo {
                                is_reply: true,
                                accepted: true,
                                learned: Some((sender_ip, arp.sender_mac)),
                                full: false,
                            }))
                        }
                        LearnResult::Conflict => Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: false,
                            learned: None,
                            full: false,
                        })),
                        LearnResult::Full => Ok(Decoded::Arp(ArpInfo {
                            is_reply: true,
                            accepted: true,
                            learned: None,
                            full: true,
                        })),
                    }
                }
                _ => Err(DecodeError::BadArp),
            }
        }
        ETHERTYPE_IPV4 => {
            if dst_mac != state.cfg.link_mac {
                return Err(DecodeError::NotOurDestination);
            }
            let ip = Ipv4Packet::new_checked(payload).map_err(|_| DecodeError::BadIpv4)?;
            if ip.version() != 4 || ip.header_len() < 20 {
                return Err(DecodeError::BadIpv4);
            }
            let total = ip.total_len() as usize;
            if !(20..=MAX_IPV4_FRAME).contains(&total) || total > payload.len() {
                return Err(DecodeError::BadIpv4);
            }
            if ip.more_frags() || ip.frag_offset() != 0 {
                return Err(DecodeError::BadIpv4);
            }
            if !ip.verify_checksum() {
                return Err(DecodeError::BadChecksum);
            }
            // Ethernet minimum-frame padding is tolerated only when the bytes
            // after the IPv4 total length are zero; anything else is malformed.
            if total < payload.len() && !payload[total..].iter().all(|b| *b == 0) {
                return Err(DecodeError::BadIpv4);
            }
            if payload[8] == 0 {
                return Err(DecodeError::TtlZero);
            }
            let src = Ipv4Addr::new(payload[12], payload[13], payload[14], payload[15]);
            let dst = Ipv4Addr::new(payload[16], payload[17], payload[18], payload[19]);
            if src == state.cfg.router_ip {
                return Err(DecodeError::SourceIsRouter);
            }
            // Routed mode: only remote-prefix sources may deliver to VPN/router
            // destinations (the VPN subnet itself is never accepted from the
            // underlay: anti-spoof). Link-only mode keeps the historical
            // same-segment source contract for the existing fixtures.
            let routed = state.cfg.remote_prefix.is_some();
            let source_ok = if routed {
                match state.cfg.remote_prefix {
                    Some((net, prefix)) => in_subnet(src, net, prefix),
                    None => false,
                }
            } else {
                state.cfg.in_subnet(src) && allowed_sources.contains(&src)
            };
            if !source_ok {
                return Err(if routed || !state.cfg.in_subnet(src) {
                    DecodeError::SourceOffSegment
                } else {
                    DecodeError::SourceUnauthorized
                });
            }
            let dst_ok = if state.cfg.remote_prefix.is_some() {
                dst == state.cfg.router_ip
                    || in_subnet(dst, state.cfg.vpn_subnet, state.cfg.vpn_prefix)
            } else {
                dst == state.cfg.router_ip || state.cfg.in_subnet(dst)
            };
            if !dst_ok {
                return Err(DecodeError::DestinationOffSegment);
            }
            if let Some(mac) = state.lookup(src, now) {
                if mac != src_mac {
                    return Err(DecodeError::SourceMacMismatch);
                }
            }
            Ok(Decoded::Ipv4(payload[..total].to_vec()))
        }
        _ => Err(DecodeError::BadEthertype),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vxlan::build_arp_reply;

    fn cfg() -> AdapterConfig {
        AdapterConfig {
            link_mac: [0x02, 0, 0, 0, 0, 0x01],
            router_ip: "10.0.0.1".parse().unwrap(),
            router_vpn_ip: "10.100.0.1".parse().unwrap(),
            router_mac: [0x02, 0, 0, 0, 0, 0x02],
            subnet: "10.0.0.0".parse().unwrap(),
            prefix: 24,
            vpn_subnet: "10.100.0.0".parse().unwrap(),
            vpn_prefix: 24,
            remote_prefix: None,
            gateway_ip: "10.0.0.1".parse().unwrap(),
            max_neighbors: 4,
            neighbor_ttl: 1000,
            max_pending_arp: 4,
            arp_ttl: 100,
        }
    }

    /// Same segment plus one routed remote prefix behind an on-link gateway.
    fn cfg_remote() -> AdapterConfig {
        let mut c = cfg();
        c.remote_prefix = Some(("10.20.0.0".parse().unwrap(), 16));
        c.gateway_ip = "10.0.0.2".parse().unwrap();
        c
    }

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    fn mac(s: &str) -> Mac {
        let parts: Vec<u8> = s
            .split(':')
            .map(|x| u8::from_str_radix(x, 16).unwrap())
            .collect();
        parts.try_into().unwrap()
    }

    fn ip_checksum(data: &[u8]) -> u16 {
        let mut sum: u32 = 0;
        for chunk in data.chunks(2) {
            let word = u16::from_be_bytes([chunk[0], *chunk.get(1).unwrap_or(&0)]);
            sum += u32::from(word);
        }
        while sum >> 16 != 0 {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        !(sum as u16)
    }

    fn ipv4_with_ttl(src: &str, dst: &str, ttl: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = Vec::with_capacity(20 + payload.len());
        p.push(0x45); // version/IHL
        p.push(0); // DSCP/ECN
        p.extend_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
        p.extend_from_slice(&[0x00, 0x01]); // identification
        p.extend_from_slice(&[0x40, 0x00]); // flags/fragment offset (DF)
        p.push(ttl);
        p.push(17); // UDP
        p.extend_from_slice(&[0, 0]); // header checksum (filled below)
        p.extend_from_slice(&ip(src).octets());
        p.extend_from_slice(&ip(dst).octets());
        let ck = ip_checksum(&p);
        p[10..12].copy_from_slice(&ck.to_be_bytes());
        p.extend_from_slice(payload);
        p
    }

    fn ipv4(src: &str, dst: &str, payload: &[u8]) -> Vec<u8> {
        ipv4_with_ttl(src, dst, 64, payload)
    }

    fn eth_ethertype(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = Vec::with_capacity(ETH_HEADER_LEN + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&src);
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    fn eth(dst: Mac, src: Mac, payload: &[u8]) -> Vec<u8> {
        eth_ethertype(dst, src, ETHERTYPE_IPV4, payload)
    }

    fn arp_payload(
        opcode: u16,
        sender_mac: Mac,
        sender_ip: Ipv4Addr,
        target_mac: Mac,
        target_ip: Ipv4Addr,
    ) -> Vec<u8> {
        let mut v = Vec::with_capacity(28);
        v.extend_from_slice(&1u16.to_be_bytes()); // Ethernet
        v.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        v.extend_from_slice(&[6, 4]);
        v.extend_from_slice(&opcode.to_be_bytes());
        v.extend_from_slice(&sender_mac);
        v.extend_from_slice(&sender_ip.octets());
        v.extend_from_slice(&target_mac);
        v.extend_from_slice(&target_ip.octets());
        v
    }

    fn arp_reply_for(
        sender_mac: Mac,
        sender_ip: Ipv4Addr,
        target_mac: Mac,
        target_ip: Ipv4Addr,
    ) -> Vec<u8> {
        // Build the *request* the receiver would have sent (requester =
        // target, owner = sender), then the reply to that request.
        let req = arp_payload(1, target_mac, target_ip, sender_mac, sender_ip);
        let req = parse_arp(&req).expect("test arp request parses");
        build_arp_reply(&req, sender_mac, sender_ip.octets())
    }

    /// Learn through the real ARP path: pending request, then a reply framed
    /// to the adapter's MAC.
    fn learn(state: &mut AdapterState, host_ip: Ipv4Addr, host_mac: Mac, now: u64) {
        state.note_arp_request(host_ip, now).expect("arp request");
        let reply = arp_reply_for(
            host_mac,
            host_ip,
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(state.config().link_mac, host_mac, ETHERTYPE_ARP, &reply);
        match decode_ethernet(state, &frame, &[host_ip], now).expect("decode arp") {
            Decoded::Arp(info) => assert!(info.learned.is_some(), "arp learn failed: {info:?}"),
            other => panic!("expected ARP, got {other:?}"),
        }
    }

    #[test]
    fn ipv4_roundtrip_same_segment_and_gateway() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2"), ip("10.0.0.3")];
        learn(&mut state, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 10);
        learn(&mut state, ip("10.0.0.3"), mac("02:00:00:00:00:0b"), 11);

        let packet = ipv4("10.0.0.2", "10.0.0.3", b"hello");
        let frame = encode_ipv4(&mut state, &packet, &allowed, 12).unwrap();
        assert_eq!(
            frame,
            eth(mac("02:00:00:00:00:0b"), state.config().link_mac, &packet)
        );

        // Ingress: the frame is addressed to the adapter and carries A's MAC.
        let ingress = eth(state.config().link_mac, mac("02:00:00:00:00:0a"), &packet);
        match decode_ethernet(&mut state, &ingress, &allowed, 12).unwrap() {
            Decoded::Ipv4(p) => assert_eq!(p, packet),
            other => panic!("expected IPv4, got {other:?}"),
        }

        // Gateway destination uses the router MAC without a neighbour entry.
        let to_router = ipv4("10.0.0.2", "10.0.0.1", b"gw");
        let frame = encode_ipv4(&mut state, &to_router, &allowed, 13).unwrap();
        assert_eq!(
            frame,
            eth(
                state.config().router_mac,
                state.config().link_mac,
                &to_router
            )
        );
    }

    #[test]
    fn unknown_neighbor_requires_arp_then_encodes() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2")];
        let packet = ipv4("10.0.0.2", "10.0.0.99", b"x");
        assert_eq!(
            encode_ipv4(&mut state, &packet, &allowed, 10),
            Err(EncodeError::NeighborUnknown)
        );
        state.note_arp_request(ip("10.0.0.99"), 10).unwrap();
        learn(&mut state, ip("10.0.0.99"), mac("02:00:00:00:00:0c"), 11);
        let frame = encode_ipv4(&mut state, &packet, &allowed, 12).unwrap();
        assert_eq!(
            frame,
            eth(mac("02:00:00:00:00:0c"), state.config().link_mac, &packet)
        );
    }

    #[test]
    fn rejects_off_segment_and_unauthorized_sources() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2")];
        let off = ipv4("10.0.0.2", "10.1.0.1", b"x");
        assert_eq!(
            encode_ipv4(&mut state, &off, &allowed, 10),
            Err(EncodeError::DestinationOffSegment)
        );
        let unauth = ipv4("10.0.0.4", "10.0.0.3", b"x");
        assert_eq!(
            encode_ipv4(&mut state, &unauth, &allowed, 10),
            Err(EncodeError::SourceUnauthorized)
        );
        let router_src = ipv4("10.0.0.1", "10.0.0.3", b"x");
        assert_eq!(
            encode_ipv4(&mut state, &router_src, &allowed, 10),
            Err(EncodeError::SourceIsRouter)
        );

        let ingress = eth(state.config().link_mac, mac("02:00:00:00:00:0a"), &off);
        assert_eq!(
            decode_ethernet(&mut state, &ingress, &allowed, 10),
            Err(DecodeError::DestinationOffSegment)
        );
        let ingress = eth(state.config().link_mac, mac("02:00:00:00:00:0a"), &unauth);
        assert_eq!(
            decode_ethernet(&mut state, &ingress, &allowed, 10),
            Err(DecodeError::SourceUnauthorized)
        );
    }

    #[test]
    fn ingress_isolation_and_malformed_frames_are_dropped() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2")];
        let link_mac = state.config().link_mac;
        let packet = ipv4("10.0.0.2", "10.0.0.3", b"hello");

        // Unicast to another host MAC is not for this adapter.
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth(mac("02:00:00:00:00:0b"), mac("02:00:00:00:00:0a"), &packet),
                &allowed,
                10
            ),
            Err(DecodeError::NotOurDestination)
        );
        assert_eq!(
            decode_ethernet(&mut state, &[0u8; 13], &allowed, 10),
            Err(DecodeError::TooShort)
        );
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth_ethertype(link_mac, mac("02:00:00:00:00:0a"), 0x0801, &packet,),
                &allowed,
                10
            ),
            Err(DecodeError::BadEthertype)
        );

        let mut bad_cksum = packet.clone();
        bad_cksum[10] ^= 0xff;
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth(link_mac, mac("02:00:00:00:00:0a"), &bad_cksum),
                &allowed,
                10
            ),
            Err(DecodeError::BadChecksum)
        );

        let zero_ttl = ipv4_with_ttl("10.0.0.2", "10.0.0.3", 0, b"hello");
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth(link_mac, mac("02:00:00:00:00:0a"), &zero_ttl),
                &allowed,
                10
            ),
            Err(DecodeError::TtlZero)
        );

        // Nonzero padding after the IPv4 total length is malformed.
        let mut padded = packet.clone();
        padded.push(0x01);
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth(link_mac, mac("02:00:00:00:00:0a"), &padded),
                &allowed,
                10
            ),
            Err(DecodeError::BadIpv4)
        );

        // Malformed ARP is rejected; a well-formed unauthorized ARP is not
        // learned but is not treated as IPv4.
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth_ethertype(
                    link_mac,
                    mac("02:00:00:00:00:0a"),
                    ETHERTYPE_ARP,
                    &[0, 0, 0, 0],
                ),
                &allowed,
                10
            ),
            Err(DecodeError::BadArp)
        );
    }

    #[test]
    fn arp_learning_is_pending_scoped_and_spoof_aware() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2"), ip("10.0.0.97"), ip("10.0.0.99")];
        state.note_arp_request(ip("10.0.0.99"), 10).unwrap();
        let reply = arp_reply_for(
            mac("02:00:00:00:00:0c"),
            ip("10.0.0.99"),
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(
            state.config().link_mac,
            mac("02:00:00:00:00:0c"),
            ETHERTYPE_ARP,
            &reply,
        );
        match decode_ethernet(&mut state, &frame, &allowed, 11).unwrap() {
            Decoded::Arp(info) => assert_eq!(
                info.learned,
                Some((ip("10.0.0.99"), mac("02:00:00:00:00:0c")))
            ),
            other => panic!("expected ARP, got {other:?}"),
        }

        // Unsolicited reply (no pending request) is not learned.
        state.note_arp_request(ip("10.0.0.98"), 12).unwrap();
        let unsolicited = arp_reply_for(
            mac("02:00:00:00:00:0d"),
            ip("10.0.0.97"),
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(
            state.config().link_mac,
            mac("02:00:00:00:00:0d"),
            ETHERTYPE_ARP,
            &unsolicited,
        );
        match decode_ethernet(&mut state, &frame, &allowed, 13).unwrap() {
            Decoded::Arp(info) => {
                assert!(!info.accepted);
                assert!(info.learned.is_none());
            }
            other => panic!("expected ARP, got {other:?}"),
        }

        // Unauthorized ARP source is not accepted/learned.
        state.note_arp_request(ip("10.0.0.4"), 14).unwrap();
        let unauth_reply = arp_reply_for(
            mac("02:00:00:00:00:0e"),
            ip("10.0.0.4"),
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(
            state.config().link_mac,
            mac("02:00:00:00:00:0e"),
            ETHERTYPE_ARP,
            &unauth_reply,
        );
        match decode_ethernet(&mut state, &frame, &allowed, 14).unwrap() {
            Decoded::Arp(info) => assert!(!info.accepted && info.learned.is_none()),
            other => panic!("expected ARP, got {other:?}"),
        }

        // Known binding conflict: an authorized IP arriving with another MAC
        // is dropped, and a conflicting ARP reply does not overwrite it.
        learn(&mut state, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 9);
        let link_mac = state.config().link_mac;
        let packet = ipv4("10.0.0.2", "10.0.0.3", b"x");
        assert_eq!(
            decode_ethernet(
                &mut state,
                &eth(link_mac, mac("02:00:00:00:00:0b"), &packet),
                &allowed,
                15
            ),
            Err(DecodeError::SourceMacMismatch)
        );
        state.note_arp_request(ip("10.0.0.2"), 16).unwrap();
        let conflict_reply = arp_reply_for(
            mac("02:00:00:00:00:0b"),
            ip("10.0.0.2"),
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(
            state.config().link_mac,
            mac("02:00:00:00:00:0b"),
            ETHERTYPE_ARP,
            &conflict_reply,
        );
        match decode_ethernet(&mut state, &frame, &allowed, 16).unwrap() {
            Decoded::Arp(info) => {
                assert!(!info.accepted);
                assert!(info.learned.is_none());
            }
            other => panic!("expected ARP, got {other:?}"),
        }
    }

    #[test]
    fn neighbour_table_is_finite_and_expires() {
        let mut state = AdapterState::new(cfg());
        learn(&mut state, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 10);
        learn(&mut state, ip("10.0.0.3"), mac("02:00:00:00:00:0b"), 11);
        learn(&mut state, ip("10.0.0.4"), mac("02:00:00:00:00:0c"), 12);

        // Third distinct entry with max_neighbors=4 is fine; fill the last
        // slot and verify Full on a fourth distinct address.
        let before = state.neighbor_count();
        assert_eq!(before, 3);
        let allowed_all = vec![ip("10.0.0.2"), ip("10.0.0.3"), ip("10.0.0.4")];
        let mut full_state = AdapterState::new(AdapterConfig {
            max_neighbors: 2,
            ..cfg()
        });
        learn(
            &mut full_state,
            ip("10.0.0.2"),
            mac("02:00:00:00:00:0a"),
            10,
        );
        learn(
            &mut full_state,
            ip("10.0.0.3"),
            mac("02:00:00:00:00:0b"),
            11,
        );
        full_state.note_arp_request(ip("10.0.0.4"), 12).unwrap();
        let reply = arp_reply_for(
            mac("02:00:00:00:00:0c"),
            ip("10.0.0.4"),
            full_state.config().link_mac,
            full_state.config().router_ip,
        );
        let frame = eth_ethertype(
            full_state.config().link_mac,
            mac("02:00:00:00:00:0c"),
            ETHERTYPE_ARP,
            &reply,
        );
        match decode_ethernet(&mut full_state, &frame, &allowed_all, 12).unwrap() {
            Decoded::Arp(info) => {
                assert!(info.full);
                assert!(info.learned.is_none());
            }
            other => panic!("expected ARP, got {other:?}"),
        }

        // Expiry: a fresh state with a short TTL drops old entries but keeps
        // recent ones; pending requests expire too.
        let mut expiring = AdapterState::new(AdapterConfig {
            neighbor_ttl: 10,
            arp_ttl: 5,
            ..cfg()
        });
        learn(&mut expiring, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 10);
        expiring.note_arp_request(ip("10.0.0.99"), 11).unwrap();
        expiring.expire(30);
        assert_eq!(expiring.lookup(ip("10.0.0.2"), 30), None);
        assert_eq!(expiring.pending_count(), 0);
        // Recent entry survives.
        let mut recent = AdapterState::new(AdapterConfig {
            neighbor_ttl: 1000,
            ..cfg()
        });
        learn(&mut recent, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 10);
        recent.expire(20);
        assert_eq!(
            recent.lookup(ip("10.0.0.2"), 20),
            Some(mac("02:00:00:00:00:0a"))
        );
    }

    #[test]
    fn detach_clears_bindings_and_pending_and_rejects_stale_arp() {
        let mut state = AdapterState::new(cfg());
        let allowed = vec![ip("10.0.0.2")];
        learn(&mut state, ip("10.0.0.2"), mac("02:00:00:00:00:0a"), 10);
        state.note_arp_request(ip("10.0.0.99"), 11).unwrap();
        let old_generation = state.generation();

        state.detach();
        assert_eq!(state.generation(), old_generation + 1);
        assert_eq!(state.neighbor_count(), 0);
        assert_eq!(state.pending_count(), 0);
        assert_eq!(
            encode_ipv4(
                &mut state,
                &ipv4("10.0.0.2", "10.0.0.3", b"x"),
                &allowed,
                12
            ),
            Err(EncodeError::NeighborUnknown)
        );

        // A stale reply for the old pending IP is not learned.
        let reply = arp_reply_for(
            mac("02:00:00:00:00:0c"),
            ip("10.0.0.99"),
            state.config().link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(
            state.config().link_mac,
            mac("02:00:00:00:00:0c"),
            ETHERTYPE_ARP,
            &reply,
        );
        match decode_ethernet(&mut state, &frame, &allowed, 13).unwrap() {
            Decoded::Arp(info) => {
                assert!(!info.accepted);
                assert!(info.learned.is_none());
            }
            other => panic!("expected ARP, got {other:?}"),
        }
    }

    #[test]
    fn arp_request_boundaries_are_finite_and_off_segment() {
        let mut state = AdapterState::new(cfg());
        assert_eq!(
            state.note_arp_request(state.config().router_ip, 10),
            Err(ArpError::IsRouter)
        );
        assert_eq!(
            state.note_arp_request("10.1.0.1".parse().unwrap(), 10),
            Err(ArpError::OffSegment)
        );
        state.note_arp_request(ip("10.0.0.99"), 10).unwrap();
        // Duplicate is idempotent.
        state.note_arp_request(ip("10.0.0.99"), 11).unwrap();
        assert_eq!(state.pending_count(), 1);
        // Fill the finite pending table.
        for (i, offset) in [0x02, 0x03, 0x04].into_iter().enumerate() {
            state
                .note_arp_request(Ipv4Addr::new(10, 0, 0, offset), 20 + i as u64)
                .unwrap();
        }
        assert_eq!(
            state.note_arp_request(ip("10.0.0.50"), 30),
            Err(ArpError::Full)
        );
    }

    #[test]
    fn routed_mode_uses_gateway_and_rejects_same_segment_sources() {
        let mut state = AdapterState::new(cfg_remote());
        let link_mac = state.config().link_mac;
        // Resolve the on-link gateway with a request/reply pair (the only
        // ARP the actor issues for next-hop resolution).
        state.note_arp_request(ip("10.0.0.2"), 10).unwrap();
        let gw_reply = arp_reply_for(
            mac("02:00:00:00:00:02"),
            ip("10.0.0.2"),
            link_mac,
            state.config().router_ip,
        );
        let frame = eth_ethertype(link_mac, mac("02:00:00:00:00:02"), ETHERTYPE_ARP, &gw_reply);
        match decode_ethernet(&mut state, &frame, &[], 10).unwrap() {
            Decoded::Arp(info) => assert_eq!(
                info.learned,
                Some((ip("10.0.0.2"), mac("02:00:00:00:00:02")))
            ),
            other => panic!("expected ARP, got {other:?}"),
        }
        // Resolve two remote hosts through pending requests/replies.
        for (offset, mac_octet) in [(0x02u8, 0x0au8), (0x03, 0x0bu8)] {
            let host = Ipv4Addr::new(10, 20, 0, offset);
            state.note_arp_request(host, 11 + offset as u64).unwrap();
            let reply = arp_reply_for(
                [0x02, 0, 0, 0, 0, mac_octet],
                host,
                link_mac,
                state.config().router_ip,
            );
            let frame = eth_ethertype(
                link_mac,
                [0x02, 0, 0, 0, 0, mac_octet],
                ETHERTYPE_ARP,
                &reply,
            );
            match decode_ethernet(&mut state, &frame, &[], 12 + offset as u64).unwrap() {
                Decoded::Arp(info) => assert!(info.learned.is_some()),
                other => panic!("expected ARP, got {other:?}"),
            }
        }

        // Forward to a remote host: the Ethernet destination is the gateway
        // MAC, and the IPv4 packet is untouched (TTL already decremented).
        let packet = ipv4("10.20.0.2", "10.20.0.3", b"hello");
        let frame = encode_ipv4(&mut state, &packet, &[ip("10.20.0.2")], 20).unwrap();
        assert_eq!(&frame[..6], mac("02:00:00:00:00:02"));
        assert_eq!(&frame[6..12], link_mac);
        assert_eq!(&frame[14..], packet.as_slice());

        // Ingress from the remote prefix to a VPN address is accepted.
        let ingress = eth(
            link_mac,
            mac("02:00:00:00:00:0a"),
            &ipv4("10.20.0.2", "10.100.0.10", b"back"),
        );
        match decode_ethernet(&mut state, &ingress, &[], 21).unwrap() {
            Decoded::Ipv4(p) => assert_eq!(p, ipv4("10.20.0.2", "10.100.0.10", b"back")),
            other => panic!("expected IPv4, got {other:?}"),
        }

        // Routed mode rejects same-subnet/VPN-subnet sources and off-route
        // destinations, and never accepts a link-subnet source as remote.
        let vpn_src = eth(
            link_mac,
            mac("02:00:00:00:00:0a"),
            &ipv4("10.100.0.10", "10.20.0.3", b"x"),
        );
        assert!(matches!(
            decode_ethernet(&mut state, &vpn_src, &[], 22),
            Err(DecodeError::SourceOffSegment)
        ));
        let link_src = eth(
            link_mac,
            mac("02:00:00:00:00:02"),
            &ipv4("10.0.0.2", "10.100.0.10", b"x"),
        );
        assert!(matches!(
            decode_ethernet(&mut state, &link_src, &[], 23),
            Err(DecodeError::SourceOffSegment)
        ));
        let off_route = encode_ipv4(
            &mut state,
            &ipv4("10.20.0.2", "10.9.9.9", b"x"),
            &[ip("10.20.0.2")],
            24,
        );
        assert_eq!(off_route, Err(EncodeError::DestinationOffSegment));
        // A router source is never accepted on egress either.
        let router_src = encode_ipv4(
            &mut state,
            &ipv4("10.100.0.1", "10.20.0.3", b"x"),
            &[ip("10.100.0.1")],
            25,
        );
        assert_eq!(router_src, Err(EncodeError::SourceIsRouter));
    }
}
