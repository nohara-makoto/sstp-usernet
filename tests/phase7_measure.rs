//! Phase 7a-3c resource/throughput measurement harness (manual, ignored).
//!
//! Run explicitly, e.g.:
//!   cargo test --locked --test phase7_measure -- --ignored --nocapture
//! External-relay measurements need a non-loopback egress IPv4
//! (auto-detected like the other integration tests) and bind echo servers
//! on ephemeral ports only. Resource limits for concurrent load are set by
//! the caller (e.g. CARGO_BUILD_JOBS / taskset / timeout), not here.
//!
//! `hold_sessions` connects to an *external* serve process (env
//! SSTP_MEASURE_ADDR/CA/CERT, SSTP_MEASURE_N) and holds the sessions open
//! so an operator can sample the server process directly
//! (`/proc/<pid>/status` VmRSS/Threads, `/proc/<pid>/fd` count) before and
//! after the clients disconnect (reclamation check).

mod common;

use std::io::Write;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::{
    egress_ipv4_opt, handshake, ipv4_udp_ext_sport, open_external_tcp_sport, ppp, read_ppp,
    send_data, setup_tcp, setup_udp, tcp_pkt, try_read_ppp,
};
use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
use tokio::net::{TcpListener, UdpSocket};

const CLIENT_ISN: u32 = 1000;

// ---------------------------------------------------------------------------
// Minimal stateful scripted TCP client (same pattern as tests/tcp_close.rs).
// ---------------------------------------------------------------------------

struct ScriptedTcp {
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
}

impl ScriptedTcp {
    fn new(client_ip: Ipv4Addr, dst: Ipv4Addr, sport: u16, dport: u16) -> Self {
        Self {
            client_ip,
            dst,
            sport,
            dport,
            seq: CLIENT_ISN,
            ack: 0,
        }
    }

    async fn raw(&self, tls: &mut common::Client, seq: u32, ack: u32, flags: u8, payload: &[u8]) {
        send_data(
            tls,
            &ppp(
                0x0021,
                &tcp_pkt(
                    self.client_ip,
                    self.dst,
                    self.sport,
                    self.dport,
                    seq,
                    ack,
                    flags,
                    payload,
                ),
            ),
        )
        .await;
    }

    async fn connect(&mut self, tls: &mut common::Client) {
        self.raw(tls, self.seq, 0, 0x02, &[]).await;
        let server_isn = loop {
            let (_, r) = read_ppp(tls).await;
            let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
            if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
                let h =
                    netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
                if h.dst_port() == self.sport && h.syn() && h.ack() {
                    break h.seq_number().0 as u32;
                }
            }
        };
        self.seq = CLIENT_ISN.wrapping_add(1);
        self.ack = server_isn.wrapping_add(1);
        self.raw(tls, self.seq, self.ack, 0x10, &[]).await;
    }

    async fn send(&mut self, tls: &mut common::Client, data: &[u8]) {
        self.raw(tls, self.seq, self.ack, 0x18, data).await;
        self.seq = self.seq.wrapping_add(data.len() as u32);
    }

    /// Read one segment for our port, ACK any data, return payload length.
    async fn poll_len(&mut self, tls: &mut common::Client) -> usize {
        loop {
            let (_, r) = read_ppp(tls).await;
            let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
            if ip.next_header() != netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
                continue;
            }
            let h = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()).unwrap();
            if h.dst_port() != self.sport {
                continue;
            }
            let n = h.payload().len();
            if n != 0 {
                self.ack = self.ack.wrapping_add(n as u32);
                self.raw(tls, self.seq, self.ack, 0x10, &[]).await;
            }
            return n;
        }
    }
}

