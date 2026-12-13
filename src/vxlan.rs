//! Userspace VXLAN (RFC 7348) codec, Phase 10a (AGENTS.md §15.3).
//!
//! Pure byte-level build/parse for the fixed single-VTEP/single-VNI
//! IPv4-unicast design: 8-byte VXLAN header + Ethernet II frame carrying
//! IPv4 (or a minimal ARP control packet). No sockets live here; the
//! UDP transport and router integration are Phase 10b. Reserved header
//! bits are sent as zero and ignored on receipt, per RFC 7348 §5.

/// Ethernet II header length.
pub const ETH_LEN: usize = 14;
/// VXLAN header length.
pub const VXLAN_LEN: usize = 8;
/// EtherType for IPv4.
pub const ETHERTYPE_IPV4: u16 = 0x0800;
/// EtherType for ARP.
pub const ETHERTYPE_ARP: u16 = 0x0806;
/// VXLAN I-flag (VNI valid bit) in the flags octet.
const VXLAN_I_FLAG: u8 = 0x08;
/// Per-packet underlay overhead accounted against the inner MTU:
/// outer IPv4 (20) + UDP (8) + VXLAN (8) + inner Ethernet (14).
pub const VXLAN_OVERHEAD: usize = 50;

/// The maximum inner IPv4 packet size for an underlay MTU
/// (`underlay_mtu - 50`, saturating).
pub fn inner_mtu(underlay_mtu: usize) -> usize {
    underlay_mtu.saturating_sub(VXLAN_OVERHEAD)
}

/// Build a VXLAN packet: header + Ethernet II + inner payload.
pub fn build_packet(
    vni: u32,
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    ethertype: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(VXLAN_LEN + ETH_LEN + payload.len());
    out.push(VXLAN_I_FLAG);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&[(vni >> 16) as u8, (vni >> 8) as u8, vni as u8]);
    out.push(0);
    out.extend_from_slice(&dst_mac);
    out.extend_from_slice(&src_mac);
    out.extend_from_slice(&ethertype.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A parsed VXLAN/Ethernet frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPacket {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub ethertype: u16,
    /// Bytes after the Ethernet header.
    pub payload: Vec<u8>,
}

/// Parse and validate a VXLAN packet for `expected_vni`. Rejects: short
/// frames, missing I-flag, VNI mismatch, and non-IPv4/non-ARP EtherTypes.
pub fn parse_packet(frame: &[u8], expected_vni: u32) -> Result<ParsedPacket, String> {
    if frame.len() < VXLAN_LEN + ETH_LEN {
        return Err("vxlan frame too short".into());
    }
    if frame[0] & VXLAN_I_FLAG == 0 {
        return Err("vxlan I-flag not set".into());
    }
    let vni = ((frame[4] as u32) << 16) | ((frame[5] as u32) << 8) | frame[6] as u32;
    if vni != expected_vni {
        return Err("vxlan vni mismatch".into());
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[VXLAN_LEN..VXLAN_LEN + 6]);
    src_mac.copy_from_slice(&frame[VXLAN_LEN + 6..VXLAN_LEN + 12]);
    let ethertype = u16::from_be_bytes([frame[VXLAN_LEN + 12], frame[VXLAN_LEN + 13]]);
    if ethertype != ETHERTYPE_IPV4 && ethertype != ETHERTYPE_ARP {
        return Err("unsupported inner ethertype".into());
    }
    Ok(ParsedPacket {
        src_mac,
        dst_mac,
        ethertype,
        payload: frame[VXLAN_LEN + ETH_LEN..].to_vec(),
    })
}

/// Minimal ARP packet fields (IPv4 over Ethernet, RFC 826 layout).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArpPacket {
    pub opcode: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

/// Parse an ARP payload (Ethernet/IPv4, 6/4 addressing only).
pub fn parse_arp(payload: &[u8]) -> Result<ArpPacket, String> {
    if payload.len() < 28 {
        return Err("arp packet too short".into());
    }
    let htype = u16::from_be_bytes([payload[0], payload[1]]);
    let ptype = u16::from_be_bytes([payload[2], payload[3]]);
    if htype != 1 || ptype != ETHERTYPE_IPV4 || payload[4] != 6 || payload[5] != 4 {
        return Err("unsupported arp format".into());
    }
    let opcode = u16::from_be_bytes([payload[6], payload[7]]);
    let mut sender_mac = [0u8; 6];
    let mut sender_ip = [0u8; 4];
    let mut target_mac = [0u8; 6];
    let mut target_ip = [0u8; 4];
    sender_mac.copy_from_slice(&payload[8..14]);
    sender_ip.copy_from_slice(&payload[14..18]);
    target_mac.copy_from_slice(&payload[18..24]);
    target_ip.copy_from_slice(&payload[24..28]);
    Ok(ArpPacket {
        opcode,
        sender_mac,
        sender_ip,
        target_mac,
        target_ip,
    })
}

/// Build an ARP reply answering `request` for `own_ip`/`own_mac`
/// (the only ARP response the fixed-gateway design needs in 10a/10b).
pub fn build_arp_reply(request: &ArpPacket, own_mac: [u8; 6], own_ip: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(&1u16.to_be_bytes()); // htype Ethernet
    out.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    out.push(6);
    out.push(4);
    out.extend_from_slice(&2u16.to_be_bytes()); // opcode reply
    out.extend_from_slice(&own_mac);
    out.extend_from_slice(&own_ip);
    out.extend_from_slice(&request.sender_mac);
    out.extend_from_slice(&request.sender_ip);
    out
}

// ---------------------------------------------------------------- transport

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket, UdpPacket};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

