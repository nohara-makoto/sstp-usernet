//! F: explicit deny wins over allow (allow+deny overlap) for TCP and UDP,
//! using the real relay paths (connect + UDP flow handler) and loopback targets.
//! Ensures an explicit deny blocks egress even when an allow covers the same
//! destination, and that allow-only still works (no over-blocking).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UdpSocket;
use wstp_experimental::relay::{
    connect_egress_with_internal, encode_udp_frame, handle_udp_stream_with_gateway, AllowList,
    EgressPolicy, ResolverContext, SessionBinding,
};

fn v4(sa: SocketAddr) -> Ipv4Addr {
    match sa.ip() {
        IpAddr::V4(v) => v,
        _ => panic!("expected ipv4"),
    }
}

fn policy(target: Ipv4Addr, deny: bool) -> EgressPolicy {
    EgressPolicy {
        allow: AllowList::Explicit(vec![(target, 32)]),
        deny_cidrs: if deny { vec![(target, 32)] } else { Vec::new() },
        allow_public: false,
    }
}

fn ctx(addr: IpAddr, port: u16, policy: &EgressPolicy) -> ResolverContext {
    ResolverContext {
        addr: addr.to_string(),
        port,
        principal: "alice".into(),
        session_id: 1,
        authz_generation: 1,
        policy: policy.clone(),
        // No internal resolver in this test: the external path uses the
        // separately passed policy. Unbound keeps a future resolver fail-closed.
        binding: SessionBinding::unbound(),
        deadline: std::time::Instant::now() + Duration::from_secs(5),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

#[tokio::test]
async fn tcp_explicit_deny_over_allow_is_rejected() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let v4 = v4(addr);
    // allow+deny overlap -> denied before connect
    let denied = policy(v4, true);
    let r = connect_egress_with_internal(
        ctx(addr.ip(), addr.port(), &denied),
        &denied,
        None,
        None,
        Duration::from_secs(3),
    )
    .await;
    assert!(
        r.is_err(),
        "explicit deny must win over allow for TCP connect"
    );
    // allow-only -> connects and echoes
    let allow = policy(v4, false);
    let mut s = connect_egress_with_internal(
        ctx(addr.ip(), addr.port(), &allow),
        &allow,
        None,
        None,
        Duration::from_secs(3),
    )
    .await
    .expect("allow-only TCP should connect");
    let (mut stream, _) = listener.accept().await.unwrap();
    s.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
}

#[tokio::test]
async fn udp_explicit_deny_over_allow_drops_datagram() {
    let echo = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let target = echo.local_addr().unwrap();
    let tv4 = v4(target);
    let packets = Arc::new(AtomicUsize::new(0));
    let e2 = echo.clone();
    let p2 = packets.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, peer)) = e2.recv_from(&mut buf).await {
            p2.fetch_add(1, Ordering::SeqCst);
            let _ = e2.send_to(&buf[..n], peer).await;
        }
    });

    let (mut c_deny, s_deny) = tokio::io::duplex(64);
    let (mut c_ok, s_ok) = tokio::io::duplex(64);
    let h_deny = tokio::spawn(async move {
        handle_udp_stream_with_gateway(s_deny, policy(tv4, true), Default::default()).await;
    });
    let h_ok = tokio::spawn(async move {
        handle_udp_stream_with_gateway(s_ok, policy(tv4, false), Default::default()).await;
    });

    // denied datagram
    c_deny
        .write_all(&encode_udp_frame(1, tv4, target.port(), b"denied-payload").unwrap())
        .await
        .unwrap();
    // allowed datagram
    c_ok.write_all(&encode_udp_frame(2, tv4, target.port(), b"allowed-payload").unwrap())
        .await
        .unwrap();

    // allowed: expect the relayed response framed back on c_ok
    let resp = tokio::time::timeout(Duration::from_secs(3), async {
        let mut hdr = [0u8; 12];
        c_ok.read_exact(&mut hdr).await.ok()?;
        let len = u16::from_be_bytes([hdr[10], hdr[11]]) as usize;
        let mut payload = vec![0u8; len];
        c_ok.read_exact(&mut payload).await.ok()?;
        Some(payload)
    })
    .await;
    let payload = resp
        .ok()
        .flatten()
        .expect("allow-only UDP should relay a response");
    assert_eq!(payload.as_slice(), b"allowed-payload");

    // denied must not reach the echo: total packets == 1 (allowed only)
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        packets.load(Ordering::SeqCst),
        1,
        "denied datagram must not reach the echo (deny wins)"
    );

    drop(c_deny);
    drop(c_ok);
    h_deny.abort();
    h_ok.abort();
}
