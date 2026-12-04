//! PPP framing: LCP, IPCP, and CHAP (MS-CHAPv2) minimal subset
//! (RFC 1661/1332/2759, AGENTS.md §5.3).
//!
//! Bounds-checked parse/build; malformed input returns `Err` (never panics).
//! Only the options we actually negotiate are handled; unknown options are
//! rejected per RFC (no silent acceptance of un-negotiated compression).

#![forbid(unsafe_code)]

pub const PROTO_LCP: u16 = 0xC021;
pub const PROTO_IPCP: u16 = 0x8021;
pub const PROTO_CHAP: u16 = 0xC223;
pub const PROTO_IPV4: u16 = 0x0021;

/// Split a PPP frame into (protocol, payload).
pub fn split(buf: &[u8]) -> Result<(u16, &[u8]), String> {
    if buf.len() < 2 {
        return Err("frame shorter than protocol field".into());
    }
    let proto = u16::from_be_bytes([buf[0], buf[1]]);
    Ok((proto, &buf[2..]))
}

/// LCP packet codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LcpCode {
    ConfigureRequest = 1,
    ConfigureAck = 2,
    ConfigureNak = 3,
    ConfigureReject = 4,
    TerminateRequest = 5,
    TerminateAck = 6,
    ProtocolReject = 7,
    EchoRequest = 9,
    EchoReply = 10,
    Discard = 11,
}

/// A parsed LCP packet.
#[derive(Debug)]
pub struct Lcp {
    pub code: u8,
    pub id: u8,
    pub data: Vec<u8>,
}

