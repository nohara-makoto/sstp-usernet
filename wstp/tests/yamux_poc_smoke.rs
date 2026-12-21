//! R35 P3 — minimal Yamux PoC smoke test (feature `yamux-poc`).
//!
//! Topology mirrors the intended 1:1 path:
//!   test app -> client front (yamux client) -> Yamux conn -> server (yamux
//!   server) -> upstream -> echo, and back. The front owns the app socket; the
//!   test speaks to it as the remote application would.

#![cfg(feature = "yamux-poc")]

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream as TokioTcpStream;
use tokio::net::{TcpListener, TcpStream};

use wstp_experimental::yamux_poc;

async fn spawn_echo() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            tokio::spawn(async move {
                // Single ordered reflector: read and write the same socket in
                // one task so the echo preserves order (no competing readers).
                let mut c = conn;
                let mut buf = [0u8; 65536];
                loop {
                    let n = match c.read(&mut buf).await {
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    if n == 0 {
                        break;
                    }
                    if c.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

async fn spawn_backend(echo: std::net::SocketAddr) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (srv_io, _) = listener.accept().await.unwrap();
        let upstream = TokioTcpStream::connect(echo).await.unwrap();
        let _ = yamux_poc::run_session(srv_io, upstream, true).await;
    });
    addr
}

fn spawn_front(yamux_addr: std::net::SocketAddr, app_listener: TcpListener) {
    tokio::spawn(async move {
        let (app_conn, _) = app_listener.accept().await.unwrap();
        let cli_io = TokioTcpStream::connect(yamux_addr).await.unwrap();
        let _ = yamux_poc::run_session(cli_io, app_conn, false).await;
    });
}

fn pattern_gen(size: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut v = Vec::with_capacity(size);
    for _ in 0..size {
        x ^= (x << 13) & 0xFFFF_FFFF_FFFF_FFFF;
        x ^= x >> 7;
        x ^= (x << 17) & 0xFFFF_FFFF_FFFF_FFFF;
        v.push((x >> 24) as u8);
    }
    v
}

async fn fd_case(size: usize) {
    let echo = spawn_echo().await;
    let backend = spawn_backend(echo).await;
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    spawn_front(backend, app_listener);

    let payload = pattern_gen(size);
    let app = TokioTcpStream::connect(app_addr).await.unwrap();
    let (mut ar, mut aw) = app.into_split();

    let data = payload.clone();
    let writer = tokio::spawn(async move {
        let mut chunk = Vec::new();
        for c in &data {
            chunk.push(*c);
            if chunk.len() >= 65536 {
                aw.write_all(&chunk).await.unwrap();
                chunk.clear();
            }
        }
        if !chunk.is_empty() {
            aw.write_all(&chunk).await.unwrap();
        }
        let _ = aw.shutdown().await;
    });

    let mut got = Vec::with_capacity(size);
    let mut buf = [0u8; 65536];
    while got.len() < size {
        let n = ar.read(&mut buf).await.unwrap();
        assert!(n > 0, "EOF early at {}/{}", got.len(), size);
        got.extend_from_slice(&buf[..n]);
    }
    writer.await.unwrap();
    assert_eq!(got.len(), payload.len(), "length mismatch ({size})");
    if let Some(pos) = got.iter().zip(&payload).position(|(a, b)| a != b) {
        panic!(
            "{size}: content mismatch at byte {pos} (got {:02x} want {:02x})",
            got[pos], payload[pos]
        );
    }
    assert_eq!(got, payload, "full-duplex content mismatch ({size})");
}

#[tokio::test]
async fn yamux_fd_20mib() {
    fd_case(20 * 1024 * 1024).await;
}

#[tokio::test]
async fn yamux_half_close_small() {
    for size in [1usize, 64, 1024, 64 * 1024] {
        let echo = spawn_echo().await;
        let backend = spawn_backend(echo).await;
        let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_addr = app_listener.local_addr().unwrap();
        spawn_front(backend, app_listener);

        let payload = pattern_gen(size);
        let app = TokioTcpStream::connect(app_addr).await.unwrap();
        let (mut ar, mut aw) = app.into_split();
        let data = payload.clone();
        let writer = tokio::spawn(async move {
            let mut chunk = Vec::new();
            for c in &data {
                chunk.push(*c);
                if chunk.len() >= 4096 {
                    aw.write_all(&chunk).await.unwrap();
                    chunk.clear();
                }
            }
            if !chunk.is_empty() {
                aw.write_all(&chunk).await.unwrap();
            }
            let _ = aw.shutdown().await; // half-close write side
        });
        let mut got = Vec::with_capacity(size);
        let mut buf = [0u8; 8192];
        loop {
            let n = ar.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        writer.await.unwrap();
        assert_eq!(got, payload, "half-close mismatch ({size})");
    }
}
