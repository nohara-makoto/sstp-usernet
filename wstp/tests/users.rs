//! E2: public-key user management semantics.
use std::sync::Arc;

use wstp_experimental::users::{SessionTracker, UserRecord, UserStore};

fn user(name: &str, keys: &[&[u8]]) -> UserRecord {
    let mut u = UserRecord::new(name);
    u.keys = keys.iter().map(|k| k.to_vec()).collect();
    u
}

#[test]
fn multi_user_authentication_and_authorization_separation() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[b"alice-key-1", b"alice-key-2"]))?;
            e.add_user(user("bob", &[b"bob-key-1"]))?;
            e.grant("alice", "socks5-e1")?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 1);
    assert_eq!(snap.user_count(), 2);
    // Authentication by any of a user's keys.
    assert_eq!(snap.authenticate(b"alice-key-2").unwrap().name, "alice");
    assert_eq!(snap.authenticate(b"bob-key-1").unwrap().name, "bob");
    assert!(snap.authenticate(b"unknown").is_none());
    // Authorization is separate: bob authenticated but not granted.
    assert!(snap.authorize(b"alice-key-1", "socks5-e1"));
    assert!(!snap.authorize(b"bob-key-1", "socks5-e1"));
    assert!(!snap.authorize(b"unknown", "socks5-e1"));
    // Enabled SPKI set for the RPK verifier.
    assert_eq!(snap.enabled_spkis().len(), 3);
}

#[test]
fn duplicate_key_across_users_rejected_and_old_snapshot_kept() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[b"shared-key"]))?;
            Ok(())
        })
        .unwrap();
    let before = store.snapshot();
    let res = store.update(|e| {
        e.add_user(user("bob", &[b"shared-key"]))?;
        Ok(())
    });
    assert!(res.is_err(), "same key for two users must be rejected");
    // Previous snapshot remains active (same Arc contents).
    assert!(Arc::ptr_eq(&before, &store.snapshot()));
    assert_eq!(store.snapshot().generation, 1);
}

#[test]
fn revoke_and_disable_take_effect_next_generation() {
    let store = UserStore::new();
    store
        .update(|e| {
            e.add_user(user("alice", &[b"k1", b"k2"]))?;
            e.grant("alice", "socks5-e1")?;
            Ok(())
        })
        .unwrap();
    assert!(store.snapshot().authenticate(b"k1").is_some());

    store
        .update(|e| {
            e.revoke_key("alice", b"k1")?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 2);
    assert!(
        snap.authenticate(b"k1").is_none(),
        "revoked key must not authenticate"
    );
    assert!(snap.authenticate(b"k2").is_some());
    assert!(!snap.enabled_spkis().iter().any(|k| k == b"k1"));

    store
        .update(|e| {
            e.set_disabled("alice", true)?;
            Ok(())
        })
        .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.generation, 3);
    assert!(
        snap.authenticate(b"k2").is_none(),
        "disabled user must not authenticate"
    );
    assert!(!snap.authorize(b"k2", "socks5-e1"));
}

#[test]
fn per_user_session_limit_and_revocation_list() {
    let mut tracker = SessionTracker::new();
    assert!(tracker.try_acquire("alice", b"k1", 100, 2));
    assert!(tracker.try_acquire("alice", b"k1", 101, 2));
    assert!(
        !tracker.try_acquire("alice", b"k1", 102, 2),
        "third session over limit"
    );
    assert!(tracker.try_acquire("bob", b"k2", 200, 2));
    assert_eq!(tracker.active_for_user("alice"), 2);
    // Revoking k1 must surface exactly alice's sessions for termination.
    let mut kill = tracker.sessions_for_key(b"k1");
    kill.sort_unstable();
    assert_eq!(kill, vec![100, 101]);
    tracker.release("alice", 100);
    assert_eq!(tracker.active_for_user("alice"), 1);
    assert!(tracker.try_acquire("alice", b"k1", 103, 2));
}

#[test]
fn invalid_candidate_rejected() {
    let store = UserStore::new();
    let res = store.update(|e| {
        e.add_user(user("alice", &[b""]))?;
        Ok(())
    });
    assert!(res.is_err(), "empty key must be rejected");
    assert_eq!(store.snapshot().generation, 0);
    assert_eq!(store.snapshot().user_count(), 0);
}
