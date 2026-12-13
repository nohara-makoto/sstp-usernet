//! Phase 9a saslauthd wire tests against a mock mux server (std socket).
//! Real-upstream interop (T39) stays a separate, blocked-on-environment item.

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use sstp_usernet::config::{ResolvedSaslauthd, SaslAdmission};
use sstp_usernet::saslauthd::SaslauthdClient;

fn current_uid() -> u32 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next().unwrap().parse().unwrap();
        }
    }
    panic!("Uid not found in /proc/self/status");
}

fn mock_path(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("sstp-sasl-{tag}-{}-{id}", std::process::id()))
}

/// Spawn a one-shot mock saslauthd: reads 4 length-prefixed fields, replies
/// "OK" iff password == expected_password, else "NO".
fn spawn_mock(path: PathBuf, expected_password: &'static str) {
    let listener = UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else {
            return;
        };
        let mut fields: Vec<Vec<u8>> = Vec::new();
        for _ in 0..4 {
            let mut len = [0u8; 2];
            if conn.read_exact(&mut len).is_err() {
                return;
            }
            let n = u16::from_be_bytes(len) as usize;
            let mut buf = vec![0u8; n];
            if conn.read_exact(&mut buf).is_err() {
                return;
            }
            fields.push(buf);
        }
        let ok = fields.get(1).map(|p| p.as_slice()) == Some(expected_password.as_bytes());
        let resp: &[u8] = if ok { b"OK" } else { b"NO" };
        let _ = conn.write_all(&(resp.len() as u16).to_be_bytes());
        let _ = conn.write_all(resp);
    });
}

fn client(path: &std::path::Path, expected_uid: u32) -> SaslauthdClient {
    SaslauthdClient::new(ResolvedSaslauthd {
        socket_path: path.to_path_buf(),
        service: "sstp".into(),
        realm: String::new(),
        expected_peer_uid: expected_uid,
        timeout_sec: 5,
        max_inflight: 4,
        admission: SaslAdmission::LocalAllowlist,
    })
}

#[tokio::test]
async fn mock_ok_and_no() {
    let path = mock_path("ok");
    spawn_mock(path.clone(), "clientPass");
    let c = client(&path, current_uid());
    assert_eq!(c.authenticate("alice", b"clientPass").await, Ok(true));

    let path2 = mock_path("no");
    spawn_mock(path2.clone(), "clientPass");
    let c2 = client(&path2, current_uid());
    assert_eq!(c2.authenticate("alice", b"wrongPass").await, Ok(false));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&path2);
}

#[tokio::test]
async fn peer_uid_mismatch_fails_closed() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    let path = mock_path("uid");
    // Server accepts but the client must reject on peer UID before sending:
    // assert the server received zero credential bytes.
    let received = Arc::new(AtomicUsize::new(0));
    let received2 = received.clone();
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else {
            return;
        };
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(3)));
        let mut buf = [0u8; 64];
        loop {
            match conn.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    received2.fetch_add(n, Ordering::SeqCst);
                }
            }
        }
    });
    let c = client(&path, current_uid().wrapping_add(1));
    assert!(c.authenticate("alice", b"clientPass").await.is_err());
    let _ = server.join();
    assert_eq!(
        received.load(Ordering::SeqCst),
        0,
        "no credential bytes may be sent to a mismatched peer uid"
    );
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn missing_socket_fails() {
    let path = mock_path("missing");
    let c = client(&path, current_uid());
    assert!(c.authenticate("alice", b"clientPass").await.is_err());
}
