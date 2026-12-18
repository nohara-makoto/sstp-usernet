//! DNS egress/ACL behavior (R-DNS-1).
//!
//! DNS is not intercepted or specially authorized: it is relayed as ordinary
//! UDP/TCP through the user-mode stack and subject to the same destination ACL.
//! This test proves the observable boundary for UDP:
//!   - a UDP stub on the allowed egress IP is reached and replies;
//!   - a loopback destination (denied by default) produces no reply and does
//!     not create a host socket (the test listener sees 0 packets).
//!
//! It does not claim DNS-aware policy, split DNS, resolver interception, or
//! U2 internal-resolver wiring; those remain unimplemented/out of scope.

mod common;

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{egress_ipv4_opt, handshake, ipv4_udp_ext_sport, ppp, read_ppp, send_data, setup};
use tokio::net::UdpSocket;

/// UDP stub: records every received source port and optionally echoes.
async fn spawn_udp_server(
    bind: (Ipv4Addr, u16),
    echo: bool,
) -> Option<(u16, Arc<Mutex<Vec<u16>>>)> {
    let s = UdpSocket::bind(bind).await.ok()?;
    let port = s.local_addr().unwrap().port();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let hits2 = hits.clone();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            hits2.lock().unwrap().push(f.port());
            if echo {
                let _ = s.send_to(&b[..n], f).await;
            }
        }
    });
    Some((port, hits))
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

async fn await_udp_reply(
    tls: &mut common::Client,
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

#[tokio::test]
async fn dns_allowed_relays_and_denied_loopback_fails_closed() {
    let bind_ip = match egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };

    // Allowed DNS stub on the egress IP (prefer port 53, fall back to ephemeral).
    let (port, allowed_hits) = match spawn_udp_server((bind_ip, 53), true).await {
        Some(v) => v,
        None => match spawn_udp_server((bind_ip, 0), true).await {
            Some(v) => v,
            None => return,
        },
    };
    // Denied listener on loopback: same port, counts but does not reply.
    let (denied_port, denied_hits) =
        match spawn_udp_server((Ipv4Addr::LOCALHOST, port), false).await {
            Some(v) => v,
            None => panic!("cannot bind denied loopback listener"),
        };
    assert_eq!(denied_port, port);

    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Allowed: a UDP "DNS query" to the egress-IP stub is relayed and answered.
    send_udp(&mut tls, ip_a, bind_ip, 40001, port, b"allowed-dns").await;
    let got = await_udp_reply(&mut tls, ip_a, bind_ip, 40001, port, Duration::from_secs(3))
        .await
        .expect("allowed DNS stub must reply");
    assert_eq!(got, b"allowed-dns");
    assert_eq!(
        allowed_hits.lock().unwrap().len(),
        1,
        "stub must see 1 query"
    );

    // Denied: loopback must not be relayed; no reply and no host socket/packet.
    send_udp(
        &mut tls,
        ip_a,
        Ipv4Addr::LOCALHOST,
        40002,
        port,
        b"blocked-dns",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        await_udp_reply(
            &mut tls,
            ip_a,
            Ipv4Addr::LOCALHOST,
            40002,
            port,
            Duration::from_millis(300)
        )
        .await
        .is_none(),
        "denied loopback DNS must not get a reply"
    );
    assert_eq!(
        denied_hits.lock().unwrap().len(),
        0,
        "denied loopback destination reached the host listener"
    );

    let _ = tokio::time::timeout(Duration::from_secs(9), server.shutdown()).await;
    let _ = std::fs::remove_dir_all(&env.dir);
}
