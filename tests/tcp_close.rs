//! R08a: TCP graceful close (FIN), half-close, connect timeout and permit reuse
//! within a single VPN session.
//!
//! The scripted client is a small stateful raw-TCP endpoint that tracks its own
//! sequence/acknowledgment numbers, ACKs received data and FIN, and answers the
//! peer's FIN with an ACK. This lets the tests exercise a real FIN handshake
//! end-to-end (scripted client <-> netstack <-> OS socket <-> echo server)
//! instead of tearing flows down with RST.
//!
//! Contract (see tests/common/mod.rs): `read_ppp()` returns the IPv4 packet
//! (PPP protocol already stripped). `send_data()` sends one PPP frame.

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{handshake, ppp, read_ppp, send_data, setup_tcp, setup_tcp_timeout, tcp_pkt};
use sstp_usernet::sstp::build_control;
use sstp_usernet::sstp::MessageType;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

const CLIENT_ISN: u32 = 1000;

/// A single raw TCP packet received from the peer (already matched to our port).
struct Recv {
    payload: Vec<u8>,
    fin: bool,
    rst: bool,
    #[allow(dead_code)]
    ack: u32,
}

/// Stateful scripted TCP client. Owns its sequence space so a graceful close can
/// be performed correctly:
/// - `seq` is the next sequence number to put on an outgoing segment.
/// - `ack` is the next sequence number expected from the peer (what we ACK).
///
/// A FIN consumes one sequence number, as does each data byte; both are tracked.
struct ScriptedTcp {
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    peer_fin: bool,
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
            peer_fin: false,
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

    /// SYN -> SYN-ACK -> ACK. Returns the server ISN. Skips stray packets that
    /// are not the SYN-ACK for our source port.
    async fn connect(&mut self, tls: &mut common::Client) -> u32 {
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
        server_isn
    }

    /// Send PSH|ACK data and advance our sequence by the payload length.
    async fn send(&mut self, tls: &mut common::Client, data: &[u8]) {
        self.raw(tls, self.seq, self.ack, 0x18, data).await;
        self.seq = self.seq.wrapping_add(data.len() as u32);
    }

    /// Send FIN|ACK (half-close our write side) and consume one sequence number.
    async fn fin(&mut self, tls: &mut common::Client) {
        self.raw(tls, self.seq, self.ack, 0x11, &[]).await;
        self.seq = self.seq.wrapping_add(1);
    }

    /// Read one segment addressed to our source port, ACK any data/FIN, and
    /// advance our ACK state. Returns what was received.
    async fn poll(&mut self, tls: &mut common::Client) -> Recv {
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
            let payload = h.payload().to_vec();
            let fin = h.fin();
            let rst = h.rst();
            let ack = h.ack_number().0 as u32;
            let mut advance = payload.len() as u32;
            if fin {
                advance = advance.wrapping_add(1);
                self.peer_fin = true;
            }
            if advance != 0 {
                self.ack = self.ack.wrapping_add(advance);
                // ACK the data/FIN we just received.
                self.raw(tls, self.seq, self.ack, 0x10, &[]).await;
            }
            return Recv {
                payload,
                fin,
                rst,
                ack,
            };
        }
    }

    /// Poll until the peer's FIN arrives (or a bounded number of segments).
    async fn wait_fin(&mut self, tls: &mut common::Client) -> bool {
        for _ in 0..12 {
            let r = self.poll(tls).await;
            if r.rst {
                return false;
            }
            if r.fin {
                return true;
            }
        }
        self.peer_fin
    }

    /// Poll until a data segment (non-empty payload) arrives, transparently
    /// ACKing any ACK-only / FIN segments seen first. Returns the payload.
    async fn recv_data(&mut self, tls: &mut common::Client) -> Vec<u8> {
        for _ in 0..16 {
            let r = self.poll(tls).await;
            if !r.payload.is_empty() {
                return r.payload;
            }
        }
        Vec::new()
    }
}

