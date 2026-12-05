//! R08b-2a: fault-injection tests for abnormal-termination recovery.
//!
//! Compiled only with `--features fault-injection` (never in release) and run
//! single-threaded (`--test-threads=1`) because they use process-global env
//! vars to select the fault per user. They verify that:
//! - a panicking session task is reaped (JoinError recovery) and its IP reused,
//!   while the server + other users keep working;
//! - an ended/killed/panicking base task (runner, base) closes only that
//!   session (fatal propagation);
//! - a panicking UDP flow is retired and its slot reused (not a base anomaly);
//! - a panicking UDP writer is a base anomaly that closes the session;
//! - a full UDP response queue drops only datagrams and keeps the flow alive.
//!
//! No dangerous management API is added to the production binary; the hooks are
//! `#[cfg(feature = "fault-injection")]` and the feature is off by default.

#![cfg(feature = "fault-injection")]

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    handshake, ipv4_udp_ext_sport, ppp, read_ppp, send_ctrl, send_data, setup, setup_udp,
};
use sstp_usernet::sstp::MessageType;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpStream, UdpSocket};

/// RAII env-var guard so a fault var is always cleared, even on panic.
struct EnvVar(&'static str);
impl EnvVar {
    fn set(k: &'static str, v: &str) -> Self {
        std::env::set_var(k, v);
        Self(k)
    }
}
impl Drop for EnvVar {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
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

/// UDP server that replies `req[0]` times (capped) with distinct payloads.
async fn udp_reply_count(bind_ip: Ipv4Addr) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            let count = if n > 0 { (b[0] as usize).min(200) } else { 1 };
            for i in 0..count {
                let _ = s.send_to(format!("r{i}").as_bytes(), f).await;
            }
        }
    });
    Some(port)
}

async fn send_udp(
    tls: &mut common::Client,
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    payload: &[u8],
) {
    send_data(
        tls,
        &ppp(
            0x0021,
            &ipv4_udp_ext_sport(client_ip, dst, sport, dport, 64, payload),
        ),
    )
    .await;
}

async fn read_udp_sport(tls: &mut common::Client, want_sport: u16) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    loop {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            let u = UdpPacket::new_checked(ip.payload()).unwrap();
            if u.dst_port() == want_sport {
                return u.payload().to_vec();
            }
        }
    }
}

async fn try_read_udp_sport(
    tls: &mut common::Client,
    want_sport: u16,
    within: Duration,
) -> Option<Vec<u8>> {
    tokio::time::timeout(within, read_udp_sport(tls, want_sport))
        .await
        .ok()
}

async fn udp_roundtrip(tls: &mut common::Client, ip: Ipv4Addr, dst: Ipv4Addr, port: u16) -> bool {
    send_udp(tls, ip, dst, 1234, port, b"ping").await;
    try_read_udp_sport(tls, 1234, Duration::from_secs(2))
        .await
        .map(|p| p == b"ping")
        .unwrap_or(false)
}

