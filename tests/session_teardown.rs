//! R07b: session teardown and whole-task ownership.
//!
//! Each test keeps the Tokio runtime alive after the session ends and verifies
//! that the session's resources were actually reclaimed (external OS socket
//! closed, virtual IP reservation released, same user can reconnect, server can
//! shut down and be awaited) rather than relying on the runtime dropping tasks.

mod common;

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{handshake, ipv4_udp_ext, open_external_tcp, ppp, read_ppp, send_data, setup, Client};
use sstp_usernet::sstp::{build_control, MessageType};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Notify;

fn egress_ip() -> Ipv4Addr {
    std::env::var("SSTP_TEST_EGRESS_IP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(Ipv4Addr::new(192, 168, 3, 230))
}

/// External TCP echo server that tracks the number of *active* connections and
/// notifies `closed` whenever one closes. Returns None (skip) if the egress IP
/// is unavailable.
async fn tcp_echo_counted(
    bind_ip: Ipv4Addr,
    active: Arc<AtomicUsize>,
    closed: Arc<Notify>,
) -> Option<u16> {
    let tl = TcpListener::bind((bind_ip, 0)).await.ok()?;
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            active.fetch_add(1, Ordering::SeqCst);
            let active2 = active.clone();
            let closed2 = closed.clone();
            tokio::spawn(async move {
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
                active2.fetch_sub(1, Ordering::SeqCst);
                closed2.notify_one();
            });
        }
    });
    Some(port)
}

/// Wait until `active` drops to zero, bounded.
async fn wait_active_zero(active: &AtomicUsize, closed: &Notify, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        while active.load(Ordering::SeqCst) != 0 {
            closed.notified().await;
        }
    })
    .await
    .is_ok()
}

async fn read_tcp_payload(tls: &mut Client, want: &[u8]) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..16 {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            let t = TcpPacket::new_checked(ip.payload()).unwrap();
            if t.payload() == want {
                return true;
            }
        }
    }
    false
}

async fn read_udp_payload(tls: &mut Client) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    for _ in 0..32 {
        let (_, r) = read_ppp(tls).await;
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            let u = UdpPacket::new_checked(ip.payload()).unwrap();
            return u.payload().to_vec();
        }
    }
    Vec::new()
}

/// External TCP held open, then SSTP CallDisconnect: the external OS socket must
/// close, the runtime stays alive, the same user reconnects, and the server can
/// be shut down and awaited.
#[tokio::test]
async fn tcp_open_then_disconnect_reclaims_all() {
    let bind_ip = egress_ip();
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return; // egress IP unavailable -> BLOCKED
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"hello").await;
    assert!(read_tcp_payload(&mut alice, b"hello").await, "no echo");
    assert_eq!(active.load(Ordering::SeqCst), 1, "one active conn");

    // Disconnect the SSTP session.
    let disc = build_control(MessageType::CallDisconnect, &[]).unwrap();
    alice.write_all(&disc).await.unwrap();
    alice.flush().await.unwrap();

    // The external OS socket must be closed by teardown (runtime still alive).
    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(4)).await,
        "external TCP socket not closed after disconnect"
    );
    // Runtime is alive: a fresh task still runs.
    assert_eq!(tokio::spawn(async { 7 }).await.unwrap(), 7);

    // Same user can reconnect (virtual IP reservation was released).
    let (_alice2, _ip_b) = handshake(&env, "alice", "clientPass").await;

    // Server shuts down and is awaited within the bound.
    tokio::time::timeout(Duration::from_secs(8), server.shutdown())
        .await
        .expect("server shutdown did not complete");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// SSTP CallAbort also tears the whole session down and closes the external
/// socket.
#[tokio::test]
async fn call_abort_reclaims_all() {
    let bind_ip = egress_ip();
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"abort-me").await;
    assert!(read_tcp_payload(&mut alice, b"abort-me").await);

    let abort = build_control(MessageType::CallAbort, &[]).unwrap();
    alice.write_all(&abort).await.unwrap();
    alice.flush().await.unwrap();

    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(4)).await,
        "external TCP socket not closed after abort"
    );
    let _ = handshake(&env, "alice", "clientPass").await;
    tokio::time::timeout(Duration::from_secs(8), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// TLS EOF (client drops the connection) tears the session down and closes the
/// external socket.
#[tokio::test]
async fn tls_eof_reclaims_all() {
    let bind_ip = egress_ip();
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"eof").await;
    assert!(read_tcp_payload(&mut alice, b"eof").await);

    // Abruptly drop the client (TLS EOF).
    drop(alice);

    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(4)).await,
        "external TCP socket not closed after TLS EOF"
    );
    let _ = handshake(&env, "alice", "clientPass").await;
    tokio::time::timeout(Duration::from_secs(8), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// UDP reply pending when the session disconnects: the pending flow is aborted,
/// and a new session (same user, same IP, same UDP 5-tuple) only ever sees its
/// own reply, never the stale one.
#[tokio::test]
async fn udp_pending_then_disconnect_no_stale_reply() {
    let bind_ip = egress_ip();
    let udp = match UdpSocket::bind((bind_ip, 0)).await {
        Ok(s) => s,
        Err(_) => return,
    };
    let port = udp.local_addr().unwrap().port();
    let received = Arc::new(AtomicUsize::new(0));
    let recv2 = received.clone();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = udp.recv_from(&mut b).await {
            recv2.fetch_add(1, Ordering::SeqCst);
            // Delay the reply past the teardown + reconnect window.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let _ = udp.send_to(&b[..n], f).await;
        }
    });

    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    send_data(
        &mut alice,
        &ppp(0x0021, &ipv4_udp_ext(ip_a, bind_ip, port, 64, b"pending")),
    )
    .await;
    // Wait until the server has received the datagram (flow now pending).
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while received.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(received.load(Ordering::SeqCst), 1);

    // Disconnect while the reply is still pending.
    let disc = build_control(MessageType::CallDisconnect, &[]).unwrap();
    alice.write_all(&disc).await.unwrap();
    alice.flush().await.unwrap();

    // Reconnect the same user; the new session must get only its own reply.
    let (mut alice2, ip_b) = handshake(&env, "alice", "clientPass").await;
    send_data(
        &mut alice2,
        &ppp(0x0021, &ipv4_udp_ext(ip_b, bind_ip, port, 64, b"fresh")),
    )
    .await;
    let got = read_udp_payload(&mut alice2).await;
    assert_eq!(got, b"fresh".to_vec(), "new session saw a stale/old reply");

    tokio::time::timeout(Duration::from_secs(8), server.shutdown())
        .await
        .expect("server shutdown timeout");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Server shutdown while a session holds an external TCP connection: shutdown
/// completes within the bound, the external socket is closed, and the runtime
/// is still usable afterwards.
#[tokio::test]
async fn server_shutdown_reclaims_session() {
    let bind_ip = egress_ip();
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"shutdown").await;
    assert!(read_tcp_payload(&mut alice, b"shutdown").await);
    assert_eq!(active.load(Ordering::SeqCst), 1);

    tokio::time::timeout(Duration::from_secs(8), server.shutdown())
        .await
        .expect("server shutdown did not complete in time");
    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(2)).await,
        "external socket not closed after server shutdown"
    );
    // Runtime still works after the server is gone.
    assert_eq!(tokio::spawn(async { 1 + 1 }).await.unwrap(), 2);
    let _ = std::fs::remove_dir_all(&env.dir);
}
