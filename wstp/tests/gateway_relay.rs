//! U1: WSTP virtual-gateway local TCP/UDP relay.
//!
//! The gateway is the server's own virtual IP (10.100.0.1 in these tests) on
//! explicitly allowed ports. A local echo/UDP service listens on 127.0.0.1:
//! the same port. Tests verify:
//! - allowed gateway TCP/UDP is relayed locally with data/boundaries intact;
//! - a gateway port that is not allowed is denied (no external fallback);
//! - an allowed gateway port with a policy ACL deny is dropped (no local
//!   fallback, even though 127.0.0.1:<port> is listening);
//! - UDP gateway replies are framed with the original gateway destination.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::keys::generate_identity;
use wstp_experimental::relay::{
    handle_stream_with_gateway, AllowList, EgressPolicy, GatewayConfig, RelayLimits,
};
use wstp_experimental::rpk::{client_config, server_config, server_name};
use wstp_experimental::socks5::run_socks5;

const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);

fn gateway_target(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(GATEWAY), port)
}

fn gateway_policy(allow_gateway: bool) -> EgressPolicy {
    let allow_cidrs = if allow_gateway {
        vec![(GATEWAY, 32)]
    } else {
        vec![(Ipv4Addr::new(127, 0, 0, 1), 32)]
    };
    EgressPolicy {
        allow: AllowList::Explicit(allow_cidrs),
        deny_cidrs: Vec::new(),
        allow_public: false,
    }
}

async fn spawn_server(policy: EgressPolicy, gateway: GatewayConfig) -> SocketAddr {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let connector = TlsConnector::from(ccfg);
    let (tx, mut rx) = mpsc::channel::<PipeStream>(16);
    tokio::spawn(async move {
        while let Some(server_half) = rx.recv().await {
            let acceptor = acceptor.clone();
            let policy = policy.clone();
            let gateway = gateway.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(server_half).await {
                    // R42 (review 8120358284): test-fixture-only fix for the
                    // E0061 API mismatch — the product signature gained a
                    // session CancellationToken as its 6th argument. A fresh
                    // (never-cancelled) token mirrors exactly what the
                    // product's own backward-compatible `handle_stream`
                    // wrapper passes, so the test's execution conditions are
                    // unchanged.
                    handle_stream_with_gateway(
                        tls,
                        policy,
                        gateway,
                        Duration::from_secs(5),
                        RelayLimits::idle_after(Duration::from_secs(30)),
                        tokio_util::sync::CancellationToken::new(),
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
    listen
}

async fn tcp_echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    addr
}

async fn udp_echo() -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            let Ok((n, peer)) = sock.recv_from(&mut buf).await else {
                break;
            };
            let _ = sock.send_to(&buf[..n], peer).await;
        }
    });
    addr
}

async fn udp_echo_on(ip: Ipv4Addr) -> SocketAddr {
    let sock = UdpSocket::bind((ip, 0)).await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            let Ok((n, peer)) = sock.recv_from(&mut buf).await else {
                break;
            };
            let _ = sock.send_to(&buf[..n], peer).await;
        }
    });
    addr
}

async fn tcp_echo_on(ip: Ipv4Addr) -> SocketAddr {
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    addr
}

async fn free_tcp_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p = l.local_addr().unwrap().port();
    drop(l);
    p
}

async fn free_udp_port() -> u16 {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let p = s.local_addr().unwrap().port();
    drop(s);
    p
}

async fn socks_connect(listen: SocketAddr, target: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(listen).await.unwrap();
    s.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    let mut req = vec![5, 1, 0, 1];
    let ip = match target.ip() {
        IpAddr::V4(v4) => v4,
        _ => panic!("gateway test targets must be IPv4"),
    };
    req.extend_from_slice(&ip.octets());
    req.extend_from_slice(&target.port().to_be_bytes());
    s.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0, "SOCKS5 connect must succeed: {rep:?}");
    s
}

