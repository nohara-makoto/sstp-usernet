#![cfg(feature = "relay-credits")]
//! R32 integration tests for the experimental credit relay bridge
//! (`relay_credit`). These exercise the framed prelude, directional byte/frame
//! credits, FIN/half-close, idle timeout, fail-closed negatives, and concurrent
//! session isolation without altering production CONNECT/STATUS bytes.
//!
//! Topology per flow:
//!   test app <-> client bridge raw <-> (credit) <-> server bridge credit <-> raw <-> target
//! The credit stream is a plain TCP connection standing in for the Engine.IO
//! inner-TLS stream; the raw streams are plain TCP (app and target).

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wstp_experimental::relay_credit::{
    self, Config, CreditError, CAP_CREDIT, DIR0, DIR1, OP_DATA, OP_PRELUDE, RELAY_VERSION,
};

const ECHO: u8 = 0;
const ACK: u8 = 1;

fn test_cfg(window: u64, max_frame: u32, idle: Duration) -> Config {
    Config::new(window, max_frame, 4096, 16 * 1024 * 1024, idle)
}

async fn setup(
    cfg: Config,
    target_mode: u8,
) -> (
    TcpStream,
    tokio::task::JoinHandle<Result<(), CreditError>>,
    tokio::task::JoinHandle<Result<(), CreditError>>,
) {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    // Target: immediate echo (ECHO) or read-until-EOF then respond+close-write (ACK).
    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let mut buf = [0u8; 16 * 1024];
        if target_mode == ECHO {
            loop {
                match r.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if w.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        } else {
            let mut data = Vec::new();
            loop {
                match r.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            let mut resp = Vec::new();
            resp.extend_from_slice(b"ACK[");
            resp.extend_from_slice(&data);
            resp.push(b']');
            let _ = w.write_all(&resp).await;
            let _ = w.shutdown().await;
        }
    });

    // Server bridge: prelude (server first) + credit_bridge(dir0_outbound=false).
    let server_cfg = cfg.clone();
    let server_bridge = tokio::spawn(async move {
        let (mut credit_server, _) = credit_listener.accept().await.unwrap();
        let target_client = TcpStream::connect(target_addr).await.unwrap();
        let pre = relay_credit::exchange_prelude(false, &mut credit_server, &server_cfg)
            .await
            .expect("server prelude");
        relay_credit::credit_bridge(credit_server, target_client, false, &server_cfg, &pre).await
    });

    // Client bridge: prelude (client first) + credit_bridge(dir0_outbound=true).
    let client_cfg = cfg.clone();
    let client_bridge = tokio::spawn(async move {
        let mut credit_client = TcpStream::connect(credit_addr).await.unwrap();
        let (app_server, _) = app_listener.accept().await.unwrap();
        let pre = relay_credit::exchange_prelude(true, &mut credit_client, &client_cfg)
            .await
            .expect("client prelude");
        relay_credit::credit_bridge(credit_client, app_server, true, &client_cfg, &pre).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    drop(target_task); // detached; exits when the target socket closes
    (app, client_bridge, server_bridge)
}

/// Transfer a full-duplex flow: concurrently read the echo/download while
/// writing the upload, then half-close upload and drain to EOF. Reading
/// concurrently avoids download backpressure deadlocking the upload.
async fn transfer(app: TcpStream, payload: &[u8]) -> Vec<u8> {
    let (mut r, mut w) = tokio::io::split(app);
    let reader = tokio::spawn(async move {
        let mut v = Vec::new();
        r.read_to_end(&mut v).await.unwrap();
        v
    });
    w.write_all(payload).await.unwrap();
    w.shutdown().await.unwrap(); // FIN upload
    reader.await.unwrap()
}

async fn await_bridges(
    cb: tokio::task::JoinHandle<Result<(), CreditError>>,
    sb: tokio::task::JoinHandle<Result<(), CreditError>>,
) {
    let c = tokio::time::timeout(Duration::from_secs(10), cb)
        .await
        .expect("client bridge timeout")
        .expect("client bridge panicked");
    let s = tokio::time::timeout(Duration::from_secs(10), sb)
        .await
        .expect("server bridge timeout")
        .expect("server bridge panicked");
    assert!(c.is_ok() && s.is_ok());
}

#[tokio::test]
async fn bidirectional_exact_with_credit_exhaustion() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(30));
    let (app, cb, sb) = setup(cfg, ECHO).await;
    let payload: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    let got = transfer(app, &payload).await;
    assert_eq!(
        got.len(),
        payload.len(),
        "len {} vs {}",
        got.len(),
        payload.len()
    );
    if let Some(d) = got.iter().zip(payload.iter()).position(|(a, b)| a != b) {
        panic!(
            "first diff at {d}: got[{:?}] payload[{:?}]",
            &got[d..d.min(48)],
            &payload[d..d.min(48)]
        );
    }
    assert_eq!(got, payload, "echo mismatch under credit exhaustion");
    await_bridges(cb, sb).await;
}

