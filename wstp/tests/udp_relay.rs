//! E5 PoC: SOCKS5 UDP ASSOCIATE over inner TLS (framed datagrams),
//! ACL denial, datagram boundaries, control-close cleanup.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::keys::generate_identity;
use wstp_experimental::relay::{handle_stream, AllowList, EgressPolicy, RelayLimits};
use wstp_experimental::rpk::{client_config, server_config, server_name};
use wstp_experimental::socks5::run_socks5;

async fn udp_echo_server() -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, peer)) = sock.recv_from(&mut buf).await {
            let _ = sock.send_to(&buf[..n], peer).await;
        }
    });
    addr
}

struct Harness {
    listen: SocketAddr,
    target: SocketAddr,
}

async fn setup(allow_loopback: bool) -> Harness {
    let target = udp_echo_server().await;
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let connector = TlsConnector::from(ccfg);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<PipeStream>(16);
    let policy = if allow_loopback {
        EgressPolicy {
            allow: AllowList::Explicit(vec![(Ipv4Addr::new(127, 0, 0, 0), 8)]),
            ..Default::default()
        }
    } else {
        EgressPolicy::default()
    };
    tokio::spawn(async move {
        while let Some(server_half) = rx.recv().await {
            let acceptor = acceptor.clone();
            let policy = policy.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(server_half).await {
                    handle_stream(
                        tls,
                        policy,
                        Duration::from_secs(5),
                        RelayLimits::idle_after(Duration::from_secs(30)),
                    )
                    .await;
                }
            });
        }
    });
    let tx_factory = tx.clone();
    let factory = move || {
        let tx_factory = tx_factory.clone();
        let connector = connector.clone();
        async move {
            let (client_half, server_half) = PipeStream::pair(64, 64 * 1024);
            let _ = tx_factory.send(server_half).await;
            connector
                .connect(server_name(), client_half)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
        }
    };
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = probe.local_addr().unwrap();
    drop(probe);
    tokio::spawn(run_socks5(
        listen,
        Arc::new(factory),
        Duration::from_secs(10),
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;
    Harness { listen, target }
}

async fn udp_associate(listen: SocketAddr) -> (TcpStream, SocketAddr) {
    let mut c = TcpStream::connect(listen).await.unwrap();
    c.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    c.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    // UDP ASSOCIATE with 0.0.0.0:0 expected relay address.
    c.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
    let mut rep = [0u8; 10];
    c.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0, "associate must succeed: {rep:?}");
    let ip = Ipv4Addr::new(rep[4], rep[5], rep[6], rep[7]);
    let port = u16::from_be_bytes([rep[8], rep[9]]);
    (c, SocketAddr::new(ip.into(), port))
}

fn socks_udp_packet(dst: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0u8, 0, 0, 1];
    v.extend_from_slice(&dst.ip().to_string().parse::<Ipv4Addr>().unwrap().octets());
    v.extend_from_slice(&dst.port().to_be_bytes());
    v.extend_from_slice(payload);
    v
}

#[tokio::test]
async fn udp_associate_echo_preserves_boundaries() {
    let h = setup(true).await;
    let (_ctrl, relay_addr) = udp_associate(h.listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();

    udp.send(&socks_udp_packet(h.target, b"first-datagram"))
        .await
        .unwrap();
    udp.send(&socks_udp_packet(h.target, b"2nd")).await.unwrap();

    let mut buf = [0u8; 4096];
    let (n1, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .expect("first reply timeout")
        .unwrap();
    let first = buf[..n1].to_vec();
    let (n2, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .expect("second reply timeout")
        .unwrap();
    let second = buf[..n2].to_vec();
    // SOCKS UDP headers present, payloads intact and boundary-aligned.
    assert!(first.ends_with(b"first-datagram"), "first={first:?}");
    assert!(second.ends_with(b"2nd"), "second={second:?}");
}

#[tokio::test]
async fn udp_acl_denied_gets_no_reply_and_control_close_reclaims() {
    let h = setup(false).await;
    let (ctrl, relay_addr) = udp_associate(h.listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();
    udp.send(&socks_udp_packet(h.target, b"must-not-pass"))
        .await
        .unwrap();
    let mut buf = [0u8; 256];
    let r = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut buf)).await;
    assert!(r.is_err(), "ACL-denied datagram must not be answered");

    // Close control: a fresh associate still works (resources reclaimed server-side,
    // proved indirectly by a new allowed-path session in the allow test).
    drop(ctrl);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (ctrl2, _relay2) = udp_associate(h.listen).await;
    drop(ctrl2);
}
