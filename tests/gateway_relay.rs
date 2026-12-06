//! Phase 6B: virtual-gateway local TCP/UDP relay — real Linux-native data path.
//!
//! These tests run the REAL `serve` handshake over real TLS/TCP and inject real
//! IPv4 packets from a scripted client. The server relays gateway-destined
//! allowed ports to 127.0.0.1 in the server namespace using REAL OS sockets, so
//! the external side of every flow is a genuine kernel TCP/UDP connection to a
//! local test service. No TUN/TAP and no container runtime is required.
//!
//! Verified against the approved Phase 6B design:
//! - gateway TCP connect + bidirectional transfer + half-close;
//! - gateway UDP send/receive;
//! - a port NOT in [network.gateway] is dropped (no SYN-ACK);
//! - a DIRECT 127.0.0.0/8 destination is still denied by the egress ACL;
//! - an allowed port with no service fails that flow WITHOUT tearing down the
//!   session (a subsequent good flow still works);
//! - the virtual-gateway ICMP Echo reply still works with gateway configured.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

mod common;
use common::{Client, Env};

/// Start a server whose config enables the virtual-gateway relay for the given
/// TCP/UDP ports. Returns the test `Env` and the running server handle.
async fn setup_gateway(
    tcp_ports: &[u16],
    udp_ports: &[u16],
    deny_cidrs: &[&str],
) -> (Env, ServerHandle) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-gw-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: Vec::new(),
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();

    // Patch the existing [network.gateway] arrays (generate writes empty ones).
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    let tcp = tcp_ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let udp = udp_ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let patched = cfg_text
        .replace("tcp_ports = []", &format!("tcp_ports = [{tcp}]"))
        .replace("udp_ports = []", &format!("udp_ports = [{udp}]"));
    let deny = deny_cidrs
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let patched = patched.replace("deny_cidrs = []", &format!("deny_cidrs = [{deny}]"));
    std::fs::write(&info.config_path, patched).unwrap();

    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    (
        Env {
            addr,
            ca: info.test_ca_path.unwrap(),
            cert: info.cert_path,
            dir,
        },
        handle,
    )
}

/// Spawn a 127.0.0.1 TCP echo server on an ephemeral port; returns the port.
async fn spawn_tcp_echo() -> u16 {
    let tl = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = tl.accept().await {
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
        }
    });
    port
}

/// Spawn a 127.0.0.1 UDP echo server on an ephemeral port; returns the port.
async fn spawn_udp_echo() -> u16 {
    let s = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 512];
        loop {
            match s.recv_from(&mut b).await {
                Ok((n, from)) => {
                    if s.send_to(&b[..n], from).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    port
}

/// Read IPv4 packets until a TCP packet with the given source port and a
/// SYN+ACK arrives; returns the server ISN. Times out -> None.
async fn wait_synack(tls: &mut Client, sport: u16, secs: u64) -> Option<u32> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..16 {
        let (_, r) = common::try_read_ppp(tls, secs).await?;
        let ip = Ipv4Packet::new_checked(&r).ok()?;
        if ip.next_header() == IpProtocol::Tcp {
            if let Ok(h) = TcpPacket::new_checked(ip.payload()) {
                if h.dst_port() == sport && h.syn() && h.ack() {
                    return Some(h.seq_number().0 as u32);
                }
            }
        }
    }
    None
}

const SPORT: u16 = 40000;
const CLIENT_ISN: u32 = 1000;

/// Build an IPv4 ICMP Echo Request (local helper; not in `common`).
fn ipv4_icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, ttl: u8) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Packet, IpProtocol, Ipv4Packet};
    let mut buf = vec![0u8; 20 + 8];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(28);
        ip.set_next_header(IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(ttl);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.set_msg_type(netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoRequest);
        ic.set_checksum(0);
        ic.set_echo_ident(id);
        ic.set_echo_seq_no(seq);
    }
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

