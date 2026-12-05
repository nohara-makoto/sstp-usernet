//! R08b-1: bidirectional MRU / MTU / UDP packet-boundary alignment.
//!
//! Covers (AGENTS.md §5.3/§6.2/§6.3):
//! - per-direction negotiated MRU (client receive MRU vs server receive MRU),
//! - internal forwarding that respects the destination session's receive MRU,
//! - the IPv4 MTU boundary (max, one below, one above),
//! - UDP max payload round-trip and over-limit truncation prevention,
//! - UDP idle-timeout extension by continued traffic,
//! - the SSTP frame capacity (4089-byte IPv4) enforced by the router.
//!
//! Contract (tests/common/mod.rs): read_ppp() returns the IPv4 packet.

mod common;

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    handshake, handshake_with_mru, ipv4_udp_ext_sport, ppp, read_ppp, send_data, setup_mru_udp,
    setup_udp,
};
use tokio::net::UdpSocket;

/// UDP echo server recording the OS source port of every received datagram.
async fn udp_echo_counted(bind_ip: Ipv4Addr, src_ports: Arc<Mutex<Vec<u16>>>) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 4096];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            src_ports.lock().unwrap().push(f.port());
            let _ = s.send_to(&b[..n], f).await;
        }
    });
    Some(port)
}

/// UDP server that replies with `n` bytes, where `n` is the big-endian u16 in
/// the first two request bytes (so one server can produce different reply
/// sizes, including values above 255).
async fn udp_reply_sized(bind_ip: Ipv4Addr) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 4096];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            let want = if n >= 2 {
                u16::from_be_bytes([b[0], b[1]]) as usize
            } else {
                1
            };
            let reply = vec![0xAAu8; want.min(4000)];
            let _ = s.send_to(&reply, f).await;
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

/// Read one UDP reply addressed to our source port. Returns (payload, src, dst).
async fn read_udp_sport(
    tls: &mut common::Client,
    want_sport: u16,
) -> (Vec<u8>, Ipv4Addr, Ipv4Addr) {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    loop {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            let u = UdpPacket::new_checked(ip.payload()).unwrap();
            if u.dst_port() == want_sport {
                return (u.payload().to_vec(), ip.src_addr(), ip.dst_addr());
            }
        }
    }
}

/// Bounded read for a UDP reply; returns None if nothing arrives in time.
async fn try_read_udp_sport(
    tls: &mut common::Client,
    want_sport: u16,
    within: Duration,
) -> Option<(Vec<u8>, Ipv4Addr, Ipv4Addr)> {
    tokio::time::timeout(within, read_udp_sport(tls, want_sport))
        .await
        .ok()
}

const SPORT: u16 = 1234;

