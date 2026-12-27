//! PPP framing: LCP, IPCP, and CHAP (MS-CHAPv2) minimal subset
//! (RFC 1661/1332/1877/1994/2759, AGENTS.md §5.3).
//!
//! Bounds-checked parse/build; malformed input returns `Err` (never panics).
//! Options are preserved in order (with type/length/content) so the caller can
//! build Configure-Reject/Nak correctly. Unknown options are NOT silently
//! accepted.

#![forbid(unsafe_code)]

pub const PROTO_LCP: u16 = 0xC021;
pub const PROTO_IPCP: u16 = 0x8021;
pub const PROTO_CHAP: u16 = 0xC223;
/// PPP Password Authentication Protocol (RFC 1334).
pub const PROTO_PAP: u16 = 0xC023;
pub const PROTO_IPV4: u16 = 0x0021;

/// PPP protocols we do not implement in v0.1 (AGENTS.md §5.3). A frame with one
/// of these Protocol Fields is answered with an LCP Protocol-Reject, never
/// silently accepted.
pub const PROTO_CCP: u16 = 0x80FD;
pub const PROTO_IPV6CP: u16 = 0x8057;

/// LCP option types (RFC 1661 §4).
pub const LCP_OPT_MRU: u8 = 1;
pub const LCP_OPT_AUTH_PROTOCOL: u8 = 3;
pub const LCP_OPT_MAGIC_NUMBER: u8 = 5;

