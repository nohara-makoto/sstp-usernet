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
pub fn asymmetric_start_key(
    master_key: &[u8; 16],
    len: usize,
    is_send: bool,
    is_server: bool,
) -> Vec<u8> {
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
    digest[..len].to_vec()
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
        let send = asymmetric_start_key(&mk, 16, true, true);
        assert_eq!(hex(&send), "8b7cdc149b993a1ba118cb153f56dccb");
    }
}
