//! R07c: per-session TCP concurrent-flow limit and permit reuse within a single
//! VPN session (no whole-session teardown between flows).
//!
//! Flows are closed with RST so the reset is definitive; FIN / half-close is
//! recorded as PENDING (the scripted client does not complete a graceful
//! close handshake).

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{handshake, open_external_tcp_sport, ppp, read_ppp, send_data, setup_tcp, tcp_pkt};
use sstp_usernet::sstp::build_control;
use sstp_usernet::sstp::MessageType;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// OS TCP echo server counting total accepts and currently-active connections.
async fn tcp_echo_counted(
    bind_ip: Ipv4Addr,
    active: Arc<AtomicUsize>,
    accepts: Arc<AtomicUsize>,
) -> Option<u16> {
    let tl = TcpListener::bind((bind_ip, 0)).await.ok()?;
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            accepts.fetch_add(1, Ordering::SeqCst);
            active.fetch_add(1, Ordering::SeqCst);
            let active2 = active.clone();
            tokio::spawn(async move {
                let mut b = [0u8; 512];
                loop {
                    match s.read(&mut b).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if s.write_all(&b[..n]).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                active2.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Some(port)
}

async fn wait_active(active: &AtomicUsize, want: usize, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        while active.load(Ordering::SeqCst) != want {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// Read a TCP echo payload addressed to our source port.
async fn read_payload_sport(tls: &mut common::Client, want: &[u8], sport: u16) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..16 {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            let t = TcpPacket::new_checked(ip.payload()).unwrap();
            if t.dst_port() == sport && t.payload() == want {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
async fn send_tcp(
    tls: &mut common::Client,
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) {
    send_data(
        tls,
        &ppp(
            0x0021,
            &tcp_pkt(client_ip, dst, sport, dport, seq, ack, flags, payload),
        ),
    )
    .await;
}

const CLIENT_ISN: u32 = 1000;

/// max_tcp_per_client = 2: two flows run, a third creates no OS connection, the
/// existing flows keep working, closing one frees a permit for a new flow, and
/// this repeats many times on one session. Bob's limit is independent. An SSTP
/// disconnect reclaims all of Alice's flows.
#[tokio::test]
async fn tcp_flow_limit_and_reuse() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return; // egress IP unavailable -> BLOCKED
    };
    let cidr = format!("{bind_ip}/32");
    // max_clients = 4 (alice + bob), max_tcp_per_client = 2.
    let (env, server) = setup_tcp(4, 2, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    // 1) two flows established, real echo.
    let isn1 = open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40001, b"one").await;
    assert!(read_payload_sport(&mut alice, b"one", 40001).await);
    assert_eq!(active.load(Ordering::SeqCst), 1);
    let isn2 = open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40002, b"two").await;
    assert!(read_payload_sport(&mut alice, b"two", 40002).await);
    assert_eq!(active.load(Ordering::SeqCst), 2);
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    // 2) third flow at capacity: no OS connection is created.
    send_tcp(
        &mut alice,
        ip_a,
        bind_ip,
        40003,
        port,
        CLIENT_ISN + 1,
        0,
        0x02,
        &[],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        active.load(Ordering::SeqCst),
        2,
        "3rd flow must not connect"
    );
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        2,
        "3rd flow must not accept"
    );

    // 3) existing flows still work (send more on flow 1).
    let seq1 = CLIENT_ISN + 1 + 3; // after "one"
    send_tcp(
        &mut alice,
        ip_a,
        bind_ip,
        40001,
        port,
        seq1,
        isn1 + 1,
        0x18,
        b"three",
    )
    .await;
    assert!(read_payload_sport(&mut alice, b"three", 40001).await);
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // 4) reset flow 1 -> active 1 (flow 2 remains); permit is released.
    send_tcp(
        &mut alice,
        ip_a,
        bind_ip,
        40001,
        port,
        seq1 + 5,
        isn1 + 1,
        0x14,
        &[],
    )
    .await;
    assert!(
        wait_active(&active, 1, Duration::from_secs(3)).await,
        "flow 1 not closed after RST"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 5) a new flow is admitted (permit was released) -> active 2.
    open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40004, b"four").await;
    assert!(read_payload_sport(&mut alice, b"four", 40004).await);
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // reset flow 2 -> active 1 (flow 4 remains).
    send_tcp(
        &mut alice,
        ip_a,
        bind_ip,
        40002,
        port,
        CLIENT_ISN + 1 + 3,
        isn2 + 1,
        0x14,
        &[],
    )
    .await;
    assert!(
        wait_active(&active, 1, Duration::from_secs(3)).await,
        "flow 2 not closed after RST"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 7) repeat connect/reset several times on one session (permit reuse).
    for i in 0..4u16 {
        let sport = 40100 + i;
        let isn = open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, sport, b"rep").await;
        assert!(read_payload_sport(&mut alice, b"rep", sport).await);
        assert_eq!(active.load(Ordering::SeqCst), 2);
        send_tcp(
            &mut alice,
            ip_a,
            bind_ip,
            sport,
            port,
            CLIENT_ISN + 1 + 3,
            isn + 1,
            0x14,
            &[],
        )
        .await;
        assert!(
            wait_active(&active, 1, Duration::from_secs(3)).await,
            "repeat flow not closed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // 8) Bob's limit is independent (Alice has 1 flow, Bob may open 1).
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    let isnb = open_external_tcp_sport(&mut bob, ip_b, bind_ip, port, 40200, b"bob").await;
    assert!(read_payload_sport(&mut bob, b"bob", 40200).await);
    assert_eq!(active.load(Ordering::SeqCst), 2, "alice(1)+bob(1)");

    // 9) SSTP disconnect of Alice reclaims her flow; Bob's remains.
    let disc = build_control(MessageType::CallDisconnect, &[]).unwrap();
    alice.write_all(&disc).await.unwrap();
    alice.flush().await.unwrap();
    assert!(
        wait_active(&active, 1, Duration::from_secs(4)).await,
        "Alice's TCP flow not reclaimed on SSTP disconnect"
    );

    // Bob can still use his flow.
    send_tcp(
        &mut bob,
        ip_b,
        bind_ip,
        40200,
        port,
        CLIENT_ISN + 1 + 3,
        isnb + 1,
        0x18,
        b"bob2",
    )
    .await;
    assert!(read_payload_sport(&mut bob, b"bob2", 40200).await);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A refused OS connection releases its permit, so a later flow is admitted
/// (max_tcp_per_client = 1).
#[tokio::test]
async fn tcp_connect_refused_reuses_permit() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return;
    };
    // A definitely-closed port: bind then drop.
    let closed_port = {
        let l = TcpListener::bind((bind_ip, 0)).await.unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_tcp(4, 1, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Flow to a closed port: netstack SYN-ACKs, then the OS connect is refused.
    open_external_tcp_sport(&mut alice, ip_a, bind_ip, closed_port, 40050, b"x").await;
    // Give the refused flow time to release its permit.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // A new flow to the real echo server is admitted (permit was reused).
    open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40051, b"ok").await;
    assert!(read_payload_sport(&mut alice, b"ok", 40051).await);
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
