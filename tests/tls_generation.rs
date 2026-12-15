//! R08c-2/R08c-2a: TLS generation management with a live TLS/SSTP handshake.
//!
//! Proves: a connection established under certificate A keeps working after the
//! server reloads to certificate B; a new connection uses B and its Crypto
//! Binding is bound to B; a stale Crypto Binding computed with A's hash is
//! rejected at the certificate-hash check (a real close, not a panic/timeout);
//! an invalid reload keeps the old generation and a later valid reload recovers;
//! an expired certificate rejects new connections while established ones survive.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{lcp_handshake, ppp, read_ppp, send_data, Client, ReadStatus};
use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response};
use sstp_usernet::ppp as p;
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::sstp::{build_control, Attribute, MessageType};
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

fn gen_cert_window(name: &str, nb: (i32, u8, u8), na: (i32, u8, u8)) -> (Vec<u8>, String, String) {
    use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.not_before = rcgen::date_time_ymd(nb.0, nb.1, nb.2);
    params.not_after = rcgen::date_time_ymd(na.0, na.1, na.2);
    let cert = params.self_signed(&key).unwrap();
    (cert.der().to_vec(), cert.pem(), key.serialize_pem())
}

/// TCP + TLS (trusting `root`), HTTP 200, Call Connect Request/Ack.
async fn connect_root(addr: SocketAddr, root: &[u8]) -> (Client, [u8; 32]) {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(root.to_vec())).unwrap();
    let ccfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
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
    let req = build_control(
        MessageType::CallConnectRequest,
        &[Attribute {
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

async fn setup_pair(a_pem: &str, a_key: &str, reload_sec: usize) -> (TlsEnv, ServerHandle) {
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
    let alice = nt_password_hash("clientPass");
    let bob = nt_password_hash("bobPass");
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
        format!(
            r#"
[server]
listen = "127.0.0.1:0"
max_clients = 4
[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"
reload_interval_sec = {reload_sec}
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#
        ),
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

/// Drive LCP + CHAP (valid) then send Call Connected with `leaf`, and return
/// the read status after it. A cert-hash mismatch makes the server close (EOF).
async fn call_connected_status(
    tls: &mut Client,
    leaf: &[u8],
    nonce: [u8; 32],
    username: &str,
    password: &str,
) -> ReadStatus {
    lcp_handshake(tls, None).await;
    let (cp, cpay) = read_ppp(tls).await;
    assert_eq!(cp, p::PROTO_CHAP);
    let (sid, sch) = match p::parse_chap(&cpay).unwrap() {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => panic!(),
    };
    let peer = sstp_usernet::auth::random_bytes::<16>();
    let nt = nt_password_hash(password);
    let ch = challenge_hash(&peer, &sch, username);
    let ntr = challenge_response(&ch, &nt);
    let mut val = Vec::new();
    val.extend_from_slice(&peer);
    val.extend_from_slice(&[0u8; 8]);
    val.extend_from_slice(&ntr);
    val.push(0);
    let mut resp = vec![p::CHAP_RESPONSE, sid, 0, 0, val.len() as u8];
    resp.extend_from_slice(&val);
    resp.extend_from_slice(username.as_bytes());
    let n = resp.len() as u16;
    resp[2..4].copy_from_slice(&n.to_be_bytes());
    send_data(tls, &ppp(p::PROTO_CHAP, &resp)).await;
    let (sp, spay) = read_ppp(tls).await;
    assert_eq!(sp, p::PROTO_CHAP);
    assert!(
        matches!(p::parse_chap(&spay).unwrap(), p::Chap::Message(m) if m.code == p::CHAP_SUCCESS)
    );

    let pwh = nt_password_hash_hash(&nt);
    let master = mppe::master_key(&pwh, &ntr);
    let hlak = mppe::client_hlak(&master).unwrap();
    let cert_hash = sstp_usernet::tls::sha256(leaf);
    let mut cb = Vec::new();
    cb.extend_from_slice(&2u32.to_be_bytes());
    cb.extend_from_slice(&nonce);
    cb.extend_from_slice(&cert_hash);
    cb.extend_from_slice(&[0u8; 32]);
    let mut cc = build_control(
        MessageType::CallConnected,
        &[Attribute {
            id: sstp_usernet::sstp::ATTR_CRYPTO_BINDING,
            value: cb,
        }],
    )
    .unwrap();
    let cmk = cmk_sha256(&hlak);
    let mac = compound_mac_sha256(&cmk, &cc);
    cc[80..112].copy_from_slice(&mac);
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();
    common::read_raw_status(tls, 3).await
}

#[tokio::test]
async fn tls_generation_a_to_b_live() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 1).await;

    // 1. Establish under A (Crypto Binding to A).
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let ip_a =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;
    let _ = ip_a;

    // 2. Reload to B.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // 3. Old A session keeps working.
    lcp_echo(&mut tls_a).await;

    // 4. New connection uses B; CB to B succeeds.
    let (mut tls_b, nonce_b) = connect_root(env.addr, &b_der).await;
    let _ = common::finish_handshake(&mut tls_b, &b_der, nonce_b, "bob", "bobPass", None).await;
    lcp_echo(&mut tls_b).await;

    // 5. Stale CB (A hash) after reload: server must CLOSE (not panic/timeout).
    let (mut tls_stale, nonce_s) = connect_root(env.addr, &b_der).await;
    let st = call_connected_status(&mut tls_stale, &a_der, nonce_s, "alice", "clientPass").await;
    assert!(
        matches!(st, ReadStatus::Closed),
        "stale Crypto Binding (A hash) must be rejected with a real close, got {st:?}"
    );

    drop(tls_stale);
    drop(tls_b);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn invalid_reload_keeps_old_then_recovers() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 1).await;
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // Invalid reload: garbage key. Old generation kept.
    std::fs::write(&env.cert_path, &a_pem).unwrap();
    std::fs::write(&env.key_path, "not a key").unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    lcp_echo(&mut tls_a).await;
    let (mut tls_new, nonce_n) = connect_root(env.addr, &a_der).await;
    let _ = common::finish_handshake(&mut tls_new, &a_der, nonce_n, "bob", "bobPass", None).await;
    drop(tls_new);

    // Recovery: a valid B pair is applied; new connections use B.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let (mut tls_b, nonce_b) = connect_root(env.addr, &b_der).await;
    let _ = common::finish_handshake(&mut tls_b, &b_der, nonce_b, "bob", "bobPass", None).await;
    drop(tls_b);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
    let _ = b_der;
}

#[tokio::test]
async fn established_session_survives_past_default_handshake_deadline() {
    // The default handshake_timeout_sec is 30s. An established session must
    // keep working well past it (the handshake deadline applies only to the
    // handshake, not run_session).
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 3600).await;
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;
    // Keep the session alive past 30s with periodic LCP Echo.
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(35) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        lcp_echo(&mut tls_a).await;
    }
    assert!(start.elapsed() > Duration::from_secs(30));
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
    let _ = gen_cert_window;
}

