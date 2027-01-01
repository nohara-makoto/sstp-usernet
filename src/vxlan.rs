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
    build_packet_into(&mut out, vni, src_mac, dst_mac, ethertype, payload);
    out
}

/// Build into a caller-owned buffer (cleared first), reusing its
/// allocation when capacity suffices. Research variant: avoids one
/// heap allocation per packet on the VXLAN send path.
pub fn build_packet_into(
    out: &mut Vec<u8>,
    vni: u32,
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    ethertype: u16,
    payload: &[u8],
) {
    out.clear();
    out.reserve(VXLAN_LEN + ETH_LEN + payload.len());
    out.push(VXLAN_I_FLAG);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&[(vni >> 16) as u8, (vni >> 8) as u8, vni as u8]);
    out.push(0);
    out.extend_from_slice(&dst_mac);
    out.extend_from_slice(&src_mac);
    out.extend_from_slice(&ethertype.to_be_bytes());
    out.extend_from_slice(payload);
}

/// Build an RFC 7348 VXLAN frame, refusing a VNI that does not fit the
/// 24-bit VNI field instead of silently truncating it. A truncated header
/// would alias a different VNI (for example `0x01000001` to `1`), so the
/// checked path is the one the L2 adapter and configuration use. The
/// unchecked `build_packet`/`build_packet_into` remain available for
/// legacy callers that already validated their VNI.
pub fn try_build_packet(
    vni: u32,
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    ethertype: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    if vni > 0x00FF_FFFF {
        return None;
    }
    let mut out = Vec::with_capacity(VXLAN_LEN + ETH_LEN + payload.len());
    build_packet_into(&mut out, vni, src_mac, dst_mac, ethertype, payload);
    Some(out)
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
    let (_vni, offset) = parse_vxlan_header(frame, expected_vni)?;
    if frame.len() < offset + ETH_LEN {
        return Err("vxlan frame too short".into());
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[offset..offset + 6]);
    src_mac.copy_from_slice(&frame[offset + 6..offset + 12]);
    let ethertype = u16::from_be_bytes([frame[offset + 12], frame[offset + 13]]);
    if ethertype != ETHERTYPE_IPV4 && ethertype != ETHERTYPE_ARP {
        return Err("unsupported inner ethertype".into());
    }
    Ok(ParsedPacket {
        src_mac,
        dst_mac,
        ethertype,
        payload: frame[offset + ETH_LEN..].to_vec(),
    })
}

/// Borrowed-payload parse: identical validation, no allocation.
/// The payload slice borrows from `frame` (recv buffer reuse path).
pub fn parse_packet_ref(frame: &[u8], expected_vni: u32) -> Result<ParsedPacketRef<'_>, String> {
    let (_vni, offset) = parse_vxlan_header(frame, expected_vni)?;
    if frame.len() < offset + ETH_LEN {
        return Err("vxlan frame too short".into());
    }
    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    dst_mac.copy_from_slice(&frame[offset..offset + 6]);
    src_mac.copy_from_slice(&frame[offset + 6..offset + 12]);
    let ethertype = u16::from_be_bytes([frame[offset + 12], frame[offset + 13]]);
    if ethertype != ETHERTYPE_IPV4 && ethertype != ETHERTYPE_ARP {
        return Err("unsupported inner ethertype".into());
    }
    Ok(ParsedPacketRef {
        src_mac,
        dst_mac,
        ethertype,
        payload: &frame[offset + ETH_LEN..],
    })
}

/// Shared VXLAN header helper: validates the fixed 8-byte header (I flag,
/// reserved bits ignored, 24-bit VNI) for `expected_vni` and returns the
/// VNI plus the offset of the inner Ethernet II frame. RFC 7348 §5: the
/// reserved bits are ignored on receipt; the VNI is the low 24 bits.
pub(crate) fn parse_vxlan_header(frame: &[u8], expected_vni: u32) -> Result<(u32, usize), String> {
    if frame.len() < VXLAN_LEN {
        return Err("vxlan header too short".into());
    }
    if frame[0] & VXLAN_I_FLAG == 0 {
        return Err("vxlan I-flag not set".into());
    }
    let vni = ((frame[4] as u32) << 16) | ((frame[5] as u32) << 8) | frame[6] as u32;
    if vni != expected_vni {
        return Err("vxlan vni mismatch".into());
    }
    Ok((vni, VXLAN_LEN))
}

/// Build the fixed 8-byte VXLAN header for `vni`: I flag, reserved zero
/// bits, 24-bit VNI, flags octet zero. Used by both the L3 and generic
/// Ethernet encapsulations so the header cannot drift between paths.
pub fn vxlan_header(vni: u32) -> [u8; VXLAN_LEN] {
    let mut h = [0u8; VXLAN_LEN];
    h[0] = VXLAN_I_FLAG;
    h[4] = (vni >> 16) as u8;
    h[5] = (vni >> 8) as u8;
    h[6] = vni as u8;
    h
}

/// A borrowed generic Ethernet-in-VXLAN view: the original inner Ethernet
/// II bytes (header + payload, any EtherType) with no reassembly, so the
/// L2 boundary does not depend on the IPv4/ARP-only L3 parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedEthVxlan<'a> {
    pub vni: u32,
    /// Inner Ethernet II frame, length >= ETH_LEN.
    pub frame: &'a [u8],
}

/// Parse a VXLAN-encapsulated arbitrary Ethernet frame for `expected_vni`.
/// Rejects only what the VXLAN header requires: a short frame, a missing
/// I-flag, a VNI mismatch, or an inner frame shorter than the Ethernet II
/// header. The EtherType and payload are opaque.
pub fn parse_eth_vxlan(frame: &[u8], expected_vni: u32) -> Result<ParsedEthVxlan<'_>, String> {
    let (vni, offset) = parse_vxlan_header(frame, expected_vni)?;
    if frame.len() < offset + ETH_LEN {
        return Err("inner eth frame too short".into());
    }
    Ok(ParsedEthVxlan {
        vni,
        frame: &frame[offset..],
    })
}

/// Encapsulate an arbitrary Ethernet II frame (>= ETH_LEN) with `vni`,
/// copying the inner bytes verbatim (no MAC/ethertype/payload split).
/// `None` when the inner frame is shorter than the Ethernet II header or
/// when `vni` does not fit the 24-bit VNI field (a truncated header would
/// alias a different VNI; this helper never does that).
///
/// This is the single generic encapsulation implementation: checked 24-bit
/// VNI, the fixed 8-byte RFC 7348 header, then `extend_from_slice(frame)`.
/// The L2 adapter and every raw encapsulation path call it so the header
/// cannot drift between paths.
pub fn encapsulate_eth_vxlan(vni: u32, frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < ETH_LEN {
        return None;
    }
    if vni > 0x00FF_FFFF {
        return None;
    }
    let mut out = Vec::with_capacity(VXLAN_LEN + frame.len());
    out.push(VXLAN_I_FLAG);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&[(vni >> 16) as u8, (vni >> 8) as u8, vni as u8]);
    out.push(0);
    out.extend_from_slice(frame);
    Some(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedPacketRef<'a> {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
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
const FLOW_TTL_TCP_CLOSING: Duration = Duration::from_secs(30);
const FLOW_TTL_UDP: Duration = Duration::from_secs(60);
const FLOW_TTL_ICMP: Duration = Duration::from_secs(30);
const MAX_FLOWS_GLOBAL: usize = 4096;
const MAX_FLOWS_PER_SESSION: usize = 128;

/// Typed reverse-flow keys (P2c): TCP, UDP and ICMP Echo never alias each
/// other. `remote` is the underlay-side endpoint, `local` the VPN endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FlowKey {
    Tcp {
        remote: Ipv4Addr,
        remote_port: u16,
        local: Ipv4Addr,
        local_port: u16,
    },
    Udp {
        remote: Ipv4Addr,
        remote_port: u16,
        local: Ipv4Addr,
        local_port: u16,
    },
    IcmpEcho {
        remote: Ipv4Addr,
        local: Ipv4Addr,
        ident: u16,
        seq: u16,
    },
}

