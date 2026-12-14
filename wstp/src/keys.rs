//! Ed25519 key generation via upstream rcgen (OS randomness).
//! Private key: PKCS#8 DER. Public key: SubjectPublicKeyInfo DER.

use rcgen::{KeyPair, PublicKeyData, PKCS_ED25519};

/// A generated identity key pair (raw DER forms).
pub struct IdentityKey {
    /// PKCS#8 DER private key.
    pub pkcs8_der: Vec<u8>,
    /// SubjectPublicKeyInfo DER public key (the RPK identity).
    pub spki_der: Vec<u8>,
}

pub fn generate_identity() -> Result<IdentityKey, String> {
    let kp = KeyPair::generate_for(&PKCS_ED25519).map_err(|e| format!("rcgen generate: {e}"))?;
    let spki_der = kp.subject_public_key_info();
    let pkcs8_der = kp.serialize_der();
    Ok(IdentityKey {
        pkcs8_der,
        spki_der,
    })
}

/// Load an identity from PKCS#8 DER + SPKI DER (e.g. files written by the E0 tools).
pub fn identity_from_der(pkcs8_der: Vec<u8>, spki_der: Vec<u8>) -> IdentityKey {
    IdentityKey {
        pkcs8_der,
        spki_der,
    }
}
