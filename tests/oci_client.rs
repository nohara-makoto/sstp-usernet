//! OCI integration client harness (env-gated).
//!
//! Reuses the exact scripted SSTP/PPP client in `tests/common/mod.rs` that
//! the native test suite uses, but pointed at an *external* server endpoint
//! (the product container published on 127.0.0.1) instead of an in-process
//! server. Driven by `tests/oci/*.sh`.
//!
//! Environment:
//! - `SSTP_OCI_ADDR`  e.g. `127.0.0.1:18443` (unset => BLOCKED(optional), return)
//! - `SSTP_OCI_CA`    path to the test CA certificate (DER, `test-ca.crt`)
//! - `SSTP_OCI_SCENARIO`  basic | auth-fail | two-client | external |
//!   external-denied | icmp
//! - `SSTP_OCI_EXT_IP`, `SSTP_OCI_EXT_TCP_PORT`, `SSTP_OCI_EXT_UDP_PORT`,
//!   `SSTP_OCI_DNS_IP`    controlled echo targets (external scenario)
//! - `SSTP_OCI_ICMP_TARGET`, `SSTP_OCI_ICMP_EXPECT` (reply|none) (icmp scenario)
//!
//! Dummy credentials only (`alice`/`clientPass`, `bob`/`bobPass`): these are
//! the public RFC 2759-style test values already used across the test suite,
//! never production secrets. Passwords are not printed.

mod common;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use common::{handshake, ppp, Client, Env};

fn env_from_vars() -> Option<Env> {
    let addr_raw = std::env::var("SSTP_OCI_ADDR").ok()?;
    let addr: SocketAddr = addr_raw.parse().expect("SSTP_OCI_ADDR must be host:port");
    let ca = PathBuf::from(std::env::var("SSTP_OCI_CA").expect("SSTP_OCI_CA is required"));
    // `cert` is the server leaf PEM (public certificate only; the harness
    // reads the leaf DER from it for Crypto Binding). Scripts copy the public
    // cert/CA out of the 0700 config dir before chowning it to uid 65532.
    let cert = PathBuf::from(
        std::env::var("SSTP_OCI_CERT").expect("SSTP_OCI_CERT (public leaf PEM) is required"),
    );
    Some(Env {
        addr,
        ca,
        cert,
        dir: PathBuf::new(),
    })
}

fn icmp_echo_packet(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ident: u16,
    seq: u16,
    payload: &[u8],
    reply: bool,
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.set_msg_type(if reply {
            Icmpv4Message::EchoReply
        } else {
            Icmpv4Message::EchoRequest
        });
        ic.set_msg_code(0);
        ic.set_checksum(0);
        ic.set_echo_ident(ident);
        ic.set_echo_seq_no(seq);
        ic.data_mut().copy_from_slice(payload);
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

fn parse_echo(pkt: &[u8]) -> (Ipv4Addr, Ipv4Addr, bool, u16, u16, Vec<u8>) {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, Ipv4Packet};
    let ip = Ipv4Packet::new_checked(pkt).expect("valid IPv4 echo packet");
    let ic = Icmpv4Packet::new_checked(ip.payload()).expect("valid ICMP packet");
    (
        ip.src_addr(),
        ip.dst_addr(),
        ic.msg_type() == Icmpv4Message::EchoReply,
        ic.echo_ident(),
        ic.echo_seq_no(),
        ic.data().to_vec(),
    )
}