impl FlowKey {
    /// The same exchange seen from the opposite direction.
    fn reversed(&self) -> FlowKey {
        match *self {
            FlowKey::Tcp {
                remote,
                remote_port,
                local,
                local_port,
            } => FlowKey::Tcp {
                remote: local,
                remote_port: local_port,
                local: remote,
                local_port: remote_port,
            },
            FlowKey::Udp {
                remote,
                remote_port,
                local,
                local_port,
            } => FlowKey::Udp {
                remote: local,
                remote_port: local_port,
                local: remote,
                local_port: remote_port,
            },
            FlowKey::IcmpEcho {
                remote,
                local,
                ident,
                seq,
            } => FlowKey::IcmpEcho {
                remote: local,
                local: remote,
                ident,
                seq,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TcpState {
    SynSent,
    /// VPN-initiated: SYN-ACK received, final ACK still outstanding.
    SynReceived,
    /// Peer-initiated: SYN-ACK sent, final ACK still outstanding.
    SynAckSent,
    Established,
    Closing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Initiator {
    Vpn,
    Peer,
}

#[derive(Debug, Clone)]
struct FlowEntry {
    sid: u64,
    gen: u64,
    expires: tokio::time::Instant,
    tcp: Option<(TcpState, Initiator)>,
    /// ICMP Echo initiator direction (R1b); None for TCP/UDP entries.
    icmp_ini: Option<Initiator>,
}

/// Minimal TCP flow state machine (P2b): not a general firewall, but a
/// bare tuple match never admits arbitrary TCP packets.
/// Returns the new state: Some(state) to keep, None to remove after this
/// packet, Err to reject the packet.
fn tcp_outbound(
    cur: Option<(TcpState, Initiator)>,
    syn: bool,
    ack: bool,
    fin: bool,
    rst: bool,
) -> Result<Option<(TcpState, Initiator)>, String> {
    match cur {
        None => {
            if syn && !ack {
                Ok(Some((TcpState::SynSent, Initiator::Vpn)))
            } else {
                Err("tcp outbound without SYN and no flow".into())
            }
        }
        Some((TcpState::SynSent, Initiator::Vpn)) => {
            if rst {
                Ok(None)
            } else if syn && !ack {
                Ok(Some((TcpState::SynSent, Initiator::Vpn))) // SYN retransmit
            } else {
                Err("tcp outbound before SYN-ACK".into())
            }
        }
        Some((TcpState::SynSent, Initiator::Peer)) => {
            if rst {
                Ok(None)
            } else if syn && ack {
                Ok(Some((TcpState::SynAckSent, Initiator::Peer)))
            } else {
                Err("tcp outbound not answering peer SYN with SYN-ACK".into())
            }
        }
        Some((TcpState::SynAckSent, Initiator::Peer)) => {
            if rst {
                Ok(None)
            } else if ack && !syn {
                Ok(Some((TcpState::Established, Initiator::Peer)))
            } else {
                Err("tcp outbound before peer final ACK".into())
            }
        }
        Some((TcpState::SynReceived, Initiator::Vpn)) => {
            if rst {
                Ok(None)
            } else if ack {
                Ok(Some((TcpState::Established, Initiator::Vpn)))
            } else {
                Err("tcp outbound before final ACK".into())
            }
        }
        Some((TcpState::Established, ini)) => {
            if rst {
                Ok(None)
            } else if fin {
                Ok(Some((TcpState::Closing, ini)))
            } else {
                Ok(Some((TcpState::Established, ini)))
            }
        }
        Some((TcpState::Closing, ini)) => {
            if rst {
                Ok(None)
            } else {
                Ok(Some((TcpState::Closing, ini)))
            }
        }
        // Unreachable combinations (state/initiator mismatch by construction).
        Some(_) => Err("tcp state/initiator mismatch".into()),
    }
}

fn tcp_inbound(
    cur: Option<(TcpState, Initiator)>,
    syn: bool,
    ack: bool,
    fin: bool,
    rst: bool,
) -> Result<Option<(TcpState, Initiator)>, String> {
    match cur {
        None => {
            if syn && !ack {
                Ok(Some((TcpState::SynSent, Initiator::Peer)))
            } else {
                Err("tcp inbound without SYN and no flow".into())
            }
        }
        Some((TcpState::SynSent, Initiator::Vpn)) => {
            if rst {
                Ok(None)
            } else if syn && ack {
                Ok(Some((TcpState::SynReceived, Initiator::Vpn)))
            } else {
                Err("tcp inbound before SYN-ACK".into())
            }
        }
        Some((TcpState::SynReceived, Initiator::Vpn)) => {
            if rst {
                Ok(None)
            } else if ack && !syn {
                Ok(Some((TcpState::Established, Initiator::Vpn)))
            } else if syn && ack {
                Ok(Some((TcpState::SynReceived, Initiator::Vpn))) // SYN-ACK retransmit
            } else {
                Err("tcp inbound before final ACK".into())
            }
        }
        Some((TcpState::SynAckSent, Initiator::Peer)) => {
            if rst {
                Ok(None)
            } else if ack && !syn {
                Ok(Some((TcpState::Established, Initiator::Peer)))
            } else {
                Err("tcp inbound before final ACK".into())
            }
        }
        Some((TcpState::SynSent, Initiator::Peer)) => {
            if rst {
                Ok(None)
            } else if syn && !ack {
                Ok(Some((TcpState::SynSent, Initiator::Peer))) // SYN retransmit
            } else {
                Err("tcp inbound not ACKing peer SYN".into())
            }
        }
        Some((TcpState::Established, ini)) => {
            if rst {
                Ok(None)
            } else if fin {
                Ok(Some((TcpState::Closing, ini)))
            } else {
                Ok(Some((TcpState::Established, ini)))
            }
        }
        Some((TcpState::Closing, ini)) => {
            if rst {
                Ok(None)
            } else {
                Ok(Some((TcpState::Closing, ini)))
            }
        }
        Some(_) => Err("tcp state/initiator mismatch".into()),
    }
}

/// Parsed transport endpoints of one inner IPv4 packet.
/// `key` is in packet perspective (remote = destination side).
struct FlowParts {
    key: FlowKey,
    is_echo_reply: bool,
    syn: bool,
    ack: bool,
    fin: bool,
    rst: bool,
}

fn flow_key_of(ipv4: &[u8], inbound: bool) -> Result<FlowParts, String> {
    let ip = Ipv4Packet::new_checked(ipv4).map_err(|_| "bad inner ipv4".to_string())?;
    let src = ip.src_addr();
    let dst = ip.dst_addr();
    match ip.next_header() {
        IpProtocol::Tcp => {
            let t =
                TcpPacket::new_checked(ip.payload()).map_err(|_| "bad inner tcp".to_string())?;
            Ok(FlowParts {
                key: FlowKey::Tcp {
                    remote: dst,
                    remote_port: t.dst_port(),
                    local: src,
                    local_port: t.src_port(),
                },
                is_echo_reply: false,
                syn: t.syn(),
                ack: t.ack(),
                fin: t.fin(),
                rst: t.rst(),
            })
        }
        IpProtocol::Udp => {
            let u =
                UdpPacket::new_checked(ip.payload()).map_err(|_| "bad inner udp".to_string())?;
            Ok(FlowParts {
                key: FlowKey::Udp {
                    remote: dst,
                    remote_port: u.dst_port(),
                    local: src,
                    local_port: u.src_port(),
                },
                is_echo_reply: false,
                syn: false,
                ack: false,
                fin: false,
                rst: false,
            })
        }
        IpProtocol::Icmp => {
            let ic = netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ip.payload())
                .map_err(|_| "bad inner icmp".to_string())?;
            use netstack_smoltcp::smoltcp::wire::Icmpv4Message;
            let is_reply = ic.msg_type() == Icmpv4Message::EchoReply;
            let ok_type = if inbound {
                matches!(
                    ic.msg_type(),
                    Icmpv4Message::EchoRequest | Icmpv4Message::EchoReply
                )
            } else {
                ic.msg_type() == Icmpv4Message::EchoRequest || is_reply
            };
            if !ok_type || ic.msg_code() != 0 {
                return Err("vxlan carries TCP/UDP/ICMP-Echo only".into());
            }
            Ok(FlowParts {
                key: FlowKey::IcmpEcho {
                    remote: dst,
                    local: src,
                    ident: ic.echo_ident(),
                    seq: ic.echo_seq_no(),
                },
                is_echo_reply: is_reply,
                syn: false,
                ack: false,
                fin: false,
                rst: false,
            })
        }
        _ => Err("vxlan carries TCP/UDP/ICMP-Echo only".into()),
    }
}

fn in_cidr(ip: Ipv4Addr, cidr: (Ipv4Addr, u8)) -> bool {
    let mask = if cidr.1 == 0 {
        0
    } else {
        u32::MAX << (32 - cidr.1)
    };
    u32::from(ip) & mask == u32::from(cidr.0) & mask
}

/// Fixed single-VTEP VXLAN uplink (Phase 10b). Owns one UDP socket and the
/// reverse-flow table; the receive loop runs in a spawned task whose
/// handle is returned to the caller for shutdown management.
pub struct VxlanUplink {
    cfg: ResolvedVxlan,
    acl: Arc<Acl>,
    router: Arc<Router>,
    sock: Arc<UdpSocket>,
    flows: Arc<Mutex<FlowTable>>,
    next_gen: std::sync::atomic::AtomicU64,
    send_scratch: Mutex<Vec<u8>>,
}

/// Flow table with incrementally maintained per-session counters and
/// lazy expiry (research candidate; see
/// docs/research/USERNET_PERFORMANCE_REVIEW.md).
/// Invariants: per_session[sid] always equals the number of entries
/// in `flows` with that sid; expired entries may linger in the map
/// but are never treated as live (per-key expiry check on access,
/// full purge only at cap pressure or periodic amortization).
#[derive(Default)]
struct FlowTable {
    flows: HashMap<FlowKey, FlowEntry>,
    per_session: HashMap<u64, usize>,
    ops_since_purge: u64,
}

const PURGE_EVERY_OPS: u64 = 1024;

impl FlowTable {
    fn dec(&mut self, sid: u64) {
        if let Some(c) = self.per_session.get_mut(&sid) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                self.per_session.remove(&sid);
            }
        }
    }

    fn purge_expired(&mut self, now: tokio::time::Instant) {
        self.flows.retain(|_, v| v.expires > now);
        self.per_session.clear();
        for v in self.flows.values() {
            *self.per_session.entry(v.sid).or_insert(0) += 1;
        }
        self.ops_since_purge = 0;
    }

    fn maybe_purge(&mut self, now: tokio::time::Instant) {
        self.ops_since_purge += 1;
        if self.ops_since_purge >= PURGE_EVERY_OPS {
            self.purge_expired(now);
        }
    }

    /// Live entry for `key`: expired entries are removed on access
    /// (counter decremented) and reported absent.
    fn live_get(&mut self, key: &FlowKey, now: tokio::time::Instant) -> Option<&FlowEntry> {
        let expired = self
            .flows
            .get(key)
            .map(|e| e.expires <= now)
            .unwrap_or(false);
        if expired {
            if let Some(old) = self.flows.remove(key) {
                self.dec(old.sid);
            }
            return None;
        }
        self.maybe_purge(now);
        self.flows.get(key)
    }

    fn live_cloned(&mut self, key: &FlowKey, now: tokio::time::Instant) -> Option<FlowEntry> {
        self.live_get(key, now).cloned()
    }

    /// Insert/refresh with O(1) counter checks. `fresh_gen` must be a
    /// never-reused generation from the uplink counter (fixes the
    /// delete+recreate generation-reuse rollback race).
    /// Returns (created_new, gen_applied).
    fn insert(
        &mut self,
        key: FlowKey,
        mut entry: FlowEntry,
        fresh_gen: u64,
    ) -> Result<(bool, u64), String> {
        let now = tokio::time::Instant::now();
        // Expired same-key entry: evict (counter) and treat as absent.
        let existing_live = match self.flows.get(&key) {
            Some(e) if e.expires > now => true,
            Some(_) => {
                let old_sid = self.flows.remove(&key).expect("present").sid;
                self.dec(old_sid);
                false
            }
            None => false,
        };
        if existing_live {
            let existing = self.flows.get_mut(&key).expect("live checked");
            if existing.sid != entry.sid {
                return Err("vxlan flow owned by another session".into());
            }
            entry.gen = fresh_gen;
            *existing = entry;
            self.maybe_purge(now);
            return Ok((false, fresh_gen));
        }
        let my = self.per_session.get(&entry.sid).copied().unwrap_or(0);
        if my >= MAX_FLOWS_PER_SESSION || self.flows.len() >= MAX_FLOWS_GLOBAL {
            // Cap pressure: one full purge + recount, then re-check.
            self.purge_expired(now);
            let my = self.per_session.get(&entry.sid).copied().unwrap_or(0);
            if my >= MAX_FLOWS_PER_SESSION || self.flows.len() >= MAX_FLOWS_GLOBAL {
                return Err("vxlan flow table full".into());
            }
        }
        entry.gen = fresh_gen;
        let sid = entry.sid;
        self.flows.insert(key, entry);
        *self.per_session.entry(sid).or_insert(0) += 1;
        self.maybe_purge(now);
        Ok((true, fresh_gen))
    }

    fn remove_if_gen(&mut self, key: &FlowKey, gen: u64) -> bool {
        match self.flows.get(key) {
            Some(e) if e.gen == gen => {
                let sid = e.sid;
                self.flows.remove(key);
                self.dec(sid);
                true
            }
            _ => false,
        }
    }

    fn remove_key(&mut self, key: &FlowKey) -> bool {
        match self.flows.remove(key) {
            Some(old) => {
                self.dec(old.sid);
                true
            }
            None => false,
        }
    }

    /// Restore a previous entry after failed delivery (caller checks
    /// that the current gen is still the one its update applied).
    fn restore(&mut self, key: FlowKey, prev: FlowEntry) {
        match self.flows.get(&key) {
            Some(cur) if cur.sid == prev.sid => {
                self.flows.insert(key, prev);
            }
            Some(_) => {
                // Different owner replaced it meanwhile: do not overwrite.
            }
            None => {
                let sid = prev.sid;
                self.flows.insert(key, prev);
                *self.per_session.entry(sid).or_insert(0) += 1;
            }
        }
    }

    fn purge_session(&mut self, sid: u64) {
        self.flows.retain(|_, v| v.sid != sid);
        self.per_session.remove(&sid);
    }

    #[allow(dead_code)]
    fn count(&self, sid: u64) -> usize {
        self.per_session.get(&sid).copied().unwrap_or(0)
    }
}

impl VxlanUplink {
    /// Bind the underlay socket and spawn the receive loop.
    pub fn spawn(
        cfg: ResolvedVxlan,
        acl: Arc<Acl>,
        router: Arc<Router>,
    ) -> Result<(Arc<Self>, JoinHandle<()>), String> {
        // Plain bind (no SO_REUSEADDR): a second instance must not be able
        // to silently co-bind the underlay port (Q4). Real-VTEP rigs put
        // the kernel device in a separate netns instead.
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
            flows: Arc::new(Mutex::new(FlowTable::default())),
            next_gen: std::sync::atomic::AtomicU64::new(1),
            send_scratch: Mutex::new(Vec::new()),
        });
        let task = {
            let up = up.clone();
            tokio::spawn(async move { up.clone().recv_loop().await })
        };
        Ok((up, task))
    }

