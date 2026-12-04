//! Authentication primitives: NT password hashing and credential validation.
//!
//! `NT_HASH = MD4(UTF-16LE(password))` (RFC 2759 §8.3). The NT hash is
//! password-equivalent material and is treated as a secret: it is zeroised
//! where possible and never logged.

use subtle::ConstantTimeEq;
use zeroize::Zeroize;

/// Length of an NT password hash in bytes.
pub const NT_HASH_LEN: usize = 16;

/// Compute the NT password hash: `MD4(UTF-16LE(password))`.
///
/// No BOM, terminating NUL, newline, salt, or user name is included.
/// Returns the 16-byte hash. The caller is responsible for zeroising it.
pub fn nt_password_hash(password: &str) -> [u8; NT_HASH_LEN] {
    use md4::{Digest, Md4};
    let mut bytes = Vec::with_capacity(password.len().saturating_mul(2));
    for unit in password.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut hasher = Md4::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; NT_HASH_LEN];
    out.copy_from_slice(&digest);
    bytes.zeroize();
    out
}

/// `MD4(NT password hash)` (RFC 2759 §8.4), used by MPPE key derivation.
pub fn nt_password_hash_hash(nt_hash: &[u8; NT_HASH_LEN]) -> [u8; NT_HASH_LEN] {
    use md4::{Digest, Md4};
    let mut hasher = Md4::new();
    hasher.update(nt_hash);
    let digest = hasher.finalize();
    let mut out = [0u8; NT_HASH_LEN];
    out.copy_from_slice(&digest);
    out
}

/// Validate a local account name per AGENTS.md §7.4: ASCII alphanumeric first
/// character, then ASCII alphanumeric / `_` / `-`, length 1..=64, case-sensitive.
pub fn validate_username(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err("username must be 1..=64 bytes".into());
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err("username must start with an ASCII letter or digit".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err("username may contain only ASCII letters, digits, '_' and '-'".into());
    }
    Ok(())
}

/// Validate a password per AGENTS.md §7.4: non-empty, no NUL, and within the
/// RFC 2759 limit of 256 UTF-16 code units. Surrounding whitespace is preserved.
pub fn validate_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err("password must not be empty".into());
    }
    if password.contains('\0') {
        return Err("password must not contain NUL".into());
    }
    let units = password.encode_utf16().count();
    if units > 256 {
        return Err(format!(
            "password is too long ({units} UTF-16 code units, max 256)"
        ));
    }
    Ok(())
}

/// Constant-time comparison of two NT hashes.
pub fn nt_hash_eq(a: &[u8; NT_HASH_LEN], b: &[u8; NT_HASH_LEN]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Parse a 32-hex-digit NT hash (lowercase or uppercase) into 16 bytes.
pub fn parse_nt_hash(hex_str: &str) -> Result<[u8; NT_HASH_LEN], String> {
    if hex_str.len() != NT_HASH_LEN * 2 {
        return Err("nt_hash must be exactly 32 hex digits".into());
    }
    let bytes = hex::decode(hex_str).map_err(|_| "nt_hash is not valid hex".to_string())?;
    let mut out = [0u8; NT_HASH_LEN];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Format a 16-byte NT hash as 32 lowercase hex digits.
pub fn format_nt_hash(hash: &[u8; NT_HASH_LEN]) -> String {
    hex::encode(hash)
}

/// Fill a fixed-size buffer with OS cryptographic randomness.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).expect("OS cryptographic RNG");
    out
}

/// A fresh 16-byte MS-CHAPv2 peer challenge.
pub fn random_peer_challenge() -> [u8; 16] {
    random_bytes::<16>()
}

/// A fresh 32-byte SSTP Crypto Binding nonce.
pub fn random_nonce() -> [u8; 32] {
    random_bytes::<32>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc2759_9_2_clientpass() {
        // T18 public vector.
        let mut h = nt_password_hash("clientPass");
        assert_eq!(format_nt_hash(&h), "44ebba8d5312b8d611474411f56989ae");
        h.zeroize();
    }

    #[test]
    fn nt_hash_is_username_independent() {
        let a = nt_password_hash("clientPass");
        let b = nt_password_hash("clientPass");
        assert!(nt_hash_eq(&a, &b));
    }

    #[test]
    fn utf16le_surrogate_pair() {
        // U+1F600 (😀) is a surrogate pair in UTF-16LE: 3D D8 00 DE.
        let h = nt_password_hash("😀");
        // Just ensure it differs from the empty-ish cases and is stable.
        let h2 = nt_password_hash("😀");
        assert!(nt_hash_eq(&h, &h2));
        assert_ne!(h, nt_password_hash("😁"));
    }

    #[test]
    fn whitespace_preserved() {
        assert!(!nt_hash_eq(
            &nt_password_hash(" pass "),
            &nt_password_hash("pass")
        ));
    }

    #[test]
    fn rejects_empty_and_nul() {
        assert!(validate_password("").is_err());
        assert!(validate_password("a\0b").is_err());
        assert!(validate_password("ok").is_ok());
    }

    #[test]
    fn username_rules() {
        assert!(validate_username("alice").is_ok());
        assert!(validate_username("A_1-x").is_ok());
        assert!(validate_username("").is_err());
        assert!(validate_username("1abc").is_ok());
        assert!(validate_username("_abc").is_err());
        assert!(validate_username("bad name").is_err());
        assert!(validate_username("domain\\user").is_err());
    }

    #[test]
    fn hex_roundtrip() {
        let h = nt_password_hash("clientPass");
        let s = format_nt_hash(&h);
        assert_eq!(parse_nt_hash(&s).unwrap(), h);
        assert!(parse_nt_hash("xyz").is_err());
    }
}