#[tokio::test]
async fn half_close_upload_propagates_and_download_fin() {
    let cfg = test_cfg(512, 128, Duration::from_secs(30));
    let (app, cb, sb) = setup(cfg, ACK).await;
    let got = transfer(app, b"hello half-close").await;
    assert_eq!(got, b"ACK[hello half-close]");
    await_bridges(cb, sb).await;
}

#[tokio::test]
async fn concurrent_sessions_are_isolated() {
    let cfg = test_cfg(2048, 512, Duration::from_secs(30));
    let (a_app, a_cb, a_sb) = setup(cfg.clone(), ECHO).await;
    let (b_app, b_cb, b_sb) = setup(cfg, ECHO).await;
    let pa: Vec<u8> = (0..64 * 1024).map(|i| (i as u8).wrapping_mul(7)).collect();
    let pb: Vec<u8> = (0..64 * 1024).map(|i| (i as u8).wrapping_mul(13)).collect();
    let pa_task = pa.clone();
    let pb_task = pb.clone();
    let ta = tokio::spawn(async move { transfer(a_app, &pa_task).await });
    let tb = tokio::spawn(async move { transfer(b_app, &pb_task).await });
    let ra = ta.await.unwrap();
    let rb = tb.await.unwrap();
    assert_eq!(ra.len(), pa.len(), "A len {} vs {}", ra.len(), pa.len());
    assert_eq!(rb.len(), pb.len(), "B len {} vs {}", rb.len(), pb.len());
    assert_eq!(ra, pa, "session A cross-talked");
    assert_eq!(rb, pb, "session B cross-talked");
    await_bridges(a_cb, a_sb).await;
    await_bridges(b_cb, b_sb).await;
}

fn bad_prelude(version: u16, caps: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(31);
    v.push(OP_PRELUDE);
    v.extend_from_slice(&version.to_be_bytes());
    v.extend_from_slice(&caps.to_be_bytes());
    v.extend_from_slice(&1024u64.to_be_bytes());
    v.extend_from_slice(&256u32.to_be_bytes());
    v.extend_from_slice(&64u32.to_be_bytes());
    v.extend_from_slice(&((1u64) << 20).to_be_bytes());
    v
}

async fn spawn_prelude_server(
    cfg: Config,
) -> (TcpStream, tokio::task::JoinHandle<Result<(), CreditError>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (s, _) = listener.accept().await.unwrap();
        let mut s = s;
        relay_credit::exchange_prelude(false, &mut s, &cfg)
            .await
            .map(|_| ())
    });
    let c = TcpStream::connect(addr).await.unwrap();
    (c, server)
}

#[tokio::test]
async fn prelude_version_mismatch_fails_closed() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(5));
    let (mut c, server) = spawn_prelude_server(cfg).await;
    c.write_all(&bad_prelude(2, CAP_CREDIT)).await.unwrap();
    let res = server.await.unwrap();
    assert!(matches!(res, Err(CreditError::Unsupported(_))));
}

#[tokio::test]
async fn prelude_missing_capability_fails_closed() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(5));
    let (mut c, server) = spawn_prelude_server(cfg).await;
    c.write_all(&bad_prelude(RELAY_VERSION, 0)).await.unwrap(); // no CAP_CREDIT
    let res = server.await.unwrap();
    assert!(matches!(res, Err(CreditError::Unsupported(_))));
}

