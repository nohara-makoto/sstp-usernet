#![cfg(feature = "credits")]

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use wstp_experimental::credit::{
    run_client, run_server, Config, OP_CREDIT, OP_DATA, OP_DONE, OP_FINAL, OP_HANDSHAKE,
};

fn cfg(window: u64) -> Config {
    Config::new(
        window,
        65536,
        4096,
        16 * 1024 * 1024,
        Duration::from_secs(10),
    )
}

fn payload(n: usize) -> Vec<u8> {
    (0..n as u32).map(|i| (i % 251) as u8).collect()
}

async fn run_case(window: u64, len: usize) {
    let (mut a, mut b) = tokio::io::duplex(256 * 1024);
    let data = payload(len);
    let c = cfg(window);
    let server = async { run_server(&mut a, &c).await };
    let client = async { run_client(&mut b, &data, &c).await };
    let (sr, cr) = tokio::join!(server, client);
    assert!(sr.is_ok(), "server error: {:?}", sr.err());
    assert!(cr.is_ok(), "client error: {:?}", cr.err());
}

#[tokio::test]
async fn credit_roundtrip_small_window() {
    run_case(4096, 100_000).await;
}

#[tokio::test]
async fn credit_roundtrip_default_window() {
    run_case(65536, 200_000).await;
}

#[tokio::test]
async fn credit_roundtrip_tiny_window() {
    run_case(64, 5000).await;
}

fn mk_handshake(rx: u64, max_frame: u32, max_frames: u32, max_total: u64) -> Vec<u8> {
    let mut v = vec![OP_HANDSHAKE, wstp_experimental::credit::CRED_VERSION];
    v.extend_from_slice(&rx.to_be_bytes());
    v.extend_from_slice(&max_frame.to_be_bytes());
    v.extend_from_slice(&max_frames.to_be_bytes());
    v.extend_from_slice(&max_total.to_be_bytes());
    v
}

fn mk_data(p: &[u8]) -> Vec<u8> {
    let mut v = vec![OP_DATA];
    v.extend_from_slice(&(p.len() as u32).to_be_bytes());
    v.extend_from_slice(p);
    v
}

fn mk_final(total: u64, hash: &[u8; 32]) -> Vec<u8> {
    let mut v = vec![OP_FINAL];
    v.extend_from_slice(&total.to_be_bytes());
    v.extend_from_slice(hash);
    v
}

#[tokio::test]
async fn server_rejects_oversized_single_frame() {
    let (mut peer, mut server) = tokio::io::duplex(64 * 1024);
    let c = cfg(4096);
    let server_task = async { run_server(&mut server, &c).await };
    let peer_task = async move {
        peer.write_all(&mk_handshake(4096, 65536, 4096, 16 * 1024 * 1024))
            .await
            .unwrap();
        // One frame larger than the server's receive capacity: fail closed.
        peer.write_all(&mk_data(&[0u8; 5000])).await.unwrap();
        let _ = peer.shutdown().await;
    };
    let (sr, _) = tokio::join!(server_task, peer_task);
    assert!(
        sr.is_err(),
        "server should reject oversized frame, got {sr:?}"
    );
}

#[tokio::test]
async fn server_rejects_final_hash_mismatch() {
    let (mut peer, mut server) = tokio::io::duplex(64 * 1024);
    let c = cfg(65536);
    let server_task = async { run_server(&mut server, &c).await };
    let peer_task = async move {
        peer.write_all(&mk_handshake(65536, 65536, 4096, 16 * 1024 * 1024))
            .await
            .unwrap();
        peer.write_all(&mk_data(b"hello credit")).await.unwrap();
        let wrong = [0u8; 32];
        peer.write_all(&mk_final(11, &wrong)).await.unwrap();
        let _ = peer.shutdown().await;
    };
    let (sr, _) = tokio::join!(server_task, peer_task);
    assert!(
        sr.is_err(),
        "server should reject FINAL hash mismatch, got {sr:?}"
    );
}

#[tokio::test]
async fn server_rejects_unknown_opcode() {
    let (mut peer, mut server) = tokio::io::duplex(64 * 1024);
    let c = cfg(65536);
    let server_task = async { run_server(&mut server, &c).await };
    let peer_task = async move {
        peer.write_all(&mk_handshake(65536, 65536, 4096, 16 * 1024 * 1024))
            .await
            .unwrap();
        peer.write_all(&[0x99]).await.unwrap();
        let _ = peer.shutdown().await;
    };
    let (sr, _) = tokio::join!(server_task, peer_task);
    assert!(
        sr.is_err(),
        "server should reject unknown opcode, got {sr:?}"
    );
}

/// Bad server: performs the handshake, consumes the client's DATA/FINAL, then
/// replies with a DONE carrying a wrong hash. The client must fail closed.
async fn bad_server_done_mismatch(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    payload_len: usize,
) {
    let mut b = [0u8; 26];
    stream.read_exact(&mut b).await.unwrap();
    stream
        .write_all(&mk_handshake(65536, 65536, 4096, 16 * 1024 * 1024))
        .await
        .unwrap();
    loop {
        let mut op = [0u8; 1];
        stream.read_exact(&mut op).await.unwrap();
        match op[0] {
            OP_DATA => {
                let mut lb = [0u8; 4];
                stream.read_exact(&mut lb).await.unwrap();
                let n = u32::from_be_bytes(lb) as usize;
                let mut p = vec![0u8; n];
                stream.read_exact(&mut p).await.unwrap();
            }
            OP_CREDIT => {
                let mut b = [0u8; 9];
                stream.read_exact(&mut b).await.unwrap();
            }
            OP_FINAL => {
                let mut b = [0u8; 40];
                stream.read_exact(&mut b).await.unwrap();
                break;
            }
            OP_HANDSHAKE => {
                let mut b = [0u8; 25];
                stream.read_exact(&mut b).await.unwrap();
            }
            _ => break,
        }
    }
    let mut done = vec![OP_DONE];
    done.extend_from_slice(&(payload_len as u64).to_be_bytes());
    let wrong = [0u8; 32];
    done.extend_from_slice(&wrong);
    stream.write_all(&done).await.unwrap();
}

#[tokio::test]
async fn client_rejects_bad_done() {
    let (mut server_side, mut client_side) = tokio::io::duplex(64 * 1024);
    let c = cfg(4096);
    let data = payload(1000);
    let len = data.len();
    let server_task = async move {
        bad_server_done_mismatch(&mut server_side, len).await;
    };
    let client_task = async move { run_client(&mut client_side, &data, &c).await };
    let (_, cr) = tokio::join!(server_task, client_task);
    assert!(cr.is_err(), "client should reject bad DONE, got {cr:?}");
}
