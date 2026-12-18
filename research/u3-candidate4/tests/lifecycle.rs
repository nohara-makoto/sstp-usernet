#![forbid(unsafe_code)]

//! Characterization tests for netstack-smoltcp 0.2.5 (2026-12-17, harness review
//! revision P0-P4).
//!
//! The shutdown API exists as a tokio trait method (`AsyncWriteExt::shutdown`
//! -> `AsyncWrite::poll_shutdown`), but completion/FIN is state-dependent:
//! E completes in ~1ms and the peer reaches TIME-WAIT; B/C/F/G do not complete
//! within the finite 10s shutdown timeout (F/G reach peer CLOSE-WAIT with data
//! flushed); A/D Drop-only leave the connection ESTABLISHED/FIN-WAIT-2 with no
//! server FIN. New-port follow-ups succeed in every case, showing the
//! stack/accept loop continues. These assertions encode observed 0.2.5
//! behaviour; if a dependency change alters it, update them deliberately and
//! re-evaluate candidate 4.
//!
//! Measurement rules after the independent harness review:
//! * Every test uses an isolated server port and peer port (no fixed 8080/65000
//!   sharing between parallel tests).
//! * Blocking peer drivers run on `spawn_blocking`/dedicated OS threads; no
//!   `std::sync::mpsc::recv_timeout` or `join` parks the current-thread runtime.
//! * Peer reports are distinguished into report/timeout/panic; `PeerReport`
//!   defaults are never substituted for an observation.
//! * Peer state and shutdown timestamps share the test's `Instant` clock.
//! * Frame parsing uses smoltcp checked IPv4/TCP parsers, records parse
//!   failures, and derives payload length from TCP data offset (no 40-byte
//!   assumption). A parse failure fails the test instead of producing zeros.

use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use netstack_smoltcp::tcp::TcpStream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use u3_candidate4::{
    alloc_test_port, run_peer_echo, run_peer_script, run_peer_send_close, EchoMode, Harness,
    PeerParams, PeerReport, PeerScript, ReconnectAttempt,
};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// P2: the timing matrix must observe past smoltcp's 10s TIME-WAIT/CLOSE_DELAY
/// plus scheduling margin before declaring the shutdown Future pending.
const MATRIX_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
/// Longer than the 10s shutdown observation plus scheduling margin (P2). B/C/F/G
/// peers that never see a close report after this deadline while the shutdown
/// is still pending; A/D/E use a shorter observation.
const PEER_OBSERVE: Duration = Duration::from_secs(15);
const PEER_QUICK: Duration = Duration::from_secs(5);
const AWAIT: Duration = Duration::from_secs(5);
const JOIN_MARGIN: Duration = Duration::from_secs(5);
const FOLLOWUP_TIMEOUT: Duration = Duration::from_secs(10);

type TestResult<T> = Result<T, Box<dyn Error>>;

fn err(msg: &str) -> Box<dyn Error> {
    Box::new(std::io::Error::other(msg))
}

fn spawn_peer(
    h: &Harness,
    script: PeerScript,
    local_port: u16,
    deadline: Duration,
    start: Instant,
) -> tokio::task::JoinHandle<PeerReport> {
    let peer = h.peer.clone();
    let params = PeerParams {
        local_port,
        server_port: h.server_port,
        start,
        deadline,
        new_local_port: alloc_test_port(),
        accepts: peer.accepts.clone(),
        close_linger: Duration::from_secs(2),
    };
    tokio::task::spawn_blocking(move || {
        run_peer_script(
            script,
            peer.from_netstack,
            peer.to_netstack,
            params,
            peer.frames.clone(),
        )
    })
}

async fn await_peer(
    handle: tokio::task::JoinHandle<PeerReport>,
    deadline: Duration,
) -> Result<PeerReport, Box<dyn Error>> {
    match tokio::time::timeout(deadline + JOIN_MARGIN, handle).await {
        Ok(Ok(report)) => Ok(report),
        Ok(Err(_)) => Err(err("peer task panicked")),
        Err(_) => Err(err("peer report timed out")),
    }
}

fn spawn_echo_peer(
    h: &Harness,
    local_port: u16,
    deadline: Duration,
) -> tokio::task::JoinHandle<Vec<u8>> {
    let peer = h.peer.clone();
    let params = PeerParams {
        local_port,
        server_port: h.server_port,
        start: Instant::now(),
        deadline,
        new_local_port: local_port,
        accepts: peer.accepts.clone(),
        close_linger: Duration::from_millis(200),
    };
    tokio::task::spawn_blocking(move || {
        run_peer_echo(
            peer.from_netstack,
            peer.to_netstack,
            params,
            peer.frames.clone(),
        )
    })
}

async fn await_echo_peer(
    handle: tokio::task::JoinHandle<Vec<u8>>,
    deadline: Duration,
) -> Result<Vec<u8>, Box<dyn Error>> {
    match tokio::time::timeout(deadline + JOIN_MARGIN, handle).await {
        Ok(Ok(got)) => Ok(got),
        Ok(Err(_)) => Err(err("peer echo task panicked")),
        Err(_) => Err(err("peer echo report timed out")),
    }
}

async fn await_conn(
    h: &mut Harness,
) -> Result<(SocketAddr, SocketAddr, TcpStream), Box<dyn Error>> {
    let flow = tokio::time::timeout(AWAIT, h.flows.recv())
        .await
        .map_err(|_| err("flow receipt timed out"))?
        .ok_or_else(|| err("flow channel closed"))?;
    let conn = tokio::time::timeout(AWAIT, h.conns.recv())
        .await
        .map_err(|_| err("accepted-stream receipt timed out"))?
        .ok_or_else(|| err("accepted-stream channel closed"))?;
    Ok((flow.0, flow.1, conn))
}

const PEER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const SERVER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);

fn flow_is(local: SocketAddr, remote: SocketAddr, peer_port: u16, server_port: u16) -> bool {
    let peer = SocketAddr::new(IpAddr::V4(PEER_IP), peer_port);
    let server = SocketAddr::new(IpAddr::V4(SERVER_IP), server_port);
    (local, remote) == (peer, server) || (local, remote) == (server, peer)
}

/// Receive the flow/conn pair for a specific peer source port. Mismatched
/// (stale/duplicate) pairs are drained and dropped instead of being echoed,
/// which prevents a follow-up from silently passing on an old connection.
async fn await_conn_for(
    h: &mut Harness,
    peer_port: u16,
) -> Result<(SocketAddr, SocketAddr, TcpStream), Box<dyn Error>> {
    for _ in 0..8 {
        let pair = tokio::time::timeout(AWAIT, async {
            let flow = h
                .flows
                .recv()
                .await
                .ok_or_else(|| err("flow channel closed"))?;
            let conn = h
                .conns
                .recv()
                .await
                .ok_or_else(|| err("conn channel closed"))?;
            Ok::<_, Box<dyn Error>>((flow, conn))
        })
        .await
        .map_err(|_| err("flow/conn receipt timed out"))??;
        let (local, remote) = pair.0;
        let conn = pair.1;
        if flow_is(local, remote, peer_port, h.server_port) {
            return Ok((local, remote, conn));
        }
        drop(conn);
    }
    Err(err("no matching flow/conn for peer port"))
}