#[tokio::test]
async fn gateway_tcp_relay_bidirectional_and_half_close() {
    let tport = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[tport], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // SYN -> SYN-ACK
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, SPORT, tport, CLIENT_ISN, 0, 0x02, &[]),
        ),
    )
    .await;
    let server_isn = wait_synack(&mut alice, SPORT, 3)
        .await
        .expect("expected SYN-ACK via gateway");

    // ACK (establish) then payload, mirroring the proven external-TCP pattern.
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                tport,
                CLIENT_ISN + 1,
                server_isn + 1,
                0x10,
                &[],
            ),
        ),
    )
    .await;
    let payload = b"gateway-tcp-payload";
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                tport,
                CLIENT_ISN + 1,
                server_isn + 1,
                0x18,
                payload,
            ),
        ),
    )
    .await;

    // Echo comes back (skip ACK-only).
    let mut echoed = false;
    for _ in 0..16 {
        let (_, r) = common::try_read_ppp(&mut alice, 3).await.expect("reply");
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
            let h = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
            if h.payload().len() == payload.len() && &h.payload()[..] == &payload[..] {
                echoed = true;
                break;
            }
        }
    }
    assert!(echoed, "gateway TCP payload must round-trip");

    // Half-close: client FIN -> server relays EOF -> echo server closes -> FIN back.
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                tport,
                CLIENT_ISN + 1 + payload.len() as u32,
                server_isn + 1,
                0x11, // FIN + ACK
                &[],
            ),
        ),
    )
    .await;
    let mut fin_seen = false;
    for _ in 0..16 {
        let (_, r) = match common::try_read_ppp(&mut alice, 3).await {
            Some(v) => v,
            None => break,
        };
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
            let h = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
            if h.dst_port() == SPORT && h.fin() {
                fin_seen = true;
                break;
            }
        }
    }
    assert!(
        fin_seen,
        "half-close must propagate a FIN back to the client"
    );
}

#[tokio::test]
async fn gateway_udp_relay_send_receive() {
    let uport = spawn_udp_echo().await;
    let (env, _h) = setup_gateway(&[], &[uport], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    let payload = b"gateway-udp-payload";
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::ipv4_udp_ext(ip_a, server_ip, uport, 64, payload),
        ),
    )
    .await;

    let mut echoed = false;
    for _ in 0..16 {
        let (_, r) = common::try_read_ppp(&mut alice, 3)
            .await
            .expect("udp reply");
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Udp {
            let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
            if &u.payload()[..] == &payload[..] {
                echoed = true;
                break;
            }
        }
    }
    assert!(echoed, "gateway UDP payload must round-trip");
}

#[tokio::test]
async fn gateway_port_not_allowed_is_dropped() {
    let good = spawn_tcp_echo().await;
    // A port that is NOT in the allowed list (good+1 is almost certainly free
    // and, crucially, not in tcp_ports).
    let denied_port = good.wrapping_add(1).max(1024);
    let (env, _h) = setup_gateway(&[good], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                denied_port,
                CLIENT_ISN,
                0,
                0x02,
                &[],
            ),
        ),
    )
    .await;
    // No SYN-ACK must arrive (the router drops a non-allowed gateway port).
    assert!(
        wait_synack(&mut alice, SPORT, 2).await.is_none(),
        "non-allowed gateway port must NOT be relayed"
    );

    // The session is still alive: a good flow on the allowed port works.
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, SPORT, good, CLIENT_ISN, 0, 0x02, &[]),
        ),
    )
    .await;
    assert!(
        wait_synack(&mut alice, SPORT, 3).await.is_some(),
        "session must survive a dropped flow"
    );
}

#[tokio::test]
async fn direct_loopback_destination_is_denied() {
    let tport = spawn_tcp_echo().await;
    // Even with the gateway allowing this port, a DIRECT 127.0.0.1 destination
    // (not the virtual gateway IP) must be denied by the egress ACL.
    let (env, _h) = setup_gateway(&[tport], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;

    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                Ipv4Addr::LOCALHOST,
                SPORT,
                tport,
                CLIENT_ISN,
                0,
                0x02,
                &[],
            ),
        ),
    )
    .await;
    assert!(
        wait_synack(&mut alice, SPORT, 2).await.is_none(),
        "direct 127.0.0.0/8 must NOT be relayed"
    );
}

