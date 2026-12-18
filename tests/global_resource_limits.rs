//! Global resource-limit aggregation for user-mode TCP/UDP flows.
//!
//! With `max_clients = N` and `max_tcp_per_client` / `max_udp_per_client = M`,
//! the aggregate accepted-flow capacity is N * M per protocol. These tests
//! establish that bound explicitly: fill all N clients to M flows, attempt a
//! (N+1)-th flow per client (must create no OS resource), then verify permit
//! reuse after a definitive close and that the server stays alive.
//!
//! This is a test-only addition; product limits/config are unchanged.

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{
    handshake, ipv4_udp_ext_sport, open_external_tcp_sport, ppp, read_ppp, send_data, setup_tcp,
    setup_udp, tcp_pkt, Client,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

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

/// UDP echo server recording every received source port and total count.
async fn udp_echo_recorded(
    bind_ip: Ipv4Addr,
    src_ports: Arc<Mutex<Vec<u16>>>,
    total: Arc<AtomicUsize>,
) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            src_ports.lock().unwrap().push(f.port());
            total.fetch_add(1, Ordering::SeqCst);
            let _ = s.send_to(&b[..n], f).await;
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

async fn send_syn(
    tls: &mut Client,
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
) {
    send_data(
        tls,
        &ppp(
            0x0021,
            &tcp_pkt(client_ip, dst, sport, dport, seq, 0, 0x02, &[]),
        ),
    )
    .await;
}

async fn send_udp(
    tls: &mut Client,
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

/// Read one UDP reply addressed to (client_ip, sport) from (server_ip, dport).
async fn await_udp_reply(
    tls: &mut Client,
    client_ip: Ipv4Addr,
    server_ip: Ipv4Addr,
    sport: u16,
    dport: u16,
    within: Duration,
) -> Option<Vec<u8>> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let (_, r) = tokio::time::timeout(remaining, read_ppp(tls)).await.ok()?;
        let ip = Ipv4Packet::new_checked(&r).ok()?;
        if ip.next_header() != IpProtocol::Udp {
            continue;
        }
        let u = UdpPacket::new_checked(ip.payload()).ok()?;
        if ip.src_addr() == server_ip
            && ip.dst_addr() == client_ip
            && u.src_port() == dport
            && u.dst_port() == sport
        {
            return Some(u.payload().to_vec());
        }
    }
}