/// A panicking session task is reaped (JoinError recovery); the server and a
/// second user keep working, and the panicked user's virtual IP is freed.
#[tokio::test]
async fn panic_user_is_reaped_and_server_survives() {
    let _g = EnvVar::set("SSTP_FAULT_PANIC_USER", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

    let (_alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert_eq!(ip_b, ip_a, "panicked user's IP must be reused");
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// An unexpectedly-ended stack runner closes only that session.
#[tokio::test]
async fn runner_death_closes_only_that_session() {
    let _g = EnvVar::set("SSTP_FAULT_KILL_RUNNER", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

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

    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A panicking base task is caught and propagated as a fatal session error.
#[tokio::test]
async fn base_panic_closes_only_that_session() {
    let _g = EnvVar::set("SSTP_FAULT_PANIC_BASE", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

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
    assert!(closed, "base panic must close the affected session");

    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A panicking UDP writer is a base anomaly: the session closes immediately.
#[tokio::test]
async fn udp_writer_panic_closes_only_that_session() {
    let _g = EnvVar::set("SSTP_FAULT_PANIC_UDP_WRITER", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

    let (mut alice, _ip_a) = handshake(&env, "alice", "clientPass").await;
    // Trigger the writer (send one datagram); the writer panic must propagate.
    send_udp(&mut alice, _ip_a, bind_ip, 1234, port, b"x").await;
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
    assert!(closed, "udp writer panic must close the session");

    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A panicking UDP flow is retired (generation-checked) and its slot reused;
/// the panic is not a base anomaly (the session and other users continue).
#[tokio::test]
async fn udp_flow_panic_reuses_slot_and_bob_continues() {
    let _g = EnvVar::set("SSTP_FAULT_PANIC_UDP_FLOW", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let src_ports = Arc::new(Mutex::new(Vec::<u16>::new()));
    let sport_count = Arc::new(AtomicUsize::new(0));
    // UDP echo that records the OS source port of each datagram.
    let s = UdpSocket::bind((bind_ip, 0)).await.unwrap();
    let port = s.local_addr().unwrap().port();
    {
        let sp = src_ports.clone();
        let sc = sport_count.clone();
        tokio::spawn(async move {
            let mut b = [0u8; 2048];
            while let Ok((n, f)) = s.recv_from(&mut b).await {
                sp.lock().unwrap().push(f.port());
                sc.fetch_add(1, Ordering::SeqCst);
                let _ = s.send_to(&b[..n], f).await;
            }
        });
    }
    let cidr = format!("{bind_ip}/32");
    // max_udp_per_client = 1 so slot reuse is observable.
    let (env, server) = setup_udp(4, 1, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Flow 1: sends one datagram (active) then panics -> slot freed.
    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"a").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = try_read_udp_sport(&mut alice, 1234, Duration::from_millis(200)).await;

    // Flow 2 (new client port) is admitted (slot was reused). Both flows panic
    // after their first send (per-user hook), so we prove slot reuse by the OS
    // seeing two distinct sockets (a rejected flow would create none).
    send_udp(&mut alice, ip_a, bind_ip, 4321, port, b"b").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sp = src_ports.lock().unwrap().clone();
    assert!(sp.len() >= 2, "two OS sockets used (slot reused): {sp:?}");
    assert_ne!(
        sp[0],
        sp[sp.len() - 1],
        "distinct OS sockets for the two flows"
    );

    // Bob (no fault) continues to relay.
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A full UDP response queue drops only the excess datagrams and keeps the flow
/// alive (a later request on the same flow is still answered).
#[tokio::test]
async fn udp_response_full_keeps_flow() {
    let _g = EnvVar::set("SSTP_FAULT_SLOW_WRITER", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let Some(port) = udp_reply_count(bind_ip).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Ask for 100 replies; the 64-deep response queue fills and the rest are
    // dropped (Full), but the flow must survive.
    send_udp(&mut tls, ip_a, bind_ip, 1234, port, &[100u8]).await;
    let mut got = 0usize;
    while got < 64 {
        match try_read_udp_sport(&mut tls, 1234, Duration::from_secs(2)).await {
            Some(_) => got += 1,
            None => break,
        }
    }
    assert_eq!(got, 64, "exactly the queued 64 replies are delivered");
    // No 65th reply (the excess was dropped, not truncated).
    assert!(
        try_read_udp_sport(&mut tls, 1234, Duration::from_millis(300))
            .await
            .is_none(),
        "excess replies must be dropped, not delivered"
    );

    // The flow is still alive: a new request is answered.
    send_udp(&mut tls, ip_a, bind_ip, 1234, port, &[1u8]).await;
    let reply = try_read_udp_sport(&mut tls, 1234, Duration::from_secs(2)).await;
    assert_eq!(
        reply.as_deref(),
        Some(&b"r0"[..]),
        "flow survives a full queue"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// After the supervisor is aborted (or finishes) the listener is dropped, so a
/// new TCP connection is refused or times out. Polls briefly to let the runtime
/// process the abort.
async fn server_stops(env: &common::Env) -> bool {
    for _ in 0..60 {
        let r =
            tokio::time::timeout(Duration::from_millis(100), TcpStream::connect(env.addr)).await;
        match r {
            Err(_) => return true,     // timeout: listener gone
            Ok(Err(_)) => return true, // refused: listener gone
            Ok(Ok(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    false
}

/// A session that does not observe the close signal within the shutdown grace
/// forces the supervisor past its cooperative deadline. The supervisor must then
/// abort the survivor and confirm its reaping (bounded), so shutdown still
/// completes, the listener is dropped, and the runtime stays usable.
#[tokio::test]
async fn supervisor_aborts_after_deadline_and_confirms_reaping() {
    sstp_usernet::serve::fault_counters::reset();
    let _g = EnvVar::set("SSTP_FAULT_SLOW_SESSION", "alice");
    let (env, server) = setup(true, &[]).await;
    // Establish a session that will ignore the close signal past the grace.
    let _keep = handshake(&env, "alice", "clientPass").await;

    // Must finish even though the cooperative drain times out: the supervisor
    // aborts the stuck session and confirms reaping within the abort grace.
    // SUPERVISOR_HARD (12s) bounds the whole stop; allow a margin.
    tokio::time::timeout(Duration::from_secs(16), server.shutdown())
        .await
        .expect("supervisor did not finish after abort+confirm");

    // Evidence beyond the listener disappearing: the supervisor actually took
    // the forced-abort path and joined the aborted connection task.
    assert_eq!(
        sstp_usernet::serve::fault_counters::abort_path(),
        1,
        "supervisor must enter the post-deadline abort path exactly once"
    );
    assert!(
        sstp_usernet::serve::fault_counters::reaped_after_abort() >= 1,
        "the aborted connection task must be joined (reaped) after abort"
    );

    assert!(
        server_stops(&env).await,
        "listener must be dropped after the supervisor aborts the stuck session"
    );
    // Runtime still works after the server is gone.
    assert_eq!(tokio::spawn(async { 11 }).await.unwrap(), 11);
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// An unconfirmed child reclamation in one session's NAT is reported as a failed
/// teardown (never a clean reclamation) but does not abort the process: the
/// session still closes, its virtual IP is freed, and another user keeps working.
/// (The propagation to `Usernet::shutdown`'s return value is asserted directly
/// in `usernet::tests::shutdown_propagates_child_reclaim_failure`.)
#[tokio::test]
async fn child_reclaim_failure_propagates_without_regression() {
    let _g = EnvVar::set("SSTP_FAULT_FAIL_CHILD_RECLAIM", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    // Alice relays normally; the fault only affects teardown reclamation.
    assert!(udp_roundtrip(&mut alice, ip_a, bind_ip, port).await);

    // Disconnect Alice: teardown completes and the IP is released.
    send_ctrl(&mut alice, MessageType::CallDisconnect, &[]).await;
    let _ = common::try_read_ctrl(&mut alice, 3).await;

    // Bob (no fault) reuses Alice's virtual IP and keeps relaying.
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert_eq!(
        ip_b, ip_a,
        "alice's virtual IP must be reused after teardown"
    );
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A writer whose write never completes must end the session within a finite
/// time (not hang), and another user's real TCP/UDP communication must continue.
#[tokio::test]
async fn stalled_writer_ends_session_and_bob_continues() {
    let _g = EnvVar::set("SSTP_FAULT_STALL_WRITER", "alice");
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        return;
    };

    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    // Trigger a server->client write (an external UDP response); the writer
    // stalls and the finite write deadline must end the session.
    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"x").await;
    let mut closed = false;
    for _ in 0..60 {
        let mut b = [0u8; 16];
        match tokio::time::timeout(Duration::from_millis(100), alice.read(&mut b)).await {
            Ok(Ok(0)) | Ok(Err(_)) => {
                closed = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        closed,
        "a stalled writer must end the session in finite time"
    );

    // Bob (no fault) continues real communication (server + runtime alive).
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert!(udp_roundtrip(&mut bob, ip_b, bind_ip, port).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