/// Send an ICMP Echo Request through the VPN and assert on the reply shape.
/// `expect_reply` false asserts no (pseudo-)reply arrives.
#[allow(clippy::too_many_arguments)]
async fn ping_through(
    tls: &mut Client,
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ident: u16,
    seq: u16,
    payload: &[u8],
    expect_reply: bool,
    timeout_secs: u64,
) {
    common::send_data(
        tls,
        &ppp(
            0x0021,
            &icmp_echo_packet(src, dst, ident, seq, payload, false),
        ),
    )
    .await;
    match common::try_read_ppp(tls, timeout_secs).await {
        Some((proto, pl)) => {
            assert!(
                expect_reply,
                "unexpected reply for ping to {dst} (pseudo-success?)"
            );
            assert_eq!(proto, 0x0021);
            let (s, d, is_reply, id, sq, data) = parse_echo(&pl);
            assert_eq!(s, dst, "echo reply source");
            assert_eq!(d, src, "echo reply destination");
            assert!(is_reply, "expected Echo Reply type");
            assert_eq!(id, ident, "echo ident restored");
            assert_eq!(sq, seq, "echo seq restored");
            assert_eq!(data, payload, "echo payload restored");
        }
        None => assert!(!expect_reply, "expected Echo Reply from {dst}, got none"),
    }
}

async fn scenario_basic(env: &Env) {
    let router = Ipv4Addr::new(10, 100, 0, 1);
    let (mut tls, ip) = handshake(env, "alice", "clientPass").await;
    assert!(
        ip.octets()[..3] == [10, 100, 0] && ip != router,
        "allocated IPv4 in subnet: {ip}"
    );
    ping_through(
        &mut tls,
        ip,
        router,
        0x1234,
        0x5678,
        b"oci-internal",
        true,
        5,
    )
    .await;
    drop(tls);
    // Disconnect + reconnect of the same user must work (resource reclamation
    // is exercised more strictly by the native teardown tests).
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (mut tls2, ip2) = handshake(env, "alice", "clientPass").await;
    ping_through(
        &mut tls2,
        ip2,
        router,
        0x2222,
        0x3333,
        b"oci-reconnect",
        true,
        5,
    )
    .await;
    println!("PASS basic: alice handshake/IPCP/internal-ping + reconnect ip={ip2}");
}

async fn scenario_auth_fail(env: &Env) {
    for (user, pass) in [("alice", "wrongPass1"), ("nosuch1", "whatever1")] {
        let (mut tls, _leaf, _nonce) = common::connect(env).await;
        let outcome = common::lcp_and_auth_attempt(&mut tls, user, pass).await;
        assert!(
            matches!(outcome, common::AuthOutcome::Failure { .. }),
            "bad credentials for {user} must be rejected, got {outcome:?}"
        );
        drop(tls);
    }
    // A correct login still works afterwards (no lockout from one failure).
    let (mut tls, ip) = handshake(env, "alice", "clientPass").await;
    ping_through(
        &mut tls,
        ip,
        Ipv4Addr::new(10, 100, 0, 1),
        7,
        7,
        b"after-fail",
        true,
        5,
    )
    .await;
    println!("PASS auth-fail: wrong password and unknown user rejected, correct login works");
}