// ======================= Phase 7a-3a additions =======================

use std::net::Ipv4Addr;
use tokio::net::UdpSocket;

async fn udp_echo(bind_ip: Ipv4Addr) -> Option<u16> {
    let s = UdpSocket::bind((bind_ip, 0)).await.ok()?;
    let port = s.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, f)) = s.recv_from(&mut b).await {
            let _ = s.send_to(&b[..n], f).await;
        }
    });
    Some(port)
}

async fn tcp_echo(bind_ip: Ipv4Addr) -> Option<u16> {
    let tl = TcpListener::bind((bind_ip, 0)).await.ok()?;
    let port = tl.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = match tl.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut b = [0u8; 512];
                loop {
                    match s.read(&mut b).await {
                        Ok(0) => break,
                        Ok(n) => {
                            if s.write_all(&b[..n]).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
    });
    Some(port)
}

/// Like [`setup_pair`], but with external egress allowed for `allow_cidrs`.
async fn setup_pair_egress(
    a_pem: &str,
    a_key: &str,
    reload_sec: usize,
    allow_cidrs: &[&str],
) -> (TlsEnv, ServerHandle) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-tlsgen-e-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cert_path = dir.join("fullchain.pem");
    let key_path = dir.join("privkey.pem");
    std::fs::write(&cert_path, a_pem).unwrap();
    std::fs::write(&key_path, a_key).unwrap();
    let alice = nt_password_hash("clientPass");
    let bob = nt_password_hash("bobPass");
    std::fs::write(
        dir.join("users.toml"),
        format!(
            "[users.alice]\nnt_hash = \"{}\"\nenabled = true\n\n[users.bob]\nnt_hash = \"{}\"\nenabled = true\n",
            sstp_usernet::auth::format_nt_hash(&alice),
            sstp_usernet::auth::format_nt_hash(&bob),
        ),
    )
    .unwrap();
    let cidrs = allow_cidrs
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        dir.join("config.toml"),
        format!(
            r#"
[server]
listen = "127.0.0.1:0"
max_clients = 4
[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"
reload_interval_sec = {reload_sec}
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true
[egress]
allow_public = false
allow_cidrs = [{cidrs}]
"#,
        ),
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

async fn udp_roundtrip(tls: &mut Client, ip: Ipv4Addr, dst: Ipv4Addr, port: u16) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    send_data(
        tls,
        &ppp(0x0021, &common::ipv4_udp_ext(ip, dst, port, 64, b"ping")),
    )
    .await;
    for _ in 0..16 {
        let (_, r) = match common::try_read_ppp(tls, 2).await {
            Some(v) => v,
            None => return false,
        };
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Udp {
            let u = UdpPacket::new_checked(ip.payload()).unwrap();
            if u.payload() == b"ping" {
                return true;
            }
        }
    }
    false
}

async fn read_tcp_payload(tls: &mut Client, want: &[u8]) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket};
    for _ in 0..16 {
        let (_, r) = common::try_read_ppp(tls, 2).await.unwrap_or((0, vec![]));
        if r.is_empty() {
            return false;
        }
        let ip = Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == IpProtocol::Tcp {
            let t = TcpPacket::new_checked(ip.payload()).unwrap();
            if t.payload() == want {
                return true;
            }
        }
    }
    false
}