#[tokio::test]
async fn gateway_service_absent_keeps_session() {
    let good = spawn_tcp_echo().await;
    // An allowed port with NO listener: bind to get a free port, then close it.
    let tl = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let absent_port = tl.local_addr().unwrap().port();
    drop(tl); // nothing is listening on absent_port now
    let (env, _h) = setup_gateway(&[good, absent_port], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // SYN to the absent-but-allowed port. The smoltcp stack always answers the
    // SYN with a SYN-ACK; the backend connect then fails (ECONNREFUSED), so the
    // flow carries no data and is torn down by the stack. The SESSION must stay
    // up (a per-flow failure is isolated).
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                absent_port,
                CLIENT_ISN,
                0,
                0x02,
                &[],
            ),
        ),
    )
    .await;
    let sa = wait_synack(&mut alice, SPORT, 2).await;
    if let Some(server_isn) = sa {
        // Complete the handshake and send data; the dead backend yields no echo
        // (the stack still ACKs the bytes, so look for a DATA packet, not any).
        common::send_data(
            &mut alice,
            &common::ppp(
                0x0021,
                &common::tcp_pkt(
                    ip_a,
                    server_ip,
                    SPORT,
                    absent_port,
                    CLIENT_ISN + 1,
                    server_isn + 1,
                    0x18,
                    b"x",
                ),
            ),
        )
        .await;
        let mut echoed = false;
        for _ in 0..4 {
            let (_, r) = match common::try_read_ppp(&mut alice, 1).await {
                Some(v) => v,
                None => break,
            };
            let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
            if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
                let h =
                    netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
                if &h.payload()[..] == b"x" {
                    echoed = true;
                    break;
                }
            }
        }
        assert!(!echoed, "absent service must not echo data");
    }

    // The session must NOT be torn down: a good flow still connects.
    common::send_data(
        &mut alice,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, SPORT, good, CLIENT_ISN, 0, 0x02, &[]),
        ),
    )
    .await;
    assert!(
        wait_synack(&mut alice, SPORT, 3).await.is_some(),
        "a failed gateway flow must not tear down the session"
    );
}

#[tokio::test]
async fn gateway_icmp_echo_still_local() {
    let tport = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[tport], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // ICMP Echo Request to the virtual gateway must still be answered locally
    // (does NOT use the external Ping Socket).
    let req = ipv4_icmp(ip_a, server_ip, 0x1234, 1, 64);
    common::send_data(&mut alice, &common::ppp(0x0021, &req)).await;

    let mut reply = false;
    for _ in 0..8 {
        let (_, r) = common::try_read_ppp(&mut alice, 3)
            .await
            .expect("icmp reply");
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp {
            let ic =
                netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ip.payload()).unwrap();
            if ic.msg_type() == netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoReply {
                reply = true;
                break;
            }
        }
    }
    assert!(reply, "gateway ICMP Echo reply must still work");
    let _ = Duration::from_secs(0);
}

/// Complete a TCP handshake to `dport` and send `payload`; returns true iff a
/// DATA packet carrying `payload` comes back (the relay actually worked).
async fn tcp_relay_echoes(
    tls: &mut Client,
    ip_a: Ipv4Addr,
    server_ip: Ipv4Addr,
    dport: u16,
    payload: &[u8],
) -> bool {
    common::send_data(
        tls,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, SPORT, dport, CLIENT_ISN, 0, 0x02, &[]),
        ),
    )
    .await;
    let server_isn = match wait_synack(tls, SPORT, 2).await {
        Some(s) => s,
        None => return false,
    };
    common::send_data(
        tls,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                dport,
                CLIENT_ISN + 1,
                server_isn + 1,
                0x10,
                &[],
            ),
        ),
    )
    .await;
    common::send_data(
        tls,
        &common::ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                SPORT,
                dport,
                CLIENT_ISN + 1,
                server_isn + 1,
                0x18,
                payload,
            ),
        ),
    )
    .await;
    for _ in 0..6 {
        let (_, r) = match common::try_read_ppp(tls, 1).await {
            Some(v) => v,
            None => return false,
        };
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
            let h = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
            if &h.payload()[..] == payload {
                return true;
            }
        }
    }
    false
}

#[tokio::test]
async fn gateway_denied_by_loopback_cidr() {
    let tport = spawn_tcp_echo().await;
    // Explicit deny of the post-conversion 127.0.0.0/8 must win.
    let (env, _h) = setup_gateway(&[tport], &[], &["127.0.0.0/8"]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    assert!(
        !tcp_relay_echoes(&mut alice, ip_a, server_ip, tport, b"blocked").await,
        "deny 127.0.0.0/8 must block the gateway relay"
    );
}

#[tokio::test]
async fn gateway_denied_by_server_ip_cidr() {
    let tport = spawn_tcp_echo().await;
    // Explicit deny of the pre-conversion virtual gateway IP must win.
    let (env, _h) = setup_gateway(&[tport], &[], &["10.100.0.1/32"]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    assert!(
        !tcp_relay_echoes(&mut alice, ip_a, server_ip, tport, b"blocked").await,
        "deny gateway IP must block the gateway relay"
    );
}

#[tokio::test]
async fn gateway_allowed_when_deny_empty() {
    let tport = spawn_tcp_echo().await;
    // Empty deny list: the allowed port relays normally.
    let (env, _h) = setup_gateway(&[tport], &[], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    assert!(
        tcp_relay_echoes(&mut alice, ip_a, server_ip, tport, b"ok").await,
        "empty deny must allow the gateway relay"
    );
}
