//! SSTP Crypto Binding (MS-SSTP §3.2.5.2): Compound MAC computation/verification.
//!
//! The Compound MAC binds the PPP authentication to the TLS session:
//! `CMK = PRF+(HLAK, "SSTP inner method derived CMK", len)` and
//! `CompoundMAC = HMAC(CMK, CallConnectedMessage[112] with MAC+padding zeroed)`.
//! SHA-256 is preferred; SHA-1 is supported for SSTP v1 compatibility.

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::Sha256;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

const CMK_SEED: &[u8] = b"SSTP inner method derived CMK";

/// PRF+ (IKEv2, RFC 4306 §2.13) with HMAC-SHA256.
fn prf_plus_sha256(key: &[u8], seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len + 32);
    let mut prev: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while out.len() < out_len {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key");
        mac.update(&prev);
        mac.update(seed);
        mac.update(&(out_len as u16).to_le_bytes());
        mac.update(&[counter]);
        let t = mac.finalize().into_bytes();
        out.extend_from_slice(&t);
        prev = t.to_vec();
        counter = counter.wrapping_add(1);
    }
    out.truncate(out_len);
    out
}

/// PRF+ with HMAC-SHA1.
fn prf_plus_sha1(key: &[u8], seed: &[u8], out_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(out_len + 20);
    let mut prev: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while out.len() < out_len {
        let mut mac = HmacSha1::new_from_slice(key).expect("HMAC accepts any key");
        mac.update(&prev);
        mac.update(seed);
        mac.update(&(out_len as u16).to_le_bytes());
        mac.update(&[counter]);
        let t = mac.finalize().into_bytes();
        out.extend_from_slice(&t);
        prev = t.to_vec();
        counter = counter.wrapping_add(1);
    }
    out.truncate(out_len);
    out
}

/// Derive the 32-byte Compound MAC Key (SHA-256) from the HLAK.
pub fn cmk_sha256(hlak: &[u8; 32]) -> [u8; 32] {
    let v = prf_plus_sha256(hlak, CMK_SEED, 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    out
}

/// Derive the 20-byte Compound MAC Key (SHA-1) from the HLAK.
pub fn cmk_sha1(hlak: &[u8; 32]) -> [u8; 20] {
    let v = prf_plus_sha1(hlak, CMK_SEED, 20);
    let mut out = [0u8; 20];
    out.copy_from_slice(&v);
    out
}

/// Compute the SHA-256 Compound MAC over the 112-byte Call Connected message.
pub fn compound_mac_sha256(cmk: &[u8; 32], message112: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(cmk).expect("HMAC accepts any key");
    mac.update(message112);
    let out = mac.finalize().into_bytes();
    let mut r = [0u8; 32];
    r.copy_from_slice(&out);
    r
}

/// Compute the SHA-1 Compound MAC over the 112-byte Call Connected message.
pub fn compound_mac_sha1(cmk: &[u8; 20], message112: &[u8]) -> [u8; 20] {
    let mut mac = HmacSha1::new_from_slice(cmk).expect("HMAC accepts any key");
    mac.update(message112);
    let out = mac.finalize().into_bytes();
    let mut r = [0u8; 20];
    r.copy_from_slice(&out);
    r
}

/// Constant-time verify of a SHA-256 Compound MAC.
pub fn verify_compound_mac_sha256(hlak: &[u8; 32], message112: &[u8], received: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq;
    let cmk = cmk_sha256(hlak);
    let expected = compound_mac_sha256(&cmk, message112);
    bool::from(expected.ct_eq(received))
}

/// Constant-time verify of a SHA-1 Compound MAC.
pub fn verify_compound_mac_sha1(hlak: &[u8; 32], message112: &[u8], received: &[u8; 20]) -> bool {
    use subtle::ConstantTimeEq;
    let cmk = cmk_sha1(hlak);
    let expected = compound_mac_sha1(&cmk, message112);
    bool::from(expected.ct_eq(received))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..cleaned.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).unwrap())
            .collect()
    }

    fn arr<const N: usize>(v: Vec<u8>) -> [u8; N] {
        v.try_into().unwrap()
    }

    #[test]
    fn ms_sstp_sha256_compound_mac() {
        // MS-SSTP Crypto Binding example (SHA-256).
        let hlak = arr::<32>(unhex(
            "2A1BB40D55AB0F5EF32F06F2B3CC73C48FD3FAC41D7A1315A19228D9024CA164",
        ));
        let mut msg = unhex(
            "10 01 00 70 00 04 00 01 00 03 00 68 00 00 00 02 \
             41 2B 48 9A EB D7 EC C7 D0 89 66 F2 6B E7 CD 72 \
             B2 31 A0 E9 21 0D 7C 91 B3 08 86 2B 03 44 C4 35 \
             79 93 EF 31 4C 49 3D AC E9 F0 2D 60 E7 E6 1C 84 \
             B6 69 0A AF E9 D7 AE EA 92 CB BE 8A D5 99 42 2D \
             52 A6 8E FD 8C FF BF 52 77 0B 8F 0F E8 EC 73 71 \
             65 83 AF 6D 61 1E B6 D1 79 B3 B2 08 40 98 54 49",
        );
        assert_eq!(msg.len(), 112);
        // Zero the Compound MAC field [80..112] for the HMAC input.
        for b in &mut msg[80..112] {
            *b = 0;
        }
        let expected = arr::<32>(unhex(
            "52A68EFD8CFFBF52770B8F0FE8EC73716583AF6D611EB6D179B3B20840985449",
        ));
        assert!(verify_compound_mac_sha256(&hlak, &msg, &expected));

        let cmk = cmk_sha256(&hlak);
        let got = compound_mac_sha256(&cmk, &msg);
        assert_eq!(got, expected);

        // Tampered MAC must fail.
        let mut bad = expected;
        bad[0] ^= 0x01;
        assert!(!verify_compound_mac_sha256(&hlak, &msg, &bad));
    }

    #[test]
    fn ms_sstp_sha1_compound_mac() {
        // MS-SSTP Crypto Binding example (SHA-1).
        let hlak = arr::<32>(unhex(
            "4B3128F43925D9006EEFB1C4E86515A1D88E56BAB3CA2BDF0373B7F5A8A13B19",
        ));
        let mut msg = unhex(
            "10 01 00 70 00 04 00 01 00 03 00 68 00 00 00 01 \
             0F 1A 2D 58 D4 A3 E3 00 0F AD 3C E4 90 6E 07 B7 \
             07 AA 9E 44 1C CE AC 5C BD 7B 2C C1 C9 D8 6C DF \
             58 26 B6 29 BD A5 9B 8E 6F D8 DC D2 62 2F D3 4C \
             53 48 05 A5 00 00 00 00 00 00 00 00 00 00 00 00 \
             69 91 5D D5 83 D8 06 2F EF 16 F6 1D B2 F0 32 90 \
             EC 27 CB 6C 00 00 00 00 00 00 00 00 00 00 00 00",
        );
        assert_eq!(msg.len(), 112);
        // Zero Compound MAC [80..100] and padding [68..80] + [100..112].
        for b in &mut msg[68..80] {
            *b = 0;
        }
        for b in &mut msg[80..100] {
            *b = 0;
        }
        for b in &mut msg[100..112] {
            *b = 0;
        }
        let expected = arr::<20>(unhex("69915DD583D8062FEF16F61DB2F03290EC27CB6C"));
        assert!(verify_compound_mac_sha1(&hlak, &msg, &expected));

        let cmk = cmk_sha1(&hlak);
        let got = compound_mac_sha1(&cmk, &msg);
        assert_eq!(got, expected);
    }
}
