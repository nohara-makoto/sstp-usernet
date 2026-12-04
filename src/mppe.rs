//! MPPE key derivation from MS-CHAPv2 credentials (RFC 3079 §3).
//!
//! Only the master key and the asymmetric master send/receive keys are needed
//! here (to build the SSTP HLAK). MPPE data encryption itself is not performed.

use sha1::{Digest, Sha1};

const MAGIC1: &[u8; 27] = b"This is the MPPE Master Key";
const MAGIC2: &[u8; 84] =
    b"On the client side, this is the send key; on the server side, it is the receive key.";
const MAGIC3: &[u8; 84] =
    b"On the client side, this is the receive key; on the server side, it is the send key.";
const SHSPAD1: [u8; 40] = [0x00; 40];
const SHSPAD2: [u8; 40] = [0xf2; 40];

/// `GetMasterKey(PasswordHashHash, NtResponse)` → 16-byte master key.
pub fn master_key(password_hash_hash: &[u8; 16], nt_response: &[u8; 24]) -> [u8; 16] {
    let mut hasher = Sha1::new();
    hasher.update(password_hash_hash);
    hasher.update(nt_response);
    hasher.update(MAGIC1);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// `GetAsymmetricStartKey(MasterKey, len, IsSend, IsServer)` → `len` bytes.
/// Errors (never panics) if `len` exceeds the SHA-1 output size.
pub fn asymmetric_start_key(
    master_key: &[u8; 16],
    len: usize,
    is_send: bool,
    is_server: bool,
) -> Result<Vec<u8>, String> {
    if len > 20 {
        return Err(format!(
            "requested key length {len} exceeds SHA-1 output (20)"
        ));
    }
    let s: &[u8] = match (is_send, is_server) {
        (true, true) => MAGIC3,
        (true, false) => MAGIC2,
        (false, true) => MAGIC2,
        (false, false) => MAGIC3,
    };
    let mut hasher = Sha1::new();
    hasher.update(master_key);
    hasher.update(SHSPAD1);
    hasher.update(s);
    hasher.update(SHSPAD2);
    let digest = hasher.finalize();
    Ok(digest[..len].to_vec())
}

/// 16-byte master send key (server perspective).
pub fn server_send_key(master_key: &[u8; 16]) -> Result<[u8; 16], String> {
    let v = asymmetric_start_key(master_key, 16, true, true)?;
    let mut out = [0u8; 16];
    out.copy_from_slice(&v);
    Ok(out)
}

/// 16-byte master receive key (server perspective).
pub fn server_receive_key(master_key: &[u8; 16]) -> Result<[u8; 16], String> {
    let v = asymmetric_start_key(master_key, 16, false, true)?;
    let mut out = [0u8; 16];
    out.copy_from_slice(&v);
    Ok(out)
}

/// Client send key == server receive key (MS-SSTP §3.2.5.2.2/4, RFC 3079 §3).
pub fn client_send_key(master_key: &[u8; 16]) -> Result<[u8; 16], String> {
    server_receive_key(master_key)
}

/// Client receive key == server send key.
pub fn client_receive_key(master_key: &[u8; 16]) -> Result<[u8; 16], String> {
    server_send_key(master_key)
}

/// SSTP server HLAK = MasterReceiveKey | MasterSendKey.
pub fn server_hlak(master_key: &[u8; 16]) -> Result<[u8; 32], String> {
    let recv = server_receive_key(master_key)?;
    let send = server_send_key(master_key)?;
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&recv);
    out[16..].copy_from_slice(&send);
    Ok(out)
}

/// SSTP client HLAK = ClientSendKey | ClientReceiveKey == server HLAK.
pub fn client_hlak(master_key: &[u8; 16]) -> Result<[u8; 32], String> {
    let send = client_send_key(master_key)?;
    let recv = client_receive_key(master_key)?;
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&send);
    out[16..].copy_from_slice(&recv);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn rfc3079_128_master_and_send_key() {
        // RFC 3079 §3.5.3 sample.
        let pwhash = [
            0x44, 0xeb, 0xba, 0x8d, 0x53, 0x12, 0xb8, 0xd6, 0x11, 0x47, 0x44, 0x11, 0xf5, 0x69,
            0x89, 0xae,
        ];
        let pwhashhash = [
            0x41, 0xc0, 0x0c, 0x58, 0x4b, 0xd2, 0xd9, 0x1c, 0x40, 0x17, 0xa2, 0xa1, 0x2f, 0xa5,
            0x9f, 0x3f,
        ];
        let nt_response = [
            0x82, 0x30, 0x9e, 0xcd, 0x8d, 0x70, 0x8b, 0x5e, 0xa0, 0x8f, 0xaa, 0x39, 0x81, 0xcd,
            0x83, 0x54, 0x42, 0x33, 0x11, 0x4a, 0x3d, 0x85, 0xd6, 0xdf,
        ];
        // Sanity: our hash-of-hash matches the RFC.
        assert_eq!(
            hex(&crate::auth::nt_password_hash_hash(&pwhash)),
            hex(&pwhashhash)
        );

        let mk = master_key(&pwhashhash, &nt_response);
        assert_eq!(hex(&mk), "fdece3717a8c838cb388e527ae3cdd31");

        // IsServer = TRUE (server perspective), 128-bit send key.
        let send = asymmetric_start_key(&mk, 16, true, true).unwrap();
        assert_eq!(hex(&send), "8b7cdc149b993a1ba118cb153f56dccb");
    }

    #[test]
    fn bad_length_is_error_not_panic() {
        let mk = [0u8; 16];
        assert!(asymmetric_start_key(&mk, 21, true, true).is_err());
    }

    #[test]
    fn hlak_directions_and_cross_verification() {
        // RFC 3079 §3.5.3 master key (independent expected value).
        let mk: [u8; 16] = [
            0xFD, 0xEC, 0xE3, 0x71, 0x7A, 0x8C, 0x83, 0x8C, 0xB3, 0x88, 0xE5, 0x27, 0xAE, 0x3C,
            0xDD, 0x31,
        ];
        // Independent expected server send key from RFC 3079 §3.5.3.
        let server_send = server_send_key(&mk).unwrap();
        assert_eq!(hex(&server_send), "8b7cdc149b993a1ba118cb153f56dccb");
        let server_recv = server_receive_key(&mk).unwrap();

        // Cross-direction identities (R02-01).
        assert_eq!(client_send_key(&mk).unwrap(), server_recv);
        assert_eq!(client_receive_key(&mk).unwrap(), server_send);
        // Same authentication result -> identical HLAK.
        assert_eq!(client_hlak(&mk).unwrap(), server_hlak(&mk).unwrap());

        // A client-generated Compound MAC verifies with the server HLAK.
        let hlak = client_hlak(&mk).unwrap();
        let cmk = crate::crypto_binding::cmk_sha256(&hlak);
        let msg = [0u8; 112];
        let mac = crate::crypto_binding::compound_mac_sha256(&cmk, &msg);
        assert!(crate::crypto_binding::verify_compound_mac_sha256(
            &server_hlak(&mk).unwrap(),
            &msg,
            &mac
        ));

        // Reversing the key order must NOT verify.
        let mut reversed = [0u8; 32];
        reversed[..16].copy_from_slice(&server_send);
        reversed[16..].copy_from_slice(&server_recv);
        assert_ne!(reversed, server_hlak(&mk).unwrap());
        assert!(!crate::crypto_binding::verify_compound_mac_sha256(
            &reversed, &msg, &mac
        ));
    }
}