    fn flow_ttl(key: &FlowKey, tcp: Option<(TcpState, Initiator)>) -> Duration {
        match key {
            FlowKey::Tcp { .. } => {
                if matches!(tcp, Some((TcpState::Closing, _))) {
                    FLOW_TTL_TCP_CLOSING
                } else {
                    FLOW_TTL_TCP
                }
            }
            FlowKey::Udp { .. } => FLOW_TTL_UDP,
            FlowKey::IcmpEcho { .. } => FLOW_TTL_ICMP,
        }
    }

    /// Drop all flows belonging to a disconnected session (IP-reuse safety:
    /// a later session reusing the IP never inherits these flows).
    pub fn purge_session(&self, sid: u64) {
        let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        table.purge_session(sid);
    }

    fn fresh_gen(&self) -> u64 {
        self.next_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// Send one validated IPv4 packet from a VPN session toward the VXLAN
    /// peer. Caller (Router classification + ACL) has already authorized
    /// the destination; this re-checks route membership, flow state and
    /// (for ICMP replies) an existing ingress-created flow, and never
    /// falls back to another path.
    pub async fn send_from_vpn(&self, sid: u64, ipv4: &[u8]) -> Result<(), String> {
        let parts = flow_key_of(ipv4, false)?;
        let key = parts.key;
        let is_reply = parts.is_echo_reply;
        let (syn, ack, fin, rst) = (parts.syn, parts.ack, parts.fin, parts.rst);
        let (remote, _rport) = match &key {
            FlowKey::Tcp {
                remote,
                remote_port,
                ..
            }
            | FlowKey::Udp {
                remote,
                remote_port,
                ..
            } => (*remote, *remote_port),
            FlowKey::IcmpEcho { remote, .. } => (*remote, 0),
        };
        if !self.cfg.routes.iter().any(|r| in_cidr(remote, *r)) {
            return Err("vxlan destination not in routes".into());
        }
        if ipv4.len() > inner_mtu(self.cfg.underlay_mtu) {
            return Err("vxlan inner packet exceeds underlay mtu".into());
        }
        // Flow bookkeeping with TCP state tracking.
        let (_applied_tcp, remove_after, created_new, created_gen) = {
            let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            let now = tokio::time::Instant::now();
            let cur = table
                .live_get(&key, now)
                .and_then(|e| if e.sid == sid { e.tcp } else { None });
            let (new_tcp, remove_after) = if matches!(key, FlowKey::Tcp { .. }) {
                let next = tcp_outbound(cur, syn, ack, fin, rst)?;
                let remove = next.is_none();
                (next, remove)
            } else if is_reply {
                // ICMP Echo Reply from the VPN side: only against an
                // existing ingress-created flow owned by *this* session
                // (sid + expiry); never mint a new one (Q3c).
                let has = table
                    .live_get(&key, now)
                    .map(|e| e.sid == sid && e.icmp_ini == Some(Initiator::Peer))
                    .unwrap_or(false);
                if has {
                    (None, false)
                } else {
                    return Err("icmp echo reply without flow".into());
                }
            } else {
                // A fresh outbound Echo Request must not collide with a
                // peer-initiated entry for the same tuple (R1b).
                if matches!(key, FlowKey::IcmpEcho { .. }) && !is_reply {
                    if let Some(e) = table.live_get(&key, now) {
                        if e.icmp_ini == Some(Initiator::Peer) {
                            return Err("icmp echo direction collision".into());
                        }
                    }
                }
                (None, false)
            };
            if remove_after {
                // RST: flow is removed after this packet is sent (below).
                (new_tcp, true, false, 0)
            } else {
                let (created, gen) = table.insert(
                    key,
                    FlowEntry {
                        sid,
                        gen: 0,
                        expires: now + Self::flow_ttl(&key, new_tcp),
                        tcp: new_tcp,
                        icmp_ini: if matches!(key, FlowKey::IcmpEcho { .. }) && !is_reply {
                            Some(Initiator::Vpn)
                        } else {
                            None
                        },
                    },
                    self.fresh_gen(),
                )?;
                (new_tcp, false, created, gen)
            }
        };
        let mut frame = {
            let mut g = self.send_scratch.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *g)
        };
        build_packet_into(
            &mut frame,
            self.cfg.vni,
            self.cfg.local_mac,
            self.cfg.gateway_mac,
            ETHERTYPE_IPV4,
            ipv4,
        );
        let send_result = tokio::time::timeout(
            Duration::from_secs(5),
            self.sock.send_to(&frame, self.cfg.peer),
        )
        .await;
        {
            let mut g = self.send_scratch.lock().unwrap_or_else(|e| e.into_inner());
            *g = frame;
        }
        match send_result {
            Ok(Ok(n)) => {
                tracing::debug!(sid, bytes = n, "vxlan frame sent to peer");
            }
            Ok(Err(e)) => {
                if created_new {
                    let mut table = self
                        .flows
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    table.remove_if_gen(&key, created_gen);
                }
                return Err(format!("vxlan send: {e}"));
            }
            Err(_) => {
                if created_new {
                    let mut table = self
                        .flows
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    table.remove_if_gen(&key, created_gen);
                }
                return Err("vxlan send timeout".into());
            }
        }
        if remove_after {
            let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            table.remove_key(&key);
        }
        Ok(())
    }

