//! R34 P1: attribute the 16 MiB e2e transfer limitation.
//!
//! Evidence (R34): the e2e path caps at exactly 16777216 (16 MiB). The fixtures
//! (socks5_client.py / send_target.py / curl) contain no such constant, and the
//! R33 cancellation fix is unrelated (that was 65536). The cause is the
//! experimental credit relay's default per-session `max_total` budget:
//! `Config::new(.., 16 * 1024 * 1024, ..)` in wstp/src/cli.rs (:141 server,
//! :495 front), enforced as a hard total cap in `Tx` (`sent > max_total ->
//! Overflow`) and inbound (`rx_state.total` vs peer `tx_max_total`). It is not
//! CLI-configurable.
//!
//! This test pins the behavior in-process: a 32 MiB download is capped at the
//! max_total budget when max_total is small (16 MiB — the R33-era default,
//! now raised to a 1 GiB default) but completes intact when max_total is
//! raised (64 MiB). That isolates the limitation to the `max_total` budget
//! parameter (which defaulted to 16 MiB), not the fixture and not corruption.
//! The CLI default is now 1 GiB with `--*-max-total` override; budget logic
//! is unchanged and still enforced when set.

#![cfg(feature = "relay-credits")]

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use wstp_experimental::relay_credit::{credit_bridge, exchange_prelude, Config};

fn cfg_for(window: u64, max_frame: u32, max_total: u64) -> Config {
    Config::new(window, max_frame, 4096, max_total, Duration::from_secs(10))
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

async fn run_download(payload_len: usize, max_total: u64, mf: u32, window: u64) -> (usize, bool) {
    let credit_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let credit_addr = credit_listener.local_addr().unwrap();
    let app_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_addr = app_listener.local_addr().unwrap();
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();

    let payload = make_payload(payload_len);
    let target_payload = payload.clone();
    let target_task = tokio::spawn(async move {
        let (sock, _) = target_listener.accept().await.unwrap();
        let (mut r, mut w) = tokio::io::split(sock);
        let _ = w.write_all(&target_payload).await;
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = w.shutdown().await;
    });

    let server_cfg = cfg_for(window, mf, max_total);
    let server_bridge = tokio::spawn(async move {
        let mut cs = credit_listener.accept().await.unwrap().0;
        let tc = TcpStream::connect(target_addr).await.unwrap();
        let pre = exchange_prelude(false, &mut cs, &server_cfg)
            .await
            .expect("prelude");
        credit_bridge(cs, tc, false, &server_cfg, &pre).await
    });
    let client_cfg = cfg_for(window, mf, max_total);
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
        let mut got = Vec::with_capacity(payload_len);
        let _ = r.read_to_end(&mut got).await;
        let _ = done_tx.send(());
        got
    });
    let writer = tokio::spawn(async move {
        let _w = w;
        let _ = done_rx.await; // hold write open until download done
    });
    writer.await.unwrap();
    let got = reader.await.unwrap();
    let app_ok = got == payload;
    let _ = tokio::time::timeout(Duration::from_secs(30), server_bridge).await;
    let _ = tokio::time::timeout(Duration::from_secs(30), client_bridge).await;
    let _ = tokio::time::timeout(Duration::from_secs(30), target_task).await;
    (got.len(), app_ok)
}

#[tokio::test]
async fn maxtotal_default_16mib_caps_32mib_but_raised_allows() {
    let mf = 65536u32;
    let window = 1u64 << 20;
    let size = 32usize * 1024 * 1024; // 32 MiB

    // (a) explicit max_total = 16 MiB (the R33-era default; CLI default is now
    // 1 GiB): the download must be capped below the full 32 MiB (fail-closed
    // at the budget), demonstrating the budget parameter caps at max_total.
    let (len_a, ok_a) = run_download(size, 16 * 1024 * 1024, mf, window).await;
    assert!(
        len_a < size,
        "expected 32 MiB download to be capped at max_total=16 MiB, got {len_a} bytes (ok={ok_a})"
    );

    // (b) raised max_total = 64 MiB: the same 32 MiB download completes intact,
    // proving the data path/fixtures are fine at 32 MiB when max_total allows
    // (i.e. the limitation is the default max_total, not the fixture/corruption).
    let (len_b, ok_b) = run_download(size, 64 * 1024 * 1024, mf, window).await;
    assert!(
        ok_b && len_b == size,
        "expected 32 MiB download to complete intact with max_total=64 MiB, got {len_b} bytes (ok={ok_b})"
    );
}
