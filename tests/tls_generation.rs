//! R08c-2 §3: TLS generation management with a live TLS/SSTP handshake.
//!
//! Proves: a connection established under certificate A keeps working after the
//! server reloads to certificate B; a new connection uses B and its Crypto
//! Binding is bound to B; a stale Crypto Binding computed with A's hash is
//! rejected after the reload; an invalid reload keeps the old generation.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{finish_handshake, ppp, send_data, Client};
use sstp_usernet::ppp as p;
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

fn gen_cert(name: &str) -> (Vec<u8>, String, String) {
    use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = params.self_signed(&key).unwrap();
    (cert.der().to_vec(), cert.pem(), key.serialize_pem())
}

/// TCP + TLS (trusting `root`), HTTP 200, Call Connect Request/Ack.
/// Returns the TLS client and the 32-byte nonce.
async fn connect_root(addr: SocketAddr, root: &[u8]) -> (Client, [u8; 32]) {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(root.to_vec())).unwrap();
    let ccfg = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
    tls.write_all(head).await.unwrap();
    tls.flush().await.unwrap();
    let mut hbuf = Vec::new();
    while !hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut t = [0u8; 1024];
        let r = tls.read(&mut t).await.unwrap();
        hbuf.extend_from_slice(&t[..r]);
    }
    let req = sstp_usernet::sstp::build_control(
        sstp_usernet::sstp::MessageType::CallConnectRequest,
        &[sstp_usernet::sstp::Attribute {
            id: sstp_usernet::sstp::ATTR_ENCAPSULATED_PROTOCOL_ID,
            value: sstp_usernet::sstp::ENCAPSULATED_PROTOCOL_PPP
                .to_be_bytes()
                .to_vec(),
        }],
    )
    .unwrap();
    tls.write_all(&req).await.unwrap();
    tls.flush().await.unwrap();
    let ack = common::read_ctrl(&mut tls).await;
    let nonce: [u8; 32] = ack.attributes[0].value[4..36].try_into().unwrap();
    (tls, nonce)
}

struct TlsEnv {
    addr: SocketAddr,
    dir: std::path::PathBuf,
    cert_path: std::path::PathBuf,
    key_path: std::path::PathBuf,
}

async fn setup_pair(a_pem: &str, a_key: &str) -> (TlsEnv, ServerHandle) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-tlsgen-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cert_path = dir.join("fullchain.pem");
    let key_path = dir.join("privkey.pem");
    std::fs::write(&cert_path, a_pem).unwrap();
    std::fs::write(&key_path, a_key).unwrap();
    let alice = sstp_usernet::auth::nt_password_hash("clientPass");
    let bob = sstp_usernet::auth::nt_password_hash("bobPass");
    std::fs::write(
        dir.join("users.toml"),
        format!(
            "[users.alice]\nnt_hash = \"{}\"\nenabled = true\n\n[users.bob]\nnt_hash = \"{}\"\nenabled = true\n",
            sstp_usernet::auth::format_nt_hash(&alice),
            sstp_usernet::auth::format_nt_hash(&bob),
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("config.toml"),
        r#"
[server]
listen = "127.0.0.1:0"
max_clients = 4
[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"
reload_interval_sec = 1
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#,
    )
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&dir.join("config.toml")).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    (
        TlsEnv {
            addr,
            dir,
            cert_path,
            key_path,
        },
        handle,
    )
}

async fn lcp_echo(tls: &mut Client) {
    send_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    assert_eq!(p::parse_lcp(&pl).unwrap().code, p::LcpCode::EchoReply as u8);
}

#[tokio::test]
async fn tls_generation_a_to_b_live() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key).await;

    // 1. Establish a session under certificate A (Crypto Binding to A).
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ip_a = finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // 2. Reload to certificate B (reloader interval = 1s).
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // 3. The old A session keeps working (LCP Echo).
    lcp_echo(&mut tls_a).await;

    // 4. A new connection uses B; Crypto Binding to B succeeds.
    let (mut tls_b, nonce_b) = connect_root(env.addr, &b_der).await;
    let _ip_b = finish_handshake(&mut tls_b, &b_der, nonce_b, "bob", "bobPass", None).await;
    lcp_echo(&mut tls_b).await;

    // 5. A stale Crypto Binding computed with A's hash is rejected after reload.
    let addr = env.addr;
    let b_for_stale = b_der.clone();
    let a_for_stale = a_der.clone();
    let stale = tokio::spawn(async move {
        let (mut tls, nonce) = connect_root(addr, &b_for_stale).await;
        // Server now presents B; finish_handshake with A's leaf must fail.
        finish_handshake(&mut tls, &a_for_stale, nonce, "alice", "clientPass", None).await
    });
    // The task must not complete successfully (server closes on cert hash mismatch).
    let r = tokio::time::timeout(Duration::from_secs(5), stale).await;
    match r {
        Ok(Ok(_ip)) => panic!("stale Crypto Binding (A hash) must be rejected after reload"),
        Ok(Err(_join)) => {} // task panicked (read_ppp unwrap on server close)
        Err(_) => {}         // timed out (also acceptable: no established session)
    }

    drop(tls_b);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn invalid_reload_keeps_old_generation() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key).await;
    // Establish under A.
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ = finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // Invalid reload: garbage key.
    std::fs::write(&env.cert_path, &a_pem).unwrap();
    std::fs::write(&env.key_path, "not a key").unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // A still works (old generation kept).
    lcp_echo(&mut tls_a).await;
    // A new connection under A still succeeds.
    let (mut tls_new, nonce_n) = connect_root(env.addr, &a_der).await;
    let _ = finish_handshake(&mut tls_new, &a_der, nonce_n, "bob", "bobPass", None).await;
    drop(tls_new);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
}
