//! E2: public-key user management semantics.
use std::sync::Arc;

use wstp_experimental::users::{load_users_str, SessionTracker, UserRecord, UserStore};

/// Deterministic Ed25519-shaped SPKI (44 bytes, valid DER prefix).
fn spki(tag: u8) -> Vec<u8> {
    let mut v = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    v.extend(std::iter::repeat_n(tag, 32));
    v
}

fn user(name: &str, keys: &[Vec<u8>]) -> UserRecord {
    let mut u = UserRecord::new(name);
    u.keys = keys.to_vec();
    u
}

#[test]
fn multi_user_authentication_and_authorization_separation() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[spki(1), spki(2)]))?;
            e.add_user(user("bob", &[spki(3)]))?;
            e.grant("alice", "socks5-e1")?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 1);
    assert_eq!(snap.user_count(), 2);
    assert_eq!(snap.authenticate(&spki(2)).unwrap().name, "alice");
    assert_eq!(snap.authenticate(&spki(3)).unwrap().name, "bob");
    assert!(snap.authenticate(&spki(99)).is_none());
    assert!(snap.authorize(&spki(1), "socks5-e1"));
    assert!(!snap.authorize(&spki(3), "socks5-e1"));
    assert!(!snap.authorize(&spki(99), "socks5-e1"));
    assert_eq!(snap.enabled_spkis().len(), 3);
}

#[test]
fn duplicate_key_across_users_rejected_and_old_snapshot_kept() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[spki(1)]))?;
            Ok(())
        })
        .unwrap();
    let before = store.snapshot();
    let res = store.update(|e| {
        e.add_user(user("bob", &[spki(1)]))?;
        Ok(())
    });
    assert!(res.is_err(), "same key for two users must be rejected");
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(store.snapshot().generation, 1);
}

#[test]
fn revoke_and_disable_take_effect_next_generation() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[spki(1), spki(2)]))?;
            e.grant("alice", "socks5-e1")?;
            Ok(())
        })
        .unwrap();
    assert!(store.snapshot().authenticate(&spki(1)).is_some());

    store
        .update(|e| {
            e.revoke_key("alice", &spki(1))?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 2);
    assert!(
        snap.authenticate(&spki(1)).is_none(),
        "revoked key must not authenticate"
    );
    assert!(snap.authenticate(&spki(2)).is_some());
    assert!(!snap.enabled_spkis().contains(&spki(1)));

    store
        .update(|e| {
            e.set_disabled("alice", true)?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 3);
    assert!(
        snap.authenticate(&spki(2)).is_none(),
        "disabled user must not authenticate"
    );
    assert!(!snap.authorize(&spki(2), "socks5-e1"));
    assert!(
        snap.enabled_spkis().is_empty(),
        "disabled user's keys must be excluded from enabled_spkis"
    );
}

#[test]
fn per_user_session_limit_and_revocation_list() {
    let mut tracker = SessionTracker::new();
    assert!(tracker.try_acquire("alice", &spki(1), 100, 2));
    assert!(tracker.try_acquire("alice", &spki(1), 101, 2));
    assert!(
        !tracker.try_acquire("alice", &spki(1), 102, 2),
        "third session over limit"
    );
    assert!(tracker.try_acquire("bob", &spki(3), 200, 2));
    // Duplicate session_id registration is refused.
    assert!(!tracker.try_acquire("alice", &spki(1), 100, 2));
    assert!(!tracker.try_acquire("bob", &spki(3), 100, 2));
    assert_eq!(tracker.active_for_user("alice"), 2);
    let mut kill = tracker.sessions_for_key(&spki(1));
    kill.sort_unstable();
    assert_eq!(kill, vec![100, 101]);
    // Wrong-user release is a no-op.
    assert!(!tracker.release("bob", 100));
    assert_eq!(tracker.active_for_user("alice"), 2);
    assert!(tracker.release("alice", 100));
    assert_eq!(tracker.active_for_user("alice"), 1);
    assert!(tracker.try_acquire("alice", &spki(1), 103, 2));
}

#[test]
fn invalid_candidate_rejected() {
    let store = UserStore::new();
    let res = store.update(|e| {
        e.add_user(user("alice", &[vec![1, 2, 3]]))?;
        Ok(())
    });
    assert!(res.is_err(), "malformed SPKI must be rejected");
    assert_eq!(store.snapshot().generation, 0);
    assert_eq!(store.snapshot().user_count(), 0);
}

#[test]
fn load_users_toml_valid_and_invalid() {
    let hex1 = hex::encode(spki(1));
    let hex2 = hex::encode(spki(2));
    let text = format!(
        "[users.alice]\nkeys=[\"{hex1}\",\"{hex2}\"]\ngrants=[\"socks5-e1\"]\nmax_sessions=2\nallow_cidrs=[\"10.0.0.0/8\"]\n\n[users.bob]\nkeys=[]\ndisabled=true\n"
    );
    let snap = load_users_str(&text).unwrap();
    assert_eq!(snap.user_count(), 2);
    assert!(snap.authorize(&spki(1), "socks5-e1"));
    assert_eq!(
        snap.user("alice").unwrap().allow_cidrs,
        vec![(std::net::Ipv4Addr::new(10, 0, 0, 0), 8)]
    );

    // Duplicate key across users in file -> error.
    let dup = format!("[users.a]\nkeys=[\"{hex1}\"]\n[users.b]\nkeys=[\"{hex1}\"]\n");
    assert!(load_users_str(&dup).is_err());
    // Bad CIDR (host bits set) -> error.
    let bad_cidr = format!("[users.a]\nkeys=[\"{hex1}\"]\nallow_cidrs=[\"10.1.2.3/8\"]\n");
    assert!(load_users_str(&bad_cidr).is_err());
    // Bad hex / malformed SPKI -> error.
    let bad_key = "[users.a]\nkeys=[\"zz\"]\n".to_string();
    assert!(load_users_str(&bad_key).is_err());
    // Unknown field -> error (strict parsing).
    let unknown = format!("[users.a]\nkeys=[\"{hex1}\"]\nbogus=1\n");
    assert!(load_users_str(&unknown).is_err());
}

#[test]
fn unified_users_toml_with_sstp_fields_loads() {
    let hex1 = hex::encode(spki(1));
    let text = format!(
        "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nkeys = [\"{hex1}\"]\ngrants = [\"socks5-e1\", \"sstp\"]\n\n[users.bob]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nenabled = false\nkeys = [\"{}\"]\n",
        hex::encode(spki(2))
    );
    let snap = load_users_str(&text).expect("unified schema must load in WSTP loader");
    assert!(snap.authenticate(&spki(1)).is_some());
    assert!(
        snap.authenticate(&spki(2)).is_none(),
        "enabled=false (SSTP spelling) must disable WSTP auth"
    );
}
