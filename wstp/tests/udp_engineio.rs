#![cfg(feature = "engineio-client")]
//! E5 over real Engine.IO transports (WS + Polling): SOCKS5 UDP
//! ASSOCIATE through the full stack to a UDP echo target.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::engine_client::{connect_default, ClientTransport};
use wstp_experimental::engine_server::{router, WstpHandler};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::relay::{handle_stream, AllowList, EgressPolicy, RelayLimits};
use wstp_experimental::rpk::{client_config, server_config, server_name};
use wstp_experimental::socks5::run_socks5;

async fn udp_echo() -> SocketAddr {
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

async fn run(transport: ClientTransport) {
    let target = udp_echo().await;
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let on_stream = Arc::new(move |stream: wstp_experimental::adapter::PipeStream| {
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            if let Ok(tls) = acceptor.accept(stream).await {
                handle_stream(
                    tls,
                    EgressPolicy {
                        allow: AllowList::Explicit(vec![(Ipv4Addr::new(127, 0, 0, 0), 8)]),
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    RelayLimits::idle_after(Duration::from_secs(30)),
                )
                .await;
            }
        });
    }) as wstp_experimental::engine_server::StreamHandler;
    let handler = Arc::new(WstpHandler::new(on_stream));
    let transports = match transport {
        ClientTransport::WebSocket => vec![engineioxide::TransportType::Websocket],
        ClientTransport::Polling => vec![engineioxide::TransportType::Polling],
    };
    let app = router(handler, transports, 128);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let connector = TlsConnector::from(ccfg);
    let url = format!("http://{engine_addr}");
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        async move {
            let (_c, stream) = connect_default(&url, transport)
                .await
                .map_err(std::io::Error::other)?;
            connector
                .connect(server_name(), stream)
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
    tokio::time::sleep(Duration::from_millis(300)).await;

    // SOCKS5 UDP ASSOCIATE over real TCP control.
    let mut ctrl = TcpStream::connect(socks_listen).await.unwrap();
    ctrl.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    ctrl.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    ctrl.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut rep = [0u8; 10];
    ctrl.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0, "associate reply {rep:?}");
    let relay = SocketAddr::new(
        Ipv4Addr::new(rep[4], rep[5], rep[6], rep[7]).into(),
        u16::from_be_bytes([rep[8], rep[9]]),
    );

    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp.connect(relay).await.unwrap();
    let mut pkt = vec![0u8, 0, 0, 1];
    pkt.extend_from_slice(
        &target
            .ip()
            .to_string()
            .parse::<Ipv4Addr>()
            .unwrap()
            .octets(),
    );
    pkt.extend_from_slice(&target.port().to_be_bytes());
    pkt.extend_from_slice(b"engineio-udp-echo");
    udp.send(&pkt).await.unwrap();
    let mut buf = [0u8; 4096];
    let (n, _) = tokio::time::timeout(Duration::from_secs(15), udp.recv_from(&mut buf))
        .await
        .expect("udp reply timeout")
        .unwrap();
    assert!(
        buf[..n].ends_with(b"engineio-udp-echo"),
        "reply={:?}",
        &buf[..n]
    );
    drop(ctrl);
}

#[tokio::test]
async fn udp_over_engineio_websocket() {
    run(ClientTransport::WebSocket).await;
}

#[tokio::test]
async fn udp_over_engineio_polling() {
    run(ClientTransport::Polling).await;
}
