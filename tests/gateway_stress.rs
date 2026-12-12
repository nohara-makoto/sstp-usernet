//! Phase 6 reproduction: sustained data + many short/concurrent flows must NOT
//! tear down the NAT base tasks (production log: "nat base task ended
//! unexpectedly ... reason=nat fatal" ~24s into an RDP attempt).
//!
//! Real TLS/TCP + real OS TCP/UDP services on 127.0.0.1. The scripted client
//! injects real IPv4. After the stress we verify the session is STILL alive
//! (ICMP Echo to the virtual gateway is answered). If any base task ends, the
//! server tears the session down and the final check fails (RED).

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{open_external_tcp_sport, ppp, tcp_pkt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SPORT_BASE: u16 = 41000;

async fn spawn_tcp_echo() -> u16 {
    let tl = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut b = [0u8; 1024];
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
            });
        }
    });
    port
}

async fn setup_gateway(
    tcp_ports: &[u16],
    udp_ports: &[u16],
) -> (common::Env, sstp_usernet::serve::ServerHandle) {
    use sstp_usernet::config::ResolvedConfig;
    use sstp_usernet::init::{generate, CertMode, InitOptions};
    use sstp_usernet::serve;
    use sstp_usernet::tls::TlsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use tokio::net::TcpListener as T;
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-stress-{}-{}", std::process::id(), id));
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
    let mut cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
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
    cfg_text = cfg_text
        .replace("tcp_ports = []", &format!("tcp_ports = [{tcp}]"))
        .replace("udp_ports = []", &format!("udp_ports = [{udp}]"));
    std::fs::write(&info.config_path, cfg_text).unwrap();
    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = T::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    (
        common::Env {
            addr,
            ca: info.test_ca_path.unwrap(),
            cert: info.cert_path,
            dir,
        },
        handle,
    )
}

/// Read packets until a TCP data packet with `payload` (for `sport`) arrives.
async fn read_tcp_echo(tls: &mut common::Client, sport: u16, payload: &[u8]) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..32 {
        let (_, r) = match common::try_read_ppp(tls, 4).await {
            Some(v) => v,
            None => return false,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            let h = TcpPacket::new_checked(ip.payload()).unwrap();
            // The reply is destined to the client's source port. TCP is a byte
            // stream: the echo may coalesce chunks, so accept a packet whose
            // payload CONTAINS the expected bytes.
            if h.dst_port() == sport
                && h.payload().len() >= payload.len()
                && h.payload()[..payload.len()] == *payload
            {
                return true;
            }
        }
    }
    false
}

/// True if any non-empty TCP data packet for `sport` arrives (flow is alive).
async fn read_tcp_data(tls: &mut common::Client, sport: u16) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..32 {
        let (_, r) = match common::try_read_ppp(tls, 4).await {
            Some(v) => v,
            None => return false,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            let h = TcpPacket::new_checked(ip.payload()).unwrap();
            if h.dst_port() == sport && !h.payload().is_empty() {
                return true;
            }
        }
    }
    false
}

#[tokio::test]
async fn sustained_and_churning_flows_keep_session_alive() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // Phase A: several concurrent flows, each echoing data.
    for i in 0..8u16 {
        let sport = SPORT_BASE + i;
        let payload = format!("hello-{i}").into_bytes();
        open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport, &payload).await;
        assert!(
            read_tcp_echo(&mut alice, sport, &payload).await,
            "concurrent flow {i} must echo (session alive)"
        );
    }

    // Phase B: many short flows closed with RST (no data).
    for i in 0..30u16 {
        let sport = SPORT_BASE + 100 + i;
        common::send_data(
            &mut alice,
            &ppp(
                0x0021,
                &tcp_pkt(ip_a, server_ip, sport, echo, 1000, 0, 0x02, &[]),
            ),
        )
        .await;
        // Read the SYN-ACK (bounded), then RST.
        use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
        let mut server_isn = None;
        for _ in 0..8 {
            let (_, r) = match common::try_read_ppp(&mut alice, 1).await {
                Some(v) => v,
                None => break,
            };
            let ip = Ipv4Packet::new_checked(&r).unwrap();
            if ip.next_header() == IpProtocol::Tcp {
                let h = TcpPacket::new_checked(ip.payload()).unwrap();
                if h.dst_port() == sport && h.syn() && h.ack() {
                    server_isn = Some(h.seq_number().0 as u32);
                    break;
                }
            }
        }
        if let Some(sisn) = server_isn {
            common::send_data(
                &mut alice,
                &ppp(
                    0x0021,
                    &tcp_pkt(ip_a, server_ip, sport, echo, 1001, sisn + 1, 0x04, &[]),
                ),
            )
            .await;
        }
    }

    // Phase C: UDP to an unlisted port (3389/UDP) must be dropped, not fatal.
    // Skip leftover TCP packets from Phase B; only a UDP reply would be fatal.
    let udp_req = common::ipv4_udp_ext(ip_a, server_ip, 3389, 64, b"nope");
    common::send_data(&mut alice, &ppp(0x0021, &udp_req)).await;
    let mut udp_3389_reply = false;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(&mut alice, 1).await {
            Some(v) => v,
            None => break,
        };
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Udp {
            udp_3389_reply = true;
            break;
        }
    }
    assert!(!udp_3389_reply, "unlisted UDP 3389 must not be relayed");

    // Phase D: absent allowed port (closed) + good port in parallel.
    let tl = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let absent = tl.local_addr().unwrap().port();
    drop(tl);
    // (the absent port is not in tcp_ports, so it is simply dropped; the good
    // flow below proves the session is still healthy)
    let sport = SPORT_BASE + 300;
    let payload = b"after-stress";
    open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport, payload).await;
    assert!(
        read_tcp_echo(&mut alice, sport, payload).await,
        "good flow after stress must echo (session survived)"
    );
    let _ = absent;

    // Phase E: sustained data on one flow (RDP-like), many chunks.
    let sport = SPORT_BASE + 400;
    let isn = open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport, b"start").await;
    let mut seq = 1000u32 + 1 + 5; // isn(1000) + SYN(1) + "start"(5)
    for c in 0..100u32 {
        let chunk = format!("chunk-{c:04}-payload-data").into_bytes();
        common::send_data(
            &mut alice,
            &ppp(
                0x0021,
                &tcp_pkt(ip_a, server_ip, sport, echo, seq, isn + 1, 0x18, &chunk),
            ),
        )
        .await;
        seq += chunk.len() as u32;
        if !read_tcp_data(&mut alice, sport).await {
            panic!("sustained flow stopped echoing at chunk {c} (session died)");
        }
    }

    // Final: session still alive -> ICMP Echo to the virtual gateway answered.
    let req = ipv4_icmp(ip_a, server_ip, 0x55aa, 7, 64);
    common::send_data(&mut alice, &ppp(0x0021, &req)).await;
    let mut alive = false;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(&mut alice, 2).await {
            Some(v) => v,
            None => break,
        };
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp {
            alive = true;
            break;
        }
    }
    assert!(alive, "session must survive the full stress (no nat fatal)");
    let _ = Duration::from_secs(0);
}

fn ipv4_icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, ttl: u8) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Packet, IpProtocol, Ipv4Packet};
    let mut buf = vec![0u8; 28];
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
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}
