//! Phase 2 integration tests: MS-CHAPv2 server verification and Crypto Binding
//! across module boundaries (T03-style negative cases).

use sstp_usernet::auth::{nt_hash_eq, nt_password_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256, verify_compound_mac_sha256};
use sstp_usernet::mschapv2::{
    challenge_hash, challenge_response, generate_authenticator_response,
    verify_authenticator_response, verify_nt_response,
};

fn unhex(s: &str) -> Vec<u8> {
    let c: String = s.chars().filter(|ch| !ch.is_whitespace()).collect();
    (0..c.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&c[i..i + 2], 16).unwrap())
        .collect()
}

fn arr<const N: usize>(v: Vec<u8>) -> [u8; N] {
    v.try_into().unwrap()
}

#[test]
fn server_verifies_valid_client_and_rejects_forgery() {
    // A stored NT hash (as users.toml would hold it) and a client authentication.
    let stored = nt_password_hash("clientPass");
    let username = "User";
    let auth_challenge = arr::<16>(unhex("5B5D7C7D7B3F2F3E3C2C602132262628"));
    let peer_challenge = arr::<16>(unhex(
        "214023242 55E262A28295F2B3A337C7E"
            .replace(' ', "")
            .as_str(),
    ));
    let challenge = challenge_hash(&peer_challenge, &auth_challenge, username);
    let nt_response = challenge_response(&challenge, &stored);

    // Valid: server accepts.
    assert!(verify_nt_response(&stored, &challenge, &nt_response));
    assert!(nt_hash_eq(&stored, &nt_password_hash("clientPass")));

    // Wrong password: server rejects.
    let wrong = nt_password_hash("notThePassword");
    assert!(!verify_nt_response(&wrong, &challenge, &nt_response));
    assert!(!nt_hash_eq(&stored, &wrong));

    // Tampered NT response: rejected.
    let mut tampered = nt_response;
    tampered[10] ^= 0x80;
    assert!(!verify_nt_response(&stored, &challenge, &tampered));

    // Authenticator response verifies for the good case and fails for a bad password.
    let auth = generate_authenticator_response(
        "clientPass",
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
    );
    assert!(verify_authenticator_response(
        "clientPass",
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
        &auth
    ));
    assert!(!verify_authenticator_response(
        "wrong",
        &nt_response,
        &peer_challenge,
        &auth_challenge,
        username,
        &auth
    ));
}

#[test]
fn crypto_binding_binds_to_actual_certificate_hash() {
    // MS-SSTP SHA-256 example.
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
    for b in &mut msg[80..112] {
        *b = 0;
    }
    let good = arr::<32>(unhex(
        "52A68EFD8CFFBF52770B8F0FE8EC73716583AF6D611EB6D179B3B20840985449",
    ));
    assert!(verify_compound_mac_sha256(&hlak, &msg, &good));

    // A different certificate hash (msg with a flipped cert-hash byte) must not verify.
    let mut other = msg.clone();
    other[50] ^= 0x01;
    assert!(!verify_compound_mac_sha256(&hlak, &other, &good));

    // CMK derivation is deterministic and the MAC matches direct computation.
    let cmk = cmk_sha256(&hlak);
    assert_eq!(compound_mac_sha256(&cmk, &msg), good);
}
