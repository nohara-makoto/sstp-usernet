//! SSTP framing: HTTPS request parsing and SSTP control/data packets
//! (MS-SSTP §2.2, AGENTS.md §5.2).
//!
//! Wire format (MS-SSTP §2.2.1):
//! - Common header is 4 bytes: Version(1=0x10) | Reserved(7b)+C(1b) | LengthPacket(2).
//!   C is the least-significant bit of byte 1 (0x01 = control). LengthPacket packs
//!   R(4b)=0 and Length(12b) = total packet length including the 4-byte header.
//! - Control packet (§2.2.2): 4-byte header + MessageType(2) + NumAttributes(2) + attrs.
//! - Data packet (§2.2.3): 4-byte header + PPP frame.
//! - Attribute (§2.2.4): Reserved(1=0) + AttributeID(1) + LengthPacket(2: R(4b)=0,Length(12b)).
//!
//! All parsing is bounds-checked, returns `Incomplete` (need more bytes) or
//! `Invalid` (malformed) — never panics, never allocates on an untrusted length.

#![forbid(unsafe_code)]

pub const SSTP_VERSION: u8 = 0x10;
pub const MAX_PACKET_LEN: usize = 0x0FFF; // 12-bit length
pub const MAX_ATTRIBUTES: usize = 64;

/// Attribute IDs (MS-SSTP §2.2.4).
pub const ATTR_ENCAPSULATED_PROTOCOL_ID: u8 = 0x01;
pub const ATTR_STATUS_INFO: u8 = 0x02;
pub const ATTR_CRYPTO_BINDING: u8 = 0x03;
pub const ATTR_CRYPTO_BINDING_REQ: u8 = 0x04;

/// Status Info AttribID value meaning "no error" (MS-SSTP §2.2.8, Call Disconnect).
pub const ATTR_STATUS_NO_ERROR: u8 = 0x00;

/// Status Info Status values (MS-SSTP §2.2.8 / Call Abort).
pub const STATUS_NO_ERROR: u32 = 0x0000_0000;
pub const STATUS_DUPLICATE_ATTRIBUTE: u32 = 0x0000_0001;
pub const STATUS_UNRECOGNIZED_ATTRIBUTE: u32 = 0x0000_0002;
pub const STATUS_INVALID_ATTRIB_VALUE_LENGTH: u32 = 0x0000_0003;
pub const STATUS_VALUE_NOT_SUPPORTED: u32 = 0x0000_0004;
pub const STATUS_UNACCEPTED_FRAME_RECEIVED: u32 = 0x0000_0005;
pub const STATUS_RETRY_COUNT_EXCEEDED: u32 = 0x0000_0006;
pub const STATUS_INVALID_FRAME_RECEIVED: u32 = 0x0000_0007;
pub const STATUS_NEGOTIATION_TIMEOUT: u32 = 0x0000_0008;
pub const STATUS_ATTRIB_NOT_SUPPORTED_IN_MSG: u32 = 0x0000_0009;
pub const STATUS_REQUIRED_ATTRIBUTE_MISSING: u32 = 0x0000_000a;
pub const STATUS_STATUS_INFO_NOT_SUPPORTED_IN_MSG: u32 = 0x0000_000b;

/// Build a Status Info attribute value: Reserved2(3=0) | AttribID(1) | Status(4).
/// Used by Call Abort, Call Connect Nak, and Call Disconnect (MS-SSTP §2.2.8).
pub fn status_info_value(attrib_id: u8, status: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(8);
    v.extend_from_slice(&[0u8, 0, 0]); // Reserved2
    v.push(attrib_id);
    v.extend_from_slice(&status.to_be_bytes());
    v
}

/// A Status Info attribute ([`ATTR_STATUS_INFO`]) with the given AttribID/Status.
pub fn status_info_attribute(attrib_id: u8, status: u32) -> Attribute {
    Attribute {
        id: ATTR_STATUS_INFO,
        value: status_info_value(attrib_id, status),
    }
}

/// Parse a Status Info attribute value into `(attrib_id, status, attrib_value)`.
/// `value` is the attribute value (after the 4-byte attribute header). The
/// AttribValue is empty for most messages; Call Connect Nak may carry the
/// original proposed value (MS-SSTP §2.2.8).
pub fn parse_status_info(value: &[u8]) -> Result<(u8, u32, &[u8]), String> {
    if value.len() < 8 {
        return Err("Status Info value shorter than 8 bytes".into());
    }
    let attrib_id = value[3];
    let status = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
    Ok((attrib_id, status, &value[8..]))
}

/// Encapsulated protocol: PPP (MS-SSTP §2.2.5).
pub const ENCAPSULATED_PROTOCOL_PPP: u16 = 0x0001;

/// Message types (MS-SSTP §2.2.2).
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