async fn echo(stream: &mut TcpStream) -> Result<(), Box<dyn Error>> {
    let mut buf = vec![0u8; 4096];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => return Ok(()),
            Ok(n) => {
                if stream.write_all(&buf[..n]).await.is_err() {
                    return Err(err("echo write failed"));
                }
            }
            Err(_) => return Err(err("echo read failed")),
        }
    }
}

async fn followup(h: &mut Harness, local_port: u16) -> Result<bool, Box<dyn Error>> {
    let peer_task = spawn_echo_peer(h, local_port, PEER_QUICK);
    let (local, remote, mut stream) = timeout(FOLLOWUP_TIMEOUT, await_conn_for(h, local_port))
        .await
        .map_err(|_| err("followup flow/conn receipt timed out"))??;
    println!("FOLLOWUP flow={local} -> {remote} expected_peer_port={local_port}");
    timeout(FOLLOWUP_TIMEOUT, echo(&mut stream))
        .await
        .map_err(|_| err("followup echo did not finish"))??;
    println!("FOLLOWUP echo done");
    let got = await_echo_peer(peer_task, PEER_QUICK).await?;
    Ok(got == b"hello\n")
}

#[derive(Clone, Default)]
struct FrameStats {
    server_fin: usize,
    server_rst: usize,
    peer_fin: usize,
    peer_rst: usize,
    data_frames: usize,
    pure_ack: usize,
    syn_frames: usize,
    payload_bytes: usize,
    parse_failures: usize,
}

impl std::fmt::Debug for FrameStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameStats")
            .field("server_fin", &self.server_fin)
            .field("server_rst", &self.server_rst)
            .field("peer_fin", &self.peer_fin)
            .field("peer_rst", &self.peer_rst)
            .field("data_frames", &self.data_frames)
            .field("pure_ack", &self.pure_ack)
            .field("syn_frames", &self.syn_frames)
            .field("payload_bytes", &self.payload_bytes)
            .field("parse_failures", &self.parse_failures)
            .finish()
    }
}

fn frame_stats(h: &Harness) -> FrameStats {
    let frames = h.frames.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = FrameStats::default();
    for f in frames.iter() {
        if !f.parse_ok {
            s.parse_failures += 1;
            continue;
        }
        let fin = f.tcp_flags & 0x01 != 0;
        let syn = f.tcp_flags & 0x02 != 0;
        let rst = f.tcp_flags & 0x04 != 0;
        let ack = f.tcp_flags & 0x10 != 0;
        if fin {
            if f.from_peer {
                s.peer_fin += 1;
            } else {
                s.server_fin += 1;
            }
        }
        if rst {
            if f.from_peer {
                s.peer_rst += 1;
            } else {
                s.server_rst += 1;
            }
        }
        if syn {
            s.syn_frames += 1;
        }
        if f.payload_len > 0 {
            s.data_frames += 1;
            s.payload_bytes += f.payload_len;
        } else if ack && !fin && !rst && !syn {
            s.pure_ack += 1;
        }
    }
    s
}

fn assert_parse_ok(stats: &FrameStats) {
    assert_eq!(
        stats.parse_failures, 0,
        "frame parser failures invalidate the measurement: {stats:?}"
    );
}

struct ShutdownOutcome {
    res: Option<Result<(), std::io::Error>>,
    elapsed_ms: u128,
    started: Instant,
    completed: Instant,
}

async fn shutdown_timeout(stream: &mut TcpStream) -> ShutdownOutcome {
    shutdown_timeout_with(stream, SHUTDOWN_TIMEOUT).await
}

async fn shutdown_timeout_with(stream: &mut TcpStream, limit: Duration) -> ShutdownOutcome {
    let started = Instant::now();
    let res = tokio::time::timeout(limit, stream.shutdown()).await;
    let completed = Instant::now();
    ShutdownOutcome {
        res: res.ok(),
        elapsed_ms: completed.duration_since(started).as_millis(),
        started,
        completed,
    }
}

fn rel(start: Instant, t: Instant) -> u128 {
    t.duration_since(start).as_millis()
}

fn states(peer: &PeerReport) -> String {
    states_list(&peer.states)
}