async fn socks_connect_reply(listen: SocketAddr, target: SocketAddr) -> [u8; 10] {
    let mut s = TcpStream::connect(listen).await.unwrap();
    s.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    let mut req = vec![5, 1, 0, 1];
    let ip = match target.ip() {
        IpAddr::V4(v4) => v4,
        _ => panic!("gateway test targets must be IPv4"),
    };
    req.extend_from_slice(&ip.octets());
    req.extend_from_slice(&target.port().to_be_bytes());
    s.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    rep
}

async fn udp_associate(listen: SocketAddr) -> (TcpStream, SocketAddr) {
    let mut c = TcpStream::connect(listen).await.unwrap();
    c.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    c.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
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
async fn tcp_gateway_allowed_relays_to_local_service() {
    let echo = tcp_echo().await;
    let gw = GatewayConfig::new(GATEWAY, vec![echo.port()], vec![]);
    let listen = spawn_server(gateway_policy(true), gw).await;

    let mut s = socks_connect(listen, gateway_target(echo.port())).await;
    let payload: Vec<u8> = (0..3000).map(|i| (i % 241) as u8).collect();
    s.write_all(&payload).await.unwrap();
    s.shutdown().await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = s.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload, "gateway TCP echo must be complete");
}

#[tokio::test]
async fn tcp_gateway_denied_port_gets_denied() {
    let echo = tcp_echo().await;
    let denied = loop {
        let p = free_tcp_port().await;
        if p != echo.port() {
            break p;
        }
    };
    let gw = GatewayConfig::new(GATEWAY, vec![echo.port()], vec![]);
    let listen = spawn_server(gateway_policy(true), gw).await;

    let rep = socks_connect_reply(listen, SocketAddr::new(IpAddr::V4(GATEWAY), denied)).await;
    assert_ne!(
        rep[1], 0,
        "gateway port not in the allow list must be denied, not forwarded"
    );
}

#[tokio::test]
async fn tcp_gateway_acl_denied_does_not_use_local_service() {
    let echo = tcp_echo().await;
    let gw = GatewayConfig::new(GATEWAY, vec![echo.port()], vec![]);
    // The local echo on 127.0.0.1:<echo.port> is up, but the policy does not
    // allow the gateway IP, so the local relay must be denied (no fallback).
    let listen = spawn_server(gateway_policy(false), gw).await;

    let rep = socks_connect_reply(listen, gateway_target(echo.port())).await;
    assert_ne!(
        rep[1], 0,
        "gateway ACL deny must not fall back to the local service"
    );
}