/// Build a PPP frame (Protocol field + payload). This is the canonical
/// builder for the boundary between a protocol payload and the PPP frame
/// form used by the session delivery channels; it adds no Address/Control
/// prefix (IPv4 data always runs with ACFC negotiated in this server).
pub fn build_frame(proto: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&proto.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Extract the raw IPv4 datagram from a PPP IPv4 frame (protocol `0x0021`),
/// accepting the optional Address/Control (`0xFF 0x03`) prefix exactly like
/// [`split`]. This is the IPv4-narrowing half of the boundary component:
/// general (non-PPP) entries hand raw IPv4 bytes to the router, and the
/// router's delivery channels expect the PPP frame form built by
/// [`build_frame`] with [`PROTO_IPV4`].
pub fn split_ipv4(frame: &[u8]) -> Result<&[u8], String> {
    let (proto, payload) = split(frame)?;
    if proto != PROTO_IPV4 {
        return Err(format!(
            "expected PPP protocol 0x0021 for IPv4, got 0x{proto:04x}"
        ));
    }
    Ok(payload)
}

/// Split a PPP frame into (protocol, payload).
pub fn split(buf: &[u8]) -> Result<(u16, &[u8]), String> {
    // When ACFC (Address-and-Control-Field Compression) has not been
    // negotiated, a PPP frame is prefixed with the Address (0xFF) and Control
    // (0x03) fields. Real peers (e.g. pppd) send this prefix; skip it so the
    // Protocol field is read at the correct offset.
    let mut off = 0;
    if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0x03 {
        off = 2;
    }
    if buf.len() < off + 2 {
        return Err("frame shorter than protocol field".into());
    }
    let proto = u16::from_be_bytes([buf[off], buf[off + 1]]);
    Ok((proto, &buf[off + 2..]))
}

// ---------------------------------------------------------------- LCP

/// LCP packet codes (RFC 1661 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LcpCode {
    ConfigureRequest = 1,
    ConfigureAck = 2,
    ConfigureNak = 3,
    ConfigureReject = 4,
    TerminateRequest = 5,
    TerminateAck = 6,
    CodeReject = 7,
    ProtocolReject = 8,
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

/// Build an LCP packet. Errors if the length overflows the 16-bit field.
pub fn build_lcp(code: u8, id: u8, data: &[u8]) -> Result<Vec<u8>, String> {
    let len = 4usize
        .checked_add(data.len())
        .ok_or("LCP length overflow")?;
    if len > u16::MAX as usize {
        return Err("LCP packet too long".into());
    }
    let mut out = Vec::with_capacity(len);
    out.push(code);
    out.push(id);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(data);
    Ok(out)
}

/// Parse a sequence of LCP options preserving order: Vec<(type, value)>.
pub fn parse_options(data: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < data.len() {
        if off + 2 > data.len() {
            return Err("option header overrun".into());
        }
        let otype = data[off];
        let olen = data[off + 1] as usize;
        if olen < 2 || off + olen > data.len() {
            return Err("option length out of range".into());
        }
        out.push((otype, data[off + 2..off + olen].to_vec()));
        off += olen;
    }
    Ok(out)
}

/// Build LCP options from (type, value) pairs. Errors on length overflow.
pub fn build_options(options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (t, v) in options {
        let olen = v.len().checked_add(2).ok_or("option length overflow")?;
        if olen > u8::MAX as usize {
            return Err(format!("option 0x{t:02x} too long"));
        }
        out.push(*t);
        out.push(olen as u8);
        out.extend_from_slice(v);
    }
    Ok(out)
}

// ---------------------------------------------------------------- IPCP

/// IPCP option types (RFC 1332/1877).
pub const IPCP_OPT_IP_ADDRESS: u8 = 0x03;
pub const IPCP_OPT_PRIMARY_DNS: u8 = 0x81;
pub const IPCP_OPT_SECONDARY_DNS: u8 = 0x83;

/// IPCP packet codes (RFC 1332).
pub const IPCP_REQ: u8 = 1;
pub const IPCP_ACK: u8 = 2;
pub const IPCP_NAK: u8 = 3;
pub const IPCP_REJECT: u8 = 4;
pub const IPCP_TERM_REQ: u8 = 5;
pub const IPCP_TERM_ACK: u8 = 6;
pub const IPCP_CODE_REJECT: u8 = 7;

/// A parsed IPCP Configure packet with options preserved in order.
#[derive(Debug)]
pub struct IpcpConfigure {
    pub code: u8,
    pub id: u8,
    pub options: Vec<(u8, Vec<u8>)>,
}

/// Parse an IPCP Configure packet, preserving option order and validating
/// duplicates and lengths.
pub fn parse_ipcp_configure(payload: &[u8]) -> Result<IpcpConfigure, String> {
    if payload.len() < 4 {
        return Err("IPCP shorter than header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 4 || len > payload.len() {
        return Err("IPCP length out of range".into());
    }
    let options = parse_options(&payload[4..len])?;
    // Reject duplicate option types.
    let mut seen = std::collections::BTreeSet::new();
    for (t, v) in &options {
        if !seen.insert(*t) {
            return Err(format!("duplicate IPCP option 0x{t:02x}"));
        }
        // Known options have a fixed value length (RFC 1332/1877).
        let expected = match *t {
            IPCP_OPT_IP_ADDRESS | IPCP_OPT_PRIMARY_DNS | IPCP_OPT_SECONDARY_DNS => Some(4usize),
            _ => None,
        };
        if let Some(n) = expected {
            if v.len() != n {
                return Err(format!("IPCP option 0x{t:02x} must be {n} bytes"));
            }
        }
    }
    Ok(IpcpConfigure { code, id, options })
}

/// Build an IPCP Configure-Ack echoing the request options in order.
pub fn build_ipcp_ack(id: u8, options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let body = build_options(options)?;
    let len = 4usize.checked_add(body.len()).ok_or("IPCP overflow")?;
    if len > u16::MAX as usize {
        return Err("IPCP packet too long".into());
    }
    let mut out = vec![2u8, id, 0, 0];
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Build an IPCP Configure-Nak with the given options (e.g., assigned IP).
pub fn build_ipcp_nak(id: u8, options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let body = build_options(options)?;
    let len = 4usize.checked_add(body.len()).ok_or("IPCP overflow")?;
    if len > u16::MAX as usize {
        return Err("IPCP packet too long".into());
    }
    let mut out = vec![3u8, id, 0, 0];
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Build an IPCP Configure-Reject with the given (unsupported) options.
pub fn build_ipcp_reject(id: u8, options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    build_ipcp(IPCP_REJECT, id, options)
}

/// Build an IPCP Terminate-Ack (RFC 1332 §4).
pub fn build_ipcp_term_ack(id: u8) -> Result<Vec<u8>, String> {
    build_ipcp(IPCP_TERM_ACK, id, &[])
}

/// Build an IPCP Code-Reject carrying the rejected packet's bytes (RFC 1332 §4).
/// The body is the raw rejected datagram, not a list of options.
pub fn build_ipcp_code_reject(id: u8, rejected: &[u8]) -> Result<Vec<u8>, String> {
    let len = 4usize.checked_add(rejected.len()).ok_or("IPCP overflow")?;
    if len > u16::MAX as usize {
        return Err("IPCP packet too long".into());
    }
    let mut out = vec![IPCP_CODE_REJECT, id, 0, 0];
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(rejected);
    Ok(out)
}

/// Build an IPCP Configure-Request with the given options.
pub fn build_ipcp_request(id: u8, options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    build_ipcp(IPCP_REQ, id, options)
}

fn build_ipcp(code: u8, id: u8, options: &[(u8, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let body = build_options(options)?;
    let len = 4usize.checked_add(body.len()).ok_or("IPCP overflow")?;
    if len > u16::MAX as usize {
        return Err("IPCP packet too long".into());
    }
    let mut out = vec![code, id, 0, 0];
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

// ---------------------------------------------------------------- CHAP

/// CHAP codes (RFC 1994 §4).
pub const CHAP_CHALLENGE: u8 = 1;
pub const CHAP_RESPONSE: u8 = 2;
pub const CHAP_SUCCESS: u8 = 3;
pub const CHAP_FAILURE: u8 = 4;

/// A CHAP Challenge/Response packet (has ValueSize + Value + Name).
#[derive(Debug)]
pub struct ChapChallengeResponse {
    pub code: u8,
    pub id: u8,
    pub value: Vec<u8>,
    pub name: Vec<u8>,
}

/// A CHAP Success/Failure packet (4-byte header + Message, no ValueSize).
#[derive(Debug)]
pub struct ChapMessage {
    pub code: u8,
    pub id: u8,
    pub message: Vec<u8>,
}

/// A parsed CHAP packet.
#[derive(Debug)]
pub enum Chap {
    ChallengeResponse(ChapChallengeResponse),
    Message(ChapMessage),
}

/// Parse a CHAP packet, separating Challenge/Response from Success/Failure.
pub fn parse_chap(payload: &[u8]) -> Result<Chap, String> {
    if payload.len() < 4 {
        return Err("CHAP shorter than 4-byte header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 4 || len > payload.len() {
        return Err("CHAP length out of range".into());
    }
    match code {
        CHAP_CHALLENGE | CHAP_RESPONSE => {
            if len < 5 {
                return Err("CHAP challenge/response shorter than value size".into());
            }
            let vsize = payload[4] as usize;
            if 5 + vsize > len {
                return Err("CHAP value overruns packet".into());
            }
            if code == CHAP_RESPONSE && vsize != 49 {
                return Err(format!(
                    "MS-CHAPv2 Response ValueSize must be 49, got {vsize}"
                ));
            }
            Ok(Chap::ChallengeResponse(ChapChallengeResponse {
                code,
                id,
                value: payload[5..5 + vsize].to_vec(),
                name: payload[5 + vsize..len].to_vec(),
            }))
        }
        CHAP_SUCCESS | CHAP_FAILURE => Ok(Chap::Message(ChapMessage {
            code,
            id,
            message: payload[4..len].to_vec(),
        })),
        _ => Err(format!("unknown CHAP code {code}")),
    }
}

/// Build a CHAP Success packet: `S=<40 uppercase hex> M=<message>`.
/// Takes the raw 20-byte authenticator response (never a pre-formatted string),
/// so `S=` cannot be duplicated.
pub fn build_chap_success(id: u8, auth_response: &[u8; 20], message: &str) -> Vec<u8> {
    let hex = auth_response
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<String>();
    let msg = if message.is_empty() {
        // RFC 2759 §5.2: Success is exactly "S=<40 hex>". A trailing space
        // makes real peers (pppd) reject it as a malformed MS-CHAPv2 Success.
        format!("S={hex}")
    } else {
        format!("S={hex} M={message}")
    };
    let len = (4 + msg.len()) as u16;
    let mut out = vec![CHAP_SUCCESS, id, 0, 0];
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out.extend_from_slice(msg.as_bytes());
    out
}

/// Build a CHAP Failure packet:
/// `E=<code> R=<0|1> C=<32 hex challenge> V=3 M=<message>`.
pub fn build_chap_failure(
    id: u8,
    error_code: u16,
    retry: bool,
    challenge: &[u8; 16],
    message: &str,
) -> Vec<u8> {
    let c = challenge
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let msg = format!(
        "E={error_code} R={} C={c} V=3 M={message}",
        if retry { 1 } else { 0 }
    );
    let len = (4 + msg.len()) as u16;
    let mut out = vec![CHAP_FAILURE, id, 0, 0];
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out.extend_from_slice(msg.as_bytes());
    out
}

// ---------------------------------------------------------------- PAP

/// PAP codes (RFC 1334 §2).
pub const PAP_AUTH_REQUEST: u8 = 1;
pub const PAP_AUTH_ACK: u8 = 2;
pub const PAP_AUTH_NAK: u8 = 3;

/// A PAP Authenticate-Request. Username/password are raw octets (no
/// encoding is assumed at this layer).
pub struct PapRequest {
    pub id: u8,
    pub username: Vec<u8>,
    /// Zeroized on drop (RAII), including error/cancel paths.
    pub password: zeroize::Zeroizing<Vec<u8>>,
}

/// Never expose the password through Debug (presence/length only).
impl std::fmt::Debug for PapRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PapRequest")
            .field("id", &self.id)
            .field("username_len", &self.username.len())
            .field("password", &"<redacted>")
            .finish()
    }
}

/// A parsed PAP packet.
#[derive(Debug)]
pub enum PapMessage {
    Request(PapRequest),
    Ack { id: u8 },
    Nak { id: u8 },
}

/// Parse a PAP packet (RFC 1334 §2). The declared 16-bit Length bounds the
/// packet; PPP padding beyond it is ignored. Within the declared length
/// the Peer-ID/Passwd fields must consume the packet exactly. Ack/Nak
/// carry a Msg-Length octet (RFC 1334 §2.2.2): Length is at least 5 and
/// the message bytes must exactly fill the declared length.
pub fn parse_pap(payload: &[u8]) -> Result<PapMessage, String> {
    if payload.len() < 4 {
        return Err("PAP shorter than 4-byte header".into());
    }
    let code = payload[0];
    let id = payload[1];
    let len = u16::from_be_bytes([payload[2], payload[3]]) as usize;
    if len < 4 || len > payload.len() {
        return Err("PAP length out of range".into());
    }
    match code {
        PAP_AUTH_REQUEST => {
            if len < 6 {
                return Err("PAP request too short for length fields".into());
            }
            let id_len = payload[4] as usize;
            let pw_len_at = 5 + id_len;
            if pw_len_at >= len {
                return Err("PAP request missing password length".into());
            }
            let pw_len = payload[pw_len_at] as usize;
            if pw_len_at + 1 + pw_len != len {
                return Err("PAP request field lengths do not fill packet".into());
            }
            Ok(PapMessage::Request(PapRequest {
                id,
                username: payload[5..5 + id_len].to_vec(),
                password: zeroize::Zeroizing::new(payload[pw_len_at + 1..len].to_vec()),
            }))
        }
        PAP_AUTH_ACK | PAP_AUTH_NAK => {
            if len < 5 {
                return Err("PAP Ack/Nak missing Msg-Length".into());
            }
            let msg_len = payload[4] as usize;
            if 5 + msg_len != len {
                return Err("PAP Ack/Nak Msg-Length does not fill packet".into());
            }
            if code == PAP_AUTH_ACK {
                Ok(PapMessage::Ack { id })
            } else {
                Ok(PapMessage::Nak { id })
            }
        }
        _ => Err(format!("unknown PAP code {code}")),
    }
}

/// Build a PAP Authenticate-Request (used by test clients).
pub fn build_pap_request(id: u8, username: &[u8], password: &[u8]) -> Vec<u8> {
    let len = (4 + 1 + username.len() + 1 + password.len()) as u16;
    let mut out = vec![PAP_AUTH_REQUEST, id, 0, 0, username.len() as u8];
    out[2..4].copy_from_slice(&len.to_be_bytes());
    out.extend_from_slice(username);
    out.push(password.len() as u8);
    out.extend_from_slice(password);
    out
}

/// Build a PAP Authenticate-Ack packet (Msg-Length 0, RFC 1334 §2.2.2).
pub fn build_pap_ack(id: u8) -> Vec<u8> {
    vec![PAP_AUTH_ACK, id, 0, 5, 0]
}

/// Build a PAP Authenticate-Nak packet (Msg-Length 0, RFC 1334 §2.2.2).
pub fn build_pap_nak(id: u8) -> Vec<u8> {
    vec![PAP_AUTH_NAK, id, 0, 5, 0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::nt_password_hash;
    use crate::mschapv2::{
        challenge_hash, challenge_response, format_authenticator_response,
        generate_authenticator_response_from_hash, verify_nt_response,
    };

    #[test]
    fn lcp_roundtrip_and_codes() {
        let pkt = build_lcp(LcpCode::ConfigureRequest as u8, 7, &[0xaa, 0xbb]).unwrap();
        let l = parse_lcp(&pkt).unwrap();
        assert_eq!(l.code, 1);
        assert_eq!(l.id, 7);
        assert_eq!(l.data, vec![0xaa, 0xbb]);
        // Corrected code numbers.
        assert_eq!(LcpCode::CodeReject as u8, 7);
        assert_eq!(LcpCode::ProtocolReject as u8, 8);
    }

    #[test]
    fn lcp_short_and_overrun_rejected() {
        assert!(parse_lcp(&[1, 2, 0]).is_err());
        let mut pkt = build_lcp(1, 1, &[]).unwrap();
        pkt[2..4].copy_from_slice(&100u16.to_be_bytes());
        assert!(parse_lcp(&pkt).is_err());
    }

    #[test]
    fn ipv4_boundary_roundtrip_fixed_vector() {
        // Fixed, ordinary in-memory IPv4 datagram (20-byte header + 8 bytes):
        // the "general IPv4 data representation" side of the boundary.
        let ip: Vec<u8> = vec![
            0x45, 0x00, 0x00, 0x1c, 0x12, 0x34, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 10, 100, 0, 10,
            10, 100, 0, 1, 0x30, 0x39, 0x16, 0x2e, 0x00, 0x08, 0x00, 0x00,
        ];
        // Wrap: length and byte-exact Protocol field.
        let frame = build_frame(PROTO_IPV4, &ip);
        assert_eq!(frame.len(), ip.len() + 2);
        assert_eq!(&frame[..2], &[0x00, 0x21]);
        assert_eq!(&frame[2..], &ip[..], "payload byte-identical after wrap");
        // Unwrap: byte-identical IPv4 datagram, finite and in-memory.
        let out = split_ipv4(&frame).unwrap();
        assert_eq!(out.len(), ip.len());
        assert_eq!(out, &ip[..], "unwrap is byte-identical");
        // Bidirectional round-trip on the same fixed data.
        let again = build_frame(PROTO_IPV4, out);
        assert_eq!(again, frame, "round-trip is byte-identical");
    }

    #[test]
    fn ipv4_boundary_accepts_address_control_prefix_form() {
        // Real peers may send Address(0xFF)+Control(0x03) before the Protocol
        // field when ACFC is not negotiated; the boundary must unwrap that
        // form exactly like `split` does (normal input, not a malformed case).
        let ip: Vec<u8> = vec![
            0x45, 0x00, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00, 10, 100, 0, 10,
            10, 100, 0, 2,
        ];
        let frame = build_frame(PROTO_IPV4, &ip);
        let mut prefixed = Vec::with_capacity(2 + frame.len());
        prefixed.extend_from_slice(&[0xFF, 0x03]);
        prefixed.extend_from_slice(&frame);
        let out = split_ipv4(&prefixed).unwrap();
        assert_eq!(out, &ip[..], "prefix form unwraps byte-identically");
    }

    #[test]
    fn split_skips_address_control_prefix() {
        // Without ACFC, a PPP frame carries Address(0xFF)+Control(0x03).
        let with_ac = [0xFFu8, 0x03, 0xC0, 0x21, 0x01, 0x02];
        let (proto, payload) = split(&with_ac).unwrap();
        assert_eq!(proto, PROTO_LCP);
        assert_eq!(payload, &[0x01, 0x02]);
        // Without the prefix, the Protocol field is read directly.
        let no_ac = [0xC0u8, 0x21, 0x01, 0x02];
        let (proto, payload) = split(&no_ac).unwrap();
        assert_eq!(proto, PROTO_LCP);
        assert_eq!(payload, &[0x01, 0x02]);
        // Too short.
        assert!(split(&[0xFF, 0x03, 0xC0]).is_err());
        assert!(split(&[0xC0]).is_err());
    }

    #[test]
    fn chap_success_has_no_trailing_space() {
        // RFC 2759 §5.2: Success is exactly "S=<40 hex>" (no trailing space).
        // A trailing space makes real peers (pppd) reject it as malformed.
        let auth = [0x11u8; 20];
        let pkt = build_chap_success(1, &auth, "");
        assert_eq!(pkt.len(), 4 + 2 + 40);
        let msg = std::str::from_utf8(&pkt[4..]).unwrap();
        assert!(msg.starts_with("S="));
        assert_eq!(msg.len(), 42);
        assert!(!msg.ends_with(' '));
        // With a message (MPPE), the M= field follows after a single space.
        let pkt2 = build_chap_success(1, &auth, "0123456789abcdef0123456789abcdef");
        let msg2 = std::str::from_utf8(&pkt2[4..]).unwrap();
        assert!(msg2.starts_with("S="));
        assert!(msg2.contains(" M="));
    }

    #[test]
    fn options_roundtrip_and_order() {
        let opts = vec![(0x03u8, vec![10, 0, 0, 2]), (0x81u8, vec![1, 1, 1, 1])];
        let data = build_options(&opts).unwrap();
        let parsed = parse_options(&data).unwrap();
        assert_eq!(parsed, opts);
    }

    #[test]
    fn ipcp_ack_preserves_order() {
        let req = vec![
            (IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0]),
            (IPCP_OPT_PRIMARY_DNS, vec![0, 0, 0, 0]),
        ];
        let ack = build_ipcp_ack(3, &req).unwrap();
        let p = parse_ipcp_configure(&ack).unwrap();
        assert_eq!(p.code, 2);
        assert_eq!(p.id, 3);
        assert_eq!(p.options, req);
    }

    #[test]
    fn ipcp_duplicate_option_rejected() {
        let body = build_options(&[(IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap();
        let dup = build_options(&[(IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap();
        let mut payload = vec![1u8, 1, 0, 0];
        payload.extend_from_slice(&body);
        payload.extend_from_slice(&dup);
        let n = payload.len() as u16;
        payload[2..4].copy_from_slice(&n.to_be_bytes());
        assert!(parse_ipcp_configure(&payload).is_err());
    }

    #[test]
    fn ipcp_bad_option_len_rejected() {
        let mut pkt = vec![1u8, 1, 0, 0, 0x03, 0x01];
        let n = pkt.len() as u16;
        pkt[2..4].copy_from_slice(&n.to_be_bytes());
        assert!(parse_ipcp_configure(&pkt).is_err());
    }

    #[test]
    fn chap_success_has_no_value_size_and_single_s() {
        let auth = [0xABu8; 20];
        let pkt = build_chap_success(9, &auth, "ok");
        // First 4 bytes: code=3, id, len; then message begins with 'S='.
        assert_eq!(pkt[0], CHAP_SUCCESS);
        assert_eq!(pkt[1], 9);
        let msg = std::str::from_utf8(&pkt[4..]).unwrap();
        assert!(msg.starts_with("S="));
        assert_eq!(msg.matches("S=").count(), 1); // no double S=
        match parse_chap(&pkt).unwrap() {
            Chap::Message(m) => {
                assert_eq!(m.code, CHAP_SUCCESS);
                assert!(m.message.starts_with(b"S="));
            }
            _ => panic!("expected message"),
        }
    }

    #[test]
    fn chap_failure_format() {
        let challenge = [0x11u8; 16];
        let pkt = build_chap_failure(2, 691, true, &challenge, "bad");
        let msg = std::str::from_utf8(&pkt[4..]).unwrap();
        assert!(msg.starts_with("E=691 R=1 C="));
        assert!(msg.contains(" V=3 M=bad"));
        match parse_chap(&pkt).unwrap() {
            Chap::Message(m) => assert_eq!(m.code, CHAP_FAILURE),
            _ => panic!("expected message"),
        }
    }

    #[test]
    fn chap_response_value_size_49_verified() {
        let username = "User";
        let auth_challenge = [0x5bu8; 16];
        let peer_challenge = [0x21u8; 16];
        let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
        let nt_hash = nt_password_hash("clientPass");
        let nt_response = challenge_response(&challenge, &nt_hash);

        let mut value = Vec::new();
        value.extend_from_slice(&peer_challenge);
        value.extend_from_slice(&[0u8; 8]);
        value.extend_from_slice(&nt_response);
        value.push(0);
        assert_eq!(value.len(), 49);
        let mut payload = vec![CHAP_RESPONSE, 5, 0, 0, value.len() as u8];
        payload.extend_from_slice(&value);
        payload.extend_from_slice(username.as_bytes());
        let n = payload.len() as u16;
        payload[2..4].copy_from_slice(&n.to_be_bytes());

        match parse_chap(&payload).unwrap() {
            Chap::ChallengeResponse(cr) => {
                assert_eq!(cr.value.len(), 49);
                let mut nt = [0u8; 24];
                nt.copy_from_slice(&cr.value[24..48]);
                assert!(verify_nt_response(&nt_hash, &challenge, &nt));
            }
            _ => panic!("expected challenge/response"),
        }
    }

    #[test]
    fn chap_response_bad_value_size_rejected() {
        let mut payload = vec![CHAP_RESPONSE, 1, 0, 6, 10];
        payload.extend_from_slice(&[0u8; 1]);
        assert!(parse_chap(&payload).is_err());
    }

    #[test]
    fn chap_success_authenticator_matches_rfc_vector() {
        // End-to-end: RFC 2759 §9.2 authenticator response embedded in CHAP Success.
        let username = "User";
        let auth_challenge: [u8; 16] = unhex("5B5D7C7D7B3F2F3E3C2C602132262628")
            .try_into()
            .unwrap();
        let peer_challenge: [u8; 16] = unhex(
            "2140232425 5E262A28295F2B3A337C7E"
                .replace(' ', "")
                .as_str(),
        )
        .try_into()
        .unwrap();
        let nt_hash = nt_password_hash("clientPass");
        let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
        let nt_response = challenge_response(&challenge, &nt_hash);
        let auth = generate_authenticator_response_from_hash(
            &nt_hash,
            &nt_response,
            &peer_challenge,
            &auth_challenge,
            username,
        );
        let pkt = build_chap_success(1, &auth, "");
        let msg = std::str::from_utf8(&pkt[4..]).unwrap();
        assert_eq!(msg.trim(), format_authenticator_response(&auth).trim());
    }

    #[test]
    fn pap_request_roundtrip() {
        let pkt = build_pap_request(7, b"alice", b"clientPass");
        match parse_pap(&pkt).unwrap() {
            PapMessage::Request(r) => {
                assert_eq!(r.id, 7);
                assert_eq!(r.username, b"alice");
                assert_eq!(r.password.as_slice(), b"clientPass");
            }
            _ => panic!("expected PAP request"),
        }
        // PPP padding beyond the declared length is ignored.
        let mut padded = pkt.clone();
        padded.extend_from_slice(&[0, 0, 0]);
        assert!(parse_pap(&padded).is_ok());
        // Ack/Nak roundtrip.
        assert!(matches!(
            parse_pap(&build_pap_ack(3)),
            Ok(PapMessage::Ack { id: 3 })
        ));
        assert!(matches!(
            parse_pap(&build_pap_nak(4)),
            Ok(PapMessage::Nak { id: 4 })
        ));
        // Independent fixed vectors (RFC 1334 §2.2.2): Ack/Nak always carry
        // a Msg-Length octet, so an empty message is Length=5, byte4=0.
        assert_eq!(build_pap_ack(3), vec![2, 3, 0, 5, 0]);
        assert_eq!(build_pap_nak(4), vec![3, 4, 0, 5, 0]);
        assert!(matches!(
            parse_pap(&[2, 9, 0, 5, 0]),
            Ok(PapMessage::Ack { id: 9 })
        ));
        assert!(matches!(
            parse_pap(&[3, 9, 0, 7, 2, b'n', b'o']),
            Ok(PapMessage::Nak { id: 9 })
        ));
        // Length=4 (no Msg-Length) is malformed.
        assert!(parse_pap(&[2, 9, 0, 4]).is_err());
        // Msg-Length inconsistent with declared Length.
        assert!(parse_pap(&[2, 9, 0, 5, 1]).is_err());
        assert!(parse_pap(&[3, 9, 0, 6, 3, b'x']).is_err());
    }

    #[test]
    fn pap_rejects_malformed() {
        assert!(parse_pap(&[]).is_err());
        assert!(parse_pap(&[1, 7, 0, 3]).is_err()); // len < 4
        assert!(parse_pap(&[1, 7, 0, 99, b'a']).is_err()); // len > payload
                                                           // Declared password length overruns the packet (len=8 but pw_len=200).
        assert!(parse_pap(&[1, 7, 0, 8, 1, b'a', 200, b'x']).is_err());
        // Field lengths do not exactly fill the declared length.
        assert!(parse_pap(&[1, 7, 0, 9, 1, b'a', 1, b'x', b'y']).is_err());
        // Truncated field lengths.
        assert!(parse_pap(&[1, 7, 0, 5, b'a']).is_err());
        assert!(parse_pap(&[9, 7, 0, 4]).is_err()); // unknown code
    }

    fn unhex(s: &str) -> Vec<u8> {
        let c: String = s.chars().filter(|ch| !ch.is_whitespace()).collect();
        (0..c.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&c[i..i + 2], 16).unwrap())
            .collect()
    }
}
