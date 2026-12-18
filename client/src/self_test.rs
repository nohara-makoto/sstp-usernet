//! Self-test checks for C1 increment 1.
//!
//! Uses RFC 2759 / MS-SSTP public test vectors and the server library's
//! already-tested SSTP/PPP framing. The checks are fail-closed and return
//! descriptive errors; the binary prints only PASS/FAIL and check names, never
//! credentials/hashes. The vectors are public test values, not real secrets.

use sstp_usernet::auth::{nt_password_hash, validate_password};
use sstp_usernet::crypto_binding::{verify_compound_mac_sha1, verify_compound_mac_sha256};
use sstp_usernet::mschapv2::{
    challenge_hash, challenge_response, format_authenticator_response,
    generate_authenticator_response, verify_authenticator_response, verify_nt_response,
};
use sstp_usernet::ppp::{
    build_ipcp_request, build_lcp, build_options, parse_ipcp_configure, parse_lcp, parse_options,
    split, LcpCode, IPCP_OPT_IP_ADDRESS, IPCP_OPT_PRIMARY_DNS, LCP_OPT_MRU, PROTO_IPCP, PROTO_LCP,
};
use sstp_usernet::sstp::{build_control, build_data, parse_frame, Attribute, Frame, MessageType};

use crate::config::load_profile;
use crate::proxy::{ensure_proxy_ready, ProxyError, ProxyFront};
use crate::session::{Phase, Session};