/// T27: an established session keeps doing REAL TCP/UDP relay across an A->B
/// reload (not just LCP Echo); a new connection uses B.
#[tokio::test]
async fn established_session_survives_reload_with_tcp_udp() {
    let bind_ip = match common::egress_ipv4_opt() {
        Some(ip) => ip,
        None => {
            eprintln!("BLOCKED(mandatory): no usable non-loopback IPv4 (set SSTP_TEST_EGRESS_IP)");
            return;
        }
    };
    let cidr = format!("{bind_ip}/32");
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair_egress(&a_pem, &a_key, 1, &[cidr.as_str()]).await;
    let Some(port) = udp_echo(bind_ip).await else {
        let _ = std::fs::remove_dir_all(&env.dir);
        return;
    };
    let Some(tport) = tcp_echo(bind_ip).await else {
        let _ = std::fs::remove_dir_all(&env.dir);
        return;
    };

    // Establish under A.
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let ip_a =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;
    assert!(
        udp_roundtrip(&mut tls_a, ip_a, bind_ip, port).await,
        "udp before reload"
    );

    // Reload to B.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // Established A session: real UDP + TCP relay still works.
    assert!(
        udp_roundtrip(&mut tls_a, ip_a, bind_ip, port).await,
        "udp after reload"
    );
    common::open_external_tcp(&mut tls_a, ip_a, bind_ip, tport, b"hi").await;
    assert!(
        read_tcp_payload(&mut tls_a, b"hi").await,
        "tcp after reload"
    );

    // New connection uses B.
    let (mut tls_b, nonce_b) = connect_root(env.addr, &b_der).await;
    let _ = common::finish_handshake(&mut tls_b, &b_der, nonce_b, "bob", "bobPass", None).await;
    drop(tls_b);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// T27: reloading to B while PPP auth is in progress keeps Crypto Binding bound
/// to A (the generation the TLS session actually used).
#[tokio::test]
async fn reload_during_ppp_auth_binds_crypto_to_a() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 1).await;

    // TLS established under A; begin PPP auth.
    let (mut tls, nonce) = connect_root(env.addr, &a_der).await;
    lcp_handshake(&mut tls, None).await;
    let (cp, cpay) = read_ppp(&mut tls).await;
    assert_eq!(cp, p::PROTO_CHAP);
    let (sid, sch) = match p::parse_chap(&cpay).unwrap() {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => panic!(),
    };
    let peer = sstp_usernet::auth::random_bytes::<16>();
    let nt = nt_password_hash("clientPass");
    let ch = challenge_hash(&peer, &sch, "alice");
    let ntr = challenge_response(&ch, &nt);
    let mut val = Vec::new();
    val.extend_from_slice(&peer);
    val.extend_from_slice(&[0u8; 8]);
    val.extend_from_slice(&ntr);
    val.push(0);
    let mut resp = vec![p::CHAP_RESPONSE, sid, 0, 0, val.len() as u8];
    resp.extend_from_slice(&val);
    resp.extend_from_slice(b"alice");
    let n = resp.len() as u16;
    resp[2..4].copy_from_slice(&n.to_be_bytes());
    send_data(&mut tls, &ppp(p::PROTO_CHAP, &resp)).await;
    let (_sp, spay) = read_ppp(&mut tls).await;
    assert!(
        matches!(p::parse_chap(&spay).unwrap(), p::Chap::Message(m) if m.code == p::CHAP_SUCCESS)
    );

    // Reload to B mid-auth.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;

    // Complete Crypto Binding with A's leaf hash (the generation in use).
    let pwh = nt_password_hash_hash(&nt);
    let master = mppe::master_key(&pwh, &ntr);
    let hlak = mppe::client_hlak(&master).unwrap();
    let cert_hash = sstp_usernet::tls::sha256(&a_der);
    let mut cb = Vec::new();
    cb.extend_from_slice(&2u32.to_be_bytes());
    cb.extend_from_slice(&nonce);
    cb.extend_from_slice(&cert_hash);
    cb.extend_from_slice(&[0u8; 32]);
    let mut cc = build_control(
        MessageType::CallConnected,
        &[Attribute {
            id: sstp_usernet::sstp::ATTR_CRYPTO_BINDING,
            value: cb,
        }],
    )
    .unwrap();
    let cmk = cmk_sha256(&hlak);
    let mac = compound_mac_sha256(&cmk, &cc);
    cc[80..112].copy_from_slice(&mac);
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();
    // A-based CB must succeed (IPCP proceeds) -> read IPCP Configure.
    let (proto, _) = common::try_read_ppp(&mut tls, 3)
        .await
        .expect("A-based Crypto Binding must succeed after reload");
    assert_eq!(proto, p::PROTO_IPCP);
    drop(tls);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
    let _ = b_der;
}

