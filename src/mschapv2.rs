//! MS-CHAPv2 (RFC 2759) primitives: NT response and authenticator response.
//!
//! Only the algorithms needed for server-side authentication and Crypto Binding
//! are implemented. DES is used solely for the NT response (RFC 2759 §8.5/8.6);
//! no MPPE data encryption is performed.

use sha1::{Digest, Sha1};
use zeroize::Zeroize;

use crate::auth::{nt_password_hash, nt_password_hash_hash};

const MAGIC1: &[u8; 39] = b"Magic server to client signing constant";
const MAGIC2: &[u8; 41] = b"Pad to make it do more than one iteration";

/// Expand a 7-byte DES key into 8 bytes with odd parity (RFC 2759 §9.3).
fn expand_des_key(key7: &[u8; 7]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        let bit = 7 * i;
        let mut value: u8 = 0;
        for j in 0..7 {
            let b = (key7[(bit + j) / 8] >> (7 - ((bit + j) % 8))) & 1;
            value = (value << 1) | b;
        }
        value <<= 1; // parity bit is the least-significant bit
        let ones = (1..8).filter(|k| (value >> k) & 1 == 1).count();
        if ones.is_multiple_of(2) {
            value |= 1; // make total number of set bits odd
        }
        *slot = value;
    }
    out
}

/// DES-ECB encrypt one 8-byte block with a 7-byte key (RFC 2759 §8.6).
fn des_encrypt(clear: &[u8; 8], key7: &[u8; 7]) -> [u8; 8] {
    use des::cipher::generic_array::GenericArray;
    use des::cipher::{BlockEncrypt, KeyInit};
    use des::Des;

    let key8 = expand_des_key(key7);
    let cipher = Des::new_from_slice(&key8).expect("DES accepts 8-byte key");
    let mut block = *clear;
    let ga = GenericArray::from_mut_slice(&mut block);
    cipher.encrypt_block(ga);
    block
}

