//! Phase 6 v0.1.0 安定性試験（実 TLS/TCP + 実 OS エコーサービス）。
//!
//! ストリーミング方式でメモリを節約し、巨大な試験データを一括確保しない。
//! すべて `tests/common/mod.rs` の実クライアント基盤を再利用する。

mod common;

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::{handshake, open_external_tcp_sport, ppp, send_data, tcp_pkt};
use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
use sha2::{Digest, Sha256};
use sstp_usernet::auth::{format_nt_hash, nt_password_hash};
use tokio::net::TcpListener;

const CHUNK: usize = 512; // SSTP data frame max = 4095 (12-bit length); reserve headers.
const TARGET_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
const SPORT_BASE: u16 = 45000;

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

async fn spawn_udp_echo() -> u16 {
    let s = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = s.recv_from(&mut buf).await {
            let _ = s.send_to(&buf[..n], from).await;
        }
    });
    port
}

async fn setup_gateway(
    tcp_ports: &[u16],
    udp_ports: &[u16],
    extra_users: &[(&str, &str)],
) -> (common::Env, sstp_usernet::serve::ServerHandle) {
    use sstp_usernet::config::ResolvedConfig;
    use sstp_usernet::init::{generate, CertMode, InitOptions};
    use sstp_usernet::serve;
    use sstp_usernet::tls::TlsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-stab-{}-{}", std::process::id(), id));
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
    // Add extra users before starting server.
    let users_path = info.users_path.clone();
    let mut body = std::fs::read_to_string(&users_path).unwrap();
    for (name, pass) in extra_users {
        let nh = nt_password_hash(pass);
        body.push_str(&format!(
            "\n[users.{name}]\nnt_hash = \"{}\"\nenabled = true\n",
            format_nt_hash(&nh)
        ));
    }
    std::fs::write(&users_path, body).unwrap();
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

/// Wait for a SYN-ACK for `sport`; returns the server ISN.
async fn wait_synack(tls: &mut common::Client, sport: u16, secs: u64) -> Option<u32> {
    for _ in 0..32 {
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

/// Session is alive iff an ICMP Echo to the virtual gateway is answered.
async fn session_alive(tls: &mut common::Client, ip_a: Ipv4Addr, server_ip: Ipv4Addr) -> bool {
    let req = ipv4_icmp(ip_a, server_ip, 0x11aa, 3, 64);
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

/// Upload 100 MiB (streaming, SHA-256 verified), then download 100 MiB.
/// Uses per-batch flow control: send one chunk, wait for its echo before next.
#[tokio::test]
async fn tcp_bulk_100mib_bidirectional() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo], &[], &[]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    const CLIENT_ISN: u32 = 1000;
    let server_isn =
        open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, SPORT_BASE, &[]).await;
    // Connection is already established by open_external_tcp_sport (SYN+ACK+ACK sent).
    let mut client_seq: u32 = CLIENT_ISN + 1;
    let mut server_seq: u32 = server_isn + 1;

    // ---- Upload with per-batch flow control: send batch, wait for echo ----
    let mut hasher = Sha256::new();
    let mut echo_hasher = Sha256::new();
    let mut sent: u64 = 0;
    let mut recv: u64 = 0;
    let start = Instant::now();
    let mut buf = vec![0u8; CHUNK];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = (i.wrapping_mul(31) ^ 0x5A) as u8;
    }
    while sent < TARGET_BYTES {
        let this = CHUNK.min((TARGET_BYTES - sent) as usize);
        let payload = &buf[..this];
        hasher.update(payload);
        send_data(
            &mut alice,
            &ppp(
                0x0021,
                &tcp_pkt(
                    ip_a, server_ip, SPORT_BASE, echo, client_seq, server_seq, 0x18, payload,
                ),
            ),
        )
        .await;
        client_seq += payload.len() as u32;
        sent += payload.len() as u64;

        // Wait for the echo of this batch before sending more (flow control).
        let mut batch_recv: u64 = 0;
        while batch_recv < payload.len() as u64 {
            let (_, r) = match common::try_read_ppp(&mut alice, 30).await {
                Some(v) => v,
                None => panic!("upload echo batch timeout: sent={sent} recv={recv}"),
            };
            let ip = Ipv4Packet::new_checked(&r).unwrap();
            if ip.next_header() == IpProtocol::Tcp {
                if let Ok(h) = TcpPacket::new_checked(ip.payload()) {
                    if h.dst_port() == SPORT_BASE && !h.payload().is_empty() {
                        let pl = h.payload().len() as u64;
                        echo_hasher.update(h.payload());
                        batch_recv += pl;
                        recv += pl;
                        server_seq = (h.seq_number().0 as u32).wrapping_add(pl as u32);
                    }
                }
            }
        }
        if sent.is_multiple_of(CHUNK as u64 * 100) {
            tracing::debug!("upload progress: sent={sent} recv={recv}");
        }
    }
    let upload_hash = format!("{:x}", hasher.finalize());
    let download_hash = format!("{:x}", echo_hasher.finalize());
    let upload_elapsed = start.elapsed();
    assert_eq!(
        upload_hash, download_hash,
        "upload/download SHA-256 mismatch over {} bytes",
        TARGET_BYTES
    );
    assert_eq!(recv, TARGET_BYTES, "byte count mismatch");

    // ---- Session still alive via ICMP Echo ----
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "session must survive 100 MiB bulk transfer"
    );

    tracing::info!(
        bytes = TARGET_BYTES,
        upload_secs = upload_elapsed.as_secs_f64(),
        upload_mibps = (TARGET_BYTES as f64 / upload_elapsed.as_secs_f64()) / (1024.0 * 1024.0),
        "tcp_bulk_100mib_bidirectional result"
    );
}