use crate::acl::Acl;
use crate::config::{IngressProto, ResolvedIngressRule, ResolvedVxlan};
use crate::router::Router;

const FLOW_TTL_TCP: Duration = Duration::from_secs(300);
const FLOW_TTL_UDP: Duration = Duration::from_secs(60);
const FLOW_TTL_ICMP: Duration = Duration::from_secs(30);
const MAX_FLOWS_GLOBAL: usize = 4096;
const MAX_FLOWS_PER_SESSION: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FlowKey {
    proto: u8, // 6 TCP, 17 UDP, 1 ICMP
    remote: Ipv4Addr,
    remote_port: u16,
    local: Ipv4Addr,
    local_port: u16,
}

#[derive(Debug, Clone)]
struct FlowEntry {
    sid: u64,
    expires: tokio::time::Instant,
}

fn in_cidr(ip: Ipv4Addr, cidr: (Ipv4Addr, u8)) -> bool {
    let mask = if cidr.1 == 0 {
        0
    } else {
        u32::MAX << (32 - cidr.1)
    };
    u32::from(ip) & mask == u32::from(cidr.0) & mask
}

/// Parse transport ports for flow keys. For ICMP Echo the identifier and
/// sequence are packed into the port fields (id -> remote_port side is the
/// peer, seq -> local_port) so an echo reply matches its request key.
fn flow_parts(ipv4: &[u8], inbound: bool) -> Result<(u8, Ipv4Addr, u16, Ipv4Addr, u16), String> {
    let ip = Ipv4Packet::new_checked(ipv4).map_err(|_| "bad inner ipv4".to_string())?;
    let src = ip.src_addr();
    let dst = ip.dst_addr();
    match ip.next_header() {
        IpProtocol::Tcp => {
            let t =
                TcpPacket::new_checked(ip.payload()).map_err(|_| "bad inner tcp".to_string())?;
            Ok((6, dst, t.dst_port(), src, t.src_port()))
        }
        IpProtocol::Udp => {
            let u =
                UdpPacket::new_checked(ip.payload()).map_err(|_| "bad inner udp".to_string())?;
            Ok((17, dst, u.dst_port(), src, u.src_port()))
        }
        IpProtocol::Icmp => {
            let ic = netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ip.payload())
                .map_err(|_| "bad inner icmp".to_string())?;
            let ok_type = if inbound {
                matches!(
                    ic.msg_type(),
                    netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoRequest
                        | netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoReply
                )
            } else {
                ic.msg_type() == netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoRequest
            };
            if !ok_type || ic.msg_code() != 0 {
                return Err("vxlan carries TCP/UDP/ICMP-Echo only".into());
            }
            Ok((1, dst, ic.echo_ident(), src, ic.echo_seq_no()))
        }
        _ => Err("vxlan carries TCP/UDP/ICMP-Echo only".into()),
    }
}

