//! R07d: UDP flow table — socket reuse, multiple datagrams/responses,
//! independent flows, concurrent-flow limit, idle reclamation, and
//! per-session isolation.

mod common;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{handshake, ipv4_udp_ext_sport, ppp, read_ppp, send_data, setup_udp};
use sstp_usernet::sstp::build_control;
use sstp_usernet::sstp::MessageType;
use tokio::io::AsyncWriteExt;
use tokio::net::UdpSocket;

/// UDP echo server: records per-destination-port counts and the OS source port
/// of every received datagram, then echoes.
async fn udp_echo_counted(
    bind_ip: Ipv4Addr,
    dport_counts: Arc<Mutex<HashMap<u16, usize>>>,
    src_ports: Arc<Mutex<Vec<u16>>>,
) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            *dport_counts.lock().unwrap().entry(f.port()).or_insert(0) += 1;
            src_ports.lock().unwrap().push(f.port());
            let _ = s.send_to(&b[..n], f).await;
        }
    });
    Some(port)
}

/// UDP server that replies `n` times to each received datagram.
async fn udp_echo_multi(bind_ip: Ipv4Addr, n: usize) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((len, f)) = s.recv_from(&mut b).await {
            for i in 0..n {
                let msg = format!("r{i}");
                let _ = s.send_to(msg.as_bytes(), f).await;
            }
            let _ = len;
        }
    });
    Some(port)
}

/// Read one UDP reply: (payload, src, dst, src_port, dst_port).
async fn read_udp(tls: &mut common::Client) -> (Vec<u8>, Ipv4Addr, Ipv4Addr, u16, u16) {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    loop {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            let u = UdpPacket::new_checked(ip.payload()).unwrap();
            return (
                u.payload().to_vec(),
                ip.src_addr(),
                ip.dst_addr(),
                u.src_port(),
                u.dst_port(),
            );
        }
    }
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

/// B + C: multiple datagrams on one flow reuse one OS socket (same source port).
#[tokio::test]
async fn udp_same_flow_socket_reuse() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, counts.clone(), src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    for p in [b"a", b"b", b"c"] {
        send_udp(&mut alice, ip_a, bind_ip, 1234, port, p).await;
        let (pl, src, dst, _, _) = read_udp(&mut alice).await;
        assert_eq!(&pl, p);
        assert_eq!(src, bind_ip);
        assert_eq!(dst, ip_a);
    }
    let sp = src_ports.lock().unwrap().clone();
    assert_eq!(sp.len(), 3, "server saw 3 datagrams");
    assert!(
        sp.iter().all(|x| *x == sp[0]),
        "all from one OS socket: {sp:?}"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// D: one request yields multiple responses.
#[tokio::test]
async fn udp_multiple_responses() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let Some(port) = udp_echo_multi(bind_ip, 3).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"req").await;
    let mut got = Vec::new();
    for _ in 0..3 {
        let (pl, ..) = read_udp(&mut alice).await;
        got.push(pl);
    }
    got.sort();
    assert_eq!(got, vec![b"r0".to_vec(), b"r1".to_vec(), b"r2".to_vec()]);
    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// E: independent flows (different client source ports) do not mix.
#[tokio::test]
async fn udp_independent_flows() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, counts.clone(), src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"one").await;
    let (pl1, ..) = read_udp(&mut alice).await;
    send_udp(&mut alice, ip_a, bind_ip, 4321, port, b"two").await;
    let (pl2, .., dport2) = read_udp(&mut alice).await;
    assert_eq!(&pl1, b"one");
    assert_eq!(&pl2, b"two");
    assert_eq!(dport2, 4321, "reply addressed to the right client port");
    let sp = src_ports.lock().unwrap().clone();
    assert_eq!(sp.len(), 2);
    assert_ne!(sp[0], sp[1], "two independent OS sockets");
    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// F: max_udp_per_client limit + idle reclamation + slot reuse.
#[tokio::test]
async fn udp_flow_limit_and_idle_reuse() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, counts.clone(), src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // max_udp_per_client = 2, idle = 1s.
    let (env, server) = setup_udp(4, 2, 1, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Two flows (different client source ports, same server).
    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"f1").await;
    assert_eq!(&read_udp(&mut alice).await.0, b"f1");
    send_udp(&mut alice, ip_a, bind_ip, 4321, port, b"f2").await;
    assert_eq!(&read_udp(&mut alice).await.0, b"f2");
    let base = src_ports.lock().unwrap().len();
    assert_eq!(base, 2);

    // Third flow at capacity: server must not receive it.
    send_udp(&mut alice, ip_a, bind_ip, 5555, port, b"f3").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(src_ports.lock().unwrap().len(), base, "3rd flow rejected");

    // Existing flow 1 still works.
    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"f1b").await;
    assert_eq!(&read_udp(&mut alice).await.0, b"f1b");

    // Idle: stop all traffic, wait > idle -> flows reclaimed.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    // Now flow 3 is admitted (slot free).
    send_udp(&mut alice, ip_a, bind_ip, 5555, port, b"f3b").await;
    assert_eq!(&read_udp(&mut alice).await.0, b"f3b");
    assert_eq!(src_ports.lock().unwrap().len(), base + 2);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// G: Alice and Bob using the same client port are not mixed.
#[tokio::test]
async fn udp_alice_bob_same_port_isolated() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let Some(port) = udp_echo_counted(bind_ip, counts.clone(), src_ports.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_udp(4, 8, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;

    send_udp(&mut alice, ip_a, bind_ip, 1234, port, b"alice").await;
    let (pa, srca, dsta, ..) = read_udp(&mut alice).await;
    send_udp(&mut bob, ip_b, bind_ip, 1234, port, b"bob").await;
    let (pb, srcb, dstb, ..) = read_udp(&mut bob).await;
    assert_eq!(&pa, b"alice");
    assert_eq!(&pb, b"bob");
    assert_eq!(srca, bind_ip);
    assert_eq!(srcb, bind_ip);
    assert_eq!(dsta, ip_a);
    assert_eq!(dstb, ip_b);
    let sp = src_ports.lock().unwrap().clone();
    assert_eq!(sp.len(), 2);
    assert_ne!(sp[0], sp[1], "Alice and Bob use separate OS sockets");

    // SSTP disconnect of Alice must not affect Bob.
    let disc = build_control(MessageType::CallDisconnect, &[]).unwrap();
    alice.write_all(&disc).await.unwrap();
    alice.flush().await.unwrap();
    send_udp(&mut bob, ip_b, bind_ip, 1234, port, b"bob2").await;
    assert_eq!(&read_udp(&mut bob).await.0, b"bob2");

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .unwrap();
    let _ = std::fs::remove_dir_all(&env.dir);
}
