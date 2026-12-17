#![forbid(unsafe_code)]

use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use netstack_smoltcp::tcp::TcpStream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use u3_candidate4::{alloc_test_port, run_peer_echo, run_peer_hold, Harness, PeerParams};

const SERVER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const PEER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const PEER_DEADLINE: Duration = Duration::from_secs(10);

type TestResult<T> = Result<T, Box<dyn Error>>;

fn err(msg: &'static str) -> Box<dyn Error> {
    Box::new(std::io::Error::other(msg))
}

/// netstack-smoltcp 0.2.5's `TcpListener` yields the accepted stream plus its
/// `local_addr`/`remote_addr`; in this harness those are reported as
/// (peer, server) (the stream's src is the peer). Assert the 5-tuple set so
/// the test does not depend on the orientation quirk, and document that product
/// integration must verify orientation before trusting it as a flow key.
fn flow_is(local: SocketAddr, remote: SocketAddr, peer_port: u16, server_port: u16) -> bool {
    let server = SocketAddr::new(IpAddr::V4(SERVER_IP), server_port);
    let peer = SocketAddr::new(IpAddr::V4(PEER_IP), peer_port);
    (local, remote) == (peer, server) || (local, remote) == (server, peer)
}

async fn echo(mut stream: TcpStream) {
    let mut buf = vec![0u8; 4096];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

async fn exchange(harness: &mut Harness, peer_port: u16) -> TestResult<(SocketAddr, SocketAddr)> {
    let peer = harness.peer.clone();
    let params = PeerParams {
        local_port: peer_port,
        server_port: harness.server_port,
        start: Instant::now(),
        deadline: PEER_DEADLINE,
        new_local_port: peer_port,
        accepts: peer.accepts.clone(),
        close_linger: Duration::from_secs(2),
    };
    // The peer driver is blocking (smoltcp poll loop); run it on the blocking
    // pool so a current_thread runtime is not parked by recv/join/sleep.
    let peer_task = tokio::task::spawn_blocking(move || {
        run_peer_echo(
            peer.from_netstack,
            peer.to_netstack,
            params,
            peer.frames.clone(),
        )
    });

    let (local, remote) = tokio::time::timeout(PEER_DEADLINE, harness.flows.recv())
        .await
        .map_err(|_| err("flow receipt timed out"))?
        .ok_or_else(|| err("flow channel closed"))?;
    assert!(
        flow_is(local, remote, peer_port, harness.server_port),
        "unexpected flow key: {local} -> {remote}"
    );
    let stream = tokio::time::timeout(PEER_DEADLINE, harness.conns.recv())
        .await
        .map_err(|_| err("accepted-stream receipt timed out"))?
        .ok_or_else(|| err("accepted-stream channel closed"))?;
    tokio::time::timeout(PEER_DEADLINE, echo(stream))
        .await
        .map_err(|_| err("server echo did not finish"))?;
    let got = tokio::time::timeout(PEER_DEADLINE, peer_task)
        .await
        .map_err(|_| err("peer task did not finish"))?
        .map_err(|_| err("peer task panicked"))?;
    assert_eq!(got, b"hello\n");
    Ok((local, remote))
}

#[tokio::test]
async fn passive_accept_handshake_and_flow_key() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let peer_port = alloc_test_port();
    let (local, remote) = exchange(&mut h, peer_port).await?;
    assert!(local.ip() == IpAddr::V4(PEER_IP) || remote.ip() == IpAddr::V4(PEER_IP));
    assert!(
        local.port() == h.server_port || remote.port() == h.server_port,
        "server port present in flow key"
    );
    drop(h);
    Ok(())
}

#[tokio::test]
async fn peer_close_allows_reconnection() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let first = exchange(&mut h, alloc_test_port()).await?;
    let second = exchange(&mut h, alloc_test_port()).await?;
    assert_ne!(first, second, "new connection must get a fresh flow key");
    drop(h);
    Ok(())
}

/// Characterization test for netstack-smoltcp 0.2.5: `TcpStream` exposes no
/// public close/shutdown, and dropping the accepted stream did not emit FIN/RST
/// (the peer stayed established). Product U3 must not rely on `Drop` for
/// per-stream cancellation; it needs an explicit close/teardown path or a
/// newer dependency. This asserts the observed limitation so a behaviour change
/// is noticed and updated deliberately; it is NOT evidence that a product
/// cancellation path is safe or required.
#[tokio::test]
async fn dropping_accepted_stream_characterization_0_2_5() -> TestResult<()> {
    let mut h = Harness::start().await?;
    let peer = h.peer.clone();
    let params = PeerParams {
        local_port: alloc_test_port(),
        server_port: h.server_port,
        start: Instant::now(),
        deadline: Duration::from_secs(5),
        new_local_port: 0, // unused by run_peer_hold
        accepts: peer.accepts.clone(),
        close_linger: Duration::from_secs(2),
    };
    let expected_local_port = params.local_port;
    let peer_task = tokio::task::spawn_blocking(move || {
        run_peer_hold(
            peer.from_netstack,
            peer.to_netstack,
            params,
            peer.frames.clone(),
        )
    });

    let (local, remote) = tokio::time::timeout(PEER_DEADLINE, h.flows.recv())
        .await
        .map_err(|_| err("flow receipt timed out"))?
        .ok_or_else(|| err("flow channel closed"))?;
    assert!(flow_is(local, remote, expected_local_port, h.server_port));
    let stream = tokio::time::timeout(PEER_DEADLINE, h.conns.recv())
        .await
        .map_err(|_| err("accepted-stream receipt timed out"))?
        .ok_or_else(|| err("accepted-stream channel closed"))?;
    drop(stream);

    let (got, terminated) = tokio::time::timeout(Duration::from_secs(7), peer_task)
        .await
        .map_err(|_| err("peer task did not finish"))?
        .map_err(|_| err("peer task panicked"))?;
    assert!(got.is_empty(), "unexpected data: {got:?}");
    assert!(
        !terminated,
        "expected the observed 0.2.5 gap: Drop did not close the connection"
    );
    drop(h);
    Ok(())
}