    fn ingress_allowed(&self, key: &FlowKey, src: Ipv4Addr, dst: Ipv4Addr) -> bool {
        let (want, dport) = match key {
            FlowKey::Tcp { local_port, .. } => (IngressProto::Tcp, *local_port),
            FlowKey::Udp { local_port, .. } => (IngressProto::Udp, *local_port),
            FlowKey::IcmpEcho { .. } => (IngressProto::IcmpEcho, 0),
        };
        // NOTE: `key` here is the reversed (outbound) key: local_port is the
        // VPN-side destination port the ingress rule governs (Q3a).
        self.cfg
            .ingress_allow
            .iter()
            .any(|r: &ResolvedIngressRule| {
                r.protocol == want
                    && in_cidr(src, r.source)
                    && in_cidr(dst, r.destination)
                    && (r.ports.is_empty() || r.ports.contains(&dport))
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
                    let now = tokio::time::Instant::now();
                    self.flows
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .purge_expired(now);
                    continue;
                }
                Ok(Err(_)) => {
                    // Back off instead of busy-looping on a broken socket.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                Ok(Ok((n, from))) => {
                    if n >= buf_cap {
                        continue; // possibly truncated oversize datagram
                    }
                    self.handle_frame(&buf[..n], from).await;
                }
            }
        }
    }

    async fn handle_frame(&self, frame: &[u8], from: SocketAddr) {
        tracing::debug!(from = %from, len = frame.len(), "vxlan frame received");
        // Fixed peer only: source IP must be the configured VTEP
        // (source port is not assumed fixed, RFC 7348).
        if from.ip() != self.cfg.peer.ip() {
            tracing::debug!(from = %from, "vxlan drop: peer ip mismatch");
            return;
        }
        let parsed = match parse_packet_ref(frame, self.cfg.vni) {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!(error = %e, "vxlan drop: parse_packet");
                return;
            }
        };
        // Ethernet addressing must match the fixed link endpoints. ARP
        // requests legitimately use the broadcast MAC as destination
        // (target MAC is unresolved by definition), so the dst check is
        // waived for ARP only; sender identity stays strict (Q4).
        const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
        let dst_ok = parsed.dst_mac == self.cfg.local_mac
            || (parsed.ethertype == ETHERTYPE_ARP && parsed.dst_mac == BROADCAST_MAC);
        if parsed.src_mac != self.cfg.gateway_mac || !dst_ok {
            tracing::debug!("vxlan drop: eth mac mismatch");
            return;
        }
        if parsed.ethertype == ETHERTYPE_ARP {
            tracing::debug!(len = parsed.payload.len(), "vxlan arp candidate");
            if let Ok(req) = parse_arp(parsed.payload) {
                // Real kernels ARP from the LAN host's own IP (not the
                // gateway/next-hop IP), so sender identity is the fixed
                // gateway MAC plus a route-member sender IP (Q4).
                let sender_ip = Ipv4Addr::from(req.sender_ip);
                let from_gateway = req.sender_mac == self.cfg.gateway_mac
                    && (sender_ip == self.cfg.gateway_ip
                        || self.cfg.routes.iter().any(|r| in_cidr(sender_ip, *r)));
                // Any target MAC is accepted: a normal ARP Request has an
                // unresolved (often zero) target MAC. Sender identity and
                // target IP remain strict (Q4).
                if req.opcode == 1 && from_gateway && req.target_ip == self.cfg.local_ip.octets() {
                    let reply_payload =
                        build_arp_reply(&req, self.cfg.local_mac, self.cfg.local_ip.octets());
                    let mut out = {
                        let mut g = self.send_scratch.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *g)
                    };
                    build_packet_into(
                        &mut out,
                        self.cfg.vni,
                        self.cfg.local_mac,
                        req.sender_mac,
                        ETHERTYPE_ARP,
                        &reply_payload,
                    );
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        self.sock.send_to(&out, self.cfg.peer),
                    )
                    .await;
                    {
                        let mut g = self.send_scratch.lock().unwrap_or_else(|e| e.into_inner());
                        *g = out;
                    }
                }
            }
            return;
        }
        // IPv4 ingress: full inner validation.
        let payload = parsed.payload;
        let ip = match Ipv4Packet::new_checked(payload) {
            Ok(ip) => ip,
            Err(_) => {
                tracing::debug!("vxlan drop: inner ipv4 parse");
                return;
            }
        };
        if !ip.verify_checksum() {
            tracing::debug!("vxlan drop: inner ipv4 checksum");
            return;
        }
        let total_len = ip.total_len() as usize;
        if total_len < 20 || total_len > payload.len() {
            tracing::debug!(
                total_len,
                payload_len = payload.len(),
                "vxlan drop: inner total_len"
            );
            return;
        }
        if total_len > inner_mtu(self.cfg.underlay_mtu) {
            tracing::debug!(total_len, "vxlan drop: inner mtu");
            return;
        }
        // Ethernet padding beyond the IP total length is tolerated only
        // when it is all zero (minimum-frame padding from real hardware);
        // anything else is a malformed datagram, not slack to relax into.
        if total_len < payload.len() && payload[total_len..].iter().any(|b| *b != 0) {
            tracing::debug!("vxlan drop: nonzero padding");
            return;
        }
        let payload = &payload[..total_len];
        // TTL expiry is rejected before any flow state is touched (R1c).
        if ip.hop_limit() <= 1 {
            tracing::debug!("vxlan drop: ttl");
            return;
        }
        if ip.more_frags() || ip.frag_offset() != 0 {
            tracing::debug!("vxlan drop: fragment");
            return; // no reassembly (Phase 10b)
        }
        let src = ip.src_addr();
        let dst = ip.dst_addr();
        if src == dst || self.router.is_in_subnet(src) {
            tracing::debug!(src = %src, "vxlan drop: subnet spoof");
            return; // VPN-subnet spoof from the underlay: drop
        }
        if !self.cfg.routes.iter().any(|r| in_cidr(src, *r)) {
            tracing::debug!(src = %src, routes = ?self.cfg.routes, "vxlan drop: src not in routes");
            return; // ingress source must lie in a configured external route
        }
        if !self.acl.is_external_allowed(src) {
            tracing::debug!(src = %src, "vxlan drop: acl");
            return; // deny/special-address policy applies to return flows too
        }
        let Some(dst_sid) = self.router.lookup_sid(dst) else {
            tracing::debug!(dst = %dst, "vxlan drop: no session for dst");
            return; // unassigned / reserved / not a VPN endpoint
        };
        // Flow / ingress admission (typed keys; ICMP direction-correct).
        let parts = match flow_key_of(payload, true) {
            Ok(v) => v,
            Err(e) => {
                tracing::debug!(error = %e, "vxlan drop: flow parse");
                return;
            }
        };
        let (key_in, is_reply, syn, ack, fin, rst) = (
            parts.key,
            parts.is_echo_reply,
            parts.syn,
            parts.ack,
            parts.fin,
            parts.rst,
        );
        let outbound_key = key_in.reversed();
        let mut remove_flow = false;
        let mut created_new_flow = false;
        let mut created_gen: u64 = 0;
        let mut applied_gen: Option<u64> = None;
        let prev_entry: Option<FlowEntry>;
        {
            let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            let now = tokio::time::Instant::now();
            prev_entry = table.live_cloned(&outbound_key, now);
            let existing = table.live_get(&outbound_key, now).and_then(|e| {
                if e.sid == dst_sid {
                    e.tcp
                } else {
                    None
                }
            });
            let is_tcp = matches!(outbound_key, FlowKey::Tcp { .. });
            let is_icmp_reply = matches!(outbound_key, FlowKey::IcmpEcho { .. }) && is_reply;
            if is_tcp {
                match tcp_inbound(existing, syn, ack, fin, rst) {
                    Ok(next) => {
                        if existing.is_none() {
                            // New inbound flow: needs an explicit ingress rule.
                            if !self.ingress_allowed(&outbound_key, src, dst) {
                                return;
                            }
                            if !self.acl.is_external_allowed(src) {
                                return;
                            }
                        }
                        match next {
                            Some(state) => {
                                let created = table.insert(
                                    outbound_key,
                                    FlowEntry {
                                        sid: dst_sid,
                                        gen: 0,
                                        expires: now + Self::flow_ttl(&outbound_key, Some(state)),
                                        tcp: Some(state),
                                        icmp_ini: None,
                                    },
                                    self.fresh_gen(),
                                );
                                match created {
                                    Ok((c, g)) => {
                                        applied_gen = Some(g);
                                        if existing.is_none() && c {
                                            created_new_flow = true;
                                            created_gen = g;
                                        }
                                    }
                                    Err(_) => return,
                                }
                            }
                            None => {
                                remove_flow = true;
                            }
                        }
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "vxlan drop: tcp inbound transition");
                        return;
                    }
                }
            } else if is_icmp_reply {
                // Echo Reply: only against an existing VPN-initiated flow
                // (initiator recorded at creation; R1b).
                let has_flow = table
                    .live_get(&outbound_key, now)
                    .map(|e| e.sid == dst_sid && e.icmp_ini == Some(Initiator::Vpn))
                    .unwrap_or(false);
                if !has_flow {
                    return;
                }
                if !self.acl.is_external_allowed(src) {
                    return;
                }
            } else if matches!(outbound_key, FlowKey::IcmpEcho { .. }) && !is_reply {
                // ICMP Echo Request from the peer: only a peer-initiated
                // entry (or a fresh ingress-created one) may proceed; a
                // request colliding with a VPN-initiated tuple is dropped
                // (R1b direction separation).
                let peer_ini = table
                    .live_get(&outbound_key, now)
                    .map(|e| e.icmp_ini == Some(Initiator::Peer))
                    .unwrap_or(false);
                let vpn_ini = table
                    .live_get(&outbound_key, now)
                    .map(|e| e.icmp_ini == Some(Initiator::Vpn))
                    .unwrap_or(false);
                if vpn_ini {
                    tracing::debug!("vxlan drop: icmp request collides with vpn-initiated flow");
                    return;
                }
                if !peer_ini {
                    if !self.ingress_allowed(&outbound_key, src, dst)
                        || !self.acl.is_external_allowed(src)
                    {
                        return;
                    }
                    match table.insert(
                        outbound_key,
                        FlowEntry {
                            sid: dst_sid,
                            gen: 0,
                            expires: now + Self::flow_ttl(&outbound_key, None),
                            tcp: None,
                            icmp_ini: Some(Initiator::Peer),
                        },
                        self.fresh_gen(),
                    ) {
                        Ok((c, g)) => {
                            applied_gen = Some(g);
                            created_new_flow = c;
                            created_gen = g;
                        }
                        Err(_) => return,
                    }
                }
            } else {
                // UDP (or ICMP request matching an existing flow).
                let has_flow = table
                    .live_get(&outbound_key, now)
                    .map(|e| e.sid == dst_sid)
                    .unwrap_or(false);
                tracing::debug!(?outbound_key, has_flow, "vxlan udp admission");
                if !has_flow {
                    if !self.ingress_allowed(&outbound_key, src, dst)
                        || !self.acl.is_external_allowed(src)
                    {
                        return;
                    }
                    match table.insert(
                        outbound_key,
                        FlowEntry {
                            sid: dst_sid,
                            gen: 0,
                            expires: now + Self::flow_ttl(&outbound_key, None),
                            tcp: None,
                            icmp_ini: None,
                        },
                        self.fresh_gen(),
                    ) {
                        Ok((c, g)) => {
                            applied_gen = Some(g);
                            created_new_flow = c;
                            created_gen = g;
                        }
                        Err(_) => return,
                    }
                }
            }
        }
        // Router hop: TTL decrement + checksum (drop at TTL 1), then strict
        // session-bound delivery (sid re-validated at delivery time, P2a).
        let hop = ip.hop_limit();
        if hop <= 1 {
            tracing::debug!("vxlan drop: ttl");
            return;
        }
        let mut out = payload.to_vec();
        {
            let mut p = Ipv4Packet::new_unchecked(&mut out);
            p.set_hop_limit(hop - 1);
            p.set_checksum(0);
            p.fill_checksum();
        }
        let delivered = self.router.deliver_to_session(dst_sid, dst, &out);
        if let Err(e) = &delivered {
            tracing::debug!(sid = dst_sid, error = %e, "vxlan drop: deliver failed");
        }
        if delivered.is_ok() {
            tracing::debug!(sid = dst_sid, "vxlan delivered to session");
        }
        if delivered.is_err() && created_new_flow {
            let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            table.remove_if_gen(&outbound_key, created_gen);
        }
        if delivered.is_err() {
            if let Some(prev) = prev_entry {
                if let Some(applied) = applied_gen {
                    let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
                    // Restore only if our own update is still the latest
                    // (current gen == the unique gen we applied); a newer
                    // update by another task must not be overwritten (B2),
                    // and a deleted+recreated flow can never alias it
                    // because generations are never reused.
                    if table.flows.get(&outbound_key).map(|e| e.gen) == Some(applied) {
                        table.restore(outbound_key, prev);
                    }
                }
            }
        }
        if delivered.is_ok() && remove_flow {
            let mut table = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            table.remove_key(&outbound_key);
        }
    }
}

