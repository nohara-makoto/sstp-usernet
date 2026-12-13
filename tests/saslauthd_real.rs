//! Real saslauthd interop test (env-gated; AGENTS.md §15.2 T39).
//!
//! Set SASLAUTHD_SOCKET (mux path) and SASLAUTHD_EXPECTED_UID to run
//! against a live daemon; unset prints BLOCKED(optional) and passes.
//! SASLAUTHD_TEST_MODE: "up" (default) asserts OK/NO/uid-mismatch,
//! "down" asserts connect failure.

use sstp_usernet::config::{ResolvedSaslauthd, SaslAdmission};
use sstp_usernet::saslauthd::SaslauthdClient;
use std::path::PathBuf;

#[tokio::test]
async fn real_saslauthd_roundtrip() {
    let Ok(sock) = std::env::var("SASLAUTHD_SOCKET") else {
        println!("BLOCKED(optional): SASLAUTHD_SOCKET unset (no live saslauthd)");
        return;
    };
    let expected_uid: u32 = std::env::var("SASLAUTHD_EXPECTED_UID")
        .ok()
        .and_then(|v| v.parse().ok())
        .expect("SASLAUTHD_EXPECTED_UID must be set with SASLAUTHD_SOCKET");
    let mode = std::env::var("SASLAUTHD_TEST_MODE").unwrap_or_else(|_| "up".into());
    let client = SaslauthdClient::new(ResolvedSaslauthd {
        socket_path: PathBuf::from(&sock),
        service: "sstp".into(),
        realm: String::new(),
        expected_peer_uid: expected_uid,
        timeout_sec: 5,
        max_inflight: 4,
        admission: SaslAdmission::LocalAllowlist,
    });
    if mode == "down" {
        assert!(
            client
                .authenticate("sasltest", b"TestPass123")
                .await
                .is_err(),
            "daemon down must fail closed"
        );
        return;
    }
    // Correct dummy password (created by the CI job setup).
    assert_eq!(
        client.authenticate("sasltest", b"TestPass123").await,
        Ok(true),
        "real saslauthd must accept the dummy credential"
    );
    // Wrong password: clean NO, not a protocol error.
    assert_eq!(
        client.authenticate("sasltest", b"WrongPass123").await,
        Ok(false),
        "real saslauthd must cleanly reject a wrong password"
    );
    // Unknown user: clean NO.
    assert_eq!(
        client.authenticate("nosuchuser", b"TestPass123").await,
        Ok(false),
        "real saslauthd must cleanly reject unknown users"
    );
    // Peer UID mismatch (expected = daemon uid + 1 wraps to a wrong uid):
    // must fail before sending credentials.
    let bad = SaslauthdClient::new(ResolvedSaslauthd {
        socket_path: PathBuf::from(&sock),
        service: "sstp".into(),
        realm: String::new(),
        expected_peer_uid: expected_uid.wrapping_add(1),
        timeout_sec: 5,
        max_inflight: 4,
        admission: SaslAdmission::LocalAllowlist,
    });
    assert!(bad.authenticate("sasltest", b"TestPass123").await.is_err());
}