async fn spawn_tcp_echo(bind_ip: Ipv4Addr) -> u16 {
    let tl = TcpListener::bind((bind_ip, 0)).await.unwrap();
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = tl.accept().await else {
                break;
            };
            // Fixture only: avoid Nagle/delayed-ACK stalls dominating the
            // relay measurement.
            let _ = s.set_nodelay(true);
            tokio::spawn(async move {
                let mut b = [0u8; 8192];
                loop {
                    match tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tokio::io::AsyncWriteExt::write_all(&mut s, &b[..n])
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    port
}

/// Resolve (env, optional in-process server handle, echo dst ip, echo port)
/// for the external-relay measurements. External mode is selected by
/// SSTP_MEASURE_ADDR; the echo target by SSTP_MEASURE_ECHO_IP/PORT
/// (default: a locally spawned echo server on the host egress IP).
async fn resolve_echo_env(
    what: &str,
) -> Option<(
    common::Env,
    Option<sstp_usernet::serve::ServerHandle>,
    Ipv4Addr,
    u16,
)> {
    let (dst, echo_port) = if let Ok(ip) = std::env::var("SSTP_MEASURE_ECHO_IP") {
        let port: u16 = std::env::var("SSTP_MEASURE_ECHO_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(9999);
        (ip.parse().expect("SSTP_MEASURE_ECHO_IP"), port)
    } else {
        let Some(egress) = egress_ipv4_opt() else {
            println!("MEASURE_{what} BLOCKED no egress IPv4");
            return None;
        };
        let port = spawn_tcp_echo(egress).await;
        (egress, port)
    };
    if let Ok(addr_raw) = std::env::var("SSTP_MEASURE_ADDR") {
        let addr: std::net::SocketAddr = addr_raw.parse().expect("SSTP_MEASURE_ADDR host:port");
        let env = common::Env {
            addr,
            ca: std::env::var("SSTP_MEASURE_CA")
                .expect("SSTP_MEASURE_CA required")
                .into(),
            cert: std::env::var("SSTP_MEASURE_CERT")
                .expect("SSTP_MEASURE_CERT required")
                .into(),
            dir: std::path::PathBuf::new(),
        };
        Some((env, None, dst, echo_port))
    } else {
        let cidr = format!("{dst}/32");
        let (env, h) = setup_tcp(16, 128, true, &[&cidr]).await;
        Some((env, Some(h), dst, echo_port))
    }
}

async fn spawn_udp_echo(bind_ip: Ipv4Addr) -> u16 {
    let s = UdpSocket::bind((bind_ip, 0)).await.unwrap();
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, from)) = s.recv_from(&mut b).await {
            let _ = s.send_to(&b[..n], from).await;
        }
    });
    port
}

