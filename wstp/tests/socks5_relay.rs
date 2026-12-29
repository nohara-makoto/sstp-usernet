//! E1: SOCKS5 CONNECT over inner TLS 1.3 RPK to a TCP echo target,
//! with egress policy and half-close propagation.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::keys::generate_identity;
use wstp_experimental::relay::{handle_stream, AllowList, EgressPolicy, RelayLimits};
use wstp_experimental::rpk::{client_config, server_config, server_name};
use wstp_experimental::socks5::run_socks5;

async fn connect_retry(addr: SocketAddr) -> TcpStream {
    for _ in 0..100 {
        if let Ok(s) = TcpStream::connect(addr).await {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    TcpStream::connect(addr).await.unwrap()
}

async fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match s.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if s.write_all(&buf[..n]).await.is_err() {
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

#[tokio::test]
async fn socks5_connect_echo_and_half_close() {
    let target = echo_server().await;
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let connector = TlsConnector::from(ccfg);

    // Server-half handoff channel.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<PipeStream>(16);
    let policy = EgressPolicy {
        allow: AllowList::Explicit(vec![(Ipv4Addr::new(127, 0, 0, 0), 8)]),
        ..Default::default()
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

    // Client factory: one PipeStream pair + inner TLS per flow.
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
    let socks_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    // Bind probe to learn a free port, then run server on it.
    let probe = TcpListener::bind(socks_addr).await.unwrap();
    let socks_listen = probe.local_addr().unwrap();
    drop(probe);
    tokio::spawn(run_socks5(
        socks_listen,
        Arc::new(factory),
        Duration::from_secs(10),
    ));

    // SOCKS5 client handshake.
    let mut app = connect_retry(socks_listen).await;
    app.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    app.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    let mut req = vec![5, 1, 0, 1];
    req.extend_from_slice(
        &target
            .ip()
            .to_string()
            .parse::<Ipv4Addr>()
            .unwrap()
            .octets(),
    );
    req.extend_from_slice(&target.port().to_be_bytes());
    app.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    app.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0, "SOCKS5 connect must succeed: {rep:?}");

    let payload: Vec<u8> = (0..3000u32).map(|i| (i % 241) as u8).collect();
    app.write_all(&payload).await.unwrap();
    app.shutdown().await.unwrap(); // half-close
    let mut got = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = app.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, payload, "echo after half-close must be complete");
}

#[tokio::test]
async fn socks5_denied_target_gets_error_reply() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let connector = TlsConnector::from(ccfg);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<PipeStream>(16);
    tokio::spawn(async move {
        while let Some(server_half) = rx.recv().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(server_half).await {
                    // Default policy: loopback/private denied.
                    handle_stream(
                        tls,
                        EgressPolicy::default(),
                        Duration::from_secs(3),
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
    let socks_listen = probe.local_addr().unwrap();
    drop(probe);
    tokio::spawn(run_socks5(
        socks_listen,
        Arc::new(factory),
        Duration::from_secs(10),
    ));

    let mut app = connect_retry(socks_listen).await;
    app.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    app.read_exact(&mut g).await.unwrap();
    // CONNECT 127.0.0.1:9 must be denied by default policy.
    let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
    req.extend_from_slice(&9u16.to_be_bytes());
    app.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    app.read_exact(&mut rep).await.unwrap();
    assert_ne!(rep[1], 0, "denied target must not report success");
    let _ = ReadBuf::new(&mut []);
}

#[tokio::test]
async fn abrupt_app_disconnect_reclaims_relay() {
    // Reuse the harness pattern: echo target + inner-TLS relay + SOCKS5.
    // First flow is dropped abruptly mid-stream; a second flow must
    // still succeed, proving the relay task/target were reclaimed.
    let target = echo_server().await;
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let connector = TlsConnector::from(ccfg);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<PipeStream>(16);
    let policy = EgressPolicy {
        allow: AllowList::Explicit(vec![(Ipv4Addr::new(127, 0, 0, 0), 8)]),
        ..Default::default()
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
    let socks_listen = probe.local_addr().unwrap();
    drop(probe);
    tokio::spawn(run_socks5(
        socks_listen,
        Arc::new(factory),
        Duration::from_secs(10),
    ));

    async fn socks_connect(addr: SocketAddr, target: SocketAddr) -> TcpStream {
        let mut app = connect_retry(addr).await;
        app.write_all(&[5, 1, 0]).await.unwrap();
        let mut g = [0u8; 2];
        app.read_exact(&mut g).await.unwrap();
        assert_eq!(g, [5, 0]);
        let mut req = vec![5, 1, 0, 1];
        req.extend_from_slice(
            &target
                .ip()
                .to_string()
                .parse::<Ipv4Addr>()
                .unwrap()
                .octets(),
        );
        req.extend_from_slice(&target.port().to_be_bytes());
        app.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        app.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0);
        app
    }

    // Flow 1: send partial data then drop abruptly (no shutdown).
    let mut app1 = socks_connect(socks_listen, target).await;
    app1.write_all(b"partial-data").await.unwrap();
    drop(app1);
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Flow 2 must succeed end-to-end (relay/target reclaimed).
    let mut app2 = socks_connect(socks_listen, target).await;
    app2.write_all(b"second-flow").await.unwrap();
    app2.shutdown().await.unwrap();
    let mut got = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = app2.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, b"second-flow");
}

#[tokio::test]
async fn socks5_rejected_method_gets_0xff_and_closes() {
    // The factory must never run: a rejected greeting must not open a flow.
    let factory = || async {
        Err::<wstp_experimental::adapter::PipeStream, std::io::Error>(std::io::Error::other(
            "factory must not be called for a rejected method",
        ))
    };
    let socks_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let probe = TcpListener::bind(socks_addr).await.unwrap();
    let socks_listen = probe.local_addr().unwrap();
    drop(probe);
    tokio::spawn(run_socks5(
        socks_listen,
        Arc::new(factory),
        Duration::from_secs(10),
    ));

    let mut app = connect_retry(socks_listen).await;
    // Offer only username/password (0x02): no no-auth method.
    app.write_all(&[5, 1, 0x02]).await.unwrap();
    let mut g = [0u8; 2];
    app.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0xFF], "rejected method must get 0xFF");

    // The connection must close without processing a CONNECT (no 0x00/0x02).
    let mut req = vec![5, 1, 0, 1];
    req.extend_from_slice(&[10, 0, 0, 1]);
    req.extend_from_slice(&12345u16.to_be_bytes());
    app.write_all(&req).await.unwrap();
    let mut tail = [0u8; 1];
    let n = tokio::time::timeout(Duration::from_secs(5), app.read(&mut tail))
        .await
        .expect("close timeout")
        .expect("close read");
    assert_eq!(n, 0, "server must close after rejecting the method");
}
