//! Phase 6 regression: the stack-inject InvalidInput root cause.
//!
//! Production: a Windows PPP frame carries the Address/Control (0xFF 0x03)
//! prefix. serve.rs previously injected `data[2..]`, which LEFT the FF03
//! prefix in place, so netstack's `IpPacket::new_checked` returned
//! InvalidInput -> the whole session was torn down (reason=nat fatal).
//!
//! The router already splits the PPP frame correctly (`ppp::split`) and now
//! carries that validated IPv4 packet on Route::GatewayLocal; serve.rs injects
//! it verbatim. These tests use REAL TLS/TCP + a real OS TCP echo on 127.0.0.1.

mod common;

use std::net::Ipv4Addr;

use common::{ppp, send_data, tcp_pkt};
use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
use tokio::net::TcpListener;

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
                    match tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if tokio::io::AsyncWriteExt::write_all(&mut s, &b[..n])
                                .await
                                .is_err()
                            {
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

async fn setup_gateway(tcp_ports: &[u16]) -> (common::Env, sstp_usernet::serve::ServerHandle) {
    use sstp_usernet::config::ResolvedConfig;
    use sstp_usernet::init::{generate, CertMode, InitOptions};
    use sstp_usernet::serve;
    use sstp_usernet::tls::TlsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-inv-{}-{}", std::process::id(), id));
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
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    let tcp = tcp_ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let patched = cfg_text.replace("tcp_ports = []", &format!("tcp_ports = [{tcp}]"));
    std::fs::write(&info.config_path, patched).unwrap();
    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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

/// Wait for a SYN-ACK for `sport`; returns the server ISN.
async fn wait_synack(tls: &mut common::Client, sport: u16, secs: u64) -> Option<u32> {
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

async fn session_alive(tls: &mut common::Client, ip_a: Ipv4Addr, server_ip: Ipv4Addr) -> bool {
    let req = ipv4_icmp(ip_a, server_ip, 0x31aa, 5, 64);
    send_data(tls, &ppp(0x0021, &req)).await;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(tls, 2).await {
            Some(v) => v,
            None => return false,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Icmp {
            return true;
        }
    }
    false
}

const SPORT: u16 = 43000;

#[tokio::test]
async fn ff03_prefixed_syn_reaches_the_stack() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // Windows-style PPP frame: Address/Control (FF 03) prefix + Protocol + IPv4.
    let mut frame = vec![0xFF, 0x03];
    frame.extend_from_slice(&ppp(
        0x0021,
        &tcp_pkt(ip_a, server_ip, SPORT, echo, 1000, 0, 0x02, &[]),
    ));
    send_data(&mut alice, &frame).await;

    assert!(
        wait_synack(&mut alice, SPORT, 3).await.is_some(),
        "FF03-prefixed SYN must reach the stack and get a SYN-ACK (no InvalidInput)"
    );
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "session must stay alive after an FF03-prefixed packet"
    );
}

#[tokio::test]
async fn malformed_packets_are_dropped_and_session_survives() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // 1. Bad IP version (0xFF) -- router must drop it.
    let mut bad_ver = tcp_pkt(ip_a, server_ip, SPORT, echo, 1000, 0, 0x02, &[]);
    bad_ver[0] = 0xFF;
    send_data(&mut alice, &ppp(0x0021, &bad_ver)).await;

    // 2. Total Length mismatch (claims more than the buffer).
    let mut bad_len = tcp_pkt(ip_a, server_ip, SPORT + 1, echo, 1000, 0, 0x02, &[]);
    let claimed = u16::from_be_bytes([bad_len[2], bad_len[3]]);
    bad_len[2..4].copy_from_slice(&claimed.saturating_add(100).to_be_bytes());
    send_data(&mut alice, &ppp(0x0021, &bad_len)).await;

    // 3. Truncated TCP (buffer shorter than the IP total length).
    let good = tcp_pkt(ip_a, server_ip, SPORT + 2, echo, 1000, 0, 0x02, &[]);
    let truncated = good[..good.len() - 4].to_vec();
    send_data(&mut alice, &ppp(0x0021, &truncated)).await;

    // The session must survive all three malformed packets.
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "malformed packets must NOT tear down the session"
    );

    // A normal TCP connection still works afterwards.
    common::send_data(
        &mut alice,
        &ppp(
            0x0021,
            &tcp_pkt(ip_a, server_ip, SPORT + 3, echo, 2000, 0, 0x02, &[]),
        ),
    )
    .await;
    assert!(
        wait_synack(&mut alice, SPORT + 3, 3).await.is_some(),
        "a normal TCP connection must work after malformed packets"
    );
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "gateway ping must still work after malformed packets"
    );
}

fn ipv4_icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, ttl: u8) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Packet, Ipv4Packet};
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
