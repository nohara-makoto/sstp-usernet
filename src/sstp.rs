//! SSTP framing: HTTPS request parsing and SSTP control/data packets
//! (MS-SSTP, AGENTS.md §5.2).
//!
//! All parsing is bounds-checked and returns `Err` on malformed input — never
//! panics, never allocates based on an untrusted length. The 64-bit
//! `Content-Length: 18446744073709551615` used for the duplex stream is treated
//! as a stream marker, not an allocation size.

#![forbid(unsafe_code)]

/// SSTP version 1.0 (major 1, minor 0).
pub const SSTP_VERSION: u8 = 0x10;

/// Message types (MS-SSTP §2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    CallConnectRequest = 0x0001,
    CallConnectAck = 0x0002,
    CallConnectNak = 0x0003,
    CallConnected = 0x0004,
    CallAbort = 0x0005,
    CallDisconnect = 0x0006,
    CallDisconnectAck = 0x0007,
    EchoRequest = 0x0008,
    EchoResponse = 0x0009,
}

impl MessageType {
    fn from_u16(v: u16) -> Option<Self> {
        use MessageType::*;
        Some(match v {
            0x0001 => CallConnectRequest,
            0x0002 => CallConnectAck,
            0x0003 => CallConnectNak,
            0x0004 => CallConnected,
            0x0005 => CallAbort,
            0x0006 => CallDisconnect,
            0x0007 => CallDisconnectAck,
            0x0008 => EchoRequest,
            0x0009 => EchoResponse,
            _ => return None,
        })
    }
    fn to_u16(self) -> u16 {
        self as u16
    }
}

/// Attribute IDs (MS-SSTP §2.2).
pub const ATTR_ENCAPSULATED_PROTOCOL_ID: u16 = 0x0001;
pub const ATTR_CRYPTO_BINDING: u16 = 0x0003;
pub const ATTR_CRYPTO_BINDING_REQ: u16 = 0x0004;

/// A parsed SSTP attribute.
#[derive(Debug, Clone)]
pub struct Attribute {
    pub id: u16,
    pub value: Vec<u8>,
}

/// A parsed SSTP packet.
#[derive(Debug, Clone)]
pub struct Packet {
    pub control: bool,
    pub msg_type: MessageType,
    pub attributes: Vec<Attribute>,
}

/// The maximum number of attributes we accept in one packet.
pub const MAX_ATTRIBUTES: usize = 64;
/// Maximum total packet length we accept (bytes).
pub const MAX_PACKET_LEN: usize = 64 * 1024;

/// Parse an SSTP packet from a buffer. Returns the number of bytes consumed.
pub fn parse_packet(buf: &[u8]) -> Result<(Packet, usize), String> {
    // Header is 16 bytes: version(1) c(1) length(2) type(2) numattr(2) + 8 reserved.
    if buf.len() < 16 {
        return Err("packet shorter than 16-byte header".into());
    }
    if buf[0] != SSTP_VERSION {
        return Err(format!("unsupported version 0x{:02x}", buf[0]));
    }
    let control = buf[1] & 0x80 != 0;
    let length = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if length < 16 {
        return Err("packet length < header".into());
    }
    if length > MAX_PACKET_LEN {
        return Err("packet length exceeds limit".into());
    }
    if buf.len() < length {
        return Err("buffer shorter than declared packet length".into());
    }
    let msg_type = MessageType::from_u16(u16::from_be_bytes([buf[4], buf[5]]))
        .ok_or_else(|| "unknown message type".to_string())?;
    let num_attr = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    if num_attr > MAX_ATTRIBUTES {
        return Err("too many attributes".into());
    }

    let mut attributes = Vec::with_capacity(num_attr);
    let mut off = 16usize;
    for _ in 0..num_attr {
        if off + 4 > length {
            return Err("attribute header overruns packet".into());
        }
        let id = u16::from_be_bytes([buf[off], buf[off + 1]]);
        let alen = u16::from_be_bytes([buf[off + 2], buf[off + 3]]) as usize;
        if alen < 4 {
            return Err("attribute length < header".into());
        }
        if off + alen > length {
            return Err("attribute overruns packet".into());
        }
        let value = buf[off + 4..off + alen].to_vec();
        attributes.push(Attribute { id, value });
        off += alen;
    }
    Ok((
        Packet {
            control,
            msg_type,
            attributes,
        },
        length,
    ))
}

/// Build an SSTP packet with the given attributes.
pub fn build_packet(control: bool, msg_type: MessageType, attributes: &[Attribute]) -> Vec<u8> {
    let mut len = 16usize;
    for a in attributes {
        len += 4 + a.value.len();
    }
    let mut out = vec![0u8; len];
    out[0] = SSTP_VERSION;
    out[1] = if control { 0x80 } else { 0x00 };
    out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    out[4..6].copy_from_slice(&msg_type.to_u16().to_be_bytes());
    out[6..8].copy_from_slice(&(attributes.len() as u16).to_be_bytes());
    let mut off = 16usize;
    for a in attributes {
        out[off..off + 2].copy_from_slice(&a.id.to_be_bytes());
        let alen = (a.value.len() + 4) as u16;
        out[off + 2..off + 4].copy_from_slice(&alen.to_be_bytes());
        out[off + 4..off + 4 + a.value.len()].copy_from_slice(&a.value);
        off += 4 + a.value.len();
    }
    out
}