fn unhex(s: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !cleaned.len().is_multiple_of(2) {
        return Err("hex string has odd length".into());
    }
    let bytes = cleaned.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16).ok_or("invalid hex digit")?;
        let lo = (bytes[i + 1] as char)
            .to_digit(16)
            .ok_or("invalid hex digit")?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn arr<const N: usize>(v: Vec<u8>) -> Result<[u8; N], String> {
    let len = v.len();
    v.try_into()
        .map_err(|_| format!("expected {N} bytes, got {len} bytes"))
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn check_nt_hash() -> Result<(), String> {
    let h = nt_password_hash("clientPass");
    let expected = arr::<16>(unhex("44ebba8d5312b8d611474411f56989ae")?)?;
    if h != expected {
        return Err("NT hash for clientPass does not match the RFC/test vector".into());
    }
    // Whitespace is significant; surrogate pairs are valid UTF-16LE input.
    if nt_password_hash(" pass ") == nt_password_hash("pass") {
        return Err("NT hash must not trim whitespace".into());
    }
    if nt_password_hash("😀") != nt_password_hash("😀") {
        return Err("NT hash must be stable for a surrogate pair".into());
    }
    if nt_password_hash("😀") == nt_password_hash("😁") {
        return Err("NT hash must differ for different astral characters".into());
    }
    // RFC 2759's 0..=256 UTF-16 code-unit range; the server validation is reused.
    let max256 = "a".repeat(256);
    let over257 = "a".repeat(257);
    if validate_password(&max256).is_err() {
        return Err("256 UTF-16 units should be accepted".into());
    }
    if validate_password(&over257).is_ok() {
        return Err("257 UTF-16 units should be rejected".into());
    }
    if validate_password("").is_ok() || validate_password("a\0b").is_ok() {
        return Err("empty/NUL passwords should be rejected".into());
    }
    Ok(())
}

fn check_mschapv2_rfc2759() -> Result<(), String> {
    let username = "User";
    let password = "clientPass";
    let auth_challenge: [u8; 16] = arr(unhex("5B5D7C7D7B3F2F3E3C2C602132262628")?)?;
    let peer_challenge: [u8; 16] = arr(unhex("21402324255E262A28295F2B3A337C7E")?)?;

    let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
    if hex_bytes(&challenge) != "D02E4386BCE91226" {
        return Err("ChallengeHash mismatch".into());
    }
    let nt_hash = nt_password_hash(password);
    let nt_response = challenge_response(&challenge, &nt_hash);
    if hex_bytes(&nt_response) != "82309ECD8D708B5EA08FAA3981CD83544233114A3D85D6DF" {
        return Err("NT-Response mismatch".into());
    }
    let auth = generate_authenticator_response(
        password,
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
    );
    if format_authenticator_response(&auth) != "S=407A5589115FD0D6209F510FE9C04566932CDA56" {
        return Err("AuthenticatorResponse mismatch".into());
    }
    if !verify_authenticator_response(
        password,
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
        &auth,
    ) {
        return Err("valid authenticator response did not verify".into());
    }
    if !verify_nt_response(&nt_hash, &challenge, &nt_response) {
        return Err("valid NT response did not verify".into());
    }
    if !verify_nt_response(&nt_password_hash("wrongPass"), &challenge, &nt_response) {
        // Expected failure; the inversion below checks the positive case.
    } else {
        return Err("wrong password verified".into());
    }
    let mut bad_nt = nt_response;
    bad_nt[0] ^= 0xff;
    if verify_nt_response(&nt_hash, &challenge, &bad_nt) {
        return Err("tampered NT response verified".into());
    }
    let mut bad_auth = auth;
    bad_auth[0] ^= 0xff;
    if verify_authenticator_response(
        password,
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
        &bad_auth,
    ) {
        return Err("tampered authenticator response verified".into());
    }
    Ok(())
}

fn check_crypto_binding() -> Result<(), String> {
    // MS-SSTP SHA-256 example (zero the MAC field [80..112]).
    let hlak256: [u8; 32] = arr(unhex(
        "2A1BB40D55AB0F5EF32F06F2B3CC73C48FD3FAC41D7A1315A19228D9024CA164",
    )?)?;
    let mut msg256 = unhex(
        "10 01 00 70 00 04 00 01 00 03 00 68 00 00 00 02 \
         41 2B 48 9A EB D7 EC C7 D0 89 66 F2 6B E7 CD 72 \
         B2 31 A0 E9 21 0D 7C 91 B3 08 86 2B 03 44 C4 35 \
         79 93 EF 31 4C 49 3D AC E9 F0 2D 60 E7 E6 1C 84 \
         B6 69 0A AF E9 D7 AE EA 92 CB BE 8A D5 99 42 2D \
         52 A6 8E FD 8C FF BF 52 77 0B 8F 0F E8 EC 73 71 \
         65 83 AF 6D 61 1E B6 D1 79 B3 B2 08 40 98 54 49",
    )?;
    if msg256.len() != 112 {
        return Err("SHA-256 Call Connected vector is not 112 bytes".into());
    }
    for b in &mut msg256[80..112] {
        *b = 0;
    }
    let expected256 = arr::<32>(unhex(
        "52A68EFD8CFFBF52770B8F0FE8EC73716583AF6D611EB6D179B3B20840985449",
    )?)?;
    if !verify_compound_mac_sha256(&hlak256, &msg256, &expected256) {
        return Err("SHA-256 Compound MAC vector mismatch".into());
    }
    let mut bad256 = expected256;
    bad256[0] ^= 0x01;
    if verify_compound_mac_sha256(&hlak256, &msg256, &bad256) {
        return Err("tampered SHA-256 Compound MAC verified".into());
    }

    // MS-SSTP SHA-1 example (zero MAC/padding fields).
    let hlak1: [u8; 32] = arr(unhex(
        "4B3128F43925D9006EEFB1C4E86515A1D88E56BAB3CA2BDF0373B7F5A8A13B19",
    )?)?;
    let mut msg1 = unhex(
        "10 01 00 70 00 04 00 01 00 03 00 68 00 00 00 01 \
         0F 1A 2D 58 D4 A3 E3 00 0F AD 3C E4 90 6E 07 B7 \
         07 AA 9E 44 1C CE AC 5C BD 7B 2C C1 C9 D8 6C DF \
         58 26 B6 29 BD A5 9B 8E 6F D8 DC D2 62 2F D3 4C \
         53 48 05 A5 00 00 00 00 00 00 00 00 00 00 00 00 \
         69 91 5D D5 83 D8 06 2F EF 16 F6 1D B2 F0 32 90 \
         EC 27 CB 6C 00 00 00 00 00 00 00 00 00 00 00 00",
    )?;
    if msg1.len() != 112 {
        return Err("SHA-1 Call Connected vector is not 112 bytes".into());
    }
    for b in &mut msg1[68..80] {
        *b = 0;
    }
    for b in &mut msg1[80..100] {
        *b = 0;
    }
    for b in &mut msg1[100..112] {
        *b = 0;
    }
    let expected1 = arr::<20>(unhex("69915DD583D8062FEF16F61DB2F03290EC27CB6C")?)?;
    if !verify_compound_mac_sha1(&hlak1, &msg1, &expected1) {
        return Err("SHA-1 Compound MAC vector mismatch".into());
    }
    let mut bad1 = expected1;
    bad1[0] ^= 0x01;
    if verify_compound_mac_sha1(&hlak1, &msg1, &bad1) {
        return Err("tampered SHA-1 Compound MAC verified".into());
    }
    Ok(())
}

fn check_sstp_ppp_framing() -> Result<(), String> {
    // SSTP control round-trip.
    let ctl = build_control(MessageType::EchoRequest, &[])?;
    let (frame, used) = parse_frame(&ctl).map_err(|e| format!("SSTP control parse: {e:?}"))?;
    if used != ctl.len() {
        return Err("SSTP control frame consumed an unexpected length".into());
    }
    match frame {
        Frame::Control(pkt) => {
            if pkt.msg_type != MessageType::EchoRequest || !pkt.attributes.is_empty() {
                return Err("SSTP control round-trip mismatch".into());
            }
        }
        Frame::Data(_) => return Err("expected an SSTP control frame".into()),
    }

    // SSTP data carrying an LCP frame.
    let lcp_opts = build_options(&[(LCP_OPT_MRU, vec![0x05, 0x98])])?; // MRU 1400
    let lcp = build_lcp(LcpCode::ConfigureRequest as u8, 1, &lcp_opts)?;
    let mut lcp_frame = vec![0xFF, 0x03];
    lcp_frame.extend_from_slice(&PROTO_LCP.to_be_bytes());
    lcp_frame.extend_from_slice(&lcp);
    let data = build_data(&lcp_frame)?;
    let (frame, used) = parse_frame(&data).map_err(|e| format!("SSTP data parse: {e:?}"))?;
    if used != data.len() {
        return Err("SSTP data frame consumed an unexpected length".into());
    }
    let ppp_frame = match frame {
        Frame::Data(p) => p,
        Frame::Control(_) => return Err("expected an SSTP data frame".into()),
    };
    if ppp_frame != lcp_frame {
        return Err("SSTP data round-trip mismatch".into());
    }
    let (proto, payload) = split(&ppp_frame).map_err(|e| format!("PPP split: {e}"))?;
    if proto != PROTO_LCP {
        return Err("PPP LCP protocol mismatch".into());
    }
    let parsed_lcp = parse_lcp(payload).map_err(|e| format!("LCP parse: {e}"))?;
    if parsed_lcp.code != LcpCode::ConfigureRequest as u8 || parsed_lcp.id != 1 {
        return Err("LCP code/id mismatch".into());
    }
    let opts = parse_options(&parsed_lcp.data).map_err(|e| format!("LCP options: {e}"))?;
    if opts != vec![(LCP_OPT_MRU, vec![0x05, 0x98])] {
        return Err("LCP options round-trip mismatch".into());
    }

    // SSTP data carrying an IPCP Configure-Request with IP/DNS options.
    let ipcp_opts = [
        (IPCP_OPT_IP_ADDRESS, vec![10, 100, 0, 2]),
        (IPCP_OPT_PRIMARY_DNS, vec![1, 1, 1, 1]),
    ];
    let ipcp = build_ipcp_request(7, &ipcp_opts)?;
    let mut ipcp_frame = vec![0xFF, 0x03];
    ipcp_frame.extend_from_slice(&PROTO_IPCP.to_be_bytes());
    ipcp_frame.extend_from_slice(&ipcp);
    let data = build_data(&ipcp_frame)?;
    let (frame, _) = parse_frame(&data).map_err(|e| format!("SSTP IPCP data parse: {e:?}"))?;
    let ppp_frame = match frame {
        Frame::Data(p) => p,
        Frame::Control(_) => return Err("expected an SSTP data frame".into()),
    };
    let (proto, payload) = split(&ppp_frame).map_err(|e| format!("PPP split IPCP: {e}"))?;
    if proto != PROTO_IPCP {
        return Err("PPP IPCP protocol mismatch".into());
    }
    let parsed_ipcp = parse_ipcp_configure(payload).map_err(|e| format!("IPCP parse: {e}"))?;
    if parsed_ipcp.code != 1 || parsed_ipcp.id != 7 {
        return Err("IPCP code/id mismatch".into());
    }
    if parsed_ipcp.options != ipcp_opts.to_vec() {
        return Err("IPCP options round-trip mismatch".into());
    }

    // Truncated/invalid SSTP frames must be errors, not panics.
    if !matches!(
        parse_frame(&ctl[..ctl.len() - 1]),
        Err(sstp_usernet::sstp::ParseError::Incomplete)
    ) {
        return Err("truncated SSTP frame was not Incomplete".into());
    }
    if !matches!(
        parse_frame(&[0x00, 0x01, 0x00, 0x04]),
        Err(sstp_usernet::sstp::ParseError::Invalid(_))
    ) {
        return Err("bad SSTP version was not rejected".into());
    }
    if !matches!(
        parse_frame(&[0x10, 0x01, 0x10, 0x00]),
        Err(sstp_usernet::sstp::ParseError::Invalid(_))
    ) {
        return Err("SSTP length > 12-bit max was not rejected".into());
    }
    if build_control(
        MessageType::EchoRequest,
        &[Attribute {
            id: 1,
            value: vec![0u8; 0x1000],
        }],
    )
    .is_ok()
    {
        return Err("oversized SSTP control packet was accepted".into());
    }

    // PPP malformed input.
    if split(&[0xFF, 0x03]).is_ok() {
        return Err("short PPP frame was accepted".into());
    }
    if parse_lcp(&[1, 2, 0, 3]).is_ok() {
        return Err("short LCP packet was accepted".into());
    }
    let dup = [
        (IPCP_OPT_IP_ADDRESS, vec![10, 0, 0, 1]),
        (IPCP_OPT_IP_ADDRESS, vec![10, 0, 0, 2]),
    ];
    let dup_ipcp = build_ipcp_request(1, &dup)?;
    if parse_ipcp_configure(&dup_ipcp).is_ok() {
        return Err("duplicate IPCP option was accepted".into());
    }
    Ok(())
}

fn check_config_and_gates() -> Result<(), String> {
    let valid = r#"
name = "lab-a"
server = "127.0.0.1:8443"
username = "alice"
credential_ref = "keychain:lab-a"
socks5_listen = "127.0.0.1:1080"
http_connect_listen = "127.0.0.1:1081"
max_flows = 64
connect_timeout_ms = 10000
"#;
    let _profile = load_profile(valid).map_err(|e| format!("valid profile: {e}"))?;

    let with_password = valid.replace(
        "credential_ref = \"keychain:lab-a\"",
        "credential_ref = \"keychain:lab-a\"\npassword = \"plaintext\"",
    );
    if load_profile(&with_password).is_ok() {
        return Err("profile accepted a plaintext password field".into());
    }

    let mut s = Session::new();
    if ensure_proxy_ready(&s).is_ok() {
        return Err("proxy accepted a non-Ready session".into());
    }
    s.lcp_opened().map_err(|e| e.to_string())?;
    s.authentication_started().map_err(|e| e.to_string())?;
    s.authentication_succeeded().map_err(|e| e.to_string())?;
    s.crypto_binding_verified().map_err(|e| e.to_string())?;
    s.ipcp_opened().map_err(|e| e.to_string())?;
    if s.phase() != Phase::Ready || !s.allow_ip() {
        return Err("session did not reach the ready gate".into());
    }
    // Ready alone must not fake a SOCKS5/HTTP CONNECT relay in this increment.
    if ensure_proxy_ready(&s).is_ok() {
        return Err("proxy returned success without a relay implementation".into());
    }
    if ensure_proxy_ready(&s) != Err(ProxyError::UnsupportedIncrement) {
        return Err("unexpected proxy error after Ready".into());
    }
    if ProxyFront::Socks5Connect.connect(&s).is_ok() || ProxyFront::HttpConnect.connect(&s).is_ok()
    {
        return Err("proxy front returned success without a relay implementation".into());
    }
    Ok(())
}

/// Run all C1 increment-1 self-tests. Returns the first failing check name and
/// error; the binary prints PASS/FAIL. No credentials/hashes are printed.
pub fn run_self_test() -> Result<(), String> {
    check_nt_hash().map_err(|e| format!("nt_hash: {e}"))?;
    check_mschapv2_rfc2759().map_err(|e| format!("mschapv2: {e}"))?;
    check_crypto_binding().map_err(|e| format!("crypto_binding: {e}"))?;
    check_sstp_ppp_framing().map_err(|e| format!("framing: {e}"))?;
    check_config_and_gates().map_err(|e| format!("config/gates: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_increment1_self_tests_pass() {
        run_self_test().expect("C1 increment 1 self-test");
    }

    #[test]
    fn each_check_is_independently_observable() {
        check_nt_hash().expect("nt hash");
        check_mschapv2_rfc2759().expect("mschapv2");
        check_crypto_binding().expect("crypto binding");
        check_sstp_ppp_framing().expect("framing");
        check_config_and_gates().expect("config/gates");
    }
}