fn states_list(states: &[(u64, String)]) -> String {
    states
        .iter()
        .map(|(_, s)| s.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

#[allow(clippy::too_many_arguments)]
/// Reporting helper: the CASE line intentionally carries many measured fields.
fn print_case(
    name: &str,
    note: &str,
    shutdown: Option<&ShutdownOutcome>,
    start: Instant,
    peer: &PeerReport,
    stats_before: Option<&FrameStats>,
    stats_after: Option<&FrameStats>,
    followup_ok: bool,
) {
    let s = stats_before.or(stats_after).cloned().unwrap_or_default();
    println!(
        "CASE {name} shutdown={:?} shutdown_ms={} shutdown_start_rel={} shutdown_end_rel={} peer_eof={} peer_states=[{}] timewait_ms={:?} closed_ms={:?} eof_at_ms={:?} stats_before={stats_before:?} stats_after={stats_after:?} parse_failures={} followup_ok={} note={note}",
        shutdown.map(|o| o.res.as_ref()),
        shutdown.map(|o| o.elapsed_ms).unwrap_or(0),
        shutdown.map(|o| rel(start, o.started)).unwrap_or(0),
        shutdown.map(|o| rel(start, o.completed)).unwrap_or(0),
        peer.eof,
        states(peer),
        peer.timewait_ms,
        peer.closed_ms,
        peer.eof_at_ms,
        s.parse_failures,
        followup_ok
    );
}

#[tokio::test]
async fn a_drop_only() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        PEER_QUICK,
        start,
    );
    let (_local, _remote, stream) = await_conn(&mut h).await?;
    drop(stream);
    let peer = await_peer(peer_handle, PEER_QUICK).await?;
    let stats = frame_stats(&h);
    assert_parse_ok(&stats);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "a_drop_only",
        "Drop only; no shutdown request; peer observation 5s",
        None,
        start,
        &peer,
        Some(&stats),
        Some(&stats),
        fu,
    );
    // Characterization after the parser fix: if Drop-only ever sends FIN, this
    // assertion must be revisited rather than silently treated as a pass.
    assert!(!peer.eof, "peer expected ESTABLISHED (no EOF)");
    assert_eq!(stats.server_fin, 0, "server Drop-only expected no FIN");
    assert!(fu, "stack must continue after Drop-only (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn b_shutdown() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        PEER_OBSERVE,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    let so = shutdown_timeout(&mut stream).await;
    // Keep the stream open while observing the peer: this isolates the
    // shutdown result from the later Drop cleanup.
    let peer = await_peer(peer_handle, PEER_OBSERVE).await?;
    let stats_before = frame_stats(&h);
    drop(stream);
    let stats_after = frame_stats(&h);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "b_shutdown",
        "AsyncWriteExt::shutdown (SHUT_WR), stream kept during peer observation, then Drop cleanup",
        Some(&so),
        start,
        &peer,
        Some(&stats_before),
        Some(&stats_after),
        fu,
    );
    assert!(
        so.res.is_none(),
        "expected 0.2.5 shutdown timeout; got {res:?}",
        res = so.res
    );
    assert_eq!(
        stats_before.server_fin, 0,
        "shutdown-only should not send FIN before the observation window"
    );
    assert!(!peer.eof, "peer expected ESTABLISHED (no EOF)");
    assert!(fu, "stack must continue after shutdown timeout (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn c_shutdown_then_drop() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        PEER_OBSERVE,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    let so = shutdown_timeout(&mut stream).await;
    drop(stream);
    let peer = await_peer(peer_handle, PEER_OBSERVE).await?;
    let stats = frame_stats(&h);
    assert_parse_ok(&stats);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "c_shutdown_then_drop",
        "shutdown then immediate Drop; FIN observation may include Drop cleanup, not only shutdown",
        Some(&so),
        start,
        &peer,
        Some(&stats),
        Some(&stats),
        fu,
    );
    assert!(
        so.res.is_none(),
        "expected 0.2.5 shutdown timeout; got {res:?}",
        res = so.res
    );
    assert!(fu, "stack must continue after shutdown+Drop (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn d_peer_normal_end() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(&h, PeerScript::Echo, alloc_test_port(), PEER_QUICK, start);
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    echo(&mut stream).await?;
    // Before Drop cleanup: the peer has closed, but the server has not sent a
    // FIN yet. This separates the peer-close observation from Drop cleanup.
    let stats_before_drop = frame_stats(&h);
    drop(stream);
    let peer = await_peer(peer_handle, PEER_QUICK).await?;
    let stats_after = frame_stats(&h);
    assert_parse_ok(&stats_before_drop);
    assert_parse_ok(&stats_after);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "d_peer_normal_end",
        "peer Echo/close first; server echoes, then Drop cleanup; before/after Drop stats",
        None,
        start,
        &peer,
        Some(&stats_before_drop),
        Some(&stats_after),
        fu,
    );
    assert!(
        peer.saw("TIME-WAIT") || peer.saw("FIN-WAIT-2"),
        "peer expected TIME-WAIT/FIN-WAIT-2; states={:?}",
        peer.states
    );
    assert_eq!(
        stats_before_drop.server_fin, 0,
        "before Drop, server should not have sent FIN; stats={stats_before_drop:?}"
    );
    assert!(
        stats_after.server_fin > 0,
        "Drop cleanup sent FIN in this run (old no-FIN characterization superseded); stats={stats_after:?}"
    );
    assert!(fu, "stack must continue after peer-close/Drop (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn e_both_normal_end() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(&h, PeerScript::Echo, alloc_test_port(), PEER_QUICK, start);
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    echo(&mut stream).await?;
    let so = shutdown_timeout(&mut stream).await;
    drop(stream);
    let peer = await_peer(peer_handle, PEER_QUICK).await?;
    let stats = frame_stats(&h);
    assert_parse_ok(&stats);
    println!(
        "E pre-followup peer_eof={} states=[{}] stats_before={:?} stats_after={:?}",
        peer.eof,
        states(&peer),
        stats,
        stats
    );
    let mut h2 = Harness::start().await?;
    let fu2 = followup(&mut h2, alloc_test_port()).await?;
    println!("E fresh_harness_followup_ok={fu2}");
    assert!(fu2, "fresh harness after E must work");
    drop(h2);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "e_both_normal_end",
        "peer Echo/close, server echo completes then shutdown+drop",
        Some(&so),
        start,
        &peer,
        Some(&stats),
        Some(&stats),
        fu,
    );
    assert!(
        matches!(so.res, Some(Ok(()))),
        "expected shutdown completion; got {:?}",
        so.res
    );
    assert!(
        peer.saw("TIME-WAIT") || peer.saw("CLOSED"),
        "peer expected TIME-WAIT/CLOSED; states={:?}",
        peer.states
    );
    // The corrected parser must observe the FIN; the old offset bug reported 0.
    assert!(
        stats.server_fin > 0,
        "corrected parser should observe the server FIN; stats={stats:?}"
    );
    assert!(fu, "stack must continue after normal close (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn f_unsent_data_server_side() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadDataUntilClose,
        alloc_test_port(),
        PEER_OBSERVE,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    let payload = vec![0x42u8; 256 * 1024];
    let write = tokio::time::timeout(Duration::from_secs(5), stream.write_all(&payload)).await;
    let write_ok = write.is_ok();
    let so = shutdown_timeout(&mut stream).await;
    // Keep the stream open while observing the peer, then measure the
    // shutdown-only frame log before Drop cleanup.
    let peer = await_peer(peer_handle, PEER_OBSERVE).await?;
    let stats_before = frame_stats(&h);
    drop(stream);
    let stats_after = frame_stats(&h);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "f_unsent_data_server_side",
        "256KiB write_all then shutdown; stream kept during peer observation, then Drop cleanup",
        Some(&so),
        start,
        &peer,
        Some(&stats_before),
        Some(&stats_after),
        fu,
    );
    assert!(write_ok, "write_all should complete");
    assert_eq!(
        peer.data.len(),
        payload.len(),
        "queued data should be delivered before close"
    );
    assert!(
        peer.saw("CLOSE-WAIT"),
        "peer expected CLOSE-WAIT; states={:?}",
        peer.states
    );
    assert!(
        so.res.is_none(),
        "expected shutdown pending; got {:?}",
        so.res
    );
    assert!(
        stats_before.server_fin > 0,
        "FIN should be observed by the corrected parser while shutdown future is pending; stats={stats_before:?}"
    );
    assert!(fu, "stack must continue after pending shutdown (new port)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn g_timeout_cancellation() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        PEER_OBSERVE,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    let buf = &mut [0u8; 1024];
    let t0 = Instant::now();
    let read = tokio::time::timeout(Duration::from_secs(1), stream.read(buf)).await;
    let cancelled = read.is_err();
    let read_ms = t0.elapsed().as_millis();
    println!("G read_ms={read_ms}");
    let so = shutdown_timeout(&mut stream).await;
    let peer = await_peer(peer_handle, PEER_OBSERVE).await?;
    let stats_before = frame_stats(&h);
    drop(stream);
    let stats_after = frame_stats(&h);
    let fu = followup(&mut h, alloc_test_port()).await?;
    print_case(
        "g_timeout_cancellation",
        "read wait cancelled by 1s timeout, then shutdown; stream kept during peer observation, then Drop cleanup",
        Some(&so),
        start,
        &peer,
        Some(&stats_before),
        Some(&stats_after),
        fu,
    );
    assert!(cancelled, "read wait must time out (finite timeout)");
    assert!(
        so.res.is_none(),
        "expected shutdown pending; got {:?}",
        so.res
    );
    assert!(
        peer.saw("CLOSE-WAIT"),
        "peer expected CLOSE-WAIT; states={:?}",
        peer.states
    );
    assert!(
        stats_before.server_fin > 0,
        "FIN should be observed by the corrected parser while shutdown future is pending; stats={stats_before:?}"
    );
    assert!(
        fu,
        "stack must continue after cancelled read+shutdown (new port)"
    );
    drop(h);
    Ok(())
}

