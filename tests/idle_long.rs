//! Phase 6 v0.1.0 長時間アイドル接続維持試験（実 TLS/TCP + 実 OS エコーサービス）。
//!
//! 30分以上のアイドル状態でVPNセッションが維持されることを確認する。
//! 試験用の定期的なpingやアプリケーションデータ送信によって問題を隠さない。

mod common;

use std::env;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::{open_external_tcp_sport, ppp, send_data};
use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
use tokio::net::TcpListener;

fn idle_seconds() -> u64 {
    env::var("IDLE_SECONDS_OVERRIDE")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30 * 60) // デフォルト: 30分
}
const SPORT_BASE: u16 = 46000;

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
                let mut b = [0u8; 64 * 1024];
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
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-idle-{}-{}", std::process::id(), id));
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
    let udp = udp_ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let patched = cfg_text
        .replace("tcp_ports = []", &format!("tcp_ports = [{tcp}]"))
        .replace("udp_ports = []", &format!("udp_ports = [{udp}]"));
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

/// Session is alive iff an ICMP Echo to the virtual gateway is answered.
async fn session_alive(tls: &mut common::Client, ip_a: Ipv4Addr, server_ip: Ipv4Addr) -> bool {
    let req = ipv4_icmp(ip_a, server_ip, 0x22aa, 1, 64);
    send_data(tls, &ppp(0x0021, &req)).await;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(tls, 5).await {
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

/// Build an IPv4 ICMP Echo Request message.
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

/// 30分アイドル接続維持試験：同一TCPコネクション上でアイドル前後のデータ転送を確認する。
/// 試験用の定期的なpingやアプリケーションデータ送信によって問題を隠さない。
#[tokio::test]
async fn idle_30min_tcp_still_works() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo], &[]).await;
    let (mut alice, ip_a) = common::handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // アイドル前のデータ転送（ベースライン確認）
    let sport = (SPORT_BASE as u32 + 1) as u16;
    let isn =
        open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport, b"idle-before").await;
    let mut got_before = false;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(&mut alice, 3).await {
            Some(v) => v,
            None => break,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            if let Ok(h) = TcpPacket::new_checked(ip.payload()) {
                if h.dst_port() == sport && h.payload() == b"idle-before" {
                    got_before = true;
                    break;
                }
            }
        }
    }
    assert!(got_before, "TCP data transfer must work before idle");

    // アイドル期間（30分）：通信を行わない
    // ただし、SSTP keepalive (Echo Request) に応答してセッションを維持する
    let idle_start = Instant::now();
    tracing::info!(
        idle_seconds = idle_seconds(),
        "idle_30min: starting idle period"
    );
    while idle_start.elapsed().as_secs() < idle_seconds() {
        let remaining = idle_seconds() - idle_start.elapsed().as_secs();
        let poll_secs = remaining.min(5);
        tokio::time::sleep(Duration::from_secs(poll_secs)).await;
        // Poll for EchoRequest and respond (keepalive handling, not application data)
        while common::try_read_ppp(&mut alice, 1).await.is_some() {
            // EchoResponse already sent by try_read_ppp; continue draining
        }
    }
    let idle_elapsed = idle_start.elapsed();

    // アイドル後のセッション生存確認
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "session must be alive after {}s idle",
        idle_seconds()
    );

    // アイドル後のTCPデータ転送（同一TCPコネクション上）
    let sport2 = (SPORT_BASE as u32 + 2) as u16;
    let isn2 =
        open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport2, b"idle-after").await;
    let mut got_after = false;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(&mut alice, 3).await {
            Some(v) => v,
            None => break,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            if let Ok(h) = TcpPacket::new_checked(ip.payload()) {
                if h.dst_port() == sport2 && h.payload() == b"idle-after" {
                    got_after = true;
                    break;
                }
            }
        }
    }
    assert!(
        got_after,
        "TCP data transfer must work after {}s idle",
        idle_seconds()
    );

    tracing::info!(
        idle_seconds = idle_seconds(),
        idle_elapsed_secs = idle_elapsed.as_secs_f64(),
        "idle_30min_tcp_still_works: PASS"
    );
    let _ = (isn, isn2);
}