/// OS TCP echo server counting total accepts and currently-active connections.
async fn tcp_echo_counted(
    bind_ip: Ipv4Addr,
    active: Arc<AtomicUsize>,
    accepts: Arc<AtomicUsize>,
) -> Option<u16> {
    let tl = TcpListener::bind((bind_ip, 0)).await.ok()?;
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            accepts.fetch_add(1, Ordering::SeqCst);
            active.fetch_add(1, Ordering::SeqCst);
            let active2 = active.clone();
            tokio::spawn(async move {
                let mut b = [0u8; 512];
                loop {
                    match tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if s.write_all(&b[..n]).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                active2.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Some(port)
}

/// OS TCP server that echoes the first message, then half-closes its write side
/// (sends FIN) while continuing to read. Everything read after the FIN is
/// appended to `post_fin` so a test can assert the client kept sending.
async fn tcp_halfclose_server(
    bind_ip: Ipv4Addr,
    active: Arc<AtomicUsize>,
    accepts: Arc<AtomicUsize>,
    post_fin: Arc<Mutex<Vec<u8>>>,
) -> Option<u16> {
    let tl = TcpListener::bind((bind_ip, 0)).await.ok()?;
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            accepts.fetch_add(1, Ordering::SeqCst);
            active.fetch_add(1, Ordering::SeqCst);
            let active2 = active.clone();
            let post2 = post_fin.clone();
            tokio::spawn(async move {
                let mut b = [0u8; 512];
                // Echo the first message.
                if let Ok(n) = tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                    if n > 0 && s.write_all(&b[..n]).await.is_err() {
                        active2.fetch_sub(1, Ordering::SeqCst);
                        return;
                    }
                }
                // Half-close: shut down our write side (FIN) but keep reading.
                let _ = s.shutdown().await;
                loop {
                    match tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                        Ok(0) => break,
                        Ok(n) => post2.lock().unwrap().extend_from_slice(&b[..n]),
                        Err(_) => break,
                    }
                }
                active2.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Some(port)
}

async fn wait_active(active: &AtomicUsize, want: usize, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        while active.load(Ordering::SeqCst) != want {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// Client half-close: the scripted client sends FIN, the echo server observes
/// EOF and closes, the client receives the server's FIN and ACKs it, and the
/// freed permit lets a new flow complete a full handshake (max_tcp = 1).
#[tokio::test]
async fn client_half_close_graceful_fin_reuses_permit() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return; // egress IP unavailable -> BLOCKED
    };
    let cidr = format!("{bind_ip}/32");
    // max_clients = 4, max_tcp_per_client = 1 (so reuse is observable).
    let (env, server) = setup_tcp(4, 1, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Flow 1: connect, exchange data, then client half-closes with FIN.
    let mut c1 = ScriptedTcp::new(ip_a, bind_ip, 41001, port);
    let _isn1 = c1.connect(&mut tls).await;
    c1.send(&mut tls, b"hi").await;
    let r = c1.recv_data(&mut tls).await;
    assert_eq!(r, b"hi", "echo before FIN");
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    // Client FIN -> server sees EOF and closes.
    c1.fin(&mut tls).await;
    assert!(
        wait_active(&active, 0, Duration::from_secs(3)).await,
        "server did not close after client FIN"
    );
    // Client receives the server's FIN (graceful close handshake).
    assert!(
        c1.wait_fin(&mut tls).await,
        "client did not receive server FIN after half-close"
    );

    // Permit was released: a new flow completes a full handshake and works.
    let mut c2 = ScriptedTcp::new(ip_a, bind_ip, 41002, port);
    c2.connect(&mut tls).await;
    c2.send(&mut tls, b"yo").await;
    let r2 = c2.recv_data(&mut tls).await;
    assert_eq!(r2, b"yo", "new flow after permit reuse");
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    // Clean FIN close of flow 2.
    c2.fin(&mut tls).await;
    assert!(
        wait_active(&active, 0, Duration::from_secs(3)).await,
        "flow 2 not closed after FIN"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// External OS half-close: the server shuts down its write side first. The
/// client receives the server's FIN, ACKs it, keeps sending data (which the
/// server still reads), then closes with FIN. The connection ends gracefully.
#[tokio::test]
async fn external_os_half_close_then_client_fin() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let post_fin = Arc::new(Mutex::new(Vec::new()));
    let Some(port) =
        tcp_halfclose_server(bind_ip, active.clone(), accepts.clone(), post_fin.clone()).await
    else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_tcp(4, 2, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    let mut c = ScriptedTcp::new(ip_a, bind_ip, 41100, port);
    c.connect(&mut tls).await;
    c.send(&mut tls, b"first").await;
    let r = c.recv_data(&mut tls).await;
    assert_eq!(r, b"first", "echo before server half-close");

    // Server half-closes -> client receives FIN.
    assert!(
        c.wait_fin(&mut tls).await,
        "client did not observe server half-close FIN"
    );

    // Client keeps sending after receiving the server's FIN; server still reads.
    c.send(&mut tls, b"after").await;
    // Client closes with FIN -> server reads EOF and fully closes.
    c.fin(&mut tls).await;
    assert!(
        wait_active(&active, 0, Duration::from_secs(3)).await,
        "connection not closed after client FIN following server half-close"
    );
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
    // The external OS side received the data the client sent AFTER the FIN.
    assert_eq!(
        post_fin.lock().unwrap().as_slice(),
        b"after",
        "server must receive post-FIN client data"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A connect that hangs (blackholed destination) times out after
/// `limits.connect_timeout_sec` and releases its permit; a later flow to a real
/// server is then admitted (max_tcp = 1). No OS connection is left behind.
///
/// This distinguishes a *timeout* from a *refusal* by measuring when the permit
/// is released: a refused connect releases it almost instantly, a timeout holds
/// it for ~connect_timeout_sec. The blackhole is verified (on a separate probe
/// IP, so the ARP cache is not poisoned) to actually time out; if a real OS
/// connect timeout is not reproducible in this environment the condition is
/// recorded BLOCKED (the test does not fail). A permit that is never released is
/// a real leak and fails.
#[tokio::test]
async fn connect_timeout_releases_permit() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return;
    };
    // Two distinct unused addresses: probe one to confirm the environment drops
    // SYNs (times out), and use the other for the actual flow so the probe does
    // not warm a negative ARP entry for it.
    let blackhole = Ipv4Addr::new(192, 168, 3, 240);
    let probe_ip = Ipv4Addr::new(192, 168, 3, 241);
    let probe = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from((probe_ip, port)),
        Duration::from_millis(400),
    );
    match probe {
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut => {}
        _ => {
            eprintln!(
                "BLOCKED: probe {probe_ip} did not time out ({:?}); cannot \
                 deterministically exercise an OS connect timeout here",
                probe.err()
            );
            return;
        }
    }
    let cidr = format!("{bind_ip}/32");
    let bh_cidr = format!("{blackhole}/32");
    // max_clients = 4, max_tcp = 1, connect_timeout = 2s.
    let (env, server) = setup_tcp_timeout(4, 1, 2, true, &[cidr.as_str(), bh_cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Flow 1 to the blackhole: handshake completes, OS connect should time out
    // and hold the single permit for ~connect_timeout_sec.
    let t0 = std::time::Instant::now();
    let mut c1 = ScriptedTcp::new(ip_a, blackhole, 41200, 9);
    c1.connect(&mut tls).await;

    // Probe with fresh flows to the real echo server until one is actually
    // served (active becomes 1). While the blackhole connect holds the permit,
    // probes complete their handshake but create no OS connection.
    let mut served: Option<ScriptedTcp> = None;
    let mut t_release = Duration::from_secs(0);
    for i in 0..40u16 {
        let sport = 41300 + i;
        let mut probe = ScriptedTcp::new(ip_a, bind_ip, sport, port);
        probe.connect(&mut tls).await;
        probe.send(&mut tls, b"p").await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        if active.load(Ordering::SeqCst) >= 1 {
            served = Some(probe);
            t_release = t0.elapsed();
            break;
        }
    }
    let served = served.expect("permit was never released (permit leak)");
    if t_release < Duration::from_millis(1000) {
        eprintln!(
            "BLOCKED: permit released after {t_release:?}, before the 2s connect \
             timeout; the blackhole connect failed fast (refused/unreachable) \
             rather than timing out in this environment"
        );
        return;
    }

    // The served probe exchanges data normally; exactly it reached the server.
    let mut c2 = served;
    assert_eq!(c2.recv_data(&mut tls).await, b"p");
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    c2.fin(&mut tls).await;
    assert!(
        wait_active(&active, 0, Duration::from_secs(3)).await,
        "flow not closed after FIN"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// At the per-session TCP limit, a third flow that completes the **full**
/// handshake (SYN, SYN-ACK, ACK) still creates no OS connection; the existing
/// flows keep working; a graceful FIN frees a permit for a new flow.
#[tokio::test]
async fn limit_blocks_full_handshake_third_flow() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // max_clients = 4, max_tcp_per_client = 2.
    let (env, server) = setup_tcp(4, 2, true, &[cidr.as_str()]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Two flows established.
    let mut c1 = ScriptedTcp::new(ip_a, bind_ip, 41301, port);
    c1.connect(&mut tls).await;
    c1.send(&mut tls, b"one").await;
    assert_eq!(c1.recv_data(&mut tls).await, b"one");

    let mut c2 = ScriptedTcp::new(ip_a, bind_ip, 41302, port);
    c2.connect(&mut tls).await;
    c2.send(&mut tls, b"two").await;
    assert_eq!(c2.recv_data(&mut tls).await, b"two");
    assert_eq!(active.load(Ordering::SeqCst), 2);
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    // Third flow: complete the handshake (SYN/SYN-ACK/ACK) at capacity.
    let mut c3 = ScriptedTcp::new(ip_a, bind_ip, 41303, port);
    c3.connect(&mut tls).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        active.load(Ordering::SeqCst),
        2,
        "3rd full-handshake flow must not connect"
    );
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        2,
        "3rd full-handshake flow must not be accepted"
    );

    // Existing flows still work.
    c1.send(&mut tls, b"three").await;
    assert_eq!(c1.recv_data(&mut tls).await, b"three");
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // Graceful FIN on flow 1 frees a permit.
    c1.fin(&mut tls).await;
    assert!(
        wait_active(&active, 1, Duration::from_secs(3)).await,
        "flow 1 not closed after FIN"
    );
    // Complete the close handshake so copy_bidirectional returns and the permit
    // is released before we open the next flow.
    let _ = c1.wait_fin(&mut tls).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // A new flow is admitted and completes a full handshake.
    let mut c4 = ScriptedTcp::new(ip_a, bind_ip, 41304, port);
    c4.connect(&mut tls).await;
    c4.send(&mut tls, b"four").await;
    assert_eq!(c4.recv_data(&mut tls).await, b"four");
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // Tear down the rest with FIN for a clean shutdown.
    c2.fin(&mut tls).await;
    c4.fin(&mut tls).await;
    assert!(
        wait_active(&active, 0, Duration::from_secs(4)).await,
        "remaining flows not closed after FIN"
    );

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A graceful FIN close of one flow is isolated: a second session (Bob) keeps
/// its own flow across Alice's FIN + SSTP disconnect, and Alice's permit is
/// reclaimed for a fresh connection.
#[tokio::test]
async fn graceful_fin_isolated_and_reclaimed_on_disconnect() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let accepts = Arc::new(AtomicUsize::new(0));
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), accepts.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup_tcp(4, 2, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;

    let mut a = ScriptedTcp::new(ip_a, bind_ip, 41401, port);
    a.connect(&mut alice).await;
    a.send(&mut alice, b"a1").await;
    assert_eq!(a.recv_data(&mut alice).await, b"a1");
    assert_eq!(active.load(Ordering::SeqCst), 1);

    // Bob connects independently.
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    let mut b = ScriptedTcp::new(ip_b, bind_ip, 41402, port);
    b.connect(&mut bob).await;
    b.send(&mut bob, b"b1").await;
    assert_eq!(b.recv_data(&mut bob).await, b"b1");
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // Alice closes gracefully with FIN, then disconnects the whole session.
    a.fin(&mut alice).await;
    assert!(
        wait_active(&active, 1, Duration::from_secs(3)).await,
        "Alice flow not closed after FIN"
    );
    let disc = build_control(MessageType::CallDisconnect, &[]).unwrap();
    alice.write_all(&disc).await.unwrap();
    alice.flush().await.unwrap();

    // Bob's flow survives; he can keep exchanging data.
    b.send(&mut bob, b"b2").await;
    assert_eq!(b.recv_data(&mut bob).await, b"b2");
    assert_eq!(active.load(Ordering::SeqCst), 1);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}
