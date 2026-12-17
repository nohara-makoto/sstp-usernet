#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use netstack_smoltcp::tcp::TcpStream;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use u3_candidate4::{run_peer_echo, run_peer_hold, Harness, SERVER_PORT};

const SERVER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
const PEER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);

/// netstack-smoltcp 0.2.5's `TcpListener` yields the accepted stream plus its
/// `local_addr`/`remote_addr`; in this harness those are reported as
/// (peer, server) (the stream's src is the peer). Assert the 5-tuple set so
/// the test does not depend on the orientation quirk, and document that product
/// integration must verify/record the orientation before trusting it as a flow
/// key.
fn flow_is(local: SocketAddr, remote: SocketAddr, peer_port: u16) -> bool {
    let server = SocketAddr::new(IpAddr::V4(SERVER_IP), SERVER_PORT);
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

async fn exchange(harness: &mut Harness, peer_port: u16) -> (SocketAddr, SocketAddr) {
    let peer = harness.peer.clone();
    let peer_thread = std::thread::spawn(move || {
        run_peer_echo(
            peer.from_netstack,
            peer.to_netstack,
            peer_port,
            peer.frames.clone(),
        )
    });

    let (local, remote) = harness.flows.recv().await.expect("flow");
    assert!(
        flow_is(local, remote, peer_port),
        "unexpected flow key: {local} -> {remote}"
    );
    let stream = harness.conns.recv().await.expect("accepted stream");
    echo(stream).await;
    let got = peer_thread.join().expect("peer thread");
    assert_eq!(got, b"hello\n");
    (local, remote)
}

#[tokio::test]
async fn passive_accept_handshake_and_flow_key() {
    let mut h = Harness::start().await.expect("harness");
    let (local, remote) = exchange(&mut h, 65000).await;
    assert!(local.ip() == IpAddr::V4(PEER_IP) || remote.ip() == IpAddr::V4(PEER_IP));
    assert!(
        local.port() == SERVER_PORT || remote.port() == SERVER_PORT,
        "server port present in flow key"
    );
    drop(h);
}

#[tokio::test]
async fn peer_close_allows_reconnection() {
    let mut h = Harness::start().await.expect("harness");
    let first = exchange(&mut h, 65000).await;
    let second = exchange(&mut h, 65001).await;
    assert_ne!(first, second, "new connection must get a fresh flow key");
    drop(h);
}

/// Characterization test for netstack-smoltcp 0.2.5: `TcpStream` exposes no
/// public close/shutdown, and dropping the accepted stream did not emit FIN/RST
/// (the peer stayed established). Product U3 must not rely on `Drop` for
/// per-stream cancellation; it needs an explicit close/teardown path or a
/// newer dependency. This test intentionally asserts the current limitation so
/// a behaviour change is noticed and this expectation is updated deliberately.
#[tokio::test]
async fn dropping_accepted_stream_does_not_close_connection_on_netstack_0_2_5() {
    let mut h = Harness::start().await.expect("harness");
    let peer = h.peer.clone();
    let (tx, rx) = std::sync::mpsc::channel::<(Vec<u8>, bool)>();
    let _peer_thread = std::thread::spawn(move || {
        let result = run_peer_hold(
            peer.from_netstack,
            peer.to_netstack,
            65002,
            peer.frames.clone(),
        );
        let _ = tx.send(result);
    });

    let (local, remote) = h.flows.recv().await.expect("flow");
    assert!(flow_is(local, remote, 65002));
    let stream = h.conns.recv().await.expect("accepted stream");
    drop(stream);

    let (got, terminated) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("peer did not report cancellation");
    assert!(got.is_empty(), "unexpected data: {got:?}");
    assert!(
        !terminated,
        "expected the observed 0.2.5 gap: Drop did not close the connection"
    );
    drop(h);
}