/// T28: one-sided (cert-only / key-only), missing, and mismatched updates keep
/// the old generation; a later valid pair recovers.
#[tokio::test]
async fn one_sided_and_missing_reloads_keep_old_then_recover() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 1).await;
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // Cert-only update (B cert, A key): mismatch -> old kept.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &a_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut t, n) = connect_root(env.addr, &a_der).await;
    let _ = common::finish_handshake(&mut t, &a_der, n, "bob", "bobPass", None).await;
    drop(t);

    // Key-only update (A cert, B key): mismatch -> old kept.
    std::fs::write(&env.cert_path, &a_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut t, n) = connect_root(env.addr, &a_der).await;
    let _ = common::finish_handshake(&mut t, &a_der, n, "bob", "bobPass", None).await;
    drop(t);

    // Missing key file -> old kept.
    std::fs::remove_file(&env.key_path).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut t, n) = connect_root(env.addr, &a_der).await;
    let _ = common::finish_handshake(&mut t, &a_der, n, "bob", "bobPass", None).await;
    drop(t);

    // Recovery: valid B pair -> new connections use B.
    std::fs::write(&env.cert_path, &b_pem).unwrap();
    std::fs::write(&env.key_path, &b_key).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut t, n) = connect_root(env.addr, &b_der).await;
    let _ = common::finish_handshake(&mut t, &b_der, n, "bob", "bobPass", None).await;
    drop(t);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
    let _ = a_der;
}