/// A parsed SSTP attribute (Reserved is ignored on receipt).
#[derive(Debug, Clone)]
pub struct Attribute {
    pub id: u8,
    pub value: Vec<u8>,
}

/// A parsed control packet.
#[derive(Debug, Clone)]
pub struct ControlPacket {
    pub msg_type: MessageType,
    pub attributes: Vec<Attribute>,
}

/// A parsed SSTP frame.
#[derive(Debug, Clone)]
pub enum Frame {
    Control(ControlPacket),
    /// A data packet carrying one PPP frame.
    Data(Vec<u8>),
}

/// Parse error distinguishing "need more bytes" from "malformed".
#[derive(Debug)]
pub enum ParseError {
    Incomplete,
    Invalid(String),
}

/// Parse one SSTP frame from the front of `buf`. Returns the frame and bytes consumed.
pub fn parse_frame(buf: &[u8]) -> Result<(Frame, usize), ParseError> {
    if buf.len() < 4 {
        return Err(ParseError::Incomplete);
    }
    if buf[0] != SSTP_VERSION {
        return Err(ParseError::Invalid(format!(
            "unsupported version 0x{:02x}",
            buf[0]
        )));
    }
    let control = buf[1] & 0x01 != 0;
    // LengthPacket: 16-bit, lower 12 bits = length.
    let length = (u16::from_be_bytes([buf[2], buf[3]]) & 0x0FFF) as usize;
    if length < 4 {
        return Err(ParseError::Invalid("length < 4".into()));
    }
    if length > MAX_PACKET_LEN {
        return Err(ParseError::Invalid("length exceeds 12-bit max".into()));
    }
    if buf.len() < length {
        return Err(ParseError::Incomplete);
    }
    if !control {
        // Data packet: 4-byte header + PPP frame.
        return Ok((Frame::Data(buf[4..length].to_vec()), length));
    }
    // Control packet: need 8-byte fixed part.
    if length < 8 {
        return Err(ParseError::Invalid(
            "control packet shorter than 8 bytes".into(),
        ));
    }
    let msg_type = MessageType::from_u16(u16::from_be_bytes([buf[4], buf[5]]))
        .ok_or_else(|| ParseError::Invalid("unknown message type".into()))?;
    let num_attr = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    if num_attr > MAX_ATTRIBUTES {
        return Err(ParseError::Invalid("too many attributes".into()));
    }
    let mut attributes = Vec::with_capacity(num_attr);
    let mut off = 8usize;
    for _ in 0..num_attr {
        if off + 4 > length {
            return Err(ParseError::Invalid(
                "attribute header overruns packet".into(),
            ));
        }
        // byte off = Reserved (ignored); byte off+1 = Attribute ID.
        let id = buf[off + 1];
        let alen = (u16::from_be_bytes([buf[off + 2], buf[off + 3]]) & 0x0FFF) as usize;
        if alen < 4 {
            return Err(ParseError::Invalid("attribute length < 4".into()));
        }
        if off + alen > length {
            return Err(ParseError::Invalid("attribute overruns packet".into()));
        }
        attributes.push(Attribute {
            id,
            value: buf[off + 4..off + alen].to_vec(),
        });
        off += alen;
    }
    if off != length {
        return Err(ParseError::Invalid(
            "trailing bytes after attributes".into(),
        ));
    }
    Ok((
        Frame::Control(ControlPacket {
            msg_type,
            attributes,
        }),
        length,
    ))
}

/// Build a control packet. Errors if the total length exceeds the 12-bit max.
pub fn build_control(msg_type: MessageType, attributes: &[Attribute]) -> Result<Vec<u8>, String> {
    let mut len = 8usize;
    for a in attributes {
        len = len
            .checked_add(4 + a.value.len())
            .ok_or("attribute length overflow")?;
    }
    if len > MAX_PACKET_LEN {
        return Err(format!(
            "control packet length {len} exceeds {MAX_PACKET_LEN}"
        ));
    }
    let mut out = vec![0u8; len];
    out[0] = SSTP_VERSION;
    out[1] = 0x01; // C=1 (control)
    let lp = (len as u16) & 0x0FFF;
    out[2..4].copy_from_slice(&lp.to_be_bytes());
    out[4..6].copy_from_slice(&msg_type.to_u16().to_be_bytes());
    out[6..8].copy_from_slice(&(attributes.len() as u16).to_be_bytes());
    let mut off = 8usize;
    for a in attributes {
        out[off] = 0; // Reserved
        out[off + 1] = a.id;
        let alen = (4 + a.value.len()) as u16;
        if alen > 0x0FFF {
            return Err(format!("attribute length {alen} exceeds 12-bit max"));
        }
        out[off + 2..off + 4].copy_from_slice(&alen.to_be_bytes());
        out[off + 4..off + 4 + a.value.len()].copy_from_slice(&a.value);
        off += 4 + a.value.len();
    }
    Ok(out)
}