/// `ChallengeHash(PeerChallenge, AuthenticatorChallenge, UserName)` → 8 bytes
/// (RFC 2759 §8.2). Only the user name (no domain) is hashed, as raw bytes.
pub fn challenge_hash(
    peer_challenge: &[u8; 16],
    auth_challenge: &[u8; 16],
    username: &str,
) -> [u8; 8] {
    let mut hasher = Sha1::new();
    hasher.update(peer_challenge);
    hasher.update(auth_challenge);
    hasher.update(username.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

/// `ChallengeResponse(Challenge, PasswordHash)` → 24-byte NT response
/// (RFC 2759 §8.5). `ZPasswordHash` is the hash zero-padded to 21 bytes.
pub fn challenge_response(challenge: &[u8; 8], password_hash: &[u8; 16]) -> [u8; 24] {
    let mut z = [0u8; 21];
    z[..16].copy_from_slice(password_hash);
    let mut out = [0u8; 24];
    for i in 0..3 {
        let mut key7 = [0u8; 7];
        key7.copy_from_slice(&z[i * 7..i * 7 + 7]);
        out[i * 8..i * 8 + 8].copy_from_slice(&des_encrypt(challenge, &key7));
    }
    out
}

/// `GenerateAuthenticatorResponse` → 20-byte digest (RFC 2759 §8.7).
/// The wire form is `"S=" + uppercase hex`.
///
/// This server stores only the NT hash, so the primary API takes the NT hash
/// directly; the password variant is a convenience that derives the hash first.
pub fn generate_authenticator_response_from_hash(
    nt_hash: &[u8; 16],
    nt_response: &[u8; 24],
    peer_challenge: &[u8; 16],
    auth_challenge: &[u8; 16],
    username: &str,
) -> [u8; 20] {
    let password_hash_hash = nt_password_hash_hash(nt_hash);

    let mut hasher = Sha1::new();
    hasher.update(password_hash_hash);
    hasher.update(nt_response);
    hasher.update(MAGIC1);
    let digest = hasher.finalize();

    let challenge = challenge_hash(peer_challenge, auth_challenge, username);

    let mut hasher = Sha1::new();
    hasher.update(digest);
    hasher.update(challenge);
    hasher.update(MAGIC2);
    let digest = hasher.finalize();

    let mut out = [0u8; 20];
    out.copy_from_slice(&digest);
    out
}

/// Password convenience wrapper around [`generate_authenticator_response_from_hash`].
pub fn generate_authenticator_response(
    password: &str,
    nt_response: &[u8; 24],
    peer_challenge: &[u8; 16],
    auth_challenge: &[u8; 16],
    username: &str,
) -> [u8; 20] {
    let mut nt_hash = nt_password_hash(password);
    let out = generate_authenticator_response_from_hash(
        &nt_hash,
        nt_response,
        peer_challenge,
        auth_challenge,
        username,
    );
    nt_hash.zeroize();
    out
}

/// Format a 20-byte authenticator response as `"S=<40 uppercase hex>"`.
pub fn format_authenticator_response(response: &[u8; 20]) -> String {
    let hex = response
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<String>();
    format!("S={hex}")
}

/// Verify a received authenticator response in constant time (RFC 2759 §8.8),
/// from a stored NT hash. `received` is the 20 raw bytes.
pub fn verify_authenticator_response_from_hash(
    nt_hash: &[u8; 16],
    nt_response: &[u8; 24],
    peer_challenge: &[u8; 16],
    auth_challenge: &[u8; 16],
    username: &str,
    received: &[u8; 20],
) -> bool {
    use subtle::ConstantTimeEq;
    let expected = generate_authenticator_response_from_hash(
        nt_hash,
        nt_response,
        peer_challenge,
        auth_challenge,
        username,
    );
    bool::from(expected.ct_eq(received))
}

/// Password convenience wrapper around [`verify_authenticator_response_from_hash`].
pub fn verify_authenticator_response(
    password: &str,
    nt_response: &[u8; 24],
    peer_challenge: &[u8; 16],
    auth_challenge: &[u8; 16],
    username: &str,
    received: &[u8; 20],
) -> bool {
    let nt_hash = nt_password_hash(password);
    verify_authenticator_response_from_hash(
        &nt_hash,
        nt_response,
        peer_challenge,
        auth_challenge,
        username,
        received,
    )
}

/// Verify an NT response against a stored NT hash (server side).
pub fn verify_nt_response(nt_hash: &[u8; 16], challenge: &[u8; 8], nt_response: &[u8; 24]) -> bool {
    use subtle::ConstantTimeEq;
    let expected = challenge_response(challenge, nt_hash);
    bool::from(expected.ct_eq(nt_response))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn des_key_expansion_rfc2759_9_3() {
        let k7: [u8; 7] = unhex("FC156AF7EDCD6C").try_into().unwrap();
        assert_eq!(
            expand_des_key(&k7).map(|b| format!("{b:02X}")).join(""),
            "FD0B5B5E7F6E34D9"
        );
        let k7b: [u8; 7] = unhex("0EDDE3337D427F").try_into().unwrap();
        assert_eq!(
            expand_des_key(&k7b).map(|b| format!("{b:02X}")).join(""),
            "0E6E796737EA08FE"
        );
    }

    #[test]
    fn rfc2759_9_2_nt_response_and_authenticator() {
        // T01 / T02 vectors.
        let username = "User";
        let password = "clientPass";
        let auth_challenge: [u8; 16] = unhex(
            "5B5D7C7D7B3F2F3E3C2C60213226 2628"
                .replace(' ', "")
                .as_str(),
        )
        .try_into()
        .unwrap();
        let peer_challenge: [u8; 16] = unhex(
            "2140232425 5E262A28295F2B3A337C7E"
                .replace(' ', "")
                .as_str(),
        )
        .try_into()
        .unwrap();

        let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
        assert_eq!(
            challenge.map(|b| format!("{b:02X}")).join(""),
            "D02E4386BCE91226"
        );

        let nt_hash = nt_password_hash(password);
        let nt_response = challenge_response(&challenge, &nt_hash);
        assert_eq!(
            nt_response.map(|b| format!("{b:02X}")).join(""),
            "82309ECD8D708B5EA08FAA3981CD8354423311 4A3D85D6DF"
                .replace(' ', "")
                .as_str()
        );

        let auth = generate_authenticator_response(
            password,
            &nt_response,
            &peer_challenge,
            &auth_challenge,
            username,
        );
        assert_eq!(
            format_authenticator_response(&auth),
            "S=407A5589115FD0D6209F510FE9C04566932CDA56"
        );
        assert!(verify_authenticator_response(
            password,
            &nt_response,
            &peer_challenge,
            &auth_challenge,
            username,
            &auth
        ));
    }

    #[test]
    fn rfc2759_from_hash_only() {
        // T01/T02 via the NT-hash-only API (no plaintext password).
        let username = "User";
        let auth_challenge: [u8; 16] = unhex("5B5D7C7D7B3F2F3E3C2C602132262628")
            .try_into()
            .unwrap();
        let peer_challenge: [u8; 16] = unhex(
            "214023242 55E262A28295F2B3A337C7E"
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
        assert_eq!(
            format_authenticator_response(&auth),
            "S=407A5589115FD0D6209F510FE9C04566932CDA56"
        );
        assert!(verify_authenticator_response_from_hash(
            &nt_hash,
            &nt_response,
            &peer_challenge,
            &auth_challenge,
            username,
            &auth
        ));
        // A wrong NT hash must fail.
        let wrong = nt_password_hash("nope");
        assert!(!verify_authenticator_response_from_hash(
            &wrong,
            &nt_response,
            &peer_challenge,
            &auth_challenge,
            username,
            &auth
        ));
    }

    #[test]
    fn wrong_password_and_tampered_response_fail() {
        let username = "User";
        let auth_challenge = [0x5Bu8; 16];
        let peer_challenge = [0x21u8; 16];
        let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
        let nt_hash = nt_password_hash("clientPass");
        let nt_response = challenge_response(&challenge, &nt_hash);

        // Wrong password must not verify.
        assert!(!verify_nt_response(
            &nt_password_hash("wrongPass"),
            &challenge,
            &nt_response
        ));
        // Tampered NT response must not verify.
        let mut bad = nt_response;
        bad[0] ^= 0xff;
        assert!(!verify_nt_response(&nt_hash, &challenge, &bad));
    }
}