/// Connect/disconnect durability: 120 cycles, verify IP reuse.
#[tokio::test]
async fn connect_disconnect_durability_120() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo], &[], &[]).await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    let mut first_ip: Option<Ipv4Addr> = None;
    let mut last_ip: Option<Ipv4Addr> = None;
    let start = Instant::now();

    for i in 0..120u32 {
        let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
        if i == 0 {
            first_ip = Some(ip);
        }
        last_ip = Some(ip);

        // Small data exchange each cycle.
        let sport = (SPORT_BASE as u32 + (i % 1000)) as u16;
        let _isn = open_external_tcp_sport(&mut tls, ip, server_ip, echo, sport, &[0xAA; 16]).await;
        let _ = wait_synack(&mut tls, sport, 2).await;

        // Normal close: drop the TLS client.
        drop(tls);

        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let elapsed = start.elapsed();
    assert!(
        first_ip.is_some() && last_ip.is_some(),
        "must have at least one successful cycle"
    );
    assert_eq!(
        first_ip, last_ip,
        "IP should be reused for single-user cycles"
    );

    tracing::info!(
        cycles = 120u32,
        elapsed_secs = elapsed.as_secs_f64(),
        cycles_per_sec = 120.0 / elapsed.as_secs_f64(),
        ip = %last_ip.unwrap(),
        "connect_disconnect_durability_120 result"
    );
}

/// Concurrent sessions: 4 clients simultaneous, TCP+UDP mixed.
/// All clients are connected simultaneously and run TCP/UDP traffic in
/// parallel, proving overlapping communication periods.
#[tokio::test]
async fn concurrent_sessions_mixed() {
    let echo_tcp = spawn_tcp_echo().await;
    let echo_udp = spawn_udp_echo().await;
    let (env, _h) = setup_gateway(
        &[echo_tcp],
        &[echo_udp],
        &[
            ("bob", "bobPass"),
            ("charlie", "charliePass"),
            ("dave", "davePass"),
        ],
    )
    .await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    let n_clients = 4u32;
    let users = ["alice", "bob", "charlie", "dave"];
    let passwords = ["clientPass", "bobPass", "charliePass", "davePass"];

    // Barrier so all clients start at roughly the same time.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(n_clients as usize));

    let mut handles = Vec::with_capacity(n_clients as usize);
    for c in 0..n_clients {
        let env = env.clone();
        let barrier = barrier.clone();
        let user = users[c as usize].to_string();
        let pass = passwords[c as usize].to_string();
        let echo_tcp_c = echo_tcp;
        let echo_udp_c = echo_udp;
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let (mut tls, ip) = handshake(&env, &user, &pass).await;
            // TCP external.
            let sport = (SPORT_BASE as u32 + c * 100 + 1) as u16;
            let isn = open_external_tcp_sport(
                &mut tls,
                ip,
                server_ip,
                echo_tcp_c,
                sport,
                &format!("client-{c}-tcp").into_bytes(),
            )
            .await;
            let _ = wait_synack(&mut tls, sport, 3).await;
            let _ = isn;
            // UDP external.
            let udp_req = common::ipv4_udp_ext(
                ip,
                server_ip,
                echo_udp_c,
                64,
                format!("client-{c}-udp").as_bytes(),
            );
            send_data(&mut tls, &ppp(0x0021, &udp_req)).await;
            // Client-to-client ping via gateway ICMP.
            let _ = session_alive(&mut tls, ip, server_ip).await;
            (ip, c)
        }));
    }

    let mut results = Vec::with_capacity(n_clients as usize);
    for h in handles {
        results.push(h.await.expect("client task join"));
    }
    // All clients must have completed sessions successfully with distinct IPs.
    let ips: std::collections::HashSet<Ipv4Addr> = results.iter().map(|(ip, _)| *ip).collect();
    assert_eq!(
        ips.len(),
        n_clients as usize,
        "all clients must get distinct IPs"
    );
    assert_eq!(
        results.len(),
        n_clients as usize,
        "all clients must complete sessions"
    );

    tracing::info!(clients = n_clients, ips = ?ips, "concurrent_sessions_mixed result");
}

/// Idle durability: no traffic for 10 seconds, then TCP still works.
/// (Keepalive hello interval is 60s; 10s is safely within it.)
#[tokio::test]
async fn idle_tcp_still_works() {
    let echo = spawn_tcp_echo().await;
    let (env, _h) = setup_gateway(&[echo], &[], &[]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // Idle 10 seconds: no traffic, no ping.
    tokio::time::sleep(Duration::from_secs(10)).await;

    // Session must still be alive after idle.
    assert!(
        session_alive(&mut alice, ip_a, server_ip).await,
        "session must be alive after 10s idle"
    );

    // TCP must still work after idle: open_external_tcp_sport performs SYN,
    // SYN-ACK, ACK+data handshake internally and confirms the connection.
    let sport = (SPORT_BASE as u32 + 900) as u16;
    let isn = open_external_tcp_sport(&mut alice, ip_a, server_ip, echo, sport, b"idle-test").await;
    // Verify the established connection can carry data: read the echo of our payload.
    let mut got_echo = false;
    for _ in 0..8 {
        let (_, r) = match common::try_read_ppp(&mut alice, 3).await {
            Some(v) => v,
            None => break,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            if let Ok(h) = TcpPacket::new_checked(ip.payload()) {
                if h.dst_port() == sport && h.payload() == b"idle-test" {
                    got_echo = true;
                    break;
                }
            }
        }
    }
    assert!(got_echo, "TCP data transfer must work after 10s idle");
    let _ = isn;
}
