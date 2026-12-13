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