#[tokio::test]
async fn udp_gateway_allowed_relays_boundaries() {
    let echo = udp_echo().await;
    let gw = GatewayConfig::new(GATEWAY, vec![], vec![echo.port()]);
    let listen = spawn_server(gateway_policy(true), gw).await;

    let (_ctrl, relay_addr) = udp_associate(listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();
    udp.send(&socks_udp_packet(
        gateway_target(echo.port()),
        b"first-datagram",
    ))
    .await
    .unwrap();
    udp.send(&socks_udp_packet(gateway_target(echo.port()), b"2nd"))
        .await
        .unwrap();

    let mut buf = [0u8; 4096];
    let (n1, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .expect("first reply timeout")
        .unwrap();
    assert!(buf[..n1].ends_with(b"first-datagram"));
    let (n2, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .expect("second reply timeout")
        .unwrap();
    assert!(buf[..n2].ends_with(b"2nd"));
}

#[tokio::test]
async fn udp_gateway_denied_port_gets_no_reply() {
    let echo = udp_echo().await;
    let denied = loop {
        let p = free_udp_port().await;
        if p != echo.port() {
            break p;
        }
    };
    let gw = GatewayConfig::new(GATEWAY, vec![], vec![echo.port()]);
    let listen = spawn_server(gateway_policy(true), gw).await;

    let (_ctrl, relay_addr) = udp_associate(listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();
    udp.send(&socks_udp_packet(
        SocketAddr::new(IpAddr::V4(GATEWAY), denied),
        b"must-not-pass",
    ))
    .await
    .unwrap();
    let mut buf = [0u8; 256];
    let r = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut buf)).await;
    assert!(
        r.is_err(),
        "denied UDP gateway datagram must not be answered"
    );
}

#[tokio::test]
async fn udp_gateway_acl_denied_gets_no_reply() {
    let echo = udp_echo().await;
    let gw = GatewayConfig::new(GATEWAY, vec![], vec![echo.port()]);
    // Local UDP echo is up, but the gateway IP is not allowed by the ACL.
    let listen = spawn_server(gateway_policy(false), gw).await;

    let (_ctrl, relay_addr) = udp_associate(listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();
    udp.send(&socks_udp_packet(
        gateway_target(echo.port()),
        b"must-not-pass",
    ))
    .await
    .unwrap();
    let mut buf = [0u8; 256];
    let r = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut buf)).await;
    assert!(
        r.is_err(),
        "ACL-denied UDP gateway datagram must not be answered"
    );
}

#[tokio::test]
async fn base_intersection_tcp_udp_allowed_and_wstp_only_denied() {
    let common_allow = [
        (Ipv4Addr::new(127, 0, 0, 1), 32),
        (Ipv4Addr::new(127, 0, 0, 2), 32),
    ];
    let wstp_allow = [
        (Ipv4Addr::new(127, 0, 0, 1), 32),
        (Ipv4Addr::new(127, 0, 0, 2), 32),
        // WSTP-only must be denied after intersection.
        (Ipv4Addr::new(127, 0, 0, 3), 32),
    ];
    let common = EgressPolicy {
        allow: AllowList::Explicit(common_allow.to_vec()),
        deny_cidrs: Vec::new(),
        allow_public: false,
    };
    let wstp = EgressPolicy {
        allow: AllowList::Explicit(wstp_allow.to_vec()),
        deny_cidrs: Vec::new(),
        allow_public: false,
    };
    let policy = EgressPolicy::intersect_layers(&common, &wstp);
    assert!(policy.is_allowed("127.0.0.2".parse().unwrap()));
    assert!(!policy.is_allowed("127.0.0.3".parse().unwrap()));

    let echo = tcp_echo_on(Ipv4Addr::new(127, 0, 0, 2)).await;
    let listen = spawn_server(policy.clone(), GatewayConfig::default()).await;

    // TCP allowed through the intersection.
    let mut s = socks_connect(listen, echo).await;
    let payload = b"intersection-tcp-payload";
    s.write_all(payload).await.unwrap();
    s.shutdown().await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = s.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload);

    // TCP denied (WSTP-only), no local fallback.
    let denied_port = free_tcp_port().await;
    let rep = socks_connect_reply(
        listen,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 3)), denied_port),
    )
    .await;
    assert_ne!(
        rep[1], 0,
        "WSTP-only TCP allow must not survive intersection"
    );

    // UDP allowed through the intersection.
    let udp_echo = udp_echo_on(Ipv4Addr::new(127, 0, 0, 2)).await;
    let (_ctrl, relay_addr) = udp_associate(listen).await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay_addr).await.unwrap();
    udp.send(&socks_udp_packet(udp_echo, b"udp-intersection"))
        .await
        .unwrap();
    let mut buf = [0u8; 256];
    let (n, _) = tokio::time::timeout(Duration::from_secs(10), udp.recv_from(&mut buf))
        .await
        .expect("UDP allowed reply timeout")
        .unwrap();
    assert!(buf[..n].ends_with(b"udp-intersection"));

    // UDP denied (WSTP-only) gets no reply. Use a fresh association/
    // flow: the UDP associate flow is bound to the first destination,
    // so reusing it would test flow reuse, not policy intersection.
    drop(udp);
    drop(_ctrl);
    let (_ctrl2, relay_addr2) = udp_associate(listen).await;
    let denied_udp = free_udp_port().await;
    let udp2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp2.connect(relay_addr2).await.unwrap();
    udp2.send(&socks_udp_packet(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 3)), denied_udp),
        b"must-not-pass",
    ))
    .await
    .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(3), udp2.recv_from(&mut buf)).await;
    assert!(
        r.is_err(),
        "WSTP-only UDP allow must not survive intersection"
    );
}
