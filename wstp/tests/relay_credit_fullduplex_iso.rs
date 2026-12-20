//! R35 P1: isolate the wstp full-duplex large-transfer defect (e2e: wstp full
//! duplex >~16 MiB total fails; plain SOCKS5/direct 24 MiB full-duplex passes;
//! max_total is 1 GiB so not the budget). This tests the in-process credit_bridge
//! full-duplex ECHO directly: app uploads U and concurrently receives the echo
//! U (both directions large, content-verified), through client+server
//! credit_bridge over loopback.
//!
//! If this fails ~16 MiB total -> defect is in credit_bridge (fix there).
//! If it passes at 24 MiB -> defect is in the wstp front/WS layer (shared with
//! non-credit), not credit_bridge.

#![cfg(feature = "relay-credits")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use wstp_experimental::relay_credit::{credit_bridge, exchange_prelude, Config};

fn cfg_for(window: u64, max_frame: u32) -> Config {
    Config::new(window, max_frame, 4096, 1 << 30, Duration::from_secs(20)) // 1 GiB max_total
}

fn make_payload(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push((x >> 24) as u8);
    }
    out
}

struct Result {
    app_len: usize,
    app_ok: bool,
    target_recv: u64,
    srv: String,
    cli: String,
}

async fn run_fullduplex_echo(upload: usize, mf: u32, window: u64) -> Result {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let payload = make_payload(upload);
    let target_recv = Arc::new(AtomicU64::new(0));
    let tr = target_recv.clone();
    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tr.fetch_add(n as u64, Ordering::Relaxed);
                    if w.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = w.shutdown().await;
    });

    let server_cfg = cfg_for(window, mf);
    let server_bridge = tokio::spawn(async move {
        let mut cs = credit_listener.accept().await.unwrap().0;
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs, &server_cfg)
            .await
            .expect("prelude");
        credit_bridge(cs, tc, false, &server_cfg, &pre).await
    });
    let client_cfg = cfg_for(window, mf);
    let client_bridge = tokio::spawn(async move {
        let mut cc = TcpStream::connect(credit_addr).await.unwrap();
        let (as_, _) = app_listener.accept().await.unwrap();
        let pre = exchange_prelude(true, &mut cc, &client_cfg)
            .await
            .expect("prelude");
        credit_bridge(cc, as_, true, &client_cfg, &pre).await
    });

    let app = TcpStream::connect(app_addr).await.unwrap();
    let (mut r, w) = tokio::io::split(app);
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let reader = tokio::spawn(async move {
        let mut got = Vec::with_capacity(upload);
        let _ = r.read_to_end(&mut got).await;
        let _ = done_tx.send(());
        got
    });
    let writer_data = payload.clone();
    let writer = tokio::spawn(async move {
        let mut w = w;
        let _ = w.write_all(&writer_data).await;
        let _ = done_rx.await; // hold write open until download completes (full-duplex)
        let _ = w.shutdown().await;
    });
    writer.await.unwrap();
    let got = reader.await.unwrap();
    let app_ok = got == payload;
    let app_len = got.len();
    let target_recv_total = target_recv.load(Ordering::Relaxed);
    let sres = tokio::time::timeout(Duration::from_secs(8), server_bridge).await;
    let cres = tokio::time::timeout(Duration::from_secs(8), client_bridge).await;
    let _ = tokio::time::timeout(Duration::from_secs(8), target_task).await;
    let sdesc = match sres {
        Ok(Ok(Ok(()))) => "OK".into(),
        Ok(Ok(Err(e))) => format!("ERR {e:?}"),
        Ok(Err(_)) => "PANIC".into(),
        Err(_) => "TIMEOUT".into(),
    };
    let cdesc = match cres {
        Ok(Ok(Ok(()))) => "OK".into(),
        Ok(Ok(Err(e))) => format!("ERR {e:?}"),
        Ok(Err(_)) => "PANIC".into(),
        Err(_) => "TIMEOUT".into(),
    };
    Result {
        app_len,
        app_ok,
        target_recv: target_recv_total,
        srv: sdesc,
        cli: cdesc,
    }
}

#[tokio::test]
async fn fullduplex_echo_large_threshold() {
    let mf = 65536u32;
    let window = 1u64 << 20;
    for upload_mi in [8usize, 12] {
        let upload = upload_mi * 1024 * 1024;
        let r = run_fullduplex_echo(upload, mf, window).await;
        let total = upload * 2;
        // DATA correctness is the signal; bridge exit may be slow/teardown,
        // so judge on app/target data integrity, not bridge exit codes.
        let passed = r.app_ok && r.app_len == upload && r.target_recv == upload as u64;
        eprintln!(
            "FULLDUP_ECHO upload={upload_mi}MiB total={total}B: app_len={} ok={} target_recv={} srv={} cli={} DATA={}",
            r.app_len, r.app_ok, r.target_recv, r.srv, r.cli,
            if passed { "DATA_OK" } else { "DATA_CORRUPT" }
        );
        assert!(
            passed,
            "credit_bridge full-duplex echo {}MiB upload ({}MiB total) DATA corrupt: app_len={} ok={} target_recv={} srv={} cli={}",
            upload_mi, total, r.app_len, r.app_ok, r.target_recv, r.srv, r.cli
        );
    }
}