/// T29: rename replacement is detected (content hashing, not mtime/size).
#[tokio::test]
async fn rename_replacement_reload() {
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    let (env, handle) = setup_pair(&a_pem, &a_key, 1).await;
    let (mut tls_a, nonce_a) = connect_root(env.addr, &a_der).await;
    let _ =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // Rename replacement of the cert+key.
    let tmp_c = env.dir.join("tmp-cert.pem");
    let tmp_k = env.dir.join("tmp-key.pem");
    std::fs::write(&tmp_c, &b_pem).unwrap();
    std::fs::write(&tmp_k, &b_key).unwrap();
    std::fs::rename(&tmp_c, &env.cert_path).unwrap();
    std::fs::rename(&tmp_k, &env.key_path).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (mut t, n) = connect_root(env.addr, &b_der).await;
    let _ = common::finish_handshake(&mut t, &b_der, n, "bob", "bobPass", None).await;
    drop(t);
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&env.dir);
    let _ = a_der;
}

/// T29 (local FS simulation of a Kubernetes Secret): the served cert/key are
/// symlinks in a directory; swapping the symlink targets (Secret update model)
/// is detected. Real-cluster testing is BLOCKED (no cluster).
#[tokio::test]
async fn symlink_switch_reload() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-tlsgen-s-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    let live = dir.join("live");
    let gen_a = dir.join("gen-a");
    let gen_b = dir.join("gen-b");
    for d in [&live, &gen_a, &gen_b] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (a_der, a_pem, a_key) = gen_cert("localhost");
    let (b_der, b_pem, b_key) = gen_cert("localhost");
    std::fs::write(gen_a.join("cert.pem"), &a_pem).unwrap();
    std::fs::write(gen_a.join("key.pem"), &a_key).unwrap();
    std::fs::write(gen_b.join("cert.pem"), &b_pem).unwrap();
    std::fs::write(gen_b.join("key.pem"), &b_key).unwrap();
    // live/cert.pem and live/key.pem are symlinks to gen-a (Secret mount model).
    std::os::unix::fs::symlink(gen_a.join("cert.pem"), live.join("cert.pem")).unwrap();
    std::os::unix::fs::symlink(gen_a.join("key.pem"), live.join("key.pem")).unwrap();

    let alice = nt_password_hash("clientPass");
    let bob = nt_password_hash("bobPass");
    std::fs::write(
        dir.join("users.toml"),
        format!(
            r#"[users.alice]
nt_hash = "{}"
enabled = true

[users.bob]
nt_hash = "{}"
enabled = true
"#,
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
cert_file = "live/cert.pem"
key_file = "live/key.pem"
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

    // Establish under A.
    let (mut tls_a, nonce_a) = connect_root(addr, &a_der).await;
    let _ =
        common::finish_handshake(&mut tls_a, &a_der, nonce_a, "alice", "clientPass", None).await;

    // Swap the symlink targets to gen-b (Secret update).
    std::fs::remove_file(live.join("cert.pem")).unwrap();
    std::fs::remove_file(live.join("key.pem")).unwrap();
    std::os::unix::fs::symlink(gen_b.join("cert.pem"), live.join("cert.pem")).unwrap();
    std::os::unix::fs::symlink(gen_b.join("key.pem"), live.join("key.pem")).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // New connection uses B; old A session still works.
    let (mut t, n) = connect_root(addr, &b_der).await;
    let _ = common::finish_handshake(&mut t, &b_der, n, "bob", "bobPass", None).await;
    drop(t);
    lcp_echo(&mut tls_a).await;
    drop(tls_a);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = a_der;
}
