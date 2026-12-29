//! Deterministic fuzz-smoke: random/malformed inputs to the adapter,
//! relay CONNECT parser, and HTTP CONNECT front must never panic and
//! must fail closed. Seeded LCG (no external crates).
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::http_connect::run_http_connect;
use wstp_experimental::relay::read_connect;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() & 0xff) as u8).collect()
    }
}

#[tokio::test]
async fn adapter_random_roundtrip_and_oversized() {
    let (mut a, mut b) = PipeStream::pair(256, 1024);
    let mut lcg = Lcg(0x12345678);
    let mut sent = Vec::new();
    for _ in 0..200 {
        let n = (lcg.next() % 200) as usize;
        let chunk = lcg.bytes(n);
        sent.extend_from_slice(&chunk);
        a.write_all(&chunk).await.unwrap();
    }
    a.flush().await.unwrap();
    let mut got = vec![0u8; sent.len()];
    b.read_exact(&mut got).await.unwrap();
    assert_eq!(got, sent);
    // Oversized write fails closed.
    assert!(a.write_all(&vec![7u8; 2048]).await.is_err());
}

#[tokio::test]
async fn read_connect_random_inputs_no_panic() {
    let mut lcg = Lcg(0xdeadbeef);
    for _ in 0..200 {
        let (mut a, mut b) = PipeStream::pair(16, 4096);
        let n = (lcg.next() % 300) as usize;
        let data = lcg.bytes(n);
        let writer = tokio::spawn(async move {
            let _ = a.write_all(&data).await;
            let _ = a.shutdown().await;
        });
        let res = tokio::time::timeout(Duration::from_secs(5), read_connect(&mut b, 255)).await;
        // Must terminate (Ok or Err), never hang or panic.
        assert!(res.is_ok(), "read_connect must terminate");
        let _ = writer.await;
    }
    // Structurally valid control frames round-trip.
    let (mut a, mut b) = PipeStream::pair(16, 4096);
    a.write_all(&wstp_experimental::relay::encode_connect("127.0.0.1", 8443))
        .await
        .unwrap();
    let (addr, port) = read_connect(&mut b, 255).await.unwrap();
    assert_eq!((addr.as_str(), port), ("127.0.0.1", 8443));
}

#[tokio::test]
async fn http_connect_garbage_then_valid_still_serves() {
    // Factory: PipeStream pair; responder echoes control status OK then
    // echoes data (acts as a minimal relay target). This exercises the
    // HTTP front's parsing resilience, not TLS.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<PipeStream>(16);
    tokio::spawn(async move {
        while let Some(server_half) = rx.recv().await {
            tokio::spawn(async move {
                // Read CONNECT control, reply OK, then echo bytes.
                let mut s = server_half;
                let mut buf = [0u8; 4096];
                // Consume whatever arrives as the control frame approximately:
                // use read_connect for correctness.
                if read_connect(&mut s, 255).await.is_ok() {
                    let _ = s.write_all(&[wstp_experimental::relay::STATUS_OK]).await;
                    loop {
                        match s.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if s.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            });
        }
    });
    let factory = move || {
        let tx = tx.clone();
        async move {
            let (client_half, server_half) = PipeStream::pair(64, 64 * 1024);
            let _ = tx.send(server_half).await;
            Ok::<_, std::io::Error>(client_half)
        }
    };
    // SessionFactory is blanket-implemented for Fn closures returning a future.
    // run_http_connect takes Arc<F> where F: SessionFactory<S>.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = probe.local_addr().unwrap();
    drop(probe);
    let factory_arc = Arc::new(factory);
    tokio::spawn(run_http_connect(
        listen,
        factory_arc,
        Duration::from_secs(5),
        16,
        None,
        wstp_experimental::relay::RelayLimits::disabled(),
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Garbage inputs: must get an HTTP error response (or close), never panic the server.
    for garbage in [
        &b"\x00\xff\xfe garbage\r\n\r\n"[..],
        b"GET / HTTP/1.1\r\nHost: x\r\n\r\n",
        b"CONNECT :99999 HTTP/1.1\r\n\r\n",
    ] {
        let mut c = TcpStream::connect(listen).await.unwrap();
        c.write_all(garbage).await.unwrap();
        let mut buf = [0u8; 256];
        let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf))
            .await
            .expect("response timeout")
            .unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(
            text.contains("HTTP/1.1") || n == 0,
            "garbage must yield HTTP error or close, got {text:?}"
        );
    }

    // Valid CONNECT afterwards still works (server not wedged).
    let mut c = TcpStream::connect(listen).await.unwrap();
    c.write_all(b"CONNECT 127.0.0.1:12345 HTTP/1.1\r\nHost: 127.0.0.1:12345\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 64];
    let n = c.read(&mut buf).await.unwrap();
    assert!(
        String::from_utf8_lossy(&buf[..n]).contains("200"),
        "valid CONNECT must succeed after garbage"
    );
    c.write_all(b"hello").await.unwrap();
    let mut echo = [0u8; 5];
    c.read_exact(&mut echo).await.unwrap();
    assert_eq!(&echo, b"hello");
}
