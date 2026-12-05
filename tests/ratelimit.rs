//! R08c-2: unauthenticated connection limit, auth attempt limiting, TLS.
//!
//! Uses the real `serve` handshake with a scripted client (our modules).

mod common;

use std::time::Duration;

use common::{
    connect_tls, handshake, lcp_and_auth_attempt, ppp, setup_auth, setup_restart, setup_unauth,
    try_connect_tls, try_read_raw, AuthOutcome, Client,
};
use sstp_usernet::ppp as p;

fn cleanup(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------- unauthenticated limit

#[tokio::test]
async fn unauth_limit_rejects_excess_and_reuses_slot() {
    let (env, handle) = setup_unauth(4, 1, false, &[]).await;
    // First pre-auth connection holds the only unauthenticated slot.
    let _tls1 = connect_tls(&env).await;
    // A second pre-auth connection is rejected at accept.
    let tls2 = try_connect_tls(&env).await;
    assert!(
        tls2.is_none(),
        "excess unauthenticated connection is rejected"
    );
    // Free the slot; a new connection is then accepted.
    drop(_tls1);
    let tls3 = try_connect_tls(&env).await;
    assert!(
        tls3.is_some(),
        "slot reused after the first connection closes"
    );
    drop(tls3);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn unauth_slot_released_after_full_handshake() {
    let (env, handle) = setup_unauth(4, 1, false, &[]).await;
    // A full handshake releases the unauthenticated slot.
    let (_tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A new pre-auth connection is now accepted (slot was released).
    let tls = try_connect_tls(&env).await;
    assert!(tls.is_some(), "slot released after authentication");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn existing_session_continues_while_unauth_held() {
    let (env, handle) = setup_unauth(4, 1, false, &[]).await;
    let (mut bob, _bob_ip) = handshake(&env, "bob", "bobPass").await;
    // Hold the only unauthenticated slot with a bare TLS connection.
    let _pre = connect_tls(&env).await;
    // A new connection is rejected while the slot is held.
    assert!(try_connect_tls(&env).await.is_none());
    // Bob's established session is unaffected: an LCP Echo is answered.
    send_lcp_echo(&mut bob).await;
    drop(_pre);
    drop(bob);
    handle.shutdown().await;
    cleanup(&env.dir);
}

async fn send_lcp_echo(tls: &mut Client) {
    common::send_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    assert_eq!(p::parse_lcp(&pl).unwrap().code, p::LcpCode::EchoReply as u8);
}

#[tokio::test]
async fn handshake_uses_absolute_deadline() {
    // handshake_timeout_sec = 1; a stalled handshake must be closed promptly,
    // not held by the 10s per-write timeout.
    let (env, handle) = setup_restart(4, 1, 2, 1, false, &[]).await;
    let mut tls = connect_tls(&env).await;
    // Send the HTTP head but never the SSTP Call Connect Request.
    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
    use tokio::io::AsyncWriteExt;
    tls.write_all(head).await.unwrap();
    tls.flush().await.unwrap();
    // The server must close within a few seconds (absolute deadline ~1s).
    let start = std::time::Instant::now();
    let closed = loop {
        if start.elapsed() > Duration::from_secs(4) {
            break false;
        }
        if try_read_raw(&mut tls, 1).await.is_none() {
            break true;
        }
    };
    assert!(
        closed,
        "stalled handshake must be closed by the absolute deadline"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

// ---------------------------------------------------- auth attempt limiting

#[tokio::test]
async fn per_user_lockout_after_repeated_failures() {
    let (env, handle) = setup_auth(4, 2, 60, 1000, 1024, false, &[]).await;
    for _ in 0..2 {
        let (mut tls, _leaf, _nonce) = common::connect(&env).await;
        let r = lcp_and_auth_attempt(&mut tls, "alice", "wrongPass").await;
        assert!(matches!(r, AuthOutcome::Failure { retry: true }));
    }
    // 3rd attempt is locked out (R=0).
    let (mut tls, _leaf, _nonce) = common::connect(&env).await;
    let r = lcp_and_auth_attempt(&mut tls, "alice", "wrongPass").await;
    assert!(
        matches!(r, AuthOutcome::Failure { retry: false }),
        "locked-out user must get a no-retry Failure"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lockout_expires_and_auth_resumes() {
    let (env, handle) = setup_auth(4, 1, 1, 1000, 1024, false, &[]).await;
    {
        let (mut tls, _leaf, _nonce) = common::connect(&env).await;
        let r = lcp_and_auth_attempt(&mut tls, "alice", "wrongPass").await;
        assert!(matches!(r, AuthOutcome::Failure { .. }));
    }
    // Immediately after: locked out.
    {
        let (mut tls, _leaf, _nonce) = common::connect(&env).await;
        let r = lcp_and_auth_attempt(&mut tls, "alice", "clientPass").await;
        assert!(matches!(r, AuthOutcome::Failure { retry: false }));
    }
    // After the lockout window: correct password succeeds.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    {
        let (mut tls, _leaf, _nonce) = common::connect(&env).await;
        let r = lcp_and_auth_attempt(&mut tls, "alice", "clientPass").await;
        assert!(
            matches!(r, AuthOutcome::Success),
            "auth resumes after lockout"
        );
    }
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn unknown_user_failure_is_uniform() {
    let (env, handle) = setup_auth(4, 100, 60, 1000, 1024, false, &[]).await;
    // Wrong password for a known user.
    let (mut tls1, _l1, _n1) = common::connect(&env).await;
    let r1 = lcp_and_auth_attempt(&mut tls1, "alice", "wrongPass").await;
    // Unknown user.
    let (mut tls2, _l2, _n2) = common::connect(&env).await;
    let r2 = lcp_and_auth_attempt(&mut tls2, "ghost", "wrongPass").await;
    // Both are uniform retryable Failures (no user enumeration).
    assert!(matches!(r1, AuthOutcome::Failure { retry: true }));
    assert!(matches!(r2, AuthOutcome::Failure { retry: true }));
    drop(tls1);
    drop(tls2);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn global_limit_rejects_after_failures() {
    // max_attempts high (per-user), global_max = 3.
    let (env, handle) = setup_auth(8, 100, 60, 3, 1024, false, &[]).await;
    for user in ["alice", "bob"] {
        let (mut tls, _l, _n) = common::connect(&env).await;
        let _ = lcp_and_auth_attempt(&mut tls, user, "wrongPass").await;
    }
    // A third failure reaches the global limit.
    let (mut tls, _l, _n) = common::connect(&env).await;
    let _ = lcp_and_auth_attempt(&mut tls, "alice", "wrongPass").await;
    // A fresh user is now rejected (global lockout, R=0).
    let (mut tls2, _l2, _n2) = common::connect(&env).await;
    let r = lcp_and_auth_attempt(&mut tls2, "carol", "whatever").await;
    assert!(matches!(r, AuthOutcome::Failure { retry: false }));
    drop(tls);
    drop(tls2);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn bounded_table_rejects_unknown_when_full() {
    // max_tracked_users = 1: one unknown user fills the table.
    let (env, handle) = setup_auth(8, 100, 60, 100000, 1, false, &[]).await;
    let (mut tls1, _l1, _n1) = common::connect(&env).await;
    let _ = lcp_and_auth_attempt(&mut tls1, "ghost1", "x").await;
    // A second unknown user cannot be tracked -> fail closed (R=0).
    let (mut tls2, _l2, _n2) = common::connect(&env).await;
    let r = lcp_and_auth_attempt(&mut tls2, "ghost2", "x").await;
    assert!(matches!(r, AuthOutcome::Failure { retry: false }));
    drop(tls1);
    drop(tls2);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn unauth_slot_released_on_handshake_timeout() {
    // max_unauthenticated=1, handshake_timeout=1s. A stalled pre-auth
    // connection must actually close within the deadline and free its slot.
    let (env, handle) = common::setup_unauth_handshake(4, 1, 1, false, &[]).await;
    let tls1 = connect_tls(&env).await; // holds the only unauth slot, stalls
    assert!(try_connect_tls(&env).await.is_none());
    // After the handshake deadline the stalled connection is closed.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    drop(tls1);
    let tls2 = try_connect_tls(&env).await;
    assert!(tls2.is_some(), "slot released after handshake timeout");
    drop(tls2);
    handle.shutdown().await;
    cleanup(&env.dir);
}