/// RAII session-flow purge guard: drops VXLAN return flows when the owning
/// session scope ends for any reason (including panic unwind).
pub struct VxlanPurgeGuard {
    up: Option<Arc<VxlanUplink>>,
    sid: u64,
}

impl VxlanPurgeGuard {
    pub fn new(up: Option<Arc<VxlanUplink>>, sid: u64) -> Self {
        Self { up, sid }
    }
}

impl Drop for VxlanPurgeGuard {
    fn drop(&mut self) {
        if let Some(up) = &self.up {
            up.purge_session(self.sid);
        }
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
    fn tcp_state_transitions() {
        use super::Initiator::*;
        use super::TcpState::*;
        // VPN-initiated: SYN -> (inbound SYN-ACK) SynReceived -> (outbound
        // final ACK) Established -> FIN -> Closing.
        let s = tcp_outbound(None, true, false, false, false).unwrap();
        assert_eq!(s, Some((SynSent, Vpn)));
        assert!(tcp_outbound(None, false, true, false, false).is_err()); // ACK w/o SYN
        assert!(tcp_outbound(None, false, false, false, false).is_err());
        let s = tcp_inbound(s, true, true, false, false).unwrap();
        assert_eq!(s, Some((SynReceived, Vpn)));
        // Segment without ACK before the final ACK completes: rejected.
        assert!(tcp_inbound(s, false, false, false, false).is_err());
        assert_eq!(
            tcp_outbound(s, false, true, false, false).unwrap(),
            Some((Established, Vpn))
        );
        assert_eq!(
            tcp_outbound(Some((Established, Vpn)), false, true, true, false).unwrap(),
            Some((Closing, Vpn))
        );
        assert_eq!(
            tcp_inbound(Some((Established, Vpn)), false, true, false, true).unwrap(),
            None
        );
        // Peer-initiated via ingress: SYN -> (outbound SYN-ACK) Established.
        let p = tcp_inbound(None, true, false, false, false).unwrap();
        assert_eq!(p, Some((SynSent, Peer)));
        assert!(tcp_inbound(None, true, true, false, false).is_err()); // SYN-ACK unsolicited
                                                                       // A bare ACK does not answer a peer SYN; only SYN-ACK progresses.
        assert!(tcp_outbound(p, false, true, false, false).is_err());
        let p = tcp_outbound(p, true, true, false, false).unwrap();
        assert_eq!(p, Some((SynAckSent, Peer)));
        // Peer's final ACK (possibly with data) completes the handshake.
        assert_eq!(
            tcp_inbound(p, false, true, false, false).unwrap(),
            Some((Established, Peer))
        );
        assert!(tcp_outbound(None, true, true, false, false).is_err());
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
    fn udp_key(local_port: u16) -> FlowKey {
        FlowKey::Udp {
            remote: Ipv4Addr::new(10, 20, 0, 5),
            remote_port: 9999,
            local: Ipv4Addr::new(10, 100, 0, 10),
            local_port,
        }
    }

    fn entry(sid: u64, expires: tokio::time::Instant) -> FlowEntry {
        FlowEntry {
            sid,
            gen: 0,
            expires,
            tcp: None,
            icmp_ini: None,
        }
    }

    #[test]
    fn expired_flows_purged_and_cap_recovered() {
        let now = tokio::time::Instant::now();
        let mut table = FlowTable::default();
        // Fill the per-session cap with expired entries (inserted
        // directly to simulate a table aged past expiry).
        for i in 0..MAX_FLOWS_PER_SESSION as u16 {
            table
                .flows
                .insert(udp_key(48000 + i), entry(7, now - Duration::from_secs(1)));
        }
        table.per_session.insert(7, MAX_FLOWS_PER_SESSION);
        // Fresh insert at cap pressure must purge expired and succeed.
        let (created, _gen) = table
            .insert(udp_key(59999), entry(7, now + Duration::from_secs(60)), 42)
            .expect("insert after expiry purge must succeed");
        assert!(created);
        assert_eq!(table.flows.len(), 1, "only the fresh entry remains");
        assert_eq!(table.count(7), 1, "counter consistent after purge");
    }

    #[test]
    fn expired_entry_does_not_block_same_key_refresh() {
        let now = tokio::time::Instant::now();
        let mut table = FlowTable::default();
        table
            .flows
            .insert(udp_key(48000), entry(7, now - Duration::from_secs(1)));
        table.per_session.insert(7, 1);
        let (created, gen) = table
            .insert(udp_key(48000), entry(7, now + Duration::from_secs(60)), 42)
            .unwrap();
        assert!(created);
        assert_eq!(gen, 42, "fresh generation is applied, never reused 0");
        assert_eq!(table.count(7), 1);
    }

    #[test]
    fn flow_gen_unique_and_sid_conflict_rejected() {
        let now = tokio::time::Instant::now();
        let mut table = FlowTable::default();
        let (_c, g1) = table
            .insert(udp_key(48000), entry(7, now + Duration::from_secs(60)), 10)
            .unwrap();
        let (created, g2) = table
            .insert(udp_key(48000), entry(7, now + Duration::from_secs(60)), 11)
            .unwrap();
        assert!(!created);
        assert_eq!(
            (g1, g2),
            (10, 11),
            "refresh applies the fresh unique generation"
        );
        assert!(table
            .insert(udp_key(48000), entry(8, now + Duration::from_secs(60)), 12)
            .is_err());
        // Delete + recreate same key: generation must never repeat an
        // older value (rollback aliasing regression guard).
        assert!(table.remove_if_gen(&udp_key(48000), 11));
        assert_eq!(table.count(7), 0);
        let (_c, g3) = table
            .insert(udp_key(48000), entry(7, now + Duration::from_secs(60)), 13)
            .unwrap();
        assert_eq!(g3, 13);
        assert!(
            !table.remove_if_gen(&udp_key(48000), 11),
            "stale gen must not remove recreated flow"
        );
        assert_eq!(table.count(7), 1);
        assert!(table.remove_if_gen(&udp_key(48000), 13));
        assert_eq!(table.count(7), 0);
    }

    #[test]
    fn purge_session_clears_counter() {
        let now = tokio::time::Instant::now();
        let mut table = FlowTable::default();
        table
            .insert(udp_key(1), entry(7, now + Duration::from_secs(60)), 1)
            .unwrap();
        table
            .insert(udp_key(2), entry(7, now + Duration::from_secs(60)), 2)
            .unwrap();
        table
            .insert(udp_key(3), entry(8, now + Duration::from_secs(60)), 3)
            .unwrap();
        table.purge_session(7);
        assert_eq!(table.count(7), 0);
        assert_eq!(table.count(8), 1);
        assert_eq!(table.flows.len(), 1);
    }
}

#[cfg(test)]
mod perf_bench {
    use super::*;
    use std::time::Instant;

    fn udp_key(i: u32) -> FlowKey {
        FlowKey::Udp {
            remote: Ipv4Addr::new(10, 20, 0, 5),
            remote_port: 9999,
            local: Ipv4Addr::new(10, 100, 0, 10),
            local_port: (10000 + i) as u16,
        }
    }
    fn entry(sid: u64, expires: tokio::time::Instant) -> FlowEntry {
        FlowEntry {
            sid,
            gen: 0,
            expires,
            tcp: None,
            icmp_ini: None,
        }
    }

    /// Frozen (pre-candidate) algorithm, reproduced for comparison:
    /// retain-purge on every insert + per-session count by full scan.
    fn old_insert(
        flows: &mut HashMap<FlowKey, FlowEntry>,
        key: FlowKey,
        mut entry: FlowEntry,
    ) -> Result<(bool, u64), String> {
        let now = tokio::time::Instant::now();
        flows.retain(|_, v| v.expires > now);
        if let Some(existing) = flows.get_mut(&key) {
            if existing.sid != entry.sid {
                return Err("vxlan flow owned by another session".into());
            }
            entry.gen = existing.gen + 1;
            let gen = entry.gen;
            *existing = entry;
            return Ok((false, gen));
        }
        let per_session = flows.values().filter(|v| v.sid == entry.sid).count();
        if per_session >= MAX_FLOWS_PER_SESSION || flows.len() >= MAX_FLOWS_GLOBAL {
            return Err("vxlan flow table full".into());
        }
        let gen = entry.gen;
        flows.insert(key, entry);
        Ok((true, gen))
    }

    #[test]
    #[ignore = "perf bench: run with cargo test --release --lib -- --ignored --nocapture bench_"]
    fn bench_flow_insert_old_vs_new() {
        for &n in &[128usize, 1024, 4000] {
            let now = tokio::time::Instant::now();
            let reps = 2000u32;
            // Old algorithm on raw HashMap.
            let mut flows: HashMap<FlowKey, FlowEntry> = HashMap::new();
            for i in 0..n as u32 {
                flows.insert(
                    udp_key(i),
                    entry(1000 + (i as u64 % 32), now + Duration::from_secs(300)),
                );
            }
            let t0 = Instant::now();
            for r in 0..reps {
                let k = udp_key(50000 + r);
                let _ = old_insert(&mut flows, k, entry(7, now + Duration::from_secs(60)));
                flows.remove(&k);
            }
            let old_insert_ns = t0.elapsed().as_nanos() as f64 / reps as f64;
            let t0 = Instant::now();
            for _ in 0..reps {
                let _ = old_insert(
                    &mut flows,
                    udp_key(1),
                    entry(1001, now + Duration::from_secs(60)),
                );
            }
            let old_refresh_ns = t0.elapsed().as_nanos() as f64 / reps as f64;

            // New FlowTable candidate.
            let mut table = FlowTable::default();
            for i in 0..n as u32 {
                let sid = 1000 + (i as u64 % 32);
                table
                    .flows
                    .insert(udp_key(i), entry(sid, now + Duration::from_secs(300)));
                *table.per_session.entry(sid).or_insert(0) += 1;
            }
            let mut gen = 1_000_000u64;
            let t0 = Instant::now();
            for r in 0..reps {
                let k = udp_key(50000 + r);
                gen += 1;
                let _ = table.insert(k, entry(7, now + Duration::from_secs(60)), gen);
                table.remove_key(&k);
            }
            let new_insert_ns = t0.elapsed().as_nanos() as f64 / reps as f64;
            let t0 = Instant::now();
            for _ in 0..reps {
                gen += 1;
                let _ = table.insert(udp_key(1), entry(1001, now + Duration::from_secs(60)), gen);
            }
            let new_refresh_ns = t0.elapsed().as_nanos() as f64 / reps as f64;
            println!(
                "BENCH n={n} old_insert={old_insert_ns:.0}ns old_refresh={old_refresh_ns:.0}ns new_insert={new_insert_ns:.0}ns new_refresh={new_refresh_ns:.0}ns"
            );
        }
    }
    #[test]
    #[ignore = "perf bench: run with cargo test --release --lib -- --ignored --nocapture bench_"]
    fn bench_copy_paths() {
        for &size in &[64usize, 512, 1400] {
            let payload = vec![0xABu8; size];
            let reps = 20000u32;
            // Allocating build + allocating parse (frozen behaviour).
            let t0 = Instant::now();
            let mut sink = 0usize;
            for _ in 0..reps {
                let f = build_packet(
                    100,
                    [2, 0, 0, 0, 0, 1],
                    [2, 0, 0, 0, 0, 2],
                    ETHERTYPE_IPV4,
                    &payload,
                );
                let p = parse_packet(&f, 100).unwrap();
                sink += p.payload.len();
            }
            let alloc_ns = t0.elapsed().as_nanos() as f64 / reps as f64;
            // Reuse buffer + borrowed parse.
            let mut buf: Vec<u8> = Vec::new();
            let t0 = Instant::now();
            for _ in 0..reps {
                build_packet_into(
                    &mut buf,
                    100,
                    [2, 0, 0, 0, 0, 1],
                    [2, 0, 0, 0, 0, 2],
                    ETHERTYPE_IPV4,
                    &payload,
                );
                let p = parse_packet_ref(&buf, 100).unwrap();
                sink += p.payload.len();
            }
            let reuse_ns = t0.elapsed().as_nanos() as f64 / reps as f64;
            println!(
                "BENCHCOPY size={size} alloc_ns={alloc_ns:.0} reuse_ns={reuse_ns:.0} sink={sink}"
            );
        }
    }
}

/// Generic borrowed raw-Ethernet-in-VXLAN codec tests (R5 C):
/// arbitrary EtherType, byte-exact inner bytes, all 24-bit VNIs, and the
/// RFC 7348 reserved-bit/I-flag rules. No MAC/ethertype/payload split.
#[cfg(test)]
mod eth_vxlan_codec_tests {
    use super::*;

    fn eth_frame(ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(ETH_LEN + payload.len());
        v.extend_from_slice(&[0x02, 0, 0, 0, 0, 1]); // dst
        v.extend_from_slice(&[0x02, 0, 0, 0, 0, 2]); // src
        v.extend_from_slice(&ethertype.to_be_bytes());
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn eth_codec_ipv6_byte_exact_all_vni() {
        // IPv6 EtherType with a full-ish header and payload, opaque to the
        // L3 parser but exact for the generic codec.
        let mut payload = vec![0x60, 0, 0, 0, 0, 0, 0, 0];
        payload.extend_from_slice(&[0xAA; 40]);
        let eth = eth_frame(0x86dd, &payload);
        for &vni in &[0u32, 1, 0x0000ff, 0x010203, 0xffffff] {
            let outer = encapsulate_eth_vxlan(vni, &eth).expect("encap");
            assert_eq!(&outer[..8], &vxlan_header(vni));
            assert_eq!(outer.len(), VXLAN_LEN + eth.len());
            assert_eq!(outer[1..4], [0u8, 0, 0], "reserved bits sent zero");
            assert_eq!(outer[7], 0, "flags octet sent zero");
            let parsed = parse_eth_vxlan(&outer, vni).expect("parse");
            assert_eq!(parsed.vni, vni);
            assert_eq!(parsed.frame, &eth[..], "inner bytes byte-exact");
        }
    }

    #[test]
    fn eth_codec_reserved_bits_ignored_on_receive() {
        let eth = eth_frame(0x88b8, &[1, 2, 3, 4, 5]);
        let mut outer = encapsulate_eth_vxlan(0x010203, &eth).expect("encap");
        // RFC 7348 §5: reserved bits and the non-I flag bits are ignored.
        outer[1] = 0xaa;
        outer[2] = 0x55;
        outer[3] = 0x0f;
        outer[7] = 0xff;
        let parsed = parse_eth_vxlan(&outer, 0x010203).expect("reserved ignored");
        assert_eq!(parsed.vni, 0x010203);
        assert_eq!(parsed.frame, &eth[..]);
    }

    #[test]
    fn eth_codec_rejects_short_and_mismatched() {
        let eth = eth_frame(0x0800, &[1, 2, 3]);
        let outer = encapsulate_eth_vxlan(7, &eth).expect("encap");

        assert!(parse_eth_vxlan(&outer[..VXLAN_LEN - 1], 7).is_err());
        let mut no_i = outer.clone();
        no_i[0] &= !VXLAN_I_FLAG;
        assert!(parse_eth_vxlan(&no_i, 7).is_err());
        assert!(parse_eth_vxlan(&outer, 8).is_err());
        let mut short_inner = outer.clone();
        short_inner.truncate(VXLAN_LEN + ETH_LEN - 1);
        assert!(parse_eth_vxlan(&short_inner, 7).is_err());
        assert!(encapsulate_eth_vxlan(7, &[0u8; ETH_LEN - 1]).is_none());
    }

    #[test]
    fn eth_codec_rejects_non_24_bit_vni_without_alias() {
        // VNI 0x01000001 must not truncate to 1 (or any other 24-bit value).
        let eth = eth_frame(0x86dd, &[1, 2, 3, 4, 5]);
        assert!(encapsulate_eth_vxlan(0x0100_0001, &eth).is_none());
        assert!(try_build_packet(
            0x0100_0001,
            [0x02, 0, 0, 0, 0, 2],
            [0x02, 0, 0, 0, 0, 1],
            0x86dd,
            &[1, 2, 3, 4, 5]
        )
        .is_none());
        // The full 24-bit range is accepted and round-trips.
        for &vni in &[0x00FF_FFFFu32, 0x00FF_FFFE, 1] {
            let outer = encapsulate_eth_vxlan(vni, &eth).expect("full-range encap");
            assert_eq!(
                outer[4..7],
                [(vni >> 16) as u8, (vni >> 8) as u8, vni as u8]
            );
            assert_eq!(parse_eth_vxlan(&outer, vni).expect("parse").frame, &eth[..]);
        }
    }

    #[test]
    fn eth_codec_preserves_multicast_and_broadcast_macs() {
        // The codec must not normalize/group/reorder MACs; the L2 policy
        // owns group/broadcast semantics.
        let mut eth = eth_frame(0x0806, &[0x11; 28]);
        eth[0..3].copy_from_slice(&[0xff, 0xff, 0xff]);
        let outer = encapsulate_eth_vxlan(99, &eth).expect("encap");
        let parsed = parse_eth_vxlan(&outer, 99).expect("parse");
        assert_eq!(&parsed.frame[..3], &[0xff, 0xff, 0xff]);
        assert_eq!(parsed.frame, &eth[..]);
    }
}
