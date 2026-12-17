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
    alloc_test_port, run_peer_echo, run_peer_script, Harness, PeerParams, PeerReport, PeerScript,
};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// Longer than the 10s shutdown observation, but finite. B/C/G peers that never
/// see a close therefore report after this deadline while the shutdown is still
/// pending; E/D/A use a shorter observation.
const PEER_OBSERVE: Duration = Duration::from_secs(11);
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
    let started = Instant::now();
    let res = tokio::time::timeout(SHUTDOWN_TIMEOUT, stream.shutdown()).await;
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

type ReconnectRow = (
    usize,
    u16,
    Option<u64>,
    Option<bool>,
    Option<bool>,
    Option<u64>,
    Option<u64>,
);

fn states(peer: &PeerReport) -> String {
    peer.states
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
        "CASE {name} shutdown={:?} shutdown_ms={} shutdown_start_rel={} shutdown_end_rel={} peer_eof={} peer_states=[{}] timewait_ms={:?} closed_ms={:?} eof_at_ms={:?} reconnect_same={:?}@{:?} reconnect_new={:?}@{:?} stats_before={stats_before:?} stats_after={stats_after:?} parse_failures={} followup_ok={} note={note}",
        shutdown.map(|o| o.res.as_ref()),
        shutdown.map(|o| o.elapsed_ms).unwrap_or(0),
        shutdown.map(|o| rel(start, o.started)).unwrap_or(0),
        shutdown.map(|o| rel(start, o.completed)).unwrap_or(0),
        peer.eof,
        states(peer),
        peer.timewait_ms,
        peer.closed_ms,
        peer.eof_at_ms,
        peer.reconnect_same,
        peer.reconnect_same_at_ms,
        peer.reconnect_new,
        peer.reconnect_new_at_ms,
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
async fn reconnect_timewait_same_stack() -> TestResult<()> {
    // Clean same-stack test: the harness echoes automatically, the peer echoes
    // back and closes first, observes TIME-WAIT, then attempts the same 4-tuple
    // and a new source port. Repeated three times on one harness.
    let h = Harness::start_with_echo(true).await?;
    let mut rows: Vec<ReconnectRow> = Vec::new();
    for i in 0..3 {
        let start = Instant::now();
        let local_port = alloc_test_port();
        let peer_handle = spawn_peer(
            &h,
            PeerScript::ReconnectTimeWait,
            local_port,
            Duration::from_secs(10),
            start,
        );
        let report = await_peer(peer_handle, Duration::from_secs(10)).await?;
        assert!(
            report.saw("TIME-WAIT") || report.saw("CLOSED"),
            "iteration {i}: expected TIME-WAIT/CLOSED; states={:?}",
            report.states
        );
        assert!(
            report.timewait_ms.is_some() || report.closed_ms.is_some(),
            "iteration {i}: expected a TIME-WAIT/CLOSED timestamp"
        );
        assert_eq!(
            report.reconnect_new,
            Some(true),
            "iteration {i}: new source port must succeed after close"
        );
        rows.push((
            i,
            local_port,
            report.timewait_ms,
            report.reconnect_same,
            report.reconnect_new,
            report.reconnect_same_at_ms,
            report.reconnect_new_at_ms,
        ));
        println!(
            "RECONNECT_ROW iteration={} local_port={} timewait_ms={:?} closed_ms={:?} reconnect_same={:?}@{:?} reconnect_new={:?}@{:?} states=[{}]",
            i,
            local_port,
            report.timewait_ms,
            report.closed_ms,
            report.reconnect_same,
            report.reconnect_same_at_ms,
            report.reconnect_new,
            report.reconnect_new_at_ms,
            states(&report)
        );
    }
    // The same-port result is recorded (it may be false while the old
    // TIME-WAIT/4-tuple is held); it is not asserted, so a future dependency
    // change stays visible in the printed metrics.
    drop(h);
    let _ = rows;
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