async fn scenario_two_client(env: &Env) {
    let (mut alice, ip_a) = handshake(env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(env, "bob", "bobPass").await;
    assert_ne!(ip_a, ip_b, "distinct virtual IPs");
    // Alice -> Bob ICMP Echo through the virtual router; Bob answers manually
    // (scripted client, same pattern as tests/router_integration.rs).
    let payload = b"oci-c2c-ping";
    // The server registers Bob's session just after IPCP completes; a packet
    // sent in that small window can be dropped as "unassigned". Retrying the
    // (idempotent) echo a few times makes the scenario robust without
    // weakening any assertion about the delivered packet.
    let mut received = None;
    for _ in 0..5 {
        common::send_data(
            &mut alice,
            &ppp(
                0x0021,
                &icmp_echo_packet(ip_a, ip_b, 0x4242, 0x1111, payload, false),
            ),
        )
        .await;
        if let Some(r) = common::try_read_ppp(&mut bob, 2).await {
            received = Some(r);
            break;
        }
    }
    let (proto, rb) = received.expect("bob receives echo");
    assert_eq!(proto, 0x0021);
    let (s, d, is_reply, id, sq, data) = parse_echo(&rb);
    assert_eq!((s, d), (ip_a, ip_b));
    assert!(!is_reply && id == 0x4242 && sq == 0x1111 && data == payload);
    common::send_data(
        &mut bob,
        &ppp(
            0x0021,
            &icmp_echo_packet(ip_b, ip_a, 0x4242, 0x1111, payload, true),
        ),
    )
    .await;
    let (proto, ra) = common::try_read_ppp(&mut alice, 5)
        .await
        .expect("alice receives reply");
    assert_eq!(proto, 0x0021);
    let (s, d, is_reply, id, sq, data) = parse_echo(&ra);
    assert_eq!((s, d), (ip_b, ip_a));
    assert!(is_reply && id == 0x4242 && sq == 0x1111 && data == payload);
    println!("PASS two-client: alice={ip_a} bob={ip_b} internal echo round-trip");
}

async fn scenario_external(env: &Env) {
    use netstack_smoltcp::smoltcp::wire::{Ipv4Packet, TcpPacket, UdpPacket};
    let ext: Ipv4Addr = std::env::var("SSTP_OCI_EXT_IP")
        .expect("SSTP_OCI_EXT_IP")
        .parse()
        .expect("EXT_IP IPv4");
    let tcp_port: u16 = std::env::var("SSTP_OCI_EXT_TCP_PORT")
        .expect("EXT_TCP_PORT")
        .parse()
        .expect("port");
    let udp_port: u16 = std::env::var("SSTP_OCI_EXT_UDP_PORT")
        .expect("EXT_UDP_PORT")
        .parse()
        .expect("port");

    let (mut tls, ip) = handshake(env, "alice", "clientPass").await;

    // External UDP echo.
    let upayload = b"oci-ext-udp";
    common::send_data(
        &mut tls,
        &ppp(
            0x0021,
            &common::ipv4_udp_ext_sport(ip, ext, 12340, udp_port, 64, upayload),
        ),
    )
    .await;
    let (_, r) = common::try_read_ppp(&mut tls, 8)
        .await
        .expect("external UDP reply");
    let v4 = Ipv4Packet::new_checked(&r).unwrap();
    assert_eq!((v4.src_addr(), v4.dst_addr()), (ext, ip));
    assert_eq!(
        &v4.payload()[8..],
        upayload,
        "external UDP payload round-trip"
    );
    let _ = UdpPacket::new_checked(v4.payload());

    // External TCP echo (scripted handshake + payload, same as native tests).
    let tpayload = b"oci-ext-tcp";
    let _isn = common::open_external_tcp_sport(&mut tls, ip, ext, tcp_port, 40041, tpayload).await;
    let mut got = false;
    for _ in 0..16 {
        let Some((_, r)) = common::try_read_ppp(&mut tls, 8).await else {
            break;
        };
        let v4 = Ipv4Packet::new_checked(&r).unwrap();
        if v4.payload().len() >= 20 {
            if let Ok(t) = TcpPacket::new_checked(v4.payload()) {
                if t.payload() == tpayload {
                    assert_eq!((v4.src_addr(), v4.dst_addr()), (ext, ip));
                    got = true;
                    break;
                }
            }
        }
    }
    assert!(got, "external TCP echo payload not received");

    // Controlled DNS responder over the VPN (UDP).
    if let Ok(dns_raw) = std::env::var("SSTP_OCI_DNS_IP") {
        let dns: Ipv4Addr = dns_raw.parse().expect("DNS_IP IPv4");
        let query: [u8; 29] = [
            0xab, 0xcd, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, b'e',
            b'x', b'a', b'm', b'p', b'l', b'e', 0x03, b'c', b'o', b'm', 0x00, 0x00, 0x01, 0x00,
            0x01,
        ];
        common::send_data(
            &mut tls,
            &ppp(
                0x0021,
                &common::ipv4_udp_ext_sport(ip, dns, 12341, 5353, 64, &query),
            ),
        )
        .await;
        let (_, r) = common::try_read_ppp(&mut tls, 8).await.expect("DNS reply");
        let v4 = Ipv4Packet::new_checked(&r).unwrap();
        let body = &v4.payload()[8..];
        assert!(body.len() >= 12 && body[2] & 0x80 != 0, "DNS QR bit");
        assert_eq!(
            u16::from_be_bytes([body[6], body[7]]),
            1,
            "DNS answer count"
        );
        assert_eq!(
            &body[body.len() - 4..],
            &[93, 184, 216, 34],
            "DNS answer address"
        );
        println!("PASS external-dns: controlled responder via VPN");
    }
    println!("PASS external: UDP + TCP echo via VPN to {ext}");
}

async fn scenario_external_denied(env: &Env) {
    // Loopback destinations are never relayed (AGENTS.md §7.1), even though
    // the packet is otherwise well-formed. No reply, session stays alive.
    let (mut tls, ip) = handshake(env, "alice", "clientPass").await;
    common::send_data(
        &mut tls,
        &ppp(
            0x0021,
            &common::ipv4_udp_ext_sport(ip, Ipv4Addr::new(127, 0, 0, 1), 12342, 9999, 64, b"deny"),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut tls, 2).await.is_none(),
        "loopback destination must not be relayed"
    );
    ping_through(
        &mut tls,
        ip,
        Ipv4Addr::new(10, 100, 0, 1),
        9,
        9,
        b"still-alive",
        true,
        5,
    )
    .await;
    println!("PASS external-denied: loopback not relayed, session alive");
}

async fn scenario_icmp(env: &Env) {
    let target: Ipv4Addr = std::env::var("SSTP_OCI_ICMP_TARGET")
        .expect("SSTP_OCI_ICMP_TARGET")
        .parse()
        .expect("ICMP target IPv4");
    let expect = std::env::var("SSTP_OCI_ICMP_EXPECT").unwrap_or_else(|_| "none".into());
    let router = Ipv4Addr::new(10, 100, 0, 1);
    let (mut tls, ip) = handshake(env, "alice", "clientPass").await;
    // Internal (virtual-router) ping must always work, regardless of the
    // external Ping Socket state.
    ping_through(
        &mut tls,
        ip,
        router,
        0x1001,
        0x2002,
        b"oci-internal",
        true,
        5,
    )
    .await;
    let payload = b"oci-external-echo";
    match expect.as_str() {
        "reply" => {
            ping_through(&mut tls, ip, target, 0x3333, 0x4444, payload, true, 10).await;
            println!("PASS icmp: real Echo Reply from {target} restored id/seq/payload");
        }
        _ => {
            ping_through(&mut tls, ip, target, 0x3333, 0x4444, payload, false, 4).await;
            // Still alive afterwards (no pseudo-success, no session teardown).
            ping_through(
                &mut tls,
                ip,
                router,
                0x5555,
                0x6666,
                b"still-internal",
                true,
                5,
            )
            .await;
            println!("PASS icmp: no pseudo-reply from {target}, internal ping unaffected");
        }
    }
}

#[tokio::test]
async fn oci_client_scenario() {
    let Some(env) = env_from_vars() else {
        eprintln!(
            "BLOCKED(optional): SSTP_OCI_ADDR unset (OCI harness only; see tests/oci/README.md)"
        );
        return;
    };
    let scenario = std::env::var("SSTP_OCI_SCENARIO").unwrap_or_else(|_| "basic".into());
    let fut = async {
        match scenario.as_str() {
            "basic" => scenario_basic(&env).await,
            "auth-fail" => scenario_auth_fail(&env).await,
            "two-client" => scenario_two_client(&env).await,
            "external" => scenario_external(&env).await,
            "external-denied" => scenario_external_denied(&env).await,
            "icmp" => scenario_icmp(&env).await,
            other => panic!("unknown SSTP_OCI_SCENARIO={other}"),
        }
    };
    tokio::time::timeout(Duration::from_secs(120), fut)
        .await
        .expect("OCI scenario timed out after 120s");
}