/// Re-express an ingress packet's flow tuple as the outbound key it
/// reverses: flow_parts returns (proto, dst, dport, src, sport) in
/// "packet order"; the stored outbound key is (remote=dst, …) from the
/// VPN side's perspective, which for a reply is exactly this packet's
/// (src, sport) as remote and (dst, dport) as local.
fn ingress_outbound_key(ipv4: &[u8]) -> Result<FlowKey, String> {
    let (proto, dst, dport, src, sport) = flow_parts(ipv4, true)?;
    Ok(FlowKey {
        proto,
        remote: src,
        remote_port: sport,
        local: dst,
        local_port: dport,
    })
}

/// Fixed single-VTEP VXLAN uplink (Phase 10b). Owns one UDP socket and the
/// reverse-flow table; the receive loop runs in a spawned task whose
/// handle is returned to the caller for shutdown management.
pub struct VxlanUplink {
    cfg: ResolvedVxlan,
    acl: Arc<Acl>,
    router: Arc<Router>,
    sock: Arc<UdpSocket>,
    flows: Arc<Mutex<HashMap<FlowKey, FlowEntry>>>,
}

impl VxlanUplink {
    /// Bind the underlay socket and spawn the receive loop.
    pub fn spawn(
        cfg: ResolvedVxlan,
        acl: Arc<Acl>,
        router: Arc<Router>,
    ) -> Result<(Arc<Self>, JoinHandle<()>), String> {
        let sock = std::net::UdpSocket::bind(cfg.bind)
            .map_err(|e| format!("vxlan bind {}: {e}", cfg.bind))?;
        sock.set_nonblocking(true)
            .map_err(|e| format!("vxlan socket nonblocking: {e}"))?;
        let sock = Arc::new(UdpSocket::from_std(sock).map_err(|e| format!("vxlan socket: {e}"))?);
        let up = Arc::new(Self {
            cfg,
            acl,
            router,
            sock: sock.clone(),
            flows: Arc::new(Mutex::new(HashMap::new())),
        });
        let task = {
            let up = up.clone();
            tokio::spawn(async move { up.clone().recv_loop().await })
        };
        Ok((up, task))
    }

    fn flow_ttl(proto: u8) -> Duration {
        match proto {
            6 => FLOW_TTL_TCP,
            17 => FLOW_TTL_UDP,
            _ => FLOW_TTL_ICMP,
        }
    }

    /// Insert/refresh the return flow for an outbound VPN->VXLAN packet.
    /// Fails closed at the per-session/global caps (no queueing).
    fn register_flow(&self, sid: u64, key: FlowKey) -> Result<(), String> {
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        let now = tokio::time::Instant::now();
        flows.retain(|_, v| v.expires > now);
        let entry = FlowEntry {
            sid,
            expires: now + Self::flow_ttl(key.proto),
        };
        if let Some(existing) = flows.get_mut(&key) {
            existing.sid = sid;
            existing.expires = entry.expires;
            return Ok(());
        }
        let per_session = flows.values().filter(|v| v.sid == sid).count();
        if per_session >= MAX_FLOWS_PER_SESSION || flows.len() >= MAX_FLOWS_GLOBAL {
            return Err("vxlan flow table full".into());
        }
        flows.insert(key, entry);
        Ok(())
    }

    /// Drop all flows belonging to a disconnected session (IP-reuse safety:
    /// a later session reusing the IP never inherits these flows).
    pub fn purge_session(&self, sid: u64) {
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        flows.retain(|_, v| v.sid != sid);
    }