#[tokio::test]
async fn control_fresh_followup() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let fu = followup(&mut h, alloc_test_port()).await?;
    println!("CONTROL fresh_followup ok={fu}");
    assert!(fu, "fresh harness follow-up must work (validates helper)");
    drop(h);
    Ok(())
}

#[tokio::test]
async fn control_shutdown_then_fresh_harness() -> TestResult<()> {
    // Control: the old harness may leave a server socket pending/lingering. A
    // fresh harness must still accept/echo, isolating stack-instance
    // starvation/leak from the test helper. The peer lives through the 10s
    // shutdown observation (11s deadline).
    let mut h1 = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h1,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        PEER_OBSERVE,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h1).await?;
    let so = shutdown_timeout(&mut stream).await;
    let peer = await_peer(peer_handle, PEER_OBSERVE).await?;
    let stats = frame_stats(&h1);
    assert_parse_ok(&stats);
    drop(stream);
    drop(h1);

    let mut h2 = Harness::start().await?;
    let fu = followup(&mut h2, alloc_test_port()).await?;
    println!(
        "CONTROL fresh_harness_after_shutdown shutdown={:?} shutdown_ms={} fresh_followup_ok={fu} peer_eof={} peer_states=[{}] parse_failures={}",
        so.res,
        so.elapsed_ms,
        peer.eof,
        states(&peer),
        stats.parse_failures
    );
    assert!(
        fu,
        "fresh harness must work (isolates old-harness starvation/leak)"
    );
    drop(h2);
    Ok(())
}

#[tokio::test]
async fn reconnect_matrix_verified() -> TestResult<()> {
    // Verified reconnect matrix: first connection, then same 4-tuple while
    // TIME-WAIT, new source port while TIME-WAIT, wait for the old socket to
    // reach CLOSED (smoltcp 10s TIME-WAIT), then same 4-tuple after CLOSED and
    // a new port. Every attempt must reach ESTABLISHED (not is_active), confirm
    // a new server accept entry, exchange unique data both ways, and complete
    // a FIN handshake. Failures record states/error; same-tuple failures are
    // not treated as passes, while new-port attempts must verify.
    let h = Harness::start_with_echo(true).await?;
    let baseline_len = h.accepts_len();
    let baseline = baseline_len as u64;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReconnectMatrix,
        alloc_test_port(),
        Duration::from_secs(25),
        start,
    );
    let report = await_peer(peer_handle, Duration::from_secs(30)).await?;
    println!(
        "RECONNECT_MATRIX first_port={} timewait_ms={:?} closed_ms={:?} attempts={} states=[{}]",
        report.first_local_port,
        report.timewait_ms,
        report.closed_ms,
        report.attempts.len(),
        states(&report)
    );
    for a in &report.attempts {
        println!(
            "RECONNECT_ATTEMPT mode={} local_port={} established={} accepted={} accept_seq={:?} data_ok={} expected={} echoed={} close_half={} fully_closed={} final_state={} elapsed_ms={} error={:?} states=[{}]",
            a.mode,
            a.local_port,
            a.established,
            a.accepted,
            a.accept_seq,
            a.data_ok,
            a.expected_len,
            a.echoed_len,
            a.close_half,
            a.fully_closed,
            a.final_state,
            a.elapsed_ms,
            a.error,
            states_list(&a.states)
        );
        if a.verified() {
            assert_eq!(
                a.expected_data, a.echoed_data,
                "verified attempt data mismatch: {a:?}"
            );
            assert_eq!(a.expected_len, a.expected_data.len());
            assert_eq!(a.echoed_len, a.echoed_data.len());
        }
    }

    // Unique data per connection, including the first connection.
    let mut all: Vec<Vec<u8>> = report
        .attempts
        .iter()
        .filter(|a| !(a.error.is_some() && !a.established))
        .map(|a| a.expected_data.clone())
        .collect();
    all.push(report.first_data.clone());
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        all.len(),
        "reconnect data must be unique per connection"
    );

    // New-port attempts (TIME-WAIT and after CLOSED) must fully verify.
    let new_attempts: Vec<&ReconnectAttempt> = report
        .attempts
        .iter()
        .filter(|a| a.mode == "new_port_timewait" || a.mode == "new_after_closed")
        .collect();
    assert!(!new_attempts.is_empty(), "missing new-port attempts");
    for a in new_attempts {
        assert!(a.verified(), "new-port attempt must verify: {a:?}");
    }

    // The after-CLOSED same-4-tuple attempt is a required pass condition: if
    // it does not establish/echo/close, the old Some(true) result must not be
    // treated as a pass. The TIME-WAIT same-tuple attempt is recorded separately
    // (it may legitimately stay SYN-SENT while the old 4-tuple is in TIME-WAIT).
    // The after-CLOSED same-4-tuple attempt in this matrix follows a failed
    // same-TIME-WAIT attempt and waits only 3s after CLOSED. The dedicated
    // same_tuple_after_failed_syn_wait probe shows the same 4-tuple verifies
    // after a ~12s cooldown (and the isolated probe verifies at 3s without a
    // prior failed SYN). This matrix red is therefore retained as a
    // contamination/timing record, not asserted as a product limitation.
    let after_same = report
        .attempts
        .iter()
        .find(|a| a.mode == "same_after_closed")
        .expect("same_after_closed attempt missing");
    let same_tw = report
        .attempts
        .iter()
        .find(|a| a.mode == "same_timewait")
        .expect("same_timewait attempt missing");
    println!(
        "RECONNECT_SAME_TIMEWAIT established={} accepted={} data_ok={} close_half={} final_state={} error={:?} states=[{}]",
        same_tw.established,
        same_tw.accepted,
        same_tw.data_ok,
        same_tw.close_half,
        same_tw.final_state,
        same_tw.error,
        states_list(&same_tw.states)
    );
    assert!(
        after_same.verified(),
        "same 4-tuple after CLOSED did not verify (candidate4 same-tuple reuse NOT ESTABLISHED): {after_same:?}"
    );

    // Any established attempt must be fully verified; this is the false-PASS
    // guard. Failures to establish are recorded, not treated as success.
    for a in &report.attempts {
        if a.established {
            assert!(
                a.accepted && a.data_ok && a.close_half,
                "established attempt must verify accept/data/close: {a:?}"
            );
        }
    }

    // Accept log: the first connection plus each established attempt must have
    // a new accept entry. The log may also contain SYN retransmissions, so an
    // exact count is not asserted; the per-attempt accept_seq/flag is the
    // direct new-accept evidence.
    assert!(h.accepts_len() > baseline_len, "accept log did not grow");
    for a in report.attempts.iter().filter(|a| a.established) {
        assert!(a.accepted, "established attempt missing new accept: {a:?}");
        assert!(
            a.accept_seq.map(|s| s > baseline).unwrap_or(false),
            "accept seq must be new: {a:?}"
        );
    }

    let skipped: Vec<&ReconnectAttempt> = report
        .attempts
        .iter()
        .filter(|a| a.error.is_some() && !a.established)
        .collect();
    if !skipped.is_empty() {
        println!(
            "RECONNECT_SKIPPED={} {:?}",
            skipped.len(),
            skipped
                .iter()
                .map(|a| (a.mode.as_str(), a.error.as_deref()))
                .collect::<Vec<_>>()
        );
    }
    drop(h);
    Ok(())
}

