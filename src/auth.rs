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

/// Validate a canonical external identity for saslauthd delegation
/// (AGENTS.md §15.2): lowercase ASCII only — first char `[a-z0-9]`, rest
/// `[a-z0-9_-]`, length 1..=64. Uppercase, domain-qualified names, UPNs and
/// any ambiguous aliasing are rejected so one local identity cannot be
/// reached under multiple external spellings.
pub fn validate_canonical_external_id(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err("external id must be 1..=64 bytes".into());
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err("external id must start with lowercase letter or digit".into());
    }
    if !bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err("external id must be lowercase ASCII [a-z0-9_-] only".into());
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

/// Validate a PAP password at the credential layer (AGENTS.md §15.1.1):
/// 1..=255 octets (RFC 1334 length fields are one octet), no NUL. Bytes are
/// treated opaquely: no trimming, no Unicode normalization, no truncation.
pub fn validate_pap_password(password: &[u8]) -> Result<(), String> {
    if password.is_empty() || password.len() > 255 {
        return Err("pap password must be 1..=255 bytes".into());
    }
    if password.contains(&0) {
        return Err("pap password must not contain NUL".into());
    }
    Ok(())
}

/// Approved Argon2id profile (RFC 9106 memory-constrained): v=19,
/// m=65536 KiB, t=3, p=4, 16-byte salt, 32-byte output (AGENTS.md §15.1.2).
pub const ARGON2ID_M_COST: u32 = 65536;
pub const ARGON2ID_T_COST: u32 = 3;
pub const ARGON2ID_P_COST: u32 = 4;
pub const ARGON2ID_SALT_LEN: usize = 16;
pub const ARGON2ID_OUT_LEN: usize = 32;
pub const ARGON2ID_PHC_MAX_LEN: usize = 256;

/// A syntactically valid PHC string for the approved profile with dummy
/// salt/output, used so unknown/disabled users run the same Argon2id work
/// as a real verification (timing equalization, best effort). The stored
/// "hash" is all-zero bytes; it can never match a real password-derived tag
/// except with negligible probability.
pub const DUMMY_ARGON2ID_PHC: &str = concat!(
    "$argon2id$v=19$m=65536,t=3,p=4$",
    "AAAAAAAAAAAAAAAAAAAAAA",
    "$",
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
);

fn argon2_profile() -> Result<argon2::Argon2<'static>, String> {
    use argon2::Params;
    let params = Params::new(
        ARGON2ID_M_COST,
        ARGON2ID_T_COST,
        ARGON2ID_P_COST,
        Some(ARGON2ID_OUT_LEN),
    )
    .map_err(|e| format!("argon2 params: {e}"))?;
    Ok(argon2::Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        params,
    ))
}