    /// Send one validated IPv4 packet from a VPN session toward the VXLAN
    /// peer. Caller (Router classification + ACL) has already authorized
    /// the destination; this re-checks the route membership so a packet
    /// can never fall back to another path from here.
    pub async fn send_from_vpn(&self, sid: u64, ipv4: &[u8]) -> Result<(), String> {
        let (proto, remote, remote_port, local, local_port) = flow_parts(ipv4, false)?;
        if !self.cfg.routes.iter().any(|r| in_cidr(remote, *r)) {
            return Err("vxlan destination not in routes".into());
        }
        if ipv4.len() > inner_mtu(self.cfg.underlay_mtu) {
            return Err("vxlan inner packet exceeds underlay mtu".into());
        }
        let key = FlowKey {
            proto,
            remote,
            remote_port,
            local,
            local_port,
        };
        self.register_flow(sid, key)?;
        let frame = build_packet(
            self.cfg.vni,
            self.cfg.local_mac,
            self.cfg.gateway_mac,
            ETHERTYPE_IPV4,
            ipv4,
        );
        self.sock
            .send_to(&frame, self.cfg.peer)
            .await
            .map_err(|e| format!("vxlan send: {e}"))?;
        Ok(())
    }

    fn ingress_allowed(&self, parsed: &ParsedPacket, src: Ipv4Addr, dst: Ipv4Addr) -> bool {
        let (proto, rport, _dport) = match parsed.ethertype {
            ETHERTYPE_IPV4 => match flow_parts(&parsed.payload, true) {
                Ok((p, _, rp, _, _)) => (p, rp, 0u16),
                Err(_) => return false,
            },
            _ => return false,
        };
        let want = match proto {
            6 => IngressProto::Tcp,
            17 => IngressProto::Udp,
            1 => IngressProto::IcmpEcho,
            _ => return false,
        };
        self.cfg
            .ingress_allow
            .iter()
            .any(|r: &ResolvedIngressRule| {
                r.protocol == want
                    && in_cidr(src, r.source)
                    && in_cidr(dst, r.destination)
                    && (r.ports.is_empty() || r.ports.contains(&rport))
            })
    }

    async fn recv_loop(self: Arc<Self>) {
        let buf_cap = self.cfg.underlay_mtu + VXLAN_LEN + ETH_LEN + 64;
        let mut buf = vec![0u8; buf_cap];
        loop {
            let recv =
                tokio::time::timeout(Duration::from_secs(1), self.sock.recv_from(&mut buf)).await;
            match recv {
                Err(_) => {
                    // Idle tick: purge expired flows.
                    let now = tokio::time::Instant::now();
                    self.flows
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .retain(|_, v| v.expires > now);
                    continue;
                }
                Ok(Err(_)) => continue,
                Ok(Ok((n, from))) => {
                    self.handle_frame(&buf[..n], from).await;
                }
            }
        }
    }

