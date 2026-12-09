//! Regression tests for the bulk-transfer session disconnect
//! (production journal: `reason=writer queue full` on every Windows
//! session during active transfers; see
//! docs/INVESTIGATION_BULK_TRANSFER_DISCONNECT.md).
//!
//! 1. `writer_queue_saturation_must_not_tear_down_session`: a slow
//!    server->client consumer must apply backpressure, not session
//!    teardown; after congestion clears the SAME session must actually
//!    carry traffic again (ICMP Echo reply), not merely lack EOF.
//! 2. `gateway_local_tcp_bulk_transfer_integrity`: continuous TCP
//!    transfer through the GatewayLocal relay with byte-stream integrity
//!    verification, then session liveness on the same connection.
//!
//! The restored pre-existing stress test remains in
//! `tests/gateway_stress.rs`.

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{handshake, handshake_rcvbuf, ipv4_udp_ext_sport, ppp, send_data};
use tokio::io::AsyncReadExt;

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

/// Wait (discarding unrelated frames) for an ICMP Echo Reply with `ident`.
async fn wait_icmp_reply(alice: &mut common::Client, ident: u16) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
    for _ in 0..500 {
        let Some((_, r)) = common::try_read_ppp(alice, 2).await else {
            return false;
        };
        let Ok(ip) = Ipv4Packet::new_checked(&r) else {
            continue;
        };
        if ip.next_header() != IpProtocol::Icmp {
            continue;
        }
        if let Ok(ic) = netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ip.payload()) {
            if ic.echo_ident() == ident
                && ic.msg_type() == netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoReply
            {
                return true;
            }
        }
    }
    false
}

#[tokio::test]
async fn writer_queue_saturation_must_not_tear_down_session() {
    let (env, server) = common::setup(true, &[]).await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    let (alice, ip_a) = handshake_rcvbuf(&env, "alice", "clientPass", 4096).await;

    // Slow-consumer reader: owns Alice's stream, discards plaintext much
    // slower than the producer rate while throttling is on. It runs on a
    // dedicated blocking thread with its own runtime: on the shared test
    // runtime, Bob's tight producer loop can starve the reader's timers
    // for >10s, which would (correctly) trip the writer's flush deadline
    // and mask the behaviour under test. A slow-but-progressing consumer
    // is the production condition being modelled.
    let stop_throttle = Arc::new(AtomicBool::new(false));
    let reader = {
        let stop_throttle = stop_throttle.clone();
        tokio::task::spawn_blocking(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("reader runtime");
            rt.block_on(async move {
                let mut alice = alice;
                let mut buf = [0u8; 16384];
                let mut drained: u64 = 0;
                loop {
                    match tokio::time::timeout(Duration::from_millis(500), alice.read(&mut buf))
                        .await
                    {
                        Ok(Ok(0)) | Ok(Err(_)) => return (true, drained, alice),
                        Ok(Ok(n)) => {
                            drained += n as u64;
                            if !stop_throttle.load(Ordering::Relaxed) {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                        Err(_) => {
                            if stop_throttle.load(Ordering::Relaxed) {
                                match tokio::time::timeout(
                                    Duration::from_millis(500),
                                    alice.read(&mut buf),
                                )
                                .await
                                {
                                    Ok(Ok(0)) | Ok(Err(_)) => return (true, drained, alice),
                                    Ok(Ok(n)) => {
                                        drained += n as u64;
                                        continue;
                                    }
                                    Err(_) => return (false, drained, alice),
                                }
                            }
                        }
                    }
                }
            })
        })
    };

    // Bob pipelines a continuous ~53 MB UDP burst to Alice (1300 B payload
    // -> 1328 B IPv4 total, within the tunnel MRU of 1400).
    let payload = vec![0xA5u8; 1300];
    for _ in 0..40000u32 {
        let pkt = ipv4_udp_ext_sport(ip_b, ip_a, 4000, 5000, 64, &payload);
        send_data(&mut bob, &ppp(0x0021, &pkt)).await;
    }

    // Let congestion clear, then drain at full speed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    stop_throttle.store(true, Ordering::Relaxed);
    let (eof, drained, mut alice) = tokio::time::timeout(Duration::from_secs(20), reader)
        .await
        .expect("reader task timeout")
        .expect("reader task panicked");

    // The same session must actually work again (not merely lack EOF):
    // ICMP Echo to the virtual gateway must be answered.
    let resumed = if eof {
        false
    } else {
        let server_ip = Ipv4Addr::new(10, 100, 0, 1);
        let req = ipv4_icmp(ip_a, server_ip, 0x4242, 7, 64);
        send_data(&mut alice, &ppp(0x0021, &req)).await;
        wait_icmp_reply(&mut alice, 0x4242).await
    };

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);

    assert!(
        !eof,
        "SESSION TORN DOWN by writer-queue saturation: Alice's stream hit EOF \
         after draining {drained} bytes during a server->client burst. \
         A temporarily full writer queue must not end the SSTP session \
         (production log: reason=writer queue full)"
    );
    assert!(
        resumed,
        "session did not resume communication after congestion cleared \
         (drained={drained} bytes): same-session ICMP Echo got no reply"
    );
}

