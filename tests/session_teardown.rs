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

use common::{
    handshake, ipv4_udp_ext, open_external_tcp, ppp, read_ppp, send_ctrl, send_data, setup,
    setup_max, Client,
};
use sstp_usernet::sstp::{build_control, MessageType};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Notify;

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
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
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
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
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
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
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
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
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
    assert_eq!(ip_a, ip_b, "same user must reuse the same virtual IP");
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
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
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

/// Multiple sessions held open, then server shutdown: every external socket is
/// closed, shutdown completes within the bound, and the runtime stays alive.
#[tokio::test]
async fn multiple_sessions_then_server_shutdown() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"a").await;
    assert!(read_tcp_payload(&mut alice, b"a").await);
    open_external_tcp(&mut bob, ip_b, bind_ip, port, b"b").await;
    assert!(read_tcp_payload(&mut bob, b"b").await);
    assert_eq!(active.load(Ordering::SeqCst), 2);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("server shutdown did not complete in time");
    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(3)).await,
        "not all external sockets closed after server shutdown"
    );
    assert_eq!(tokio::spawn(async { 3 }).await.unwrap(), 3);
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Shutdown must complete even when the server is at max_clients and a new
/// connection arrives during shutdown (no register/deregister deadlock).
#[tokio::test]
async fn shutdown_at_max_clients() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let Some(port) = tcp_echo_counted(bind_ip, active.clone(), closed.clone()).await else {
        return;
    };
    let cidr = format!("{bind_ip}/32");
    // max_clients = 2; fill it with two sessions.
    let (env, server) = setup_max(2, true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"a").await;
    assert!(read_tcp_payload(&mut alice, b"a").await);
    open_external_tcp(&mut bob, ip_b, bind_ip, port, b"b").await;
    assert!(read_tcp_payload(&mut bob, b"b").await);
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // A third connection is rejected (server at capacity) but must not block.
    let addr = env.addr;
    let extra = tokio::spawn(async move {
        if let Ok(mut s) = TcpStream::connect(addr).await {
            let mut b = [0u8; 8];
            let _ = tokio::time::timeout(Duration::from_millis(500), s.read(&mut b)).await;
        }
    });

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("shutdown blocked at max_clients");
    let _ = extra.await;
    assert!(
        wait_active_zero(&active, &closed, Duration::from_secs(3)).await,
        "external sockets not closed after shutdown at capacity"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// A connection attempt racing with shutdown must not hang shutdown; shutdown
/// still completes and the runtime stays alive.
#[tokio::test]
async fn new_connection_vs_shutdown_race() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    // Only need the egress IP present to exercise the real accept path.
    if TcpListener::bind((bind_ip, 0)).await.is_err() {
        return;
    }
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let addr = env.addr;
    let shutdown = tokio::spawn(async move { server.shutdown().await });
    // Hammer connect while shutdown proceeds.
    let mut hs = Vec::new();
    for _ in 0..10 {
        hs.push(tokio::spawn(async move {
            let _ = TcpStream::connect(addr).await;
        }));
    }
    for h in hs {
        let _ = h.await;
    }
    tokio::time::timeout(Duration::from_secs(9), shutdown)
        .await
        .expect("shutdown hung on connect race")
        .unwrap();
    assert_eq!(tokio::spawn(async { 5 }).await.unwrap(), 5);
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// After the NAT is stopped (server shutdown), no new external socket is
/// created: the external server sees no further connections.
#[tokio::test]
async fn nat_stopped_no_new_external_socket() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(Notify::new());
    let accepts = Arc::new(AtomicUsize::new(0));
    // Inline echo server that also counts total accepts.
    let tl = match TcpListener::bind((bind_ip, 0)).await {
        Ok(t) => t,
        Err(_) => return,
    };
    let port = tl.local_addr().unwrap().port();
    {
        let active = active.clone();
        let closed = closed.clone();
        let accepts = accepts.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = match tl.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                accepts.fetch_add(1, Ordering::SeqCst);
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
    }
    let cidr = format!("{bind_ip}/32");
    let (env, server) = setup(true, &[cidr.as_str()]).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    open_external_tcp(&mut alice, ip_a, bind_ip, port, b"x").await;
    assert!(read_tcp_payload(&mut alice, b"x").await);
    assert_eq!(accepts.load(Ordering::SeqCst), 1);

    tokio::time::timeout(Duration::from_secs(9), server.shutdown())
        .await
        .expect("shutdown timeout");
    assert!(wait_active_zero(&active, &closed, Duration::from_secs(3)).await);
    let after = accepts.load(Ordering::SeqCst);
    // Give any (incorrect) late relay a chance to fire, then re-check.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        after,
        "no new external socket after NAT stop"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Count open file descriptors in a `/proc/<pid>/fd`-style directory.
///
/// Returns `Err` instead of `0` on any read failure so a measurement
/// outage cannot be mistaken for "no descriptors open" (which could turn a
/// leak into a false PASS).
fn open_fd_count_from(dir: &std::path::Path) -> std::io::Result<usize> {
    Ok(std::fs::read_dir(dir)?.count())
}

/// Count open file descriptors for this process (Linux /proc).
#[cfg(target_os = "linux")]
fn open_fd_count() -> std::io::Result<usize> {
    open_fd_count_from(std::path::Path::new("/proc/self/fd"))
}

/// Parse VmRSS (kB) from `/proc/self/status` content.
fn read_rss_kb_from(status: &str) -> Option<u64> {
    status
        .lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
}

/// Read RSS (resident set size) in kilobytes from /proc/self/status (Linux).
///
/// Fails (does not return 0) when the file or the `VmRSS:` value is missing.
#[cfg(target_os = "linux")]
fn read_rss_kb() -> std::io::Result<u64> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    read_rss_kb_from(&status).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "VmRSS missing/unparseable in /proc/self/status",
        )
    })
}

