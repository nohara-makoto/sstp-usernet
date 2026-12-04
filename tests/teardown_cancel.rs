//! R08b-2: cancel-safety of the server handle.
//!
//! Dropping (cancelling) a `ServerHandle::shutdown`/`wait` future mid-await must
//! abort the supervisor rather than detach it. We verify the server actually
//! stops (the listener is dropped) after the future is cancelled.

mod common;

use std::time::Duration;

use common::{handshake, setup};
use tokio::net::TcpStream;

async fn server_stops(env: &common::Env) -> bool {
    // After the supervisor is aborted the listener is dropped, so a new
    // connection is refused (or times out). Poll briefly to allow the abort to
    // be processed by the runtime.
    for _ in 0..40 {
        let r =
            tokio::time::timeout(Duration::from_millis(100), TcpStream::connect(env.addr)).await;
        match r {
            Err(_) => return true,     // timeout: listener gone
            Ok(Err(_)) => return true, // refused: listener gone
            Ok(Ok(_)) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    false
}

/// Cancelling `shutdown()` mid-await must abort the supervisor (no detach).
#[tokio::test]
async fn shutdown_midflight_cancel_aborts_supervisor() {
    let (env, server) = setup(true, &[]).await;
    // Keep a live session so there is real work to tear down.
    let _keep = handshake(&env, "alice", "clientPass").await;

    let h = tokio::spawn(server.shutdown());
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.abort();
    let _ = h.await;

    assert!(
        server_stops(&env).await,
        "supervisor must be aborted when shutdown() is cancelled"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Cancelling `wait()` mid-await must abort the supervisor (no detach).
#[tokio::test]
async fn wait_midflight_cancel_aborts_supervisor() {
    let (env, server) = setup(true, &[]).await;
    let _keep = handshake(&env, "alice", "clientPass").await;

    let h = tokio::spawn(server.wait());
    tokio::time::sleep(Duration::from_millis(50)).await;
    h.abort();
    let _ = h.await;

    assert!(
        server_stops(&env).await,
        "supervisor must be aborted when wait() is cancelled"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}