/// Aggregate TCP capacity: max_clients=2, max_tcp_per_client=2 → 4 total.
/// A 5th flow per client creates no OS connection; after a definitive RST a
/// new flow is admitted (permit reuse); the server stays alive.
#[tokio::test]
async fn tcp_aggregate_capacity_is_max_clients_times_per_client() {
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
    // max_clients = 2 (alice + bob), max_tcp_per_client = 2 → aggregate 4.
    let (env, server) = setup_tcp(2, 2, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert_eq!(accepts.load(Ordering::SeqCst), 0);

    // Fill Alice (2) and Bob (2).
    const CLIENT_ISN: u32 = 1000;
    let isn_a1 = open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40001, b"a1").await;
    assert!(read_payload_sport_local(&mut alice, b"a1", 40001).await);
    open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40002, b"a2").await;
    assert!(read_payload_sport_local(&mut alice, b"a2", 40002).await);
    let isn_b1 = open_external_tcp_sport(&mut bob, ip_b, bind_ip, port, 41001, b"b1").await;
    assert!(read_payload_sport_local(&mut bob, b"b1", 41001).await);
    open_external_tcp_sport(&mut bob, ip_b, bind_ip, port, 41002, b"b2").await;
    assert!(read_payload_sport_local(&mut bob, b"b2", 41002).await);
    assert_eq!(active.load(Ordering::SeqCst), 4, "aggregate 4 active");
    assert_eq!(accepts.load(Ordering::SeqCst), 4);

    // Permit reuse: reset one flow per client, then reopen one slot each.
    // A fresh flow has client ISN 1000; SYN (1) + the 2-byte data ("a1"/"b1")
    // moves the sequence to 1003.
    for (tls, ip, sport, isn) in [
        (&mut alice, ip_a, 40001u16, isn_a1),
        (&mut bob, ip_b, 41001u16, isn_b1),
    ] {
        send_data(
            tls,
            &ppp(
                0x0021,
                &tcp_pkt(ip, bind_ip, sport, port, CLIENT_ISN + 3, isn + 1, 0x14, &[]),
            ),
        )
        .await;
    }
    assert!(
        wait_active(&active, 2, Duration::from_secs(3)).await,
        "RSTs did not close both flows"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Reopen one slot per client; the aggregate stays 4.
    open_external_tcp_sport(&mut alice, ip_a, bind_ip, port, 40004, b"a3").await;
    assert!(read_payload_sport_local(&mut alice, b"a3", 40004).await);
    open_external_tcp_sport(&mut bob, ip_b, bind_ip, port, 41003, b"b3").await;
    assert!(read_payload_sport_local(&mut bob, b"b3", 41003).await);
    assert_eq!(
        active.load(Ordering::SeqCst),
        4,
        "reuse fills the aggregate"
    );
    assert_eq!(accepts.load(Ordering::SeqCst), 6);

    // 5th flow per client while at the limit: rejected, no OS connection.
    // (Done last: a rejected half-open SYN must not affect the reuse checks.)
    send_syn(&mut alice, ip_a, bind_ip, 40005, port, 2002).await;
    send_syn(&mut bob, ip_b, bind_ip, 41004, port, 2003).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        6,
        "5th TCP flow must not create an OS connection"
    );
    assert_eq!(active.load(Ordering::SeqCst), 4);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Read a TCP echo payload addressed to our source port (local helper so this
/// file stays self-contained).
async fn read_payload_sport_local(tls: &mut Client, want: &[u8], sport: u16) -> bool {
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

/// Aggregate UDP capacity: max_clients=2, max_udp_per_client=2 → 4 flows.
/// A 5th flow per client gets no reply and reaches no OS socket; the four
/// allowed flows all exchange data.
#[tokio::test]
async fn udp_aggregate_capacity_is_max_clients_times_per_client() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let src_ports = Arc::new(Mutex::new(Vec::new()));
    let total = Arc::new(AtomicUsize::new(0));
    let Some(port) = udp_echo_recorded(bind_ip, src_ports.clone(), total.clone()).await else {
        return; // egress IP unavailable -> BLOCKED
    };
    let cidr = format!("{bind_ip}/32");
    // max_clients = 2 (alice + bob), max_udp_per_client = 2 → aggregate 4.
    let (env, server) = setup_udp(2, 2, 60, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;

    // Fill Alice (2) and Bob (2).
    send_udp(&mut alice, ip_a, bind_ip, 50001, port, b"a1").await;
    assert_eq!(
        await_udp_reply(
            &mut alice,
            ip_a,
            bind_ip,
            50001,
            port,
            Duration::from_secs(3)
        )
        .await
        .as_deref(),
        Some(b"a1".as_slice())
    );
    send_udp(&mut alice, ip_a, bind_ip, 50002, port, b"a2").await;
    assert_eq!(
        await_udp_reply(
            &mut alice,
            ip_a,
            bind_ip,
            50002,
            port,
            Duration::from_secs(3)
        )
        .await
        .as_deref(),
        Some(b"a2".as_slice())
    );
    send_udp(&mut bob, ip_b, bind_ip, 51001, port, b"b1").await;
    assert_eq!(
        await_udp_reply(&mut bob, ip_b, bind_ip, 51001, port, Duration::from_secs(3))
            .await
            .as_deref(),
        Some(b"b1".as_slice())
    );
    send_udp(&mut bob, ip_b, bind_ip, 51002, port, b"b2").await;
    assert_eq!(
        await_udp_reply(&mut bob, ip_b, bind_ip, 51002, port, Duration::from_secs(3))
            .await
            .as_deref(),
        Some(b"b2".as_slice())
    );
    assert_eq!(total.load(Ordering::SeqCst), 4, "aggregate 4 datagrams");

    // 5th flow per client: rejected, no reply, no new OS datagram.
    send_udp(&mut alice, ip_a, bind_ip, 50003, port, b"a3").await;
    send_udp(&mut bob, ip_b, bind_ip, 51003, port, b"b3").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        await_udp_reply(
            &mut alice,
            ip_a,
            bind_ip,
            50003,
            port,
            Duration::from_millis(300)
        )
        .await
        .is_none(),
        "rejected UDP flow must not get a reply"
    );
    assert!(
        await_udp_reply(
            &mut bob,
            ip_b,
            bind_ip,
            51003,
            port,
            Duration::from_millis(300)
        )
        .await
        .is_none(),
        "rejected UDP flow must not get a reply"
    );
    let ports = src_ports.lock().unwrap().clone();
    assert_eq!(
        ports.len(),
        4,
        "server must see exactly 4 datagrams, got {ports:?}"
    );
    assert!(!ports.contains(&50003) && !ports.contains(&51003));

    // Allowed flows still work after the rejected attempts.
    send_udp(&mut alice, ip_a, bind_ip, 50001, port, b"a1b").await;
    let got = await_udp_reply(
        &mut alice,
        ip_a,
        bind_ip,
        50001,
        port,
        Duration::from_secs(3),
    )
    .await
    .expect("allowed flow must still reply");
    assert_eq!(got, b"a1b");

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
