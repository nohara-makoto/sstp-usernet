//! Adapter semantics + RPK over the message adapter (fragmentation,
//! coalescing, backpressure bound, oversized-message failure).
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::adapter::PipeStream;
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

#[tokio::test]
async fn adapter_split_coalesce_roundtrip() {
    let (mut a, mut b) = PipeStream::pair(64, 1024);
    // many small writes coalesce into reads
    for i in 0..50u8 {
        a.write_all(&[i]).await.unwrap();
    }
    a.flush().await.unwrap();
    let mut buf = [0u8; 50];
    b.read_exact(&mut buf).await.unwrap();
    for (i, v) in buf.iter().enumerate() {
        assert_eq!(*v, i as u8);
    }
    // one large write splits across reads
    let big = vec![7u8; 500];
    a.write_all(&big).await.unwrap();
    let mut got = Vec::new();
    let mut chunk = [0u8; 64];
    while got.len() < 500 {
        let n = b.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        got.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(got, big);
}

#[tokio::test]
async fn adapter_oversized_write_rejected() {
    let (mut a, _b) = PipeStream::pair(4, 16);
    let res = a.write_all(&[1u8; 100]).await;
    assert!(res.is_err(), "oversized write must fail closed");
}

#[tokio::test]
async fn rpk_over_adapter_echo() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let (client_stream, server_stream) = PipeStream::pair(64, 64 * 1024);
    let acceptor = TlsAcceptor::from(scfg);
    let server_task = tokio::spawn(async move {
        let mut tls = acceptor.accept(server_stream).await.unwrap();
        let v = format!("{:?}", tls.get_ref().1.protocol_version());
        let mut buf = [0u8; 11];
        tls.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"over-engine");
        tls.write_all(b"over-engine").await.unwrap();
        tls.flush().await.unwrap();
        v
    });
    let connector = TlsConnector::from(ccfg);
    let mut tls = connector
        .connect(server_name(), client_stream)
        .await
        .unwrap();
    let cv = format!("{:?}", tls.get_ref().1.protocol_version());
    tls.write_all(b"over-engine").await.unwrap();
    let mut buf = [0u8; 11];
    tls.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"over-engine");
    let sv = server_task.await.unwrap();
    assert!(cv.contains("TLSv1_3") && sv.contains("TLSv1_3"));
}

#[tokio::test]
async fn adapter_empty_message_is_not_eof() {
    use tokio::io::AsyncWriteExt as _;
    let (mut a, mut b) = PipeStream::pair(64, 1024);
    // Empty write produces an empty message; reader must skip it and
    // deliver following bytes instead of reporting EOF.
    a.write_all(b"").await.unwrap();
    a.write_all(b"data").await.unwrap();
    a.flush().await.unwrap();
    let mut buf = [0u8; 4];
    b.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"data");
    // After peer shutdown, reader sees EOF only after draining.
    b.write_all(b"xy").await.unwrap();
    b.shutdown().await.unwrap();
    let mut two = [0u8; 2];
    a.read_exact(&mut two).await.unwrap();
    assert_eq!(&two, b"xy");
    let mut one = [0u8; 1];
    let n = a.read(&mut one).await.unwrap();
    assert_eq!(n, 0, "EOF only after shutdown and drain");
}