/// The maximum UDP payload (MTU - 20 IPv4 - 8 UDP) round-trips; one byte less
/// also works; one byte more is dropped by the router (exceeds local MRU) and
/// produces no reply.
#[tokio::test]
async fn udp_max_payload_boundary() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // default mru 1400 -> local_recv_mru 1400, peer default 1500, MTU 1400,
    // udp payload max = 1400 - 28 = 1372.
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // One below the max.
    let below = vec![0x11u8; 1371];
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &below).await;
    let (pl, src, dst) = read_udp_sport(&mut tls, SPORT).await;
    assert_eq!(pl.len(), 1371, "one below max delivered");
    assert_eq!(src, bind_ip);
    assert_eq!(dst, ip_a);

    // Exactly the max.
    let max = vec![0x22u8; 1372];
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &max).await;
    let (pl, ..) = read_udp_sport(&mut tls, SPORT).await;
    assert_eq!(pl.len(), 1372, "max payload delivered");
    assert!(pl.iter().all(|b| *b == 0x22));

    // One above the max: total 1401 > local_recv_mru 1400 -> dropped, no reply.
    let over = vec![0x33u8; 1373];
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &over).await;
    assert!(
        try_read_udp_sport(&mut tls, SPORT, Duration::from_millis(500))
            .await
            .is_none(),
        "over-limit datagram must not be delivered"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A reply larger than the UDP payload max is dropped, never forwarded as a
/// truncated datagram; a reply exactly at the max is delivered intact.
#[tokio::test]
async fn udp_over_max_reply_not_truncated() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let Some(port) = udp_reply_sized(bind_ip).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // mru 600 -> local 600, peer 1500, MTU 600, udp payload max = 572.
    let (env, server) = setup_mru_udp(4, 8, 60, 600, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Request a 600-byte reply (> 572): must be dropped, not truncated.
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &600u16.to_be_bytes()).await;
    assert!(
        try_read_udp_sport(&mut tls, SPORT, Duration::from_millis(500))
            .await
            .is_none(),
        "oversized reply must not be delivered (truncated or otherwise)"
    );

    // Request a 572-byte reply (== max): delivered intact.
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &572u16.to_be_bytes()).await;
    let (pl, ..) = read_udp_sport(&mut tls, SPORT).await;
    assert_eq!(pl.len(), 572, "max-size reply delivered");
    assert!(pl.iter().all(|b| *b == 0xAA));

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Continued traffic extends the idle deadline: datagrams spaced by less than
/// the idle timeout keep one OS socket; a gap longer than the idle timeout
/// reclaims the flow and the next datagram uses a new OS socket.
#[tokio::test]
async fn udp_idle_extension() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // idle = 1s.
    let (env, server) = setup_udp(4, 8, 1, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Three datagrams, each 600ms apart (< 1s idle): one flow, one OS socket.
    for p in [b"a", b"b", b"c"] {
        send_udp(&mut tls, ip_a, bind_ip, SPORT, port, p).await;
        assert_eq!(&read_udp_sport(&mut tls, SPORT).await.0, p);
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    let sp = src_ports.lock().unwrap().clone();
    assert_eq!(sp.len(), 3);
    assert!(sp.iter().all(|x| *x == sp[0]), "idle extended: {sp:?}");

    // Gap > idle -> flow reclaimed; next datagram uses a new OS socket.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, b"d").await;
    assert_eq!(&read_udp_sport(&mut tls, SPORT).await.0, b"d");
    let sp2 = src_ports.lock().unwrap().clone();
    assert_eq!(sp2.len(), 4);
    assert_ne!(sp2[3], sp2[0], "new flow after idle reclamation");

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Internal forwarding respects the destination session's receive MRU: a packet
/// that fits Bob's advertised MRU is delivered; a larger one is dropped.
#[tokio::test]
async fn internal_forward_respects_dest_mru() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    // client_to_client is on by default; external access is irrelevant here.
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    // Alice advertises a large receive MRU, Bob a small one (200).
    let (mut alice, ip_a) = handshake_with_mru(&env, "alice", "clientPass", Some(1400)).await;
    let (mut bob, ip_b) = handshake_with_mru(&env, "bob", "bobPass", Some(200)).await;

    // 150-byte IPv4 packet (payload 122) fits Bob's 200-byte MRU.
    let small = vec![0x44u8; 122];
    send_udp(&mut alice, ip_a, ip_b, SPORT, 5678, &small).await;
    let (pl, src, dst) = read_udp_sport(&mut bob, 5678).await;
    assert_eq!(pl.len(), 122, "small packet forwarded to Bob");
    assert_eq!(src, ip_a);
    assert_eq!(dst, ip_b);

    // 250-byte IPv4 packet (payload 222) exceeds Bob's MRU -> dropped.
    let big = vec![0x55u8; 222];
    send_udp(&mut alice, ip_a, ip_b, SPORT, 5678, &big).await;
    assert!(
        try_read_udp_sport(&mut bob, 5678, Duration::from_millis(500))
            .await
            .is_none(),
        "oversized packet must not reach Bob"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// The reply (server -> client) direction respects the client's advertised MRU:
/// with a 200-byte client MRU the UDP payload max is 172; a 200-byte reply is
/// dropped, a 172-byte reply is delivered.
#[tokio::test]
async fn external_reply_respects_client_mru() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let Some(port) = udp_reply_sized(bind_ip).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // server mru 1400, client advertises 200 -> netstack MTU 200, payload max 172.
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake_with_mru(&env, "alice", "clientPass", Some(200)).await;

    // 200-byte reply (> 172): dropped.
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &200u16.to_be_bytes()).await;
    assert!(
        try_read_udp_sport(&mut tls, SPORT, Duration::from_millis(500))
            .await
            .is_none(),
        "reply exceeding client MRU must be dropped"
    );

    // 172-byte reply (== max): delivered.
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &172u16.to_be_bytes()).await;
    let (pl, ..) = read_udp_sport(&mut tls, SPORT).await;
    assert_eq!(pl.len(), 172);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// The SSTP frame capacity (4089-byte IPv4) is honoured end-to-end: a 4089-byte
/// IPv4 packet (UDP payload 4061) round-trips when both sides advertise a large
/// enough MRU; 4090 bytes is dropped (would exceed an SSTP data frame).
#[tokio::test]
async fn sstp_max_ipv4_roundtrip() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // mru 4095 -> local capped 4089; client advertises 4089 -> MTU 4089.
    let (env, server) = setup_mru_udp(4, 8, 60, 4095, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake_with_mru(&env, "alice", "clientPass", Some(4089)).await;

    // 4089-byte IPv4 packet = 4061-byte UDP payload (the SSTP max: 4 + 2 + 4089
    // = 4095). A 4090-byte IPv4 packet would need a 4096-byte SSTP frame and
    // cannot be framed; the router-level drop of 4090 is covered by the
    // `sstp_max_ipv4_boundary` unit test.
    let max = vec![0x66u8; 4061];
    send_udp(&mut tls, ip_a, bind_ip, SPORT, port, &max).await;
    let (pl, ..) = read_udp_sport(&mut tls, SPORT).await;
    assert_eq!(pl.len(), 4061, "4089-byte IPv4 packet round-trips");
    assert!(pl.iter().all(|b| *b == 0x66));

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