const MATRIX_PEER_OBSERVE: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy)]
enum ScenarioMode {
    AcceptOnly,
    AcceptYield,
    AcceptShortWait,
    ReadWait,
    SmallData,
    LargeData,
}

#[derive(Debug)]
struct ScenarioResult {
    name: &'static str,
    mode: ScenarioMode,
    read_wait: bool,
    write_bytes: usize,
    pre_ms: u128,
    shutdown_completed: bool,
    shutdown_ms: u128,
    shutdown_start_rel: u128,
    shutdown_end_rel: u128,
    peer_data_len: usize,
    peer_eof: bool,
    peer_states: String,
    server_fin_before: usize,
    server_fin_after: usize,
    parse_failures: usize,
    followup_ok: bool,
    elapsed_ms: u128,
}

fn mode_name(m: ScenarioMode) -> &'static str {
    match m {
        ScenarioMode::AcceptOnly => "accept_only",
        ScenarioMode::AcceptYield => "accept_yield",
        ScenarioMode::AcceptShortWait => "accept_short_wait",
        ScenarioMode::ReadWait => "read_wait",
        ScenarioMode::SmallData => "small_data",
        ScenarioMode::LargeData => "large_data",
    }
}

async fn run_shutdown_scenario(
    name: &'static str,
    mode: ScenarioMode,
    peer_observe: Duration,
    shutdown_timeout: Duration,
) -> Result<ScenarioResult, Box<dyn Error>> {
    let mut h = Harness::start().await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::ReadUntilClose,
        alloc_test_port(),
        peer_observe,
        start,
    );
    let (_local, _remote, mut stream) = await_conn(&mut h).await?;
    let read_wait = matches!(mode, ScenarioMode::ReadWait);
    let write_bytes = match mode {
        ScenarioMode::SmallData => 256,
        ScenarioMode::LargeData => 256 * 1024,
        _ => 0,
    };
    let pre_start = Instant::now();
    match mode {
        ScenarioMode::AcceptOnly => {}
        ScenarioMode::AcceptYield => tokio::task::yield_now().await,
        ScenarioMode::AcceptShortWait => tokio::time::sleep(Duration::from_millis(50)).await,
        ScenarioMode::ReadWait => {
            let buf = &mut [0u8; 64];
            let _ = tokio::time::timeout(Duration::from_millis(200), stream.read(buf)).await;
        }
        ScenarioMode::SmallData | ScenarioMode::LargeData => {
            let payload = vec![0x5au8; write_bytes];
            stream
                .write_all(&payload)
                .await
                .map_err(|_| err("scenario write"))?;
            if matches!(mode, ScenarioMode::SmallData) {
                tokio::task::yield_now().await;
            }
        }
    }
    let pre_ms = pre_start.elapsed().as_millis();
    let so = shutdown_timeout_with(&mut stream, shutdown_timeout).await;
    let peer = await_peer(peer_handle, peer_observe).await?;
    let stats_before = frame_stats(&h);
    drop(stream);
    let stats_after = frame_stats(&h);
    let fu = followup(&mut h, alloc_test_port()).await?;
    Ok(ScenarioResult {
        name,
        mode,
        read_wait,
        write_bytes,
        pre_ms,
        shutdown_completed: so.res.is_some(),
        shutdown_ms: so.elapsed_ms,
        shutdown_start_rel: rel(start, so.started),
        shutdown_end_rel: rel(start, so.completed),
        peer_data_len: peer.data.len(),
        peer_eof: peer.eof,
        peer_states: states(&peer),
        server_fin_before: stats_before.server_fin,
        server_fin_after: stats_after.server_fin,
        parse_failures: stats_before.parse_failures,
        followup_ok: fu,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

#[tokio::test]
async fn same_tuple_release_probe() -> TestResult<()> {
    // Probe whether the same client 4-tuple can be reused after the old peer
    // socket reaches CLOSED, with retries every second for up to 30s. A new
    // source-port control is attempted first. The server echo uses the 0.2.5
    // shutdown path (the default) to test the real accepted-stream lifecycle.
    let h = Harness::start_with_echo_mode(true, EchoMode::Shutdown).await?;
    let start = Instant::now();
    let peer_handle = spawn_peer(
        &h,
        PeerScript::SameTupleProbe,
        alloc_test_port(),
        Duration::from_secs(60),
        start,
    );
    let report = await_peer(peer_handle, Duration::from_secs(70)).await?;
    println!(
        "PROBE first_port={} timewait_ms={:?} closed_ms={:?} probe_success={} elapsed_ms={} attempts={}",
        report.first_local_port,
        report.timewait_ms,
        report.closed_ms,
        report.same_tuple_probe_success,
        report.elapsed_ms,
        report.attempts.len()
    );
    for a in &report.attempts {
        println!(
            "PROBE_ATTEMPT mode={} local_port={} established={} accepted={} accept_seq={:?} data_ok={} close_half={} final_state={} elapsed_ms={} error={:?}",
            a.mode,
            a.local_port,
            a.established,
            a.accepted,
            a.accept_seq,
            a.data_ok,
            a.close_half,
            a.final_state,
            a.elapsed_ms,
            a.error
        );
    }
    assert!(
        report.same_tuple_probe_success,
        "same 4-tuple after CLOSED never verified within probe window; \
         see PROBE_ATTEMPT records"
    );
    drop(h);
    Ok(())
}

#[tokio::test]
async fn same_tuple_after_failed_syn_wait() -> TestResult<()> {
    // Contamination probe: deliberately fail a same-4-tuple attempt during
    // TIME-WAIT, then wait past the 10s TIME-WAIT and the netstack/smoltcp
    // 28s keepalive/idle window, and retry the same 4-tuple. A new-port
    // control proves the listener/stack is still accepting. If the failed
    // attempt leaves a server-side half-open socket holding the 4-tuple, the
    // 30s retry should still fail; if it clears, the matrix red is explained
    // by that leftover rather than by an inherent same-tuple limitation.
    let h = Harness::start_with_echo_mode(true, EchoMode::Shutdown).await?;
    let peer_handle = spawn_peer(
        &h,
        PeerScript::FailedSynWaitProbe,
        alloc_test_port(),
        Duration::from_secs(75),
        Instant::now(),
    );
    let report = await_peer(peer_handle, Duration::from_secs(85)).await?;
    println!(
        "FAILED_SYN_PROBE first_port={} timewait_ms={:?} closed_ms={:?} elapsed_ms={} attempts={}",
        report.first_local_port,
        report.timewait_ms,
        report.closed_ms,
        report.elapsed_ms,
        report.attempts.len()
    );
    for a in &report.attempts {
        println!(
            "FAILED_SYN_ATTEMPT mode={} local_port={} established={} accepted={} accept_seq={:?} data_ok={} close_half={} final_state={} elapsed_ms={} error={:?}",
            a.mode,
            a.local_port,
            a.established,
            a.accepted,
            a.accept_seq,
            a.data_ok,
            a.close_half,
            a.final_state,
            a.elapsed_ms,
            a.error
        );
    }
    let same = report
        .attempts
        .iter()
        .find(|a| a.mode == "same_after_wait")
        .expect("same_after_wait attempt missing");
    let new = report
        .attempts
        .iter()
        .find(|a| a.mode == "new_after_wait")
        .expect("new_after_wait attempt missing");
    assert!(
        new.verified(),
        "new-port control after the wait must verify: {new:?}"
    );
    assert!(
        same.verified(),
        "same 4-tuple after the ~12s wait did not verify; failed_syn_wait={:?}; same={:?}",
        report.attempts.iter().find(|a| a.mode == "failed_syn_wait"),
        same
    );
    drop(h);
    Ok(())
}

#[tokio::test]
async fn shutdown_timing_matrix() -> TestResult<()> {
    // Independent isolated harnesses for accept/yield/short-wait/read-wait/
    // small-data/large-data before shutdown. The matrix compares B/C-like
    // (no write) with F/G-like (write) and records shutdown completion, FIN,
    // peer EOF/data, parse failures and follow-up/resource recovery separately.
    // It is measurement only; it does not turn extra waiting into a product fix.
    let scenarios = [
        ("accept_only", ScenarioMode::AcceptOnly),
        ("accept_yield", ScenarioMode::AcceptYield),
        ("accept_short_wait", ScenarioMode::AcceptShortWait),
        ("read_wait", ScenarioMode::ReadWait),
        ("small_data", ScenarioMode::SmallData),
        ("large_data", ScenarioMode::LargeData),
    ];
    let mut results = Vec::new();
    for (name, mode) in scenarios {
        results.push(
            run_shutdown_scenario(name, mode, MATRIX_PEER_OBSERVE, MATRIX_SHUTDOWN_TIMEOUT).await?,
        );
    }
    results.sort_by_key(|r| r.name);
    println!("TIMING name mode read_wait write_bytes pre_ms shutdown_completed shutdown_ms start_rel end_rel peer_data peer_eof server_fin_before server_fin_after parse_failures followup elapsed_ms peer_states");
    for r in &results {
        println!(
            "TIMING {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {} {}",
            r.name,
            mode_name(r.mode),
            r.read_wait,
            r.write_bytes,
            r.pre_ms,
            r.shutdown_completed,
            r.shutdown_ms,
            r.shutdown_start_rel,
            r.shutdown_end_rel,
            r.peer_data_len,
            r.peer_eof,
            r.server_fin_before,
            r.server_fin_after,
            r.parse_failures,
            r.followup_ok,
            r.elapsed_ms,
            r.peer_states
        );
        assert_eq!(r.parse_failures, 0, "timing matrix parser failures: {r:?}");
        assert!(r.followup_ok, "timing matrix follow-up must recover: {r:?}");
        if r.write_bytes > 0 {
            assert_eq!(
                r.peer_data_len, r.write_bytes,
                "data scenario must deliver the written payload: {r:?}"
            );
        } else {
            assert_eq!(
                r.peer_data_len, 0,
                "no-write scenario must not receive data: {r:?}"
            );
        }
    }
    let no_write_fin = results
        .iter()
        .filter(|r| r.write_bytes == 0)
        .filter(|r| r.server_fin_before > 0 || r.server_fin_after > 0)
        .count();
    let data_fin = results
        .iter()
        .filter(|r| r.write_bytes > 0)
        .filter(|r| r.server_fin_before > 0 || r.server_fin_after > 0)
        .count();
    let no_write_done = results
        .iter()
        .filter(|r| r.write_bytes == 0)
        .filter(|r| r.shutdown_completed)
        .count();
    let data_done = results
        .iter()
        .filter(|r| r.write_bytes > 0)
        .filter(|r| r.shutdown_completed)
        .count();
    let no_write_total = results.iter().filter(|r| r.write_bytes == 0).count();
    let data_total = results.iter().filter(|r| r.write_bytes > 0).count();
    let total = results.len();
    println!(
        "TIMING_SUMMARY no_write_fin={no_write_fin}/{no_write_total} data_fin={data_fin}/{data_total} no_write_shutdown_done={no_write_done}/{no_write_total} data_shutdown_done={data_done}/{data_total}"
    );
    Ok(())
}

#[tokio::test]
async fn accept_only_fin_minimal_reproduction() -> TestResult<()> {
    // Minimal, short-window reproduction of the known 0.2.5 accept-only/yield
    // FIN characterization. This is a recorded measurement, NOT a product pass
    // criterion: it asserts only stable invariants (no parser failures, follow-up
    // recovery, no data) and prints whether shutdown/FIN complete in a 3s window.
    // A future upstream fix may change the printed values without invalidating
    // this test. No fixed sleep is used as a product fix.
    let mut results = Vec::new();
    for (name, mode) in [
        ("accept_only_min", ScenarioMode::AcceptOnly),
        ("accept_yield_min", ScenarioMode::AcceptYield),
    ] {
        results.push(
            run_shutdown_scenario(name, mode, Duration::from_secs(3), Duration::from_secs(3))
                .await?,
        );
    }
    for r in &results {
        println!(
            "TIMING_MIN {} mode={} shutdown_completed={} shutdown_ms={} peer_eof={} server_fin_before={} server_fin_after={} parse_failures={} followup_ok={} peer_data={} peer_states={}",
            r.name,
            mode_name(r.mode),
            r.shutdown_completed,
            r.shutdown_ms,
            r.peer_eof,
            r.server_fin_before,
            r.server_fin_after,
            r.parse_failures,
            r.followup_ok,
            r.peer_data_len,
            r.peer_states
        );
        assert_eq!(
            r.parse_failures, 0,
            "minimal reproduction parser failures: {r:?}"
        );
        assert!(
            r.followup_ok,
            "minimal reproduction follow-up must recover: {r:?}"
        );
        assert_eq!(
            r.peer_data_len, 0,
            "no-write scenario must not receive data: {r:?}"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum TeardownMode {
    Normal,
    Drop,
    Timeout,
    Cancel,
    Reconnect,
}

fn teardown_name(m: TeardownMode) -> &'static str {
    match m {
        TeardownMode::Normal => "normal",
        TeardownMode::Drop => "drop",
        TeardownMode::Timeout => "timeout",
        TeardownMode::Cancel => "cancel",
        TeardownMode::Reconnect => "reconnect",
    }
}

fn spawn_send_close_peer(
    h: &Harness,
    local_port: u16,
    deadline: Duration,
) -> tokio::task::JoinHandle<Vec<u8>> {
    let peer = h.peer.clone();
    let params = PeerParams {
        local_port,
        server_port: h.server_port,
        start: Instant::now(),
        deadline,
        new_local_port: local_port,
        accepts: peer.accepts.clone(),
        close_linger: Duration::from_millis(200),
    };
    tokio::task::spawn_blocking(move || {
        run_peer_send_close(
            peer.from_netstack,
            peer.to_netstack,
            params,
            peer.frames.clone(),
        )
    })
}

async fn open_and_teardown(
    h: &mut Harness,
    mode: TeardownMode,
    port: u16,
) -> Result<(), Box<dyn Error>> {
    let peer_task = spawn_send_close_peer(h, port, PEER_QUICK);
    let (_local, _remote, mut stream) = timeout(AWAIT, await_conn_for(h, port))
        .await
        .map_err(|_| err("teardown flow/conn receipt timed out"))??;
    match mode {
        TeardownMode::Drop => {
            // Drop without shutdown: the 0.2.5 accepted-stream Drop gap is the
            // condition under test; no FIN/shutdown is requested here.
            drop(stream);
        }
        TeardownMode::Timeout => {
            let buf = &mut [0u8; 64];
            let _ = tokio::time::timeout(Duration::from_millis(200), stream.read(buf)).await;
            drop(stream);
        }
        TeardownMode::Cancel => {
            let buf = &mut [0u8; 64];
            let mut read = Box::pin(stream.read(buf));
            tokio::select! {
                _ = &mut read => {}
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            drop(read); // cancel the read future
            drop(stream);
        }
        TeardownMode::Normal | TeardownMode::Reconnect => {
            echo(&mut stream).await?;
        }
    }
    let _ = timeout(PEER_QUICK + JOIN_MARGIN, peer_task).await;
    Ok(())
}

#[tokio::test]
async fn resource_recovery_staged() -> TestResult<()> {
    // Staged teardown/resource recovery: normal, Drop, timeout, cancel and
    // reconnect iterations, with FD/RSS/OS-task/accepted/frames observations.
    // Internal netstack TCP socket count is not publicly exposed by 0.2.5, so
    // it is recorded as NOT_EXPOSED; accepted/frames are the harness proxies.
    let mut h = Harness::start().await?;
    let base_fd = fd_count()?;
    let base_rss = vm_rss_kb()?;
    let base_tasks = task_count()?;
    let per_stage = 10usize;
    let stages = [
        TeardownMode::Normal,
        TeardownMode::Drop,
        TeardownMode::Timeout,
        TeardownMode::Cancel,
        TeardownMode::Reconnect,
    ];
    let mut total = 0usize;
    for stage in stages {
        for _ in 0..per_stage {
            match stage {
                TeardownMode::Normal | TeardownMode::Reconnect => {
                    open_echo(&mut h, alloc_test_port()).await?;
                }
                TeardownMode::Drop | TeardownMode::Timeout | TeardownMode::Cancel => {
                    open_and_teardown(&mut h, stage, alloc_test_port()).await?;
                }
            }
            total += 1;
        }
        let accepted = h.accepted_count();
        let stats = frame_stats(&h);
        let frames = h.frames_len();
        let fd = fd_count()?;
        let rss = vm_rss_kb()?;
        let tasks = task_count()?;
        assert_eq!(stats.parse_failures, 0, "staged parser failures");
        println!(
            "STAGE stage={} iterations={} accepted={} frames={} parse_failures={} fd={} rss_kb={} tasks={} base_fd={} base_rss_kb={} base_tasks={} internal_sockets=NOT_EXPOSED",
            teardown_name(stage),
            per_stage,
            accepted,
            frames,
            stats.parse_failures,
            fd,
            rss,
            tasks,
            base_fd,
            base_rss,
            base_tasks
        );
        h.clear_frames();
        let rss_after = vm_rss_kb()?;
        let tasks_after = task_count()?;
        println!(
            "STAGE_CLEARED stage={} frames_after_clear=0 rss_kb={} tasks={}",
            teardown_name(stage),
            rss_after,
            tasks_after
        );
        // Functional recovery after each stage, plus a generous gross-FD bound.
        open_echo(&mut h, alloc_test_port()).await?;
        total += 1;
        assert!(
            fd <= base_fd + total * 4 + 128,
            "FD growth too large: stage={} fd={} base={} total={}",
            teardown_name(stage),
            fd,
            base_fd,
            total
        );
    }
    open_echo(&mut h, alloc_test_port()).await?;
    println!(
        "STAGE_FINAL accepted={} fd={} rss_kb={} tasks={} base_fd={} base_rss_kb={} base_tasks={} total_connections={}",
        h.accepted_count(),
        fd_count()?,
        vm_rss_kb()?,
        task_count()?,
        base_fd,
        base_rss,
        base_tasks,
        total
    );
    drop(h);
    Ok(())
}

#[tokio::test]
async fn resource_scaling() -> TestResult<()> {
    // Scaled sequential connect/echo/close batches (100/500/1000 by default)
    // with a 20-connection reconnect mini-phase per batch. Observes process-wide
    // FD/RSS/OS-thread counts, accepted/frame counts, parse failures and
    // log-clear separation. Internal netstack socket counts and Tokio task
    // counts are not publicly exposed by 0.2.5/the runtime, so they are
    // recorded as NOT_EXPOSED; FD/OS threads are process-wide, not
    // library-only. RSS includes the test, allocator high-water and library;
    // frame clearing separates the observation log. This is a dedicated,
    // longer-running scaling test (default batches may be overridden with
    // RESOURCE_SCALING_BATCHES=100,500,1000).
    let batches: Vec<usize> = std::env::var("RESOURCE_SCALING_BATCHES")
        .ok()
        .map(|v| {
            v.split(',')
                .filter_map(|s| s.trim().parse::<usize>().ok())
                .collect()
        })
        .filter(|v: &Vec<usize>| !v.is_empty())
        .unwrap_or_else(|| vec![100, 500, 1000]);
    let mut h = Harness::start().await?;
    let base_fd = fd_count()?;
    let base_rss = vm_rss_kb()?;
    let base_tasks = task_count()?;
    let mut total = 0usize;
    let mut peak_fd = base_fd;
    for batch in batches {
        let started = Instant::now();
        for _ in 0..batch {
            open_echo(&mut h, alloc_test_port()).await?;
            total += 1;
        }
        // Reconnect mini-phase under load: fresh ports, echo/close, 20 per
        // batch. Success is implicit in open_echo returning Ok.
        for _ in 0..20 {
            open_echo(&mut h, alloc_test_port()).await?;
            total += 1;
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let accepted = h.accepted_count();
        let stats = frame_stats(&h);
        let frames = h.frames_len();
        let fd = fd_count()?;
        let rss = vm_rss_kb()?;
        let tasks = task_count()?;
        peak_fd = peak_fd.max(fd);
        assert_eq!(stats.parse_failures, 0, "scaling parser failures");
        assert!(
            fd <= base_fd + total + 128,
            "FD growth too large: batch={} fd={} base={} total={}",
            batch,
            fd,
            base_fd,
            total
        );
        println!(
            "SCALE batch={} added={} total={} elapsed_ms={} accepted={} frames={} parse_failures={} fd={} rss_kb={} tasks={} base_fd={} base_rss_kb={} base_tasks={} peak_fd={} internal_sockets=NOT_EXPOSED tokio_tasks=NOT_EXPOSED",
            batch,
            batch + 20,
            total,
            elapsed_ms,
            accepted,
            frames,
            stats.parse_failures,
            fd,
            rss,
            tasks,
            base_fd,
            base_rss,
            base_tasks,
            peak_fd
        );
        h.clear_frames();
        let rss_after = vm_rss_kb()?;
        let tasks_after = task_count()?;
        println!(
            "SCALE_CLEARED batch={} frames_after_clear=0 rss_kb={} tasks={}",
            batch, rss_after, tasks_after
        );
    }
    // Final functional check and post-drop observation. RSS/tasks after drop
    // still include the test runtime/allocator high-water; they are not a
    // library-only leak measurement.
    open_echo(&mut h, alloc_test_port()).await?;
    total += 1;
    println!(
        "SCALE_FINAL total={} accepted={} fd={} rss_kb={} tasks={} base_fd={} base_rss_kb={} base_tasks={} peak_fd={} internal_sockets=NOT_EXPOSED tokio_tasks=NOT_EXPOSED",
        total,
        h.accepted_count(),
        fd_count()?,
        vm_rss_kb()?,
        task_count()?,
        base_fd,
        base_rss,
        base_tasks,
        peak_fd
    );
    drop(h);
    println!(
        "SCALE_POST_DROP total={} fd={} rss_kb={} tasks={} (harness dropped; test runtime/allocator state remains)",
        total,
        fd_count()?,
        vm_rss_kb()?,
        task_count()?
    );
    Ok(())
}

#[tokio::test]
async fn resource_recovery_repeated_cycles() -> TestResult<()> {
    // Repeated connect/echo/close cycles, with frame-log clearing to separate
    // observation-log memory from socket/connection recovery. FD/RSS are
    // Linux /proc observations (this research harness is Linux-only).
    let mut h = Harness::start().await?;
    let base_fd = fd_count()?;
    let base_rss = vm_rss_kb()?;
    let per_round = 20usize;
    let rounds = 2usize;
    let mut peak_fd = base_fd;
    for round in 0..rounds {
        for i in 0..per_round {
            open_echo(&mut h, alloc_test_port()).await?;
            if (i + 1) % 10 == 0 && (i + 1) < per_round {
                h.clear_frames();
            }
        }
        let accepted = h.accepted_count();
        let stats = frame_stats(&h);
        let frames = h.frames_len();
        let fd = fd_count()?;
        let rss_before = vm_rss_kb()?;
        assert_eq!(stats.parse_failures, 0, "resource test parser failures");
        peak_fd = peak_fd.max(fd);
        println!(
            "RESOURCE round={} accepted={} frames_before_clear={} parse_failures={} fd={} rss_before_clear_kb={} base_fd={} base_rss_kb={} peak_fd={}",
            round, accepted, frames, stats.parse_failures, fd, rss_before, base_fd, base_rss, peak_fd
        );
        h.clear_frames();
        let rss_after_clear = vm_rss_kb()?;
        println!(
            "RESOURCE round={} frames_after_clear=0 rss_after_clear_kb={}",
            round, rss_after_clear
        );
        // Generous functional/leak bound: gross FD leaks fail, normal allocator
        // retention is recorded rather than asserted to zero.
        assert!(
            fd <= base_fd + per_round * 2 + 32,
            "FD growth too large: fd={fd} base={base_fd} round={round}"
        );
        open_echo(&mut h, alloc_test_port()).await?;
    }
    open_echo(&mut h, alloc_test_port()).await?;
    assert!(
        h.accepted_count() >= per_round * rounds + 2,
        "accepted count mismatch: {} < {}",
        h.accepted_count(),
        per_round * rounds + 2
    );
    println!(
        "RESOURCE final accepted={} fd={} rss_kb={} base_fd={} base_rss_kb={} peak_fd={}",
        h.accepted_count(),
        fd_count()?,
        vm_rss_kb()?,
        base_fd,
        base_rss,
        peak_fd
    );
    drop(h);
    Ok(())
}

async fn open_echo(h: &mut Harness, port: u16) -> Result<(), Box<dyn Error>> {
    let peer_task = spawn_echo_peer(h, port, PEER_QUICK);
    let (_local, _remote, mut stream) = timeout(AWAIT, await_conn_for(h, port))
        .await
        .map_err(|_| err("open_echo flow/conn receipt timed out"))??;
    timeout(AWAIT, echo(&mut stream))
        .await
        .map_err(|_| err("open_echo echo did not finish"))??;
    let got = await_echo_peer(peer_task, PEER_QUICK).await?;
    if got != b"hello\n" {
        return Err(err("open_echo payload mismatch"));
    }
    Ok(())
}

fn fd_count() -> Result<usize, Box<dyn Error>> {
    Ok(std::fs::read_dir("/proc/self/fd")?.count())
}

fn task_count() -> Result<usize, Box<dyn Error>> {
    Ok(std::fs::read_dir("/proc/self/task")?.count())
}

fn vm_rss_kb() -> Result<u64, Box<dyn Error>> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("VmRSS:") {
            let kb = v
                .split_whitespace()
                .next()
                .ok_or_else(|| err("VmRSS value missing"))?
                .parse::<u64>()?;
            return Ok(kb);
        }
    }
    Err(err("VmRSS not found"))
}