    async fn handle_frame(&self, frame: &[u8], from: SocketAddr) {
        // Fixed peer only: source IP must be the configured VTEP
        // (source port is not assumed fixed, RFC 7348).
        if from.ip() != self.cfg.peer.ip() {
            return;
        }
        let parsed = match parse_packet(frame, self.cfg.vni) {
            Ok(p) => p,
            Err(_) => return,
        };
        if parsed.ethertype == ETHERTYPE_ARP {
            if let Ok(req) = parse_arp(&parsed.payload) {
                if req.opcode == 1 && req.target_ip == self.cfg.local_ip.octets() {
                    let reply_payload =
                        build_arp_reply(&req, self.cfg.local_mac, self.cfg.local_ip.octets());
                    let out = build_packet(
                        self.cfg.vni,
                        self.cfg.local_mac,
                        req.sender_mac,
                        ETHERTYPE_ARP,
                        &reply_payload,
                    );
                    let _ = self.sock.send_to(&out, self.cfg.peer).await;
                }
            }
            return;
        }
        // IPv4 ingress.
        let ip = match Ipv4Packet::new_checked(&parsed.payload) {
            Ok(ip) => ip,
            Err(_) => return,
        };
        if ip.total_len() as usize != parsed.payload.len() {
            return;
        }
        if ip.more_frags() || ip.frag_offset() != 0 {
            return; // no reassembly (Phase 10b)
        }
        let src = ip.src_addr();
        let dst = ip.dst_addr();
        if self.router.lookup_sid(dst).is_none() {
            return; // unassigned / reserved / not a VPN endpoint
        }
        if self.router.lookup_sid(src).is_some() {
            return; // spoofed VPN-pool source from the underlay
        }
        // Reverse-flow match first.
        let flow_ok = match ingress_outbound_key(&parsed.payload) {
            Ok(fwd) => {
                let flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
                match flows.get(&fwd) {
                    Some(entry) => {
                        entry.expires > tokio::time::Instant::now()
                            && Some(entry.sid) == self.router.lookup_sid(dst)
                    }
                    None => false,
                }
            }
            Err(_) => false,
        };
        if !flow_ok {
            if !self.ingress_allowed(&parsed, src, dst) {
                return;
            }
            // New inbound flow: the same egress deny/special-address policy
            // applies to the source (spec: deny priority, no exceptions).
            if !self.acl.is_external_allowed(src) {
                return;
            }
        }
        // Router hop: TTL decrement + checksum (drop at TTL 1).
        let hop = ip.hop_limit();
        if hop <= 1 {
            return;
        }
        let mut out = parsed.payload.clone();
        {
            let mut p = Ipv4Packet::new_unchecked(&mut out);
            p.set_hop_limit(hop - 1);
            p.set_checksum(0);
            p.fill_checksum();
        }
        let _ = self.router.deliver_to_ip(dst, &out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
    const DST: [u8; 6] = [0x02, 0, 0, 0, 0, 2];

    #[test]
    fn known_frame_layout() {
        let frame = build_packet(100, SRC, DST, ETHERTYPE_IPV4, &[0x45, 0x00]);
        // VXLAN: I-flag, reserved, VNI=100 (24-bit BE), reserved.
        assert_eq!(&frame[0..8], &[0x08, 0, 0, 0, 0, 0, 100, 0]);
        assert_eq!(&frame[8..14], &DST);
        assert_eq!(&frame[14..20], &SRC);
        assert_eq!(&frame[20..22], &[0x08, 0x00]);
        let parsed = parse_packet(&frame, 100).unwrap();
        assert_eq!(parsed.src_mac, SRC);
        assert_eq!(parsed.dst_mac, DST);
        assert_eq!(parsed.payload, vec![0x45, 0x00]);
    }

    #[test]
    fn parse_rejects() {
        let good = build_packet(7, SRC, DST, ETHERTYPE_IPV4, &[1, 2, 3]);
        assert!(parse_packet(&good[..10], 7).is_err()); // truncated
        let mut no_i = good.clone();
        no_i[0] = 0;
        assert!(parse_packet(&no_i, 7).is_err()); // I-flag clear
        assert!(parse_packet(&good, 8).is_err()); // wrong VNI
        let bad_type = build_packet(7, SRC, DST, 0x86DD, &[1]);
        assert!(parse_packet(&bad_type, 7).is_err()); // IPv6 inner unsupported
    }

    #[test]
    fn inner_mtu_subtracts_overhead() {
        assert_eq!(inner_mtu(1500), 1450);
        assert_eq!(inner_mtu(50), 0);
        assert_eq!(inner_mtu(10), 0);
    }

    #[test]
    fn arp_reply_roundtrip() {
        // Request: peer asks who-has 172.31.255.1 (us).
        let mut req_pkt = Vec::new();
        req_pkt.extend_from_slice(&1u16.to_be_bytes());
        req_pkt.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        req_pkt.push(6);
        req_pkt.push(4);
        req_pkt.extend_from_slice(&1u16.to_be_bytes());
        req_pkt.extend_from_slice(&SRC);
        req_pkt.extend_from_slice(&[172, 31, 255, 2]);
        req_pkt.extend_from_slice(&[0u8; 6]);
        req_pkt.extend_from_slice(&[172, 31, 255, 1]);
        let req = parse_arp(&req_pkt).unwrap();
        assert_eq!(req.opcode, 1);
        let reply = build_arp_reply(&req, DST, [172, 31, 255, 1]);
        let parsed = parse_arp(&reply).unwrap();
        assert_eq!(parsed.opcode, 2);
        assert_eq!(parsed.sender_mac, DST);
        assert_eq!(parsed.sender_ip, [172, 31, 255, 1]);
        assert_eq!(parsed.target_mac, SRC);
        assert_eq!(parsed.target_ip, [172, 31, 255, 2]);
        assert!(parse_arp(&reply[..10]).is_err());
    }
}