#[tokio::test]
async fn prelude_non_opcode_fails_closed() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(5));
    let (mut c, server) = spawn_prelude_server(cfg).await;
    let mut wrong = vec![0x00u8]; // not OP_PRELUDE
    wrong.extend_from_slice(&bad_prelude(RELAY_VERSION, CAP_CREDIT)[1..]);
    c.write_all(&wrong).await.unwrap();
    let res = server.await.unwrap();
    assert!(matches!(res, Err(CreditError::Protocol(_))));
}

#[tokio::test]
async fn rejects_wrong_direction_data() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(5));
    let (mut credit_c, credit_s) = tokio::io::duplex(1024);
    let (raw_c, _raw_s) = tokio::io::duplex(1024);
    // Client bridge (dir0_outbound=true): inbound is DIR1.
    let j = tokio::spawn(async move {
        let pre = relay_credit::exchange_prelude(true, &mut credit_c, &cfg)
            .await
            .expect("client prelude");
        relay_credit::credit_bridge(credit_c, raw_c, true, &cfg, &pre).await
    });
    let mut s = credit_s;
    let mut client_pre = [0u8; 31];
    s.read_exact(&mut client_pre).await.unwrap();
    s.write_all(&bad_prelude(RELAY_VERSION, CAP_CREDIT))
        .await
        .unwrap();
    // Send DATA with dir=DIR0 (the client's outbound direction) -> wrong.
    let payload = b"wrong";
    let mut frame = vec![OP_DATA, DIR0];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    s.write_all(&frame).await.unwrap();
    let r = j.await.unwrap();
    assert!(matches!(r, Err(CreditError::Protocol(_))), "got {r:?}");
}

#[tokio::test]
async fn rejects_data_after_fin() {
    let cfg = test_cfg(1024, 256, Duration::from_secs(5));
    let (mut credit_c, credit_s) = tokio::io::duplex(1024);
    let (raw_c, _raw_s) = tokio::io::duplex(1024);
    let j = tokio::spawn(async move {
        let pre = relay_credit::exchange_prelude(true, &mut credit_c, &cfg)
            .await
            .expect("client prelude");
        relay_credit::credit_bridge(credit_c, raw_c, true, &cfg, &pre).await
    });
    let mut s = credit_s;
    let mut client_pre = [0u8; 31];
    s.read_exact(&mut client_pre).await.unwrap();
    s.write_all(&bad_prelude(RELAY_VERSION, CAP_CREDIT))
        .await
        .unwrap();
    // Send FIN inbound (DIR1), then DATA inbound (DIR1) -> violation.
    s.write_all(&[relay_credit::OP_FIN, DIR1]).await.unwrap();
    let payload = b"after";
    let mut frame = vec![OP_DATA, DIR1];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    s.write_all(&frame).await.unwrap();
    let r = j.await.unwrap();
    assert!(matches!(r, Err(CreditError::Violation(_))), "got {r:?}");
}

#[tokio::test]
async fn idle_timeout() {
    let cfg = test_cfg(1024, 256, Duration::from_millis(300));
    let (mut credit_c, credit_s) = tokio::io::duplex(1024);
    let (raw_c, raw_s) = tokio::io::duplex(1024);
    let client_cfg = cfg.clone();
    let j = tokio::spawn(async move {
        let pre = relay_credit::exchange_prelude(true, &mut credit_c, &client_cfg)
            .await
            .expect("client prelude");
        relay_credit::credit_bridge(credit_c, raw_c, true, &client_cfg, &pre).await
    });
    // Act as the server: complete the prelude, then stay silent and keep the
    // raw peer open so the only possible outcome is the client idle timeout
    // (not a peer-close/IO error).
    let mut cs = credit_s;
    let mut client_pre = [0u8; 31];
    cs.read_exact(&mut client_pre).await.unwrap();
    cs.write_all(&bad_prelude(RELAY_VERSION, CAP_CREDIT))
        .await
        .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), j)
        .await
        .expect("client bridge did not finish")
        .expect("client bridge panicked");
    assert!(matches!(r, Err(CreditError::Timeout)), "got {r:?}");
    drop(cs);
    drop(raw_s);
}
