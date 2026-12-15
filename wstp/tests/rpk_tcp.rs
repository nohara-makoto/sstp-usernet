//! D1-style checks: TLS 1.3 RPK mutual authentication over a byte stream.
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::keys::generate_identity;
use wstp_experimental::rpk::{client_config, server_config, server_name};

#[tokio::test]
async fn rpk_mutual_auth_tcp_echo_and_tls13() {
    // Build identities here and inline the pair flow using them.
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(stream).await.unwrap();
        let v = format!("{:?}", tls.get_ref().1.protocol_version());
        let mut buf = [0u8; 5];
        tls.read_exact(&mut buf).await.unwrap();
        tls.write_all(&buf).await.unwrap();
        tls.flush().await.unwrap();
        v
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(ccfg);
    let mut tls = connector.connect(server_name(), tcp).await.unwrap();
    let cv = format!("{:?}", tls.get_ref().1.protocol_version());
    tls.write_all(b"hello").await.unwrap();
    let mut buf = [0u8; 5];
    tls.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hello");
    let sv = server_task.await.unwrap();
    assert!(cv.contains("TLSv1_3"), "client version {cv}");
    assert!(sv.contains("TLSv1_3"), "server version {sv}");
}

#[tokio::test]
async fn rpk_wrong_server_pin_rejected() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let other = generate_identity().unwrap();
    let scfg = server_config(&server_id, &client_id.spki_der).unwrap();
    // client pins a different server key
    let ccfg = client_config(&client_id, &other.spki_der).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        acceptor
            .accept(stream)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(ccfg);
    let res = connector.connect(server_name(), tcp).await;
    assert!(res.is_err(), "wrong server pin must be rejected");
    let _ = server_task.await;
}

#[tokio::test]
async fn rpk_wrong_client_pin_rejected() {
    let server_id = generate_identity().unwrap();
    let client_id = generate_identity().unwrap();
    let other = generate_identity().unwrap();
    // server pins a different client key
    let scfg = server_config(&server_id, &other.spki_der).unwrap();
    let ccfg = client_config(&client_id, &server_id.spki_der).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acceptor = TlsAcceptor::from(scfg);
    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        acceptor
            .accept(stream)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(ccfg);
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        connector.connect(server_name(), tcp),
    )
    .await;
    // handshake must fail on at least one side
    let client_failed = res.map(|r| r.is_err()).unwrap_or(true);
    let server_res = server_task.await.unwrap();
    assert!(
        client_failed || server_res.is_err(),
        "wrong client pin must be rejected"
    );
}