// Linux-only: /proc-based FD/RSS measurement. Non-Linux skips this test
// explicitly (it is not a PASS and does not claim resource coverage).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn repeated_reconnect_does_not_leak_fds_or_ips() {
    // Repeatedly connect and tear down; file descriptors (sockets) and the
    // virtual IP must be reclaimed each time (no leak), and the server must
    // survive. Uses a real TCP/TLS/SSTP/PPP session per cycle.
    let (env, handle) = setup(false, &[]).await;
    // Warm up once so one-time allocations are not counted.
    {
        let (tls, _ip) = handshake(&env, "alice", "clientPass").await;
        drop(tls);
    }
    let baseline_fd = open_fd_count().expect("/proc/self/fd must be readable for the FD leak test");
    let baseline_rss =
        read_rss_kb().expect("/proc/self/status VmRSS must be readable for the RSS leak test");
    assert!(
        baseline_fd > 0,
        "baseline FD count should be positive, got {baseline_fd}"
    );
    assert!(
        baseline_rss > 0,
        "baseline RSS should be positive, got {baseline_rss} KB"
    );
    let mut last_ip = None;
    for i in 0..120 {
        let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
        // Same user, single connection: the dynamic IP must be reused.
        if let Some(prev) = last_ip {
            assert_eq!(ip, prev, "cycle {i}: virtual IP must be reused");
        }
        last_ip = Some(ip);
        // Normal disconnect and wait for the server to close.
        send_ctrl(&mut tls, MessageType::CallDisconnect, &[]).await;
        let _ = common::try_read_ctrl(&mut tls, 3).await;
        drop(tls);
    }
    // Allow a small delta for unrelated runtime fds, but no per-cycle growth.
    let after_fd = open_fd_count().expect("/proc/self/fd must be readable for the FD leak test");
    let after_rss =
        read_rss_kb().expect("/proc/self/status VmRSS must be readable for the RSS leak test");
    assert!(
        after_fd > 0,
        "after FD count should be positive, got {after_fd}"
    );
    assert!(
        after_rss > 0,
        "after RSS should be positive, got {after_rss} KB"
    );
    eprintln!(
        "resource_leak: baseline_fd={baseline_fd} after_fd={after_fd} baseline_rss_kb={baseline_rss} after_rss_kb={after_rss}"
    );
    assert!(
        after_fd <= baseline_fd + 4,
        "fd leak: baseline {baseline_fd}, after {after_fd}"
    );
    // RSS growth should be bounded (no per-cycle leak). Allow up to 4MB growth.
    assert!(
        after_rss <= baseline_rss + 4096,
        "rss leak: baseline {baseline_rss} KB, after {after_rss} KB"
    );
    // Server still alive: a new connection succeeds.
    let (_tls, _ip) = handshake(&env, "alice", "clientPass").await;
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    /// The FD helper must fail rather than report zero when /proc is unreadable.
    #[test]
    fn fd_counter_is_fail_closed_on_missing_path() {
        assert!(open_fd_count_from(std::path::Path::new("/nonexistent/fd")).is_err());
    }

    /// The RSS parser must fail rather than report zero when VmRSS is absent.
    #[test]
    fn rss_parser_is_fail_closed_on_missing_value() {
        assert!(read_rss_kb_from("Name: t\nVmSize: 1 kB\n").is_none());
        assert!(read_rss_kb_from("VmRSS: not-a-number kB").is_none());
        assert_eq!(read_rss_kb_from("VmRSS: 12345 kB"), Some(12345));
    }
}
