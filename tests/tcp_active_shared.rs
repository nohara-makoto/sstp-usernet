//! Root-side minimal normal check for the shared active TCP stack.
//!
//! The shared `TcpStack` is driven as the VPN client of a single virtual IP
//! (10.100.0.10) through an in-process packet channel to a passive
//! `netstack-smoltcp` server that bridges to a real OS TCP echo listener.
//! This verifies the shared implementation (client-side active stack) with a
//! real peer, known payload/echo byte match, clean shutdown and resource
//! release. It is not a substitute for the full client/server SSTP test.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::smoltcp::wire::{IpAddress, IpCidr};
use netstack_smoltcp::StackBuilder;
use sstp_usernet::tcp_stack::TcpStack;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};

#[tokio::test]
async fn shared_active_tcp_roundtrip_memory_channel() {
    // Real OS echo peer (the "external" test peer).
    let echo_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let echo_addr = echo_listener.local_addr().expect("echo addr");
    let echo_port = echo_addr.port();
    let echo_task = tokio::spawn(async move {
        let (mut stream, _) = echo_listener.accept().await.expect("accept echo");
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

    // Passive server side of the in-process network: accepts the client's SYN
    // and bridges to the OS echo peer. Its raw stream is the server-to-client
    // direction for the shared active stack.
    let (server, runner, _udp, tcp_listener) = StackBuilder::default()
        .enable_udp(false)
        .enable_tcp(true)
        .enable_icmp(false)
        .mtu(1400)
        .build()
        .expect("build passive server stack");
    let server_runner = tokio::spawn(runner.expect("passive runner"));
    let (mut server_sink, mut server_stream) = server.split();

    // Shared active stack: single virtual client IP, default gateway.
    let (net_in_tx, stack_rx) = mpsc::channel::<Vec<u8>>(256);
    let (stack_tx, mut net_out_rx) = mpsc::channel::<Vec<u8>>(256);
    let notify = Arc::new(Notify::new());
    let stack = TcpStack::spawn(
        IpAddress::v4(10, 100, 0, 10),
        IpCidr::new(IpAddress::v4(10, 100, 0, 10), 24),
        Ipv4Addr::new(10, 100, 0, 1),
        1400,
        8,
        Duration::from_secs(10),
        1,
        notify.clone(),
        stack_rx,
        stack_tx,
    )
    .expect("spawn shared TcpStack");

    // client stack -> passive server
    let client_to_server = tokio::spawn(async move {
        while let Some(packet) = net_out_rx.recv().await {
            if server_sink.send(packet).await.is_err() {
                break;
            }
        }
    });

    // passive server -> client stack
    let server_to_client = tokio::spawn(async move {
        while let Some(packet) = server_stream.next().await {
            match packet {
                Ok(packet) => {
                    if net_in_tx.send(packet).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Accept the passive side and bridge to the OS echo peer.
    let accept_task = tokio::spawn(async move {
        let (virtual_stream, _local, _remote) = tcp_listener
            .expect("tcp listener")
            .next()
            .await
            .expect("passive accept");
        let os_stream = TcpStream::connect(echo_addr)
            .await
            .expect("connect echo peer");
        let (mut vread, mut vwrite) = tokio::io::split(virtual_stream);
        let (mut oread, mut owrite) = tokio::io::split(os_stream);
        let up = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match vread.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if owrite.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let down = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match oread.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if vwrite.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let _ = tokio::try_join!(up, down);
    });

    println!("stage: connect");
    let flow = stack
        .connect(
            SocketAddr::new(IpAddress::v4(127, 0, 0, 1).into(), echo_port),
            Duration::from_secs(5),
        )
        .await
        .expect("shared TcpStack connect");
    println!("stage: connected");
    let mut flow = flow;
    tokio::time::timeout(
        Duration::from_secs(5),
        flow.write_all(b"HELLO-SHARED-STACK"),
    )
    .await
    .expect("write timeout")
    .expect("write");
    println!("stage: written");
    let expected = b"HELLO-SHARED-STACK";
    let mut echoed = Vec::with_capacity(expected.len());
    let mut chunk = [0u8; 64];
    while echoed.len() < expected.len() {
        let n = tokio::time::timeout(Duration::from_secs(5), flow.read(&mut chunk))
            .await
            .expect("read timeout")
            .expect("read");
        assert!(n > 0, "unexpected EOF before full echo");
        echoed.extend_from_slice(&chunk[..n]);
    }
    println!("stage: read {}", echoed.len());
    assert_eq!(echoed, expected, "echo byte mismatch");
    flow.shutdown().await.expect("flow shutdown");
    drop(flow);
    println!("stage: flow closed");

    assert!(
        stack.shutdown(Duration::from_secs(2)).await,
        "shared TcpStack clean shutdown"
    );
    println!("stage: stack shutdown");

    server_runner.abort();
    let _ = server_runner.await;
    client_to_server.abort();
    let _ = client_to_server.await;
    server_to_client.abort();
    let _ = server_to_client.await;
    accept_task.abort();
    let _ = accept_task.await;
    echo_task.abort();
    let _ = echo_task.await;
}
