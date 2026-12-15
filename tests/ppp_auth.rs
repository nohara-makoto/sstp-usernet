//! Phase 3 PPP auth integration (scripted client using our modules; NOT an
//! independent client — R03-03's fixed-bytes test is the independent one).
//!
//! Drives LCP → MS-CHAPv2 → Call Connected (Crypto Binding) → IPCP and asserts
//! the server reaches the post-IPCP state (gate opened) before closing.

use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response};
use sstp_usernet::ppp as p;
use sstp_usernet::serve;
use sstp_usernet::sstp::{
    build_control, build_data, parse_frame, Attribute, ControlPacket, Frame, MessageType,
};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

type Client = tokio_rustls::client::TlsStream<TcpStream>;

async fn read_raw(tls: &mut Client) -> (Vec<u8>, bool) {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut hdr))
        .await
        .unwrap()
        .unwrap();
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut rest))
        .await
        .unwrap()
        .unwrap();
    let mut raw = hdr.to_vec();
    raw.extend_from_slice(&rest);
    (raw, hdr[1] & 0x01 != 0)
}

async fn read_ppp(tls: &mut Client) -> (u16, Vec<u8>) {
    let (raw, ctl) = read_raw(tls).await;
    assert!(!ctl, "expected data packet");
    let (f, _) = parse_frame(&raw).unwrap();
    let d = match f {
        Frame::Data(d) => d,
        _ => panic!("expected data"),
    };
    let (proto, payload) = p::split(&d).unwrap();
    (proto, payload.to_vec())
}

async fn read_ctrl(tls: &mut Client) -> ControlPacket {
    let (raw, ctl) = read_raw(tls).await;
    assert!(ctl, "expected control packet");
    let (f, _) = parse_frame(&raw).unwrap();
    match f {
        Frame::Control(c) => c,
        _ => panic!("expected control"),
    }
}

async fn send_data(tls: &mut Client, ppp: &[u8]) {
    let pkt = build_data(ppp).unwrap();
    tls.write_all(&pkt).await.unwrap();
    tls.flush().await.unwrap();
}

#[tokio::test]
async fn full_ppp_auth_to_ipcp() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-pppauth-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg2 = cfg.clone();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg2).await;
    });

    let ca = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca)).unwrap();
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
    let leaf =
        <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::pem_file_iter(
            &info.cert_path,
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .as_ref()
        .to_vec();

    // HTTP + 200.
    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
    tls.write_all(head).await.unwrap();
    tls.flush().await.unwrap();
    let mut hbuf = Vec::new();
    loop {
        if hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        let mut t = [0u8; 1024];
        let r = tls.read(&mut t).await.unwrap();
        hbuf.extend_from_slice(&t[..r]);
    }
    assert!(String::from_utf8_lossy(&hbuf).starts_with("HTTP/1.1 200"));

    // Call Connect Request + Ack.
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
    let ack = read_ctrl(&mut tls).await;
    let nonce: [u8; 32] = ack.attributes[0].value[4..36].try_into().unwrap();

    // LCP.
    let (_p1, lcp1_data) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
    let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_req.extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
    send_data(&mut tls, &lcp_req).await;
    let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
    let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
    assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
    let mut lcp_ack = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_ack.extend_from_slice(
        &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
    );
    send_data(&mut tls, &lcp_ack).await;

    // MS-CHAPv2 challenge.
    let (proto, cp) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_CHAP);
    let (sid, server_challenge) = match p::parse_chap(&cp).unwrap() {
        p::Chap::ChallengeResponse(c) => {
            assert_eq!(c.code, p::CHAP_CHALLENGE);
            (c.id, c.value[0..16].try_into().unwrap())
        }
        _ => panic!(),
    };
    let username = "alice";
    let peer_challenge = sstp_usernet::auth::random_bytes::<16>();
    let nt_hash = nt_password_hash("clientPass");
    let challenge = challenge_hash(&peer_challenge, &server_challenge, username);
    let nt_response = challenge_response(&challenge, &nt_hash);
    let mut value = Vec::new();
    value.extend_from_slice(&peer_challenge);
    value.extend_from_slice(&[0u8; 8]);
    value.extend_from_slice(&nt_response);
    value.push(0);
    let mut resp = vec![p::CHAP_RESPONSE, sid, 0, 0, value.len() as u8];
    resp.extend_from_slice(&value);
    resp.extend_from_slice(username.as_bytes());
    let n = resp.len() as u16;
    resp[2..4].copy_from_slice(&n.to_be_bytes());
    let mut rf = p::PROTO_CHAP.to_be_bytes().to_vec();
    rf.extend_from_slice(&resp);
    send_data(&mut tls, &rf).await;

    // CHAP success.
    let (sp, spay) = read_ppp(&mut tls).await;
    assert_eq!(sp, p::PROTO_CHAP);
    match p::parse_chap(&spay).unwrap() {
        p::Chap::Message(m) => assert_eq!(m.code, p::CHAP_SUCCESS),
        _ => panic!(),
    }

    // HLAK.
    let pwh = nt_password_hash_hash(&nt_hash);
    let master = mppe::master_key(&pwh, &nt_response);
    let hlak = mppe::client_hlak(&master).unwrap();

    // Call Connected + Crypto Binding.
    let cert_hash = sstp_usernet::tls::sha256(&leaf);
    let mut cbval = Vec::new();
    cbval.extend_from_slice(&2u32.to_be_bytes());
    cbval.extend_from_slice(&nonce);
    cbval.extend_from_slice(&cert_hash);
    cbval.extend_from_slice(&[0u8; 32]);
    let attrs = vec![Attribute {
        id: sstp_usernet::sstp::ATTR_CRYPTO_BINDING,
        value: cbval,
    }];
    let mut cc = build_control(MessageType::CallConnected, &attrs).unwrap();
    let cmk = cmk_sha256(&hlak);
    let mac = compound_mac_sha256(&cmk, &cc);
    cc[80..112].copy_from_slice(&mac);
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();

    // IPCP.
    let (ip1, ip1d) = read_ppp(&mut tls).await;
    assert_eq!(ip1, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&ip1d).unwrap();
    let mut ip_ack = p::PROTO_IPCP.to_be_bytes().to_vec();
    ip_ack.extend_from_slice(&p::build_ipcp_ack(ipcp1.id, &ipcp1.options).unwrap());
    send_data(&mut tls, &ip_ack).await;
    let our = vec![(p::IPCP_OPT_IP_ADDRESS, cfg.pool_start.octets().to_vec())];
    let mut ip_req = p::PROTO_IPCP.to_be_bytes().to_vec();
    ip_req.extend_from_slice(&p::build_ipcp_request(7, &our).unwrap());
    send_data(&mut tls, &ip_req).await;
    let (ip2, ip2d) = read_ppp(&mut tls).await;
    assert_eq!(ip2, p::PROTO_IPCP);
    let ipcp2 = p::parse_ipcp_configure(&ip2d).unwrap();
    assert_eq!(ipcp2.code, p::IPCP_ACK);

    // Server opens the gate and keeps the session alive (router wired).
    // No data flows yet, so a read must time out (connection maintained).
    let mut t = [0u8; 8];
    let r = tokio::time::timeout(Duration::from_millis(300), tls.read(&mut t)).await;
    assert!(r.is_err(), "server closed an established session");
    let _ = std::fs::remove_dir_all(&dir);
}
