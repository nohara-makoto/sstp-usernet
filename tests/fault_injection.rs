//! R08b-2: fault-injection tests for abnormal-termination recovery.
//!
//! These are compiled only with `--features fault-injection` (never in release)
//! and must be run single-threaded (`--test-threads=1`) because they use
//! process-global env vars to select the fault. They verify that:
//! - a panicking session task is reaped by the supervisor (JoinError recovery)
//!   and the server + other users keep working;
//! - an unexpectedly-ended stack runner closes only that session (fatal
//!   propagation) while the server + other users keep working.
//!
//! No dangerous management API is added to the production binary; the hooks are
//! `#[cfg(feature = "fault-injection")]` and the feature is off by default.

#![cfg(feature = "fault-injection")]

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{handshake, ipv4_udp_ext_sport, ppp, read_ppp, send_data, setup};
use tokio::io::AsyncReadExt;
use tokio::net::UdpSocket;

fn egress_ip() -> Ipv4Addr {
    std::env::var("SSTP_TEST_EGRESS_IP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(Ipv4Addr::new(192, 168, 3, 230))
}

async fn udp_echo(bind_ip: Ipv4Addr) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            let _ = s.send_to(&b[..n], f).await;
        }
    });
    Some(port)
}

async fn udp_roundtrip(tls: &mut common::Client, ip: Ipv4Addr, dst: Ipv4Addr, port: u16) -> bool {
    send_data(
        tls,
        &ppp(
            0x0021,
            &ipv4_udp_ext_sport(ip, dst, 1234, port, 64, b"ping"),
        ),
    )
    .await;
    for _ in 0..16 {
        let (_, r) = read_ppp(tls).await;
        let ip4 = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip4.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Udp {
            let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip4.payload()).unwrap();
            if u.payload() == b"ping" {
                return true;
            }
        }
    }
    false
}

/// A panicking session task is reaped (JoinError recovery); the server and a
/// second user keep working, and the panicked user's virtual IP is freed.
#[tokio::test]
async fn panic_user_is_reaped_and_server_survives() {
    std::env::set_var("SSTP_FAULT_PANIC_USER", "alice");
    let bind_ip = egress_ip();
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        std::env::remove_var("SSTP_FAULT_PANIC_USER");
        return;
    };

    // Alice completes the handshake; run_session then panics (fault hook).
    let (_alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The server must still accept Bob, and Bob reuses Alice's freed IP.
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert_eq!(ip_b, ip_a, "panicked user's IP must be freed and reused");
    assert!(
        udp_roundtrip(&mut bob, ip_b, bind_ip, port).await,
        "server must relay for the surviving user"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    std::env::remove_var("SSTP_FAULT_PANIC_USER");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// An unexpectedly-ended stack runner closes only that session (fatal
/// propagation); the server and a second user keep working.
#[tokio::test]
async fn runner_death_closes_only_that_session() {
    std::env::set_var("SSTP_FAULT_KILL_RUNNER", "alice");
    let bind_ip = egress_ip();
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        std::env::remove_var("SSTP_FAULT_KILL_RUNNER");
        return;
    };

    // Alice's stack runner ends immediately -> her session must close.
    let (mut alice, _ip_a) = handshake(&env, "alice", "clientPass").await;
    let mut closed = false;
    for _ in 0..40 {
        let mut b = [0u8; 16];
        match tokio::time::timeout(Duration::from_millis(100), alice.read(&mut b)).await {
            Ok(Ok(0)) | Ok(Err(_)) => {
                closed = true;
                break;
            }
            _ => {}
        }
    }
    assert!(closed, "runner death must close the affected session");

    // Bob (no fault) connects and relays normally.
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(
        udp_roundtrip(&mut bob, ip_b, bind_ip, port).await,
        "server must relay for the unaffected user"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    std::env::remove_var("SSTP_FAULT_KILL_RUNNER");
    let _ = std::fs::remove_dir_all(&env.dir);
}
