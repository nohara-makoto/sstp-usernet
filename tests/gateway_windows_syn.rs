//! Phase 6 reproduction: a Windows-like TCP SYN (with MSS / Window-Scale /
//! SACK-permitted / Timestamp options) to the virtual gateway must NOT kill the
//! netstack runner (production: "stack sink closed (runner gone)" ->
//! reason=nat fatal at TCP connect).
//!
//! Real TLS/TCP + real OS TCP echo on 127.0.0.1. After the options-SYN we
//! verify the session is STILL alive (ICMP Echo to the gateway is answered).

mod common;

use std::net::Ipv4Addr;

use common::{ppp, send_data};
use netstack_smoltcp::smoltcp::wire::{IpAddress, IpProtocol, Ipv4Packet, TcpPacket, TcpSeqNumber};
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

/// Build an IPv4/TCP SYN with options (options length must be a multiple of 4).
fn tcp_syn_with_options(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
    options: &[u8],
) -> Vec<u8> {
    assert_eq!(options.len() % 4, 0);
    let tcp_hdr = 20 + options.len();
    let total = 20 + tcp_hdr;
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Tcp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    // Options live right after the 20-byte fixed TCP header.
    buf[20 + 20..20 + 20 + options.len()].copy_from_slice(options);
    {
        let s: IpAddress = src.into();
        let d: IpAddress = dst.into();
        let mut t = TcpPacket::new_unchecked(&mut buf[20..]);
        t.set_src_port(sport);
        t.set_dst_port(dport);
        t.set_seq_number(TcpSeqNumber(seq as i32));
        t.set_ack_number(TcpSeqNumber(0));
        t.set_header_len(tcp_hdr as u8);
        t.clear_flags();
        t.set_syn(true);
        t.set_window_len(64240);
        t.fill_checksum(&s, &d);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

fn windows_syn_options() -> Vec<u8> {
    // MSS(4) NOP WS(3) NOP NOP SACK-permitted(2) NOP Timestamp(10) NOP -> 24 bytes
    let mut o = vec![
        2, 4, 0x05, 0xb4, // MSS = 1460
        1,    // NOP
        3, 3, 8, // Window Scale = 8
        1, 1, // NOP NOP
        4, 2, // SACK permitted
        1, // NOP
        8, 10, 0, 0, 0, 1, 0, 0, 0, 0, // Timestamp
        1, // NOP (pad to 24)
    ];
    assert_eq!(o.len() % 4, 0);
    o.truncate((o.len() / 4) * 4);
    o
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
    let dir = std::env::temp_dir().join(format!("sstp-winsyn-{}-{}", std::process::id(), id));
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

async fn session_alive(tls: &mut common::Client, ip_a: Ipv4Addr, server_ip: Ipv4Addr) -> bool {
    let req = ipv4_icmp(ip_a, server_ip, 0x77aa, 9, 64);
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

#[tokio::test]
async fn windows_syn_with_options_keeps_session_alive() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // Sanity: a bare SYN works (control).
    common::send_data(
        &mut alice,
        &ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, 42000, echo, 1000, 0, 0x02, &[]),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut alice, 2).await.is_some(),
        "bare SYN must get a reply (control)"
    );

    // Windows-like SYN with options.
    common::send_data(
        &mut alice,
        &ppp(
            0x0021,
            &tcp_syn_with_options(ip_a, server_ip, 42001, echo, 2000, &windows_syn_options()),
        ),
    )
    .await;

    // The session must survive regardless of whether the options-SYN is answered.
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "options-SYN must NOT kill the netstack runner (session alive)"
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