/// Validate an Argon2id PHC string against the sole approved profile
/// *before* any KDF work: length cap, algorithm, version, costs, and
/// salt/output sizes. Anything else is rejected (no silent downgrade to a
/// cheaper profile chosen by the stored string).
pub fn validate_argon2id_phc(phc: &str) -> Result<(), String> {
    use argon2::password_hash::PasswordHash;
    if phc.is_empty() || phc.len() > ARGON2ID_PHC_MAX_LEN {
        return Err("password_hash length out of range (max 256)".into());
    }
    let hash = PasswordHash::new(phc).map_err(|_| "password_hash is not a valid PHC string")?;
    if phc.split('$').nth(1) != Some("argon2id") {
        return Err("password_hash algorithm must be argon2id".into());
    }
    // Version segment checked textually (password-hash 0.5 does not export
    // its Version enum at the path one might expect; the PHC string is the
    // stable contract here).
    if phc.split('$').nth(2) != Some("v=19") {
        return Err("password_hash version must be 19 (0x13)".into());
    }
    if hash.params.to_string()
        != format!("m={ARGON2ID_M_COST},t={ARGON2ID_T_COST},p={ARGON2ID_P_COST}")
    {
        return Err("password_hash costs must be the approved profile m=65536,t=3,p=4".into());
    }
    // Salt must be canonical B64Crypt decoding to exactly 16 bytes, not
    // merely 22 characters long.
    let salt_ok = hash.salt.as_ref().map(|s| {
        argon2::password_hash::SaltString::from_b64(s.as_str())
            .map(|decoded| {
                let mut buf = [0u8; 64];
                decoded
                    .decode_b64(&mut buf)
                    .map(|b| b.len() == ARGON2ID_SALT_LEN)
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    });
    if salt_ok != Some(true) {
        return Err("password_hash salt must decode to 16 bytes".into());
    }
    let out_ok = hash
        .hash
        .as_ref()
        .map(|h| h.as_bytes().len() == ARGON2ID_OUT_LEN)
        .unwrap_or(false);
    if !out_ok {
        return Err("password_hash output must be 32 bytes".into());
    }
    Ok(())
}

/// Hash a password into the approved Argon2id PHC profile with a fresh
/// CSPRNG salt. The caller zeroises its password buffer.
pub fn hash_password_argon2id(password: &[u8]) -> Result<String, String> {
    use argon2::password_hash::{PasswordHasher, SaltString};
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    let hash = argon2_profile()?
        .hash_password(password, &salt)
        .map_err(|e| format!("argon2 hash failed: {e}"))?;
    Ok(hash.to_string())
}

/// Verify a password against a stored PHC string (approved profile only;
/// malformed or off-profile strings fail closed without KDF work).
pub fn verify_password_argon2id(password: &[u8], phc: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    if validate_argon2id_phc(phc).is_err() {
        return false;
    }
    let Ok(hash) = PasswordHash::new(phc) else {
        return false;
    };
    argon2_profile()
        .map(|a| a.verify_password(password, &hash).is_ok())
        .unwrap_or(false)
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

    #[test]
    fn canonical_external_id_rules() {
        assert!(validate_canonical_external_id("alice").is_ok());
        assert!(validate_canonical_external_id("a1_-x").is_ok());
        assert!(validate_canonical_external_id("Alice").is_err());
        assert!(validate_canonical_external_id("alice@example.com").is_err());
        assert!(validate_canonical_external_id("DOMAIN\\alice").is_err());
        assert!(validate_canonical_external_id("alice@domain").is_err());
        assert!(validate_canonical_external_id("_alice").is_err());
        assert!(validate_canonical_external_id("").is_err());
    }

    #[test]
    fn pap_password_rules() {
        assert!(validate_pap_password(b"clientPass").is_ok());
        assert!(validate_pap_password(b"").is_err());
        assert!(validate_pap_password(b"a\0b").is_err());
        assert!(validate_pap_password(&[b'x'; 255]).is_ok());
        assert!(validate_pap_password(&[b'x'; 256]).is_err());
        // Surrounding whitespace is significant (no trimming).
        assert!(validate_pap_password(b" pass ").is_ok());
    }

    #[test]
    fn argon2id_dummy_phc_shape() {
        // The timing-equalization dummy must pass the same profile gate.
        assert!(validate_argon2id_phc(DUMMY_ARGON2ID_PHC).is_ok());
        assert!(!verify_password_argon2id(b"whatever", DUMMY_ARGON2ID_PHC));
    }

    #[test]
    fn argon2id_roundtrip_and_profile_rejects() {
        let phc = hash_password_argon2id(b"clientPass").unwrap();
        assert!(phc.len() <= ARGON2ID_PHC_MAX_LEN);
        assert!(validate_argon2id_phc(&phc).is_ok());
        assert!(verify_password_argon2id(b"clientPass", &phc));
        assert!(!verify_password_argon2id(b"wrongPass", &phc));
        // Off-profile / malformed strings are rejected before KDF work.
        assert!(validate_argon2id_phc(
            "$argon2id$v=19$m=1024,t=3,p=4$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        )
        .is_err());
        assert!(validate_argon2id_phc("not-a-phc").is_err());
        assert!(validate_argon2id_phc(&"x".repeat(300)).is_err());
    }
}