/// Build a data packet carrying a PPP frame. Errors on overflow.
pub fn build_data(ppp: &[u8]) -> Result<Vec<u8>, String> {
    let len = 4usize
        .checked_add(ppp.len())
        .ok_or("data length overflow")?;
    if len > MAX_PACKET_LEN {
        return Err(format!("data packet length {len} exceeds {MAX_PACKET_LEN}"));
    }
    let mut out = vec![0u8; len];
    out[0] = SSTP_VERSION;
    out[1] = 0x00; // C=0 (data)
    let lp = (len as u16) & 0x0FFF;
    out[2..4].copy_from_slice(&lp.to_be_bytes());
    out[4..].copy_from_slice(ppp);
    Ok(out)
}

/// Validate message-specific attributes (MS-SSTP §2.2.6/2.2.7/2.2.9-2.2.17).
///
/// Enforces, per message type, the exact attribute set, count, length and
/// duplicate rules, and checks attribute values (Encapsulated Protocol ID ==
/// PPP, Crypto Binding length, Status Info layout). Unknown attributes are
/// rejected. Never panics.
pub fn validate_message(pkt: &ControlPacket) -> Result<(), String> {
    use MessageType::*;
    // Reject duplicate attribute IDs for every message type (MS-SSTP §2.2.8
    // ATTRIB_STATUS_DUPLICATE_ATTRIBUTE).
    {
        let mut seen = std::collections::BTreeSet::new();
        for a in &pkt.attributes {
            if !seen.insert(a.id) {
                return Err(format!(
                    "{:?}: duplicate attribute 0x{:02x}",
                    pkt.msg_type, a.id
                ));
            }
        }
    }
    match pkt.msg_type {
        // These messages MUST NOT carry any attribute (§2.2.15/2.2.16/2.2.17).
        CallDisconnectAck | EchoRequest | EchoResponse => {
            if !pkt.attributes.is_empty() {
                return Err(format!("{:?} must not have attributes", pkt.msg_type));
            }
            return Ok(());
        }
        // Call Abort / Call Disconnect: at most one Status Info, nothing else,
        // and the Status Info MUST NOT carry an AttribValue (§2.2.13/2.2.14).
        CallAbort | CallDisconnect => {
            for a in &pkt.attributes {
                if a.id != ATTR_STATUS_INFO {
                    return Err(format!(
                        "{:?}: only a Status Info attribute is allowed",
                        pkt.msg_type
                    ));
                }
                let (_id, _st, rest) = parse_status_info(&a.value)?;
                if !rest.is_empty() {
                    return Err(format!(
                        "{:?}: Status Info must not carry an AttribValue",
                        pkt.msg_type
                    ));
                }
            }
            if pkt.attributes.len() > 1 {
                return Err(format!(
                    "{:?}: at most one Status Info attribute",
                    pkt.msg_type
                ));
            }
            return Ok(());
        }
        _ => {}
    }
    // Count/length checks for the remaining messages.
    match pkt.msg_type {
        CallConnectRequest => {
            // Exactly one Encapsulated Protocol ID (len 2, value PPP). A Status
            // Info is tolerated structurally but a nonzero status makes the
            // request unacceptable (§3.3.1.1).
            let mut proto: Option<&Attribute> = None;
            for a in &pkt.attributes {
                match a.id {
                    ATTR_ENCAPSULATED_PROTOCOL_ID => {
                        if proto.is_some() {
                            return Err("CallConnectRequest: duplicate Protocol ID".into());
                        }
                        if a.value.len() != 2 {
                            return Err("Encapsulated Protocol ID must be 2 bytes".into());
                        }
                        proto = Some(a);
                    }
                    ATTR_STATUS_INFO => {
                        let (_id, st, _rest) = parse_status_info(&a.value)?;
                        if st != STATUS_NO_ERROR {
                            return Err("CallConnectRequest: Status Info status is nonzero".into());
                        }
                    }
                    other => {
                        return Err(format!(
                            "CallConnectRequest: unknown attribute 0x{other:02x}"
                        ));
                    }
                }
            }
            let a = proto.ok_or("CallConnectRequest: missing Protocol ID")?;
            let p = u16::from_be_bytes([a.value[0], a.value[1]]);
            if p != ENCAPSULATED_PROTOCOL_PPP {
                return Err(format!("unsupported encapsulated protocol 0x{p:04x}"));
            }
        }
        CallConnectAck => {
            let mut found = false;
            for a in &pkt.attributes {
                if a.id == ATTR_CRYPTO_BINDING_REQ {
                    if a.value.len() != 36 {
                        return Err("Crypto Binding Request must be 36 bytes".into());
                    }
                    found = true;
                } else {
                    return Err(format!(
                        "CallConnectAck: unexpected attribute 0x{:02x}",
                        a.id
                    ));
                }
            }
            if !found {
                return Err("CallConnectAck: missing Crypto Binding Request".into());
            }
        }
        CallConnectNak => {
            let mut found = false;
            for a in &pkt.attributes {
                if a.id == ATTR_STATUS_INFO {
                    parse_status_info(&a.value)?; // len >= 8, AttribValue allowed
                    found = true;
                } else {
                    return Err(format!(
                        "CallConnectNak: unexpected attribute 0x{:02x}",
                        a.id
                    ));
                }
            }
            if !found {
                return Err("CallConnectNak: missing Status Info".into());
            }
        }
        CallConnected => {
            let mut found = false;
            for a in &pkt.attributes {
                if a.id == ATTR_CRYPTO_BINDING {
                    if a.value.len() != 100 {
                        return Err("Crypto Binding must be 100 bytes".into());
                    }
                    found = true;
                } else {
                    return Err(format!(
                        "CallConnected: unexpected attribute 0x{:02x}",
                        a.id
                    ));
                }
            }
            if !found {
                return Err("CallConnected: missing Crypto Binding".into());
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// A parsed SSTP HTTP request head.
#[derive(Debug)]
pub struct HttpRequest {
    pub method: String,
    pub uri: String,
    pub version: String,
    pub content_length: Option<u64>,
    pub header_count: usize,
}

/// Parse and validate the HTTP head of an SSTP duplex POST (MS-SSTP §2.2.8,
/// AGENTS.md §5.2). Returns the head and the number of header bytes consumed;
/// any bytes after that belong to the SSTP stream and must not be discarded.
pub fn parse_http_head(
    buf: &[u8],
    max_headers: usize,
    max_header_bytes: usize,
) -> Result<(HttpRequest, usize), ParseError> {
    if buf.is_empty() {
        return Err(ParseError::Incomplete);
    }
    // httparse needs a fixed header array; cap at max_headers (bounded).
    let cap = max_headers.min(64);
    let mut headers = vec![httparse::EMPTY_HEADER; cap];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => {
            // Apply the header-size limit to the header region only, so a large
            // SSTP payload following the head is not rejected.
            if n > max_header_bytes {
                return Err(ParseError::Invalid("HTTP head exceeds size limit".into()));
            }
            let method = req.method.unwrap_or("").to_string();
            let path = req.path.unwrap_or("").to_string();
            let version = req.version.unwrap_or(0);
            if method != "SSTP_DUPLEX_POST" {
                return Err(ParseError::Invalid(format!("unexpected method '{method}'")));
            }
            if version != 1 {
                return Err(ParseError::Invalid("HTTP version must be 1.1".into()));
            }
            if !is_standard_sstp_uri(&path) {
                return Err(ParseError::Invalid(format!("invalid SSTP URI '{path}'")));
            }
            let header_count = req.headers.len();
            if header_count > max_headers {
                return Err(ParseError::Invalid("too many headers".into()));
            }
            let mut content_length: Option<u64> = None;
            let mut transfer_encoding = false;
            for h in req.headers.iter() {
                if h.name.eq_ignore_ascii_case("content-length") {
                    if content_length.is_some() {
                        return Err(ParseError::Invalid("duplicate content-length".into()));
                    }
                    let v = std::str::from_utf8(h.value)
                        .map_err(|_| ParseError::Invalid("content-length not utf8".into()))?;
                    let parsed: u64 = v
                        .trim()
                        .parse()
                        .map_err(|_| ParseError::Invalid("invalid content-length".into()))?;
                    content_length = Some(parsed);
                } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                    transfer_encoding = true;
                }
            }
            if transfer_encoding {
                return Err(ParseError::Invalid(
                    "transfer-encoding conflicts with content-length framing".into(),
                ));
            }
            if content_length != Some(u64::MAX) {
                return Err(ParseError::Invalid(
                    "SSTP duplex POST must use Content-Length: 18446744073709551615".into(),
                ));
            }
            Ok((
                HttpRequest {
                    method,
                    uri: path,
                    version: "HTTP/1.1".into(),
                    content_length,
                    header_count,
                },
                n,
            ))
        }
        Ok(httparse::Status::Partial) => Err(ParseError::Incomplete),
        Err(e) => Err(ParseError::Invalid(format!("HTTP parse error: {e}"))),
    }
}

/// The standard SSTP URI (MS-SSTP §4.1).
pub const STANDARD_SSTP_URI: &str = "/sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/";

fn is_standard_sstp_uri(uri: &str) -> bool {
    uri == STANDARD_SSTP_URI
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(id: u8, value: Vec<u8>) -> Attribute {
        Attribute { id, value }
    }

    #[test]
    fn control_roundtrip() {
        let attrs = vec![attr(
            ATTR_ENCAPSULATED_PROTOCOL_ID,
            ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
        )];
        let pkt = build_control(MessageType::CallConnectRequest, &attrs).unwrap();
        let (frame, consumed) = parse_frame(&pkt).unwrap();
        assert_eq!(consumed, pkt.len());
        let c = match &frame {
            Frame::Control(c) => c,
            _ => panic!("expected control"),
        };
        assert_eq!(c.msg_type, MessageType::CallConnectRequest);
        assert_eq!(c.attributes.len(), 1);
        assert_eq!(c.attributes[0].id, ATTR_ENCAPSULATED_PROTOCOL_ID);
        assert_eq!(
            c.attributes[0].value,
            ENCAPSULATED_PROTOCOL_PPP.to_be_bytes()
        );
        validate_message(c).unwrap();
    }

    #[test]
    fn data_roundtrip() {
        let ppp = [0xff, 0x03, 0xc0, 0x21, 0x01, 0x02, 0x00, 0x08];
        let pkt = build_data(&ppp).unwrap();
        let (frame, consumed) = parse_frame(&pkt).unwrap();
        assert_eq!(consumed, pkt.len());
        match frame {
            Frame::Data(d) => assert_eq!(d, ppp),
            _ => panic!("expected data"),
        }
    }

    #[test]
    fn incomplete_vs_invalid() {
        // Fewer than 4 bytes -> Incomplete.
        assert!(matches!(
            parse_frame(&[0x10, 0x01]),
            Err(ParseError::Incomplete)
        ));
        // Declared length larger than buffer -> Incomplete.
        let mut pkt = build_data(&[0u8; 10]).unwrap();
        pkt[2..4].copy_from_slice(&0x0FFFu16.to_be_bytes());
        assert!(matches!(parse_frame(&pkt), Err(ParseError::Incomplete)));
        // Bad version -> Invalid.
        let mut bad = build_data(&[0u8; 4]).unwrap();
        bad[0] = 0x11;
        assert!(matches!(parse_frame(&bad), Err(ParseError::Invalid(_))));
    }

    #[test]
    fn length_over_4095_rejected_by_builder() {
        let big = vec![0u8; MAX_PACKET_LEN];
        assert!(build_data(&big).is_err());
    }

    #[test]
    fn attribute_overrun_rejected() {
        // One attribute, then corrupt its declared length to overrun the packet.
        let attrs = vec![attr(ATTR_ENCAPSULATED_PROTOCOL_ID, vec![0, 1])];
        let mut pkt = build_control(MessageType::CallConnectRequest, &attrs).unwrap();
        pkt[10..12].copy_from_slice(&0x0FFFu16.to_be_bytes());
        assert!(matches!(parse_frame(&pkt), Err(ParseError::Invalid(_))));
    }

    #[test]
    fn trailing_bytes_rejected() {
        let attrs = vec![attr(ATTR_ENCAPSULATED_PROTOCOL_ID, vec![0, 1])];
        let mut pkt = build_control(MessageType::CallConnectRequest, &attrs).unwrap();
        // Append a byte and bump length by 1 -> trailing byte after attributes.
        pkt.push(0);
        let n = pkt.len() as u16;
        pkt[2..4].copy_from_slice(&n.to_be_bytes());
        assert!(matches!(parse_frame(&pkt), Err(ParseError::Invalid(_))));
    }

    #[test]
    fn multiple_frames_in_one_buffer() {
        let a = build_control(MessageType::CallConnectRequest, &[]).unwrap();
        let b = build_data(&[1, 2, 3, 4]).unwrap();
        let mut stream = a.clone();
        stream.extend_from_slice(&b);
        let (_, n1) = parse_frame(&stream).unwrap();
        let (frame2, n2) = parse_frame(&stream[n1..]).unwrap();
        assert_eq!(n1, a.len());
        assert_eq!(n2, b.len());
        assert!(matches!(frame2, Frame::Data(_)));
    }

    // ---- Independent MS-SSTP Call Connected vector (SHA-256) ----
    // From MS-SSTP §3.2.5.2 example (crypto binding). 112 bytes.
    const CALL_CONNECTED_SHA256: [u8; 112] = [
        0x10, 0x01, 0x00, 0x70, 0x00, 0x04, 0x00, 0x01, 0x00, 0x03, 0x00, 0x68, 0x00, 0x00, 0x00,
        0x02, 0x41, 0x2B, 0x48, 0x9A, 0xEB, 0xD7, 0xEC, 0xC7, 0xD0, 0x89, 0x66, 0xF2, 0x6B, 0xE7,
        0xCD, 0x72, 0xB2, 0x31, 0xA0, 0xE9, 0x21, 0x0D, 0x7C, 0x91, 0xB3, 0x08, 0x86, 0x2B, 0x03,
        0x44, 0xC4, 0x35, 0x79, 0x93, 0xEF, 0x31, 0x4C, 0x49, 0x3D, 0xAC, 0xE9, 0xF0, 0x2D, 0x60,
        0xE7, 0xE6, 0x1C, 0x84, 0xB6, 0x69, 0x0A, 0xAF, 0xE9, 0xD7, 0xAE, 0xEA, 0x92, 0xCB, 0xBE,
        0x8A, 0xD5, 0x99, 0x42, 0x2D, 0x52, 0xA6, 0x8E, 0xFD, 0x8C, 0xFF, 0xBF, 0x52, 0x77, 0x0B,
        0x8F, 0x0F, 0xE8, 0xEC, 0x73, 0x71, 0x65, 0x83, 0xAF, 0x6D, 0x61, 0x1E, 0xB6, 0xD1, 0x79,
        0xB3, 0xB2, 0x08, 0x40, 0x98, 0x54, 0x49,
    ];

    #[test]
    fn parse_official_call_connected_sha256() {
        let (frame, consumed) = parse_frame(&CALL_CONNECTED_SHA256).unwrap();
        assert_eq!(consumed, 112);
        let c = match frame {
            Frame::Control(c) => c,
            _ => panic!("expected control"),
        };
        assert_eq!(c.msg_type, MessageType::CallConnected);
        assert_eq!(c.attributes.len(), 1);
        let a = &c.attributes[0];
        assert_eq!(a.id, ATTR_CRYPTO_BINDING);
        assert_eq!(a.value.len(), 100);
        // Layout: Reserved2(3) | bitmask(1) | nonce(32) | c​ert(32) | mac(32).
        assert_eq!(&a.value[0..3], &[0, 0, 0]);
        assert_eq!(a.value[3], 0x02); // SHA256
        let nonce = &a.value[4..36];
        assert_eq!(nonce[0], 0x41);
        let cert_hash = &a.value[36..68];
        assert_eq!(cert_hash[0], 0x79);
        let mac = &a.value[68..100];
        assert_eq!(mac[0], 0x52);
        validate_message(&c).unwrap();

        // The Compound MAC must verify against the HLAK from the spec example.
        let hlak: [u8; 32] = [
            0x2A, 0x1B, 0xB4, 0x0D, 0x55, 0xAB, 0x0F, 0x5E, 0xF3, 0x2F, 0x06, 0xF2, 0xB3, 0xCC,
            0x73, 0xC4, 0x8F, 0xD3, 0xFA, 0xC4, 0x1D, 0x7A, 0x13, 0x15, 0xA1, 0x92, 0x28, 0xD9,
            0x02, 0x4C, 0xA1, 0x64,
        ];
        // Zero the MAC field in the 112-byte message for the HMAC input.
        let mut msg = CALL_CONNECTED_SHA256;
        msg[80..112].fill(0);
        let mut received = [0u8; 32];
        received.copy_from_slice(mac);
        assert!(crate::crypto_binding::verify_compound_mac_sha256(
            &hlak, &msg, &received
        ));
    }

    #[test]
    fn http_head_valid() {
        let req = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
        let (head, n) = parse_http_head(req, 32, 65536).unwrap();
        assert_eq!(head.method, "SSTP_DUPLEX_POST");
        assert_eq!(head.content_length, Some(u64::MAX));
        assert_eq!(n, req.len());
    }

    #[test]
    fn http_wrong_method_version_uri_rejected() {
        let base =
            b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n";
        assert!(parse_http_head(base, 32, 65536).is_ok());
        let m = b"GET /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n";
        assert!(matches!(
            parse_http_head(m, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
        let v =
            b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.0\r\nContent-Length: 18446744073709551615\r\n\r\n";
        assert!(matches!(
            parse_http_head(v, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
        // A different GUID is not the standard SSTP URI.
        let u = b"SSTP_DUPLEX_POST /sra_{11111111-2222-3333-4444-555555555555}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n";
        assert!(matches!(
            parse_http_head(u, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
    }

    #[test]
    fn message_attribute_requirements() {
        // ACK requires a 36-byte Crypto Binding Request.
        let ack = ControlPacket {
            msg_type: MessageType::CallConnectAck,
            attributes: vec![attr(ATTR_CRYPTO_BINDING_REQ, vec![0; 36])],
        };
        assert!(validate_message(&ack).is_ok());
        // NAK requires Status Info, not Crypto Binding Request.
        let nak_bad = ControlPacket {
            msg_type: MessageType::CallConnectNak,
            attributes: vec![attr(ATTR_CRYPTO_BINDING_REQ, vec![0; 36])],
        };
        assert!(validate_message(&nak_bad).is_err());
        let nak_ok = ControlPacket {
            msg_type: MessageType::CallConnectNak,
            attributes: vec![attr(ATTR_STATUS_INFO, status_info_value(0x01, 0x0000_0004))],
        };
        assert!(validate_message(&nak_ok).is_ok());
        // Call Connect Request requires Encapsulated Protocol ID == PPP.
        let req_bad = ControlPacket {
            msg_type: MessageType::CallConnectRequest,
            attributes: vec![attr(ATTR_ENCAPSULATED_PROTOCOL_ID, vec![0x00, 0x02])],
        };
        assert!(validate_message(&req_bad).is_err());
        // Unknown attribute rejected.
        let req_unknown = ControlPacket {
            msg_type: MessageType::CallConnectRequest,
            attributes: vec![
                attr(
                    ATTR_ENCAPSULATED_PROTOCOL_ID,
                    ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
                ),
                attr(0x7f, vec![]),
            ],
        };
        assert!(validate_message(&req_unknown).is_err());
    }

    #[test]
    fn no_attribute_messages_reject_extra_attributes() {
        // Echo Request/Response and Call Disconnect Ack MUST NOT carry attributes.
        for mt in [
            MessageType::EchoRequest,
            MessageType::EchoResponse,
            MessageType::CallDisconnectAck,
        ] {
            let empty = ControlPacket {
                msg_type: mt,
                attributes: vec![],
            };
            assert!(validate_message(&empty).is_ok(), "{mt:?} empty ok");
            let extra = ControlPacket {
                msg_type: mt,
                attributes: vec![attr(ATTR_STATUS_INFO, vec![0; 8])],
            };
            assert!(validate_message(&extra).is_err(), "{mt:?} extra rejected");
        }
    }

    #[test]
    fn abort_disconnect_only_allow_status_info() {
        // Call Abort: at most one Status Info, nothing else.
        let abort_ok = ControlPacket {
            msg_type: MessageType::CallAbort,
            attributes: vec![attr(ATTR_STATUS_INFO, status_info_value(0, 5))],
        };
        assert!(validate_message(&abort_ok).is_ok());
        let abort_empty = ControlPacket {
            msg_type: MessageType::CallAbort,
            attributes: vec![],
        };
        assert!(validate_message(&abort_empty).is_ok());
        let abort_bad = ControlPacket {
            msg_type: MessageType::CallAbort,
            attributes: vec![attr(ATTR_CRYPTO_BINDING, vec![0; 100])],
        };
        assert!(validate_message(&abort_bad).is_err());
        // Call Disconnect: at most one Status Info.
        let disc_ok = ControlPacket {
            msg_type: MessageType::CallDisconnect,
            attributes: vec![attr(ATTR_STATUS_INFO, status_info_value(0, 0))],
        };
        assert!(validate_message(&disc_ok).is_ok());
        let disc_two = ControlPacket {
            msg_type: MessageType::CallDisconnect,
            attributes: vec![
                attr(ATTR_STATUS_INFO, status_info_value(0, 0)),
                attr(ATTR_STATUS_INFO, status_info_value(0, 0)),
            ],
        };
        assert!(validate_message(&disc_two).is_err());
    }

    #[test]
    fn status_info_value_layout() {
        let v = status_info_value(0x01, 0x0000_0007);
        assert_eq!(v.len(), 8);
        assert_eq!(&v[0..3], &[0, 0, 0]);
        assert_eq!(v[3], 0x01);
        assert_eq!(&v[4..8], &0x0000_0007u32.to_be_bytes());
    }

    #[test]
    fn status_info_parse_roundtrip() {
        let v = status_info_value(0x02, 0x0000_0005);
        let (id, st, rest) = parse_status_info(&v).unwrap();
        assert_eq!(id, 0x02);
        assert_eq!(st, 0x0000_0005);
        assert!(rest.is_empty());
        // Too short is rejected.
        assert!(parse_status_info(&[0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn abort_status_info_with_attrib_value_rejected() {
        // Abort Status Info MUST NOT carry an AttribValue (len > 8).
        let mut v = status_info_value(0x01, 0x0000_0004);
        v.extend_from_slice(&[0xAA, 0xBB]);
        let pkt = ControlPacket {
            msg_type: MessageType::CallAbort,
            attributes: vec![attr(ATTR_STATUS_INFO, v)],
        };
        assert!(validate_message(&pkt).is_err());
    }

    #[test]
    fn duplicate_attribute_rejected_all_messages() {
        let pkt = ControlPacket {
            msg_type: MessageType::CallConnectRequest,
            attributes: vec![
                attr(
                    ATTR_ENCAPSULATED_PROTOCOL_ID,
                    ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
                ),
                attr(
                    ATTR_ENCAPSULATED_PROTOCOL_ID,
                    ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
                ),
            ],
        };
        assert!(validate_message(&pkt).is_err());
    }

    #[test]
    fn call_connect_request_status_info_nonzero_rejected() {
        // A Status Info with nonzero status makes the request unacceptable.
        let pkt = ControlPacket {
            msg_type: MessageType::CallConnectRequest,
            attributes: vec![
                attr(
                    ATTR_ENCAPSULATED_PROTOCOL_ID,
                    ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
                ),
                attr(ATTR_STATUS_INFO, status_info_value(0x01, 0x0000_0004)),
            ],
        };
        assert!(validate_message(&pkt).is_err());
        // With status NO_ERROR it is structurally accepted.
        let ok = ControlPacket {
            msg_type: MessageType::CallConnectRequest,
            attributes: vec![
                attr(
                    ATTR_ENCAPSULATED_PROTOCOL_ID,
                    ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
                ),
                attr(ATTR_STATUS_INFO, status_info_value(0x01, 0x0000_0000)),
            ],
        };
        assert!(validate_message(&ok).is_ok());
    }

    #[test]
    fn crypto_binding_length_enforced() {
        // Call Connected with a wrong-length Crypto Binding is rejected.
        let bad = ControlPacket {
            msg_type: MessageType::CallConnected,
            attributes: vec![attr(ATTR_CRYPTO_BINDING, vec![0; 99])],
        };
        assert!(validate_message(&bad).is_err());
        let good = ControlPacket {
            msg_type: MessageType::CallConnected,
            attributes: vec![attr(ATTR_CRYPTO_BINDING, vec![0; 100])],
        };
        assert!(validate_message(&good).is_ok());
        // Call Connect Ack requires a 36-byte Crypto Binding Request.
        let ack_bad = ControlPacket {
            msg_type: MessageType::CallConnectAck,
            attributes: vec![attr(ATTR_CRYPTO_BINDING_REQ, vec![0; 35])],
        };
        assert!(validate_message(&ack_bad).is_err());
    }

    #[test]
    fn http_bad_framing_rejected() {
        // Missing content-length.
        let a = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: x\r\n\r\n";
        assert!(matches!(
            parse_http_head(a, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
        // Wrong content-length.
        let b = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 5\r\n\r\n";
        assert!(matches!(
            parse_http_head(b, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
        // Transfer-encoding conflict.
        let c = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(matches!(
            parse_http_head(c, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
        // Duplicate content-length.
        let d = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\nContent-Length: 18446744073709551615\r\n\r\n";
        assert!(matches!(
            parse_http_head(d, 32, 65536),
            Err(ParseError::Invalid(_))
        ));
    }

    #[test]
    fn http_partial_is_incomplete() {
        let p = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: x\r\n";
        assert!(matches!(
            parse_http_head(p, 32, 65536),
            Err(ParseError::Incomplete)
        ));
    }

    #[test]
    fn http_leftover_preserved() {
        // Header + a partial SSTP frame in the same read.
        let frame = build_data(&[0xaa, 0xbb]).unwrap();
        let mut buf =
            b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n"
                .to_vec();
        buf.extend_from_slice(&frame);
        let (_, n) = parse_http_head(&buf, 32, 65536).unwrap();
        let leftover = &buf[n..];
        let (f, consumed) = parse_frame(leftover).unwrap();
        assert_eq!(consumed, frame.len());
        assert!(matches!(f, Frame::Data(_)));
    }

    /// Golden test: fixed byte strings taken DIRECTLY from MS-SSTP §2.2.1/2.2.2/
    /// 2.2.15, NOT produced by the product encoder. The Version octet is 0x10
    /// (Major=1 in the high nibble, Minor=0 in the low nibble). This guards
    /// against a shared encoder/decoder bug that a round-trip test would miss.
    #[test]
    fn golden_sstp_version_and_echo_bytes() {
        // MS-SSTP §2.2.15 Echo Request: Version=0x10, C=1, Length=8,
        // MessageType=0x0008, NumAttributes=0.
        let echo_request_expected: [u8; 8] = [0x10, 0x01, 0x00, 0x08, 0x00, 0x08, 0x00, 0x00];
        // MS-SSTP §2.2.15 Echo Response: MessageType=0x0009.
        let echo_response_expected: [u8; 8] = [0x10, 0x01, 0x00, 0x08, 0x00, 0x09, 0x00, 0x00];

        // Encoder output must equal the spec bytes exactly.
        assert_eq!(
            build_control(MessageType::EchoRequest, &[]).unwrap(),
            echo_request_expected
        );
        assert_eq!(
            build_control(MessageType::EchoResponse, &[]).unwrap(),
            echo_response_expected
        );

        // The decoder must accept the spec bytes (independent of the encoder).
        let (f, n) = parse_frame(&echo_request_expected).unwrap();
        assert_eq!(n, 8);
        assert!(matches!(f, Frame::Control(_)));

        // Data packet header: Version=0x10, C=0, Length=4+payload.
        let data = build_data(&[0xde, 0xad]).unwrap();
        assert_eq!(data[0], 0x10);
        assert_eq!(data[1], 0x00);
        assert_eq!(&data[2..4], &0x0006u16.to_be_bytes());
    }
}