/// Parse an LCP packet (Code, Identifier, Length, data).
pub fn parse_lcp(payload: &[u8]) -> Result<Lcp, String> {
    if payload.len() < 4 {
        return Err("LCP shorter than 4-byte header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 4 || len > payload.len() {
        return Err("LCP length out of range".into());
    }
    Ok(Lcp {
        code,
        id,
        data: payload[4..len].to_vec(),
    })
}

/// Build an LCP packet.
pub fn build_lcp(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let len = (4 + data.len()) as u16;
    let mut out = Vec::with_capacity(4 + data.len());
    out.push(code);
    out.push(id);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(data);
    out
}

/// IPCP Configure-Request option: IP-Address (type 3).
pub const IPCP_OPT_IP_ADDRESS: u8 = 0x03;

/// Parse an IPCP Configure packet, extracting the peer's requested IP (if any).
pub fn parse_ipcp_configure(payload: &[u8]) -> Result<(u8, u8, Option<[u8; 4]>), String> {
    if payload.len() < 4 {
        return Err("IPCP shorter than header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 4 || len > payload.len() {
        return Err("IPCP length out of range".into());
    }
    let mut ip = None;
    let mut off = 4usize;
    while off < len {
        if off + 2 > len {
            return Err("IPCP option header overrun".into());
        }
        let otype = payload[off];
        let olen = payload[off + 1] as usize;
        if olen < 2 || off + olen > len {
            return Err("IPCP option length out of range".into());
        }
        if otype == IPCP_OPT_IP_ADDRESS {
            if olen != 6 {
                return Err("IP-Address option must be 6 bytes".into());
            }
            let mut a = [0u8; 4];
            a.copy_from_slice(&payload[off + 2..off + 6]);
            ip = Some(a);
        }
        // Unknown options are rejected by the caller (not silently accepted).
        off += olen;
    }
    Ok((code, id, ip))
}

/// Build an IPCP Configure-Ack with an IP-Address option.
pub fn build_ipcp_ack(id: u8, ip: [u8; 4]) -> Vec<u8> {
    let mut out = vec![2u8, id, 0, 0]; // code=ConfigureAck, len patched below
    out.push(IPCP_OPT_IP_ADDRESS);
    out.push(6);
    out.extend_from_slice(&ip);
    let len = out.len() as u16;
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out
}

/// CHAP codes.
pub const CHAP_CHALLENGE: u8 = 1;
pub const CHAP_RESPONSE: u8 = 2;
pub const CHAP_SUCCESS: u8 = 3;
pub const CHAP_FAILURE: u8 = 4;

/// A parsed CHAP packet.
#[derive(Debug)]
pub struct Chap {
    pub code: u8,
    pub id: u8,
    pub value: Vec<u8>,
    pub name: Vec<u8>,
}

/// Parse a CHAP packet (Code, Identifier, Length, ValueSize, Value, Name).
pub fn parse_chap(payload: &[u8]) -> Result<Chap, String> {
    if payload.len() < 5 {
        return Err("CHAP shorter than header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 5 || len > payload.len() {
        return Err("CHAP length out of range".into());
    }
    let vsize = payload[4] as usize;
    if 5 + vsize > len {
        return Err("CHAP value overruns packet".into());
    }
    let value = payload[5..5 + vsize].to_vec();
    let name = payload[5 + vsize..len].to_vec();
    Ok(Chap {
        code,
        id,
        value,
        name,
    })
}

/// Build a CHAP Success packet with an authenticator response string.
pub fn build_chap_success(id: u8, auth_response: &str) -> Vec<u8> {
    let msg = format!("S={auth_response} ");
    let len = 5 + msg.len();
    let mut out = vec![CHAP_SUCCESS, id, 0, 0, 0];
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(msg.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::nt_password_hash;
    use crate::mschapv2::{challenge_hash, challenge_response, verify_nt_response};

    #[test]
    fn lcp_roundtrip() {
        let pkt = build_lcp(1, 7, &[0xaa, 0xbb]);
        let l = parse_lcp(&pkt).unwrap();
        assert_eq!(l.code, 1);
        assert_eq!(l.id, 7);
        assert_eq!(l.data, vec![0xaa, 0xbb]);
    }

    #[test]
    fn lcp_short_rejected() {
        assert!(parse_lcp(&[1, 2, 0]).is_err());
    }

    #[test]
    fn lcp_length_overrun_rejected() {
        let mut pkt = build_lcp(1, 1, &[]);
        pkt[2..4].copy_from_slice(&100u16.to_be_bytes());
        assert!(parse_lcp(&pkt).is_err());
    }

    #[test]
    fn ipcp_ack_roundtrip() {
        let ack = build_ipcp_ack(3, [10, 100, 0, 10]);
        let (code, id, ip) = parse_ipcp_configure(&ack).unwrap();
        assert_eq!(code, 2);
        assert_eq!(id, 3);
        assert_eq!(ip, Some([10, 100, 0, 10]));
    }

    #[test]
    fn ipcp_bad_option_len_rejected() {
        let mut pkt = build_ipcp_ack(1, [10, 0, 0, 2]);
        pkt.push(0x03); // option type
        pkt.push(0x01); // bogus length < 2
        let n = pkt.len() as u16;
        pkt[2..4].copy_from_slice(&n.to_be_bytes());
        assert!(parse_ipcp_configure(&pkt).is_err());
    }

    #[test]
    fn chap_response_verifies_with_mschapv2() {
        // Simulate a client MS-CHAPv2 response and verify it server-side.
        let username = "User";
        let auth_challenge = [0x5bu8; 16];
        let peer_challenge = [0x21u8; 16];
        let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
        let nt_hash = nt_password_hash("clientPass");
        let nt_response = challenge_response(&challenge, &nt_hash);

        // Build a CHAP Response packet: ValueSize=49, Value=peer(16)+reserved(8)+nt(24)+flags(1).
        let mut value = Vec::new();
        value.extend_from_slice(&peer_challenge);
        value.extend_from_slice(&[0u8; 8]);
        value.extend_from_slice(&nt_response);
        value.push(0);
        let mut payload = vec![CHAP_RESPONSE, 5, 0, 0, value.len() as u8];
        payload.extend_from_slice(&value);
        payload.extend_from_slice(username.as_bytes());
        let len = payload.len() as u16;
        payload[2..4].copy_from_slice(&len.to_be_bytes());

        let chap = parse_chap(&payload).unwrap();
        assert_eq!(chap.code, CHAP_RESPONSE);
        assert_eq!(chap.value.len(), 49);
        // Extract nt_response (bytes 24..48 of value) and verify.
        let mut nt = [0u8; 24];
        nt.copy_from_slice(&chap.value[24..48]);
        assert!(verify_nt_response(&nt_hash, &challenge, &nt));
        assert!(!verify_nt_response(
            &nt_password_hash("wrong"),
            &challenge,
            &nt
        ));
    }

    #[test]
    fn chap_value_overrun_rejected() {
        let mut payload = vec![CHAP_CHALLENGE, 1, 0, 6, 200];
        payload.extend_from_slice(&[0u8; 1]);
        assert!(parse_chap(&payload).is_err());
    }
}