// ---------------------------------------------------------------------
// GatewayLocal TCP continuous transfer with data-integrity verification.
// ---------------------------------------------------------------------

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

async fn setup_gateway_tcp(tcp_port: u16) -> (common::Env, ServerHandle) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-wb-gw-{}-{}", std::process::id(), id));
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
    let patched = cfg_text.replace("tcp_ports = []", &format!("tcp_ports = [{tcp_port}]"));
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

async fn spawn_tcp_echo_big() -> u16 {
    let tl = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = tl.accept().await {
            let mut b = vec![0u8; 65536];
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

fn pattern_byte(offset: u64) -> u8 {
    ((offset.wrapping_mul(31).wrapping_add(7)) % 256) as u8
}

#[tokio::test]
async fn gateway_local_tcp_bulk_transfer_integrity() {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};

    let tport = spawn_tcp_echo_big().await;
    let (env, server) = setup_gateway_tcp(tport).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    let sport = 40000u16;
    let isn = 1000u32;

    // SYN -> SYN-ACK -> ACK (GatewayLocal relay to 127.0.0.1:tport).
    send_data(
        &mut alice,
        &ppp(
            0x0021,
            &common::tcp_pkt(ip_a, server_ip, sport, tport, isn, 0, 0x02, &[]),
        ),
    )
    .await;
    let mut server_isn = None;
    for _ in 0..16 {
        let Some((_, r)) = common::try_read_ppp(&mut alice, 3).await else {
            break;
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
    let server_isn = server_isn.expect("expected SYN-ACK via GatewayLocal");
    let mut client_seq = isn + 1;
    let mut ack_next = server_isn + 1;
    send_data(
        &mut alice,
        &ppp(
            0x0021,
            &common::tcp_pkt(
                ip_a,
                server_ip,
                sport,
                tport,
                client_seq,
                ack_next,
                0x10,
                &[],
            ),
        ),
    )
    .await;

    // Continuous transfer: keep up to 8 chunks in flight, ACK every echoed
    // segment, verify the echoed byte stream equals the sent pattern.
    let total: u64 = 2_000_000;
    let chunk: u64 = 1000;
    let mut sent: u64 = 0;
    let mut echoed: u64 = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    while echoed < total {
        assert!(
            tokio::time::Instant::now() < deadline,
            "gateway bulk transfer timed out (sent={sent} echoed={echoed} of {total})"
        );
        while sent < total && sent - echoed < 8 * chunk {
            let n = chunk.min(total - sent) as usize;
            let mut data = vec![0u8; n];
            for (i, b) in data.iter_mut().enumerate() {
                *b = pattern_byte(sent + i as u64);
            }
            send_data(
                &mut alice,
                &ppp(
                    0x0021,
                    &common::tcp_pkt(
                        ip_a, server_ip, sport, tport, client_seq, ack_next, 0x18, &data,
                    ),
                ),
            )
            .await;
            client_seq += n as u32;
            sent += n as u64;
        }
        let Some((_, r)) = common::try_read_ppp(&mut alice, 5).await else {
            panic!("gateway bulk transfer stalled (sent={sent} echoed={echoed} of {total})");
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() != IpProtocol::Tcp {
            continue;
        }
        let h = TcpPacket::new_checked(ip.payload()).unwrap();
        if h.dst_port() != sport {
            continue;
        }
        let payload = h.payload();
        if !payload.is_empty() {
            for (i, b) in payload.iter().enumerate() {
                assert_eq!(
                    *b,
                    pattern_byte(echoed + i as u64),
                    "echoed byte mismatch at stream offset {}",
                    echoed + i as u64
                );
            }
            echoed += payload.len() as u64;
            ack_next = (h.seq_number().0 as u32).wrapping_add(payload.len() as u32);
            // ACK the echoed segment so the server window keeps sliding.
            send_data(
                &mut alice,
                &ppp(
                    0x0021,
                    &common::tcp_pkt(
                        ip_a,
                        server_ip,
                        sport,
                        tport,
                        client_seq,
                        ack_next,
                        0x10,
                        &[],
                    ),
                ),
            )
            .await;
        }
    }
    assert_eq!(echoed, total, "all echoed bytes verified");

    // Same session still alive afterwards.
    let req = ipv4_icmp(ip_a, server_ip, 0x5151, 3, 64);
    send_data(&mut alice, &ppp(0x0021, &req)).await;
    assert!(
        wait_icmp_reply(&mut alice, 0x5151).await,
        "session must remain alive after GatewayLocal bulk transfer"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