/// A parsed SSTP HTTP request head.
#[derive(Debug)]
pub struct HttpRequest {
    pub method: String,
    pub uri: String,
    pub content_length: Option<u64>,
}

/// Parse the HTTP head of an SSTP duplex POST. Enforces header count/size limits
/// and rejects duplicate/contradictory framing. Returns the parsed head and the
/// number of header bytes consumed (the remaining bytes belong to the stream).
pub fn parse_http_head(buf: &[u8], max_headers: usize) -> Result<(HttpRequest, usize), String> {
    if buf.len() > 64 * 1024 {
        return Err("HTTP head exceeds size limit".into());
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => {
            if n > buf.len() {
                return Err("header length out of range".into());
            }
            let method = req.method.unwrap_or("").to_string();
            let uri = req.path.unwrap_or("").to_string();
            if method != "SSTP_DUPLEX_POST" {
                return Err(format!("unexpected method '{method}'"));
            }
            let mut content_length: Option<u64> = None;
            let mut seen = 0usize;
            for h in req.headers.iter() {
                if h.name.eq_ignore_ascii_case("content-length") {
                    seen += 1;
                    if seen > 1 {
                        return Err("duplicate content-length".into());
                    }
                    let v = std::str::from_utf8(h.value)
                        .map_err(|_| "content-length not utf8".to_string())?;
                    let parsed: u64 = v
                        .trim()
                        .parse()
                        .map_err(|_| "invalid content-length".to_string())?;
                    content_length = Some(parsed);
                }
            }
            if seen > max_headers {
                return Err("too many headers".into());
            }
            Ok((
                HttpRequest {
                    method,
                    uri,
                    content_length,
                },
                n,
            ))
        }
        Ok(httparse::Status::Partial) => Err("incomplete HTTP head".into()),
        Err(e) => Err(format!("HTTP parse error: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_packet() {
        let attrs = vec![Attribute {
            id: ATTR_ENCAPSULATED_PROTOCOL_ID,
            value: 1u16.to_be_bytes().to_vec(),
        }];
        let pkt = build_packet(true, MessageType::CallConnectRequest, &attrs);
        let (parsed, consumed) = parse_packet(&pkt).unwrap();
        assert_eq!(consumed, pkt.len());
        assert!(parsed.control);
        assert_eq!(parsed.msg_type, MessageType::CallConnectRequest);
        assert_eq!(parsed.attributes.len(), 1);
        assert_eq!(parsed.attributes[0].id, ATTR_ENCAPSULATED_PROTOCOL_ID);
    }

    #[test]
    fn truncated_header_rejected() {
        assert!(parse_packet(&[0x10, 0x80, 0x00]).is_err());
    }

    #[test]
    fn bad_version_rejected() {
        let mut pkt = build_packet(true, MessageType::CallConnectRequest, &[]);
        pkt[0] = 0x11;
        assert!(parse_packet(&pkt).is_err());
    }

    #[test]
    fn length_overrun_rejected() {
        let mut pkt = build_packet(true, MessageType::CallConnectRequest, &[]);
        // Claim a larger length than the buffer holds.
        pkt[2..4].copy_from_slice(&1000u16.to_be_bytes());
        assert!(parse_packet(&pkt).is_err());
    }

    #[test]
    fn attribute_overrun_rejected() {
        // One attribute claiming a huge length.
        let mut pkt = build_packet(true, MessageType::CallConnectRequest, &[]);
        pkt[6..8].copy_from_slice(&1u16.to_be_bytes());
        pkt[10..12].copy_from_slice(&0xffffu16.to_be_bytes());
        assert!(parse_packet(&pkt).is_err());
    }

    #[test]
    fn too_many_attributes_rejected() {
        let mut pkt = build_packet(true, MessageType::CallConnectRequest, &[]);
        pkt[6..8].copy_from_slice(&(MAX_ATTRIBUTES as u16 + 1).to_be_bytes());
        assert!(parse_packet(&pkt).is_err());
    }

    #[test]
    fn http_head_parsed() {
        let req = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0FEBAFE}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
        let (head, n) = parse_http_head(req, 32).unwrap();
        assert_eq!(head.method, "SSTP_DUPLEX_POST");
        assert_eq!(head.content_length, Some(u64::MAX));
        assert_eq!(n, req.len());
    }

    #[test]
    fn http_wrong_method_rejected() {
        let req = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";
        assert!(parse_http_head(req, 32).is_err());
    }

    #[test]
    fn http_duplicate_content_length_rejected() {
        let req = b"SSTP_DUPLEX_POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n";
        assert!(parse_http_head(req, 32).is_err());
    }

    #[test]
    fn http_partial_rejected() {
        let req = b"SSTP_DUPLEX_POST / HTTP/1.1\r\nHost: x\r\n";
        assert!(parse_http_head(req, 32).is_err());
    }
}