/// External TCP relay throughput (pipelined send/echo-drain windows).
#[tokio::test]
#[ignore = "manual Phase 7a-3c measurement"]
async fn measure_tcp_bulk() {
    let Some((env, _h, egress, echo_port)) = resolve_echo_env("TCP").await else {
        return;
    };
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    let mut tcp = ScriptedTcp::new(ip, egress, 47001, echo_port);
    tcp.connect(&mut tls).await;

    const CHUNK: usize = 1200;
    const WINDOW: usize = 32;
    let total: usize = std::env::var("SSTP_MEASURE_TOTAL_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16 * 1024 * 1024);
    let total = total - (total % CHUNK);
    let payload = vec![0xABu8; CHUNK];
    let start = Instant::now();
    let mut sent = 0usize;
    let mut echoed = 0usize;
    while echoed < total {
        let mut win = 0usize;
        while win < WINDOW && sent < total {
            tcp.send(&mut tls, &payload).await;
            sent += CHUNK;
            win += CHUNK;
        }
        let mut got = 0usize;
        while got < win {
            got += tcp.poll_len(&mut tls).await;
        }
        echoed += got;
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "MEASURE_TCP bytes={} secs={:.3} mib_per_sec={:.2}",
        total,
        secs,
        total as f64 / secs / (1024.0 * 1024.0)
    );
    if !env.dir.as_os_str().is_empty() {
        let _ = std::fs::remove_dir_all(&env.dir);
    }
}

/// External UDP relay throughput (batched send/drain).
#[tokio::test]
#[ignore = "manual Phase 7a-3c measurement"]
async fn measure_udp_bulk() {
    let Some(egress) = egress_ipv4_opt() else {
        println!("MEASURE_UDP BLOCKED no egress IPv4");
        return;
    };
    let echo_port = spawn_udp_echo(egress).await;
    let cidr = format!("{egress}/32");
    let (env, _h) = setup_udp(16, 128, 60, true, &[&cidr]).await;
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;

    const PAYLOAD: usize = 1200;
    const BATCH: usize = 50;
    const BATCHES: usize = 40; // 2000 datagrams total
    let payload = vec![0xCDu8; PAYLOAD];
    let start = Instant::now();
    let mut received = 0usize;
    for _ in 0..BATCHES {
        for _ in 0..BATCH {
            let pkt = ipv4_udp_ext_sport(ip, egress, 47002, echo_port, 64, &payload);
            send_data(&mut tls, &ppp(0x0021, &pkt)).await;
        }
        let mut got = 0usize;
        while got < BATCH {
            match try_read_ppp(&mut tls, 1).await {
                Some(_) => got += 1,
                None => break,
            }
        }
        received += got;
    }
    let secs = start.elapsed().as_secs_f64();
    let sent = BATCH * BATCHES;
    println!(
        "MEASURE_UDP sent={} received={} secs={:.3} datagrams_per_sec_sent={:.1} \
         datagrams_per_sec_received={:.1} mib_per_sec_received={:.2}",
        sent,
        received,
        secs,
        sent as f64 / secs,
        received as f64 / secs,
        received as f64 * PAYLOAD as f64 / secs / (1024.0 * 1024.0)
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// External TCP relay throughput with the stability-style client pattern:
/// stop-and-wait per 512B chunk, ACKs piggybacked on the next data segment
/// (no pure-ACK segments). A/B against `measure_tcp_bulk` (per-segment pure
/// ACKs + 32-segment windows) on the same external relay path. With
/// SSTP_MEASURE_ADDR/CA/CERT set, targets an external serve process
/// (native or container); otherwise an in-process server.
#[tokio::test]
#[ignore = "manual Phase 7a-3c measurement"]
async fn measure_tcp_bulk_piggyback() {
    // Echo target: SSTP_MEASURE_ECHO_IP/PORT override (echo co-located with
    // an external serve process, e.g. OCI named-network rig), else a local
    // echo server on the host egress IP (see resolve_echo_env).
    let Some((env, _handle, egress, echo_port)) = resolve_echo_env("TCP_PIGGYBACK").await else {
        return;
    };
    let _ = &_handle;
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    const SPORT: u16 = 47011;
    let server_isn = open_external_tcp_sport(&mut tls, ip, egress, echo_port, SPORT, &[]).await;
    let mut client_seq: u32 = CLIENT_ISN + 1;
    let mut server_seq: u32 = server_isn + 1;

    const CHUNK: usize = 512;
    const TOTAL: usize = 4 * 1024 * 1024;
    let buf = vec![0x5Au8; CHUNK];
    let start = Instant::now();
    let mut sent = 0usize;
    let mut recv = 0usize;
    while sent < TOTAL {
        let this = CHUNK.min(TOTAL - sent);
        let payload = &buf[..this];
        send_data(
            &mut tls,
            &ppp(
                0x0021,
                &tcp_pkt(
                    ip, egress, SPORT, echo_port, client_seq, server_seq, 0x18, payload,
                ),
            ),
        )
        .await;
        client_seq += payload.len() as u32;
        sent += payload.len();
        let mut batch_recv = 0usize;
        while batch_recv < payload.len() {
            let (_, r) = try_read_ppp(&mut tls, 5)
                .await
                .expect("piggyback echo batch timeout");
            let ip_pkt = Ipv4Packet::new_checked(&r).unwrap();
            if ip_pkt.next_header() == IpProtocol::Tcp {
                if let Ok(h) = TcpPacket::new_checked(ip_pkt.payload()) {
                    if h.dst_port() == SPORT && !h.payload().is_empty() {
                        let pl = h.payload().len();
                        batch_recv += pl;
                        recv += pl;
                        server_seq = (h.seq_number().0 as u32).wrapping_add(pl as u32);
                    }
                }
            }
        }
    }
    let secs = start.elapsed().as_secs_f64();
    assert_eq!(recv, TOTAL, "piggyback echo byte count mismatch");
    println!(
        "MEASURE_TCP_PIGGYBACK bytes={} secs={:.3} mib_per_sec={:.3}",
        TOTAL,
        secs,
        TOTAL as f64 / secs / (1024.0 * 1024.0)
    );
    if env.dir.as_os_str().is_empty() {
        // external mode: nothing to clean up
    } else {
        let _ = std::fs::remove_dir_all(&env.dir);
    }
}

/// Hold N sessions to an external serve process for /proc sampling.
#[tokio::test]
#[ignore = "manual Phase 7a-3c measurement"]
async fn hold_sessions() {
    let (Ok(addr_raw), Ok(ca), Ok(cert)) = (
        std::env::var("SSTP_MEASURE_ADDR"),
        std::env::var("SSTP_MEASURE_CA"),
        std::env::var("SSTP_MEASURE_CERT"),
    ) else {
        println!("MEASURE_HOLD BLOCKED SSTP_MEASURE_ADDR/CA/CERT unset");
        return;
    };
    let addr: std::net::SocketAddr = addr_raw.parse().expect("SSTP_MEASURE_ADDR host:port");
    let env = common::Env {
        addr,
        ca: ca.into(),
        cert: cert.into(),
        dir: std::path::PathBuf::new(),
    };
    let n: usize = std::env::var("SSTP_MEASURE_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut users: Vec<(String, String)> = vec![("alice".into(), "clientPass".into())];
    for i in 2..=n {
        users.push((format!("user{i}"), format!("user{i}Pass")));
    }
    users.truncate(n.max(1));

    let mut held = Vec::new();
    for (user, pass) in &users {
        let (tls, ip) = handshake(&env, user, pass).await;
        println!("MEASURE_HOLD connected user={user} ip={ip}");
        held.push(tls);
    }
    println!("MEASURE_READY sessions={}", held.len());
    let _ = std::io::stdout().flush();
    // Hold until killed by the operator; dropping `held` closes sessions.
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
