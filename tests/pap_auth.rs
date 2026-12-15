//! Phase 8 PAP integration (scripted client, AGENTS.md §15.1).
//!
//! Drives LCP (PAP) → PAP Authenticate → Call Connected with zero HLAK
//! (MS-SSTP PAP rule) → IPCP, asserting the server opens the session.
//! A wrong-password attempt is Naked first, then the correct credentials
//! succeed on a new Identifier (no mode fallback anywhere).

mod common;

use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::config::AuthMode;
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::init::{generate_with_auth, CertMode, InitOptions};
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
    tokio::time::timeout(Duration::from_secs(30), tls.read_exact(&mut hdr))
        .await
        .unwrap()
        .unwrap();
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(30), tls.read_exact(&mut rest))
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

fn pap_frame(id: u8, user: &str, pass: &str) -> Vec<u8> {
    let mut f = p::PROTO_PAP.to_be_bytes().to_vec();
    f.extend_from_slice(&p::build_pap_request(id, user.as_bytes(), pass.as_bytes()));
    f
}

#[tokio::test]
async fn full_pap_auth_to_ipcp() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-papauth-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate_with_auth(
        &InitOptions {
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
        },
        AuthMode::PapArgon2id,
    )
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    assert_eq!(cfg.auth_mode, AuthMode::PapArgon2id);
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

    // LCP: server must advertise PAP (0xC023), not MS-CHAPv2.
    let (_p1, lcp1_data) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
    assert!(
        lcp1.data.windows(2).any(|w| w == [0xC0, 0x23]),
        "server LCP options must offer PAP"
    );
    assert!(
        !lcp1.data.windows(3).any(|w| w == [0xC2, 0x23, 0x81]),
        "server must not offer MS-CHAPv2 in PAP mode"
    );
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

    // PAP: wrong password first (new identifier each attempt).
    let t_first = std::time::Instant::now();
    send_data(&mut tls, &pap_frame(5, "alice", "wrongPass")).await;
    let (proto, pay) = read_ppp(&mut tls).await;
    let first_elapsed = t_first.elapsed();
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Nak { id: 5 }),
        "wrong PAP password must be Nak'd"
    );
    // Retransmission of the identical credential frame (same identifier
    // and credentials) must reuse the recorded result (HMAC-matched)
    // instead of re-running the Argon2id backend: the second Nak
    // returns near-instantly compared with the first KDF evaluation.
    let t_re = std::time::Instant::now();
    send_data(&mut tls, &pap_frame(5, "alice", "wrongPass")).await;
    let (proto, pay) = tokio::time::timeout(Duration::from_secs(10), read_ppp(&mut tls))
        .await
        .expect("retransmit response within 10s");
    let re_elapsed = t_re.elapsed();
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Nak { id: 5 }),
        "retransmitted wrong credential must be Nak'd from reuse state"
    );
    assert!(
        re_elapsed < first_elapsed,
        "retransmit must not re-run Argon2id (first={first_elapsed:?} retransmit={re_elapsed:?})"
    );

    // PAP: correct password.
    send_data(&mut tls, &pap_frame(6, "alice", "clientPass")).await;
    let (proto, pay) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Ack { id: 6 }),
        "correct PAP password must be Ack'd"
    );

    // HLAK for PAP is 32 zero octets (MS-SSTP PAP rule).
    let hlak = [0u8; 32];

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

    let mut t = [0u8; 8];
    let r = tokio::time::timeout(Duration::from_millis(300), tls.read(&mut t)).await;
    assert!(r.is_err(), "server closed an established PAP session");
    let _ = std::fs::remove_dir_all(&dir);
}

/// External-server PAP E2E (T43): env-gated like oci_client. When
/// SSTP_PAP_ADDR is unset this prints BLOCKED(optional) and passes.
/// Drives TLS -> SSTP -> LCP(PAP) -> PAP -> zero-HLAK Crypto Binding ->
/// IPCP against a separately running server (e.g. the scratch OCI rig),
/// then checks internal ping and (if configured) external UDP echo.
#[tokio::test]
async fn pap_external_env() {
    let Ok(addr_raw) = std::env::var("SSTP_PAP_ADDR") else {
        println!("BLOCKED(optional): SSTP_PAP_ADDR unset");
        return;
    };
    let addr: std::net::SocketAddr = addr_raw.parse().expect("SSTP_PAP_ADDR host:port");
    let ca_path = std::env::var("SSTP_PAP_CA").expect("SSTP_PAP_CA required");
    let cert_path = std::env::var("SSTP_PAP_CERT").expect("SSTP_PAP_CERT required");
    let user = std::env::var("SSTP_PAP_USER").unwrap_or_else(|_| "alice".into());
    let pass = std::env::var("SSTP_PAP_PASS").unwrap_or_else(|_| "clientPass".into());

    let ca = std::fs::read(&ca_path).unwrap();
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
            &cert_path,
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .as_ref()
        .to_vec();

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

    // LCP (server must offer PAP).
    let (_p1, lcp1_data) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
    assert!(
        lcp1.data.windows(2).any(|w| w == [0xC0, 0x23]),
        "PAP offered"
    );
    let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_req.extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
    send_data(&mut tls, &lcp_req).await;
    let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
    let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
    assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
    let mut lcp_ackb = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_ackb.extend_from_slice(
        &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
    );
    send_data(&mut tls, &lcp_ackb).await;

    // PAP wrong then correct (new identifiers).
    send_data(&mut tls, &pap_frame(5, &user, "wrongPass")).await;
    let (proto, pay) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_PAP);
    assert!(matches!(
        p::parse_pap(&pay).unwrap(),
        p::PapMessage::Nak { id: 5 }
    ));
    send_data(&mut tls, &pap_frame(6, &user, &pass)).await;
    let (proto, pay) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_PAP);
    assert!(matches!(
        p::parse_pap(&pay).unwrap(),
        p::PapMessage::Ack { id: 6 }
    ));

    // Crypto Binding with zero HLAK.
    let hlak = [0u8; 32];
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
    // Our IP address option: extract from server's IPCP Nak/Ack flow by
    // requesting 0.0.0.0 and adopting the Nak'd address (RFC 1332).
    let our = vec![(p::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])];
    let mut ip_req = p::PROTO_IPCP.to_be_bytes().to_vec();
    ip_req.extend_from_slice(&p::build_ipcp_request(7, &our).unwrap());
    send_data(&mut tls, &ip_req).await;
    let mut assigned = std::net::Ipv4Addr::new(10, 100, 0, 100);
    for _ in 0..8 {
        let (ip2, ip2d) = read_ppp(&mut tls).await;
        assert_eq!(ip2, p::PROTO_IPCP);
        let c = p::parse_ipcp_configure(&ip2d).unwrap();
        if c.code == p::IPCP_ACK {
            for (t, v) in &c.options {
                if *t == p::IPCP_OPT_IP_ADDRESS && v.len() == 4 {
                    assigned = std::net::Ipv4Addr::new(v[0], v[1], v[2], v[3]);
                }
            }
            break;
        }
        // Nak: adopt offered address and re-request.
        let mut nak_ip = assigned;
        for (t, v) in &c.options {
            if *t == p::IPCP_OPT_IP_ADDRESS && v.len() == 4 {
                nak_ip = std::net::Ipv4Addr::new(v[0], v[1], v[2], v[3]);
            }
        }
        let our2 = vec![(p::IPCP_OPT_IP_ADDRESS, nak_ip.octets().to_vec())];
        let mut req2 = p::PROTO_IPCP.to_be_bytes().to_vec();
        req2.extend_from_slice(&p::build_ipcp_request(8, &our2).unwrap());
        send_data(&mut tls, &req2).await;
        assigned = nak_ip;
    }
    println!("PAP_EXTERNAL assigned={assigned}");

    // Internal ping to the virtual router (10.100.0.1).
    {
        use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
        let mut pkt = vec![0u8; 20 + 8 + 8];
        let total_len = pkt.len() as u16;
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut pkt);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total_len);
            ip.set_next_header(IpProtocol::Icmp);
            ip.set_src_addr(assigned);
            ip.set_dst_addr(std::net::Ipv4Addr::new(10, 100, 0, 1));
            ip.set_hop_limit(64);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            use netstack_smoltcp::smoltcp::wire::Icmpv4Packet;
            let mut ic = Icmpv4Packet::new_unchecked(&mut pkt[20..]);
            ic.set_msg_type(netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoRequest);
            ic.set_msg_code(0);
            ic.set_checksum(0);
            ic.set_echo_ident(0x4242);
            ic.set_echo_seq_no(3);
            ic.data_mut().copy_from_slice(b"pap-ping");
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut pkt);
            ip.fill_checksum();
        }
        send_data(&mut tls, &common::ppp(0x0021, &pkt)).await;
        let (_p, r) = read_ppp(&mut tls).await;
        let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        assert_eq!(rip.src_addr(), std::net::Ipv4Addr::new(10, 100, 0, 1));
    }

    // Optional external UDP echo through the product NAT.
    if let Ok(ext) = std::env::var("SSTP_PAP_EXT_IP") {
        let ext_ip: std::net::Ipv4Addr = ext.parse().expect("ext ip");
        let ext_port: u16 = std::env::var("SSTP_PAP_EXT_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(9999);
        let pkt = common::ipv4_udp_ext_sport(assigned, ext_ip, 47201, ext_port, 64, b"pap-ext-udp");
        send_data(&mut tls, &common::ppp(0x0021, &pkt)).await;
        let (_p, r) = common::try_read_ppp(&mut tls, 5)
            .await
            .expect("external UDP reply via PAP session");
        let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(rip.payload()).unwrap();
        assert_eq!(u.payload(), b"pap-ext-udp");
    }
    println!("PAP_EXTERNAL PASS");
}

/// T36: with max_parallel_hashes=1, a second PAP attempt arriving while
/// the first Argon2id verification is still running is rejected (Nak)
/// immediately instead of queueing unboundedly, and the permit is held
/// until the first computation actually finishes.
#[tokio::test]
async fn pap_argon2_busy_rejects_second() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-papbusy-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate_with_auth(
        &InitOptions {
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
        },
        AuthMode::PapArgon2id,
    )
    .unwrap();
    // Clamp KDF parallelism to 1 for this test.
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    assert!(cfg_text.contains("max_parallel_hashes = 2"));
    std::fs::write(
        &info.config_path,
        cfg_text.replace("max_parallel_hashes = 2", "max_parallel_hashes = 1"),
    )
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    assert_eq!(cfg.max_parallel_hashes, 1);
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg).await;
    });
    let ca = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();

    async fn connect_lcp(
        addr: std::net::SocketAddr,
        ca: &[u8],
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.to_vec())).unwrap();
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
        loop {
            if hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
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
        let _ack = read_ctrl(&mut tls).await;
        let (_p1, lcp1_data) = read_ppp(&mut tls).await;
        let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
        let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_req
            .extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
        send_data(&mut tls, &lcp_req).await;
        let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
        let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
        assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
        let mut lcp_ackb = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_ackb.extend_from_slice(
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        );
        send_data(&mut tls, &lcp_ackb).await;
        tls
    }

    // Client A starts a (slow, debug-build) Argon2id verification.
    let mut a = connect_lcp(addr, &ca).await;
    send_data(&mut a, &pap_frame(5, "alice", "wrongPass")).await;
    // Client B connects and attempts correct auth while A is verifying.
    let mut b = connect_lcp(addr, &ca).await;
    let b_start = std::time::Instant::now();
    send_data(&mut b, &pap_frame(5, "alice", "clientPass")).await;
    // B must be rejected promptly (busy), before A's result arrives.
    let (proto, pay) =
        tokio::time::timeout(Duration::from_secs(30), async { read_ppp(&mut b).await })
            .await
            .expect("B response within 30s");
    let b_elapsed = b_start.elapsed();
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Nak { id: 5 }),
        "B must be busy-rejected with Nak"
    );
    // A is still verifying (has not answered yet within a short probe).
    let mut t = [0u8; 16];
    let a_pending = tokio::time::timeout(Duration::from_millis(150), a.read(&mut t)).await;
    assert!(
        a_pending.is_err() || matches!(a_pending, Ok(Ok(0))),
        "A must still be in KDF when B was rejected (elapsed {b_elapsed:?})"
    );
    // A completes with Nak (wrong password).
    let (proto, pay) = read_ppp(&mut a).await;
    assert_eq!(proto, p::PROTO_PAP);
    assert!(matches!(
        p::parse_pap(&pay).unwrap(),
        p::PapMessage::Nak { id: 5 }
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// T36 (delayed success): client A presents the CORRECT password and
/// disconnects immediately while Argon2id verification is running.
/// The KDF permit is held by the orphaned blocking task until the
/// computation finishes, so client B's correct attempt immediately
/// afterwards is busy-rejected (Nak); B eventually succeeds only via
/// its own attempt after the permit is released. A's delayed success
/// must not create or revive a session.
#[tokio::test]
async fn pap_argon2_permit_held_after_disconnect_then_released() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-papdelay-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate_with_auth(
        &InitOptions {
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
        },
        AuthMode::PapArgon2id,
    )
    .unwrap();
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    std::fs::write(
        &info.config_path,
        cfg_text.replace("max_parallel_hashes = 2", "max_parallel_hashes = 1"),
    )
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg).await;
    });
    let ca = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();

    async fn connect_lcp(
        addr: std::net::SocketAddr,
        ca: &[u8],
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.to_vec())).unwrap();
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
        loop {
            if hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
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
        let _ack = read_ctrl(&mut tls).await;
        let (_p1, lcp1_data) = read_ppp(&mut tls).await;
        let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
        let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_req
            .extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
        send_data(&mut tls, &lcp_req).await;
        let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
        let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
        assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
        let mut lcp_ackb = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_ackb.extend_from_slice(
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        );
        send_data(&mut tls, &lcp_ackb).await;
        tls
    }

    // Client A: correct password, then disconnect mid-verification.
    let mut a = connect_lcp(addr, &ca).await;
    send_data(&mut a, &pap_frame(5, "alice", "clientPass")).await;
    drop(a); // disconnect while KDF is running

    // Client B attempts immediately: must observe busy rejection at
    // least once (orphaned KDF still holds the only permit), then
    // succeed via its own attempt once the permit is released.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut saw_busy = false;
    let mut succeeded = false;
    while std::time::Instant::now() < deadline {
        let mut b = connect_lcp(addr, &ca).await;
        send_data(&mut b, &pap_frame(5, "alice", "clientPass")).await;
        let read_res = tokio::time::timeout(Duration::from_secs(15), read_ppp(&mut b)).await;
        match read_res {
            Ok((proto, pay)) if proto == p::PROTO_PAP => match p::parse_pap(&pay).unwrap() {
                p::PapMessage::Ack { .. } => {
                    succeeded = true;
                    break;
                }
                p::PapMessage::Nak { .. } => {
                    saw_busy = true;
                }
                _ => {}
            },
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(
        saw_busy,
        "permit must remain held after A disconnects (B busy-rejected at least once)"
    );
    assert!(
        succeeded,
        "B must eventually succeed via its own attempt after permit release"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Unified authorization (integration branch): `disabled = true`
/// (WSTP alias) and WSTP-only (keys + socks5-e1 grant, no SSTP
/// credential) users are rejected by PAP even with the correct
/// password material present/absent respectively.
#[tokio::test]
async fn pap_rejects_disabled_alias_and_wstp_only_user() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);

    async fn setup_case(
        users_mutator: fn(&mut String),
    ) -> (std::net::SocketAddr, Vec<u8>, std::path::PathBuf) {
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("sstp-papunauth-{}-{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let info = generate_with_auth(
            &InitOptions {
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
            },
            AuthMode::PapArgon2id,
        )
        .unwrap();
        let mut users_text = std::fs::read_to_string(&info.users_path).unwrap();
        users_mutator(&mut users_text);
        std::fs::write(&info.users_path, &users_text).unwrap();
        let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
        let store =
            Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            match serve::run_on(listener, store, cfg).await {
                Ok(()) => eprintln!("pap-unauth test server exited Ok"),
                Err(e) => eprintln!("pap-unauth test server exited Err: {e}"),
            }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let ca = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();
        (addr, ca, dir)
    }

    async fn connect_lcp(
        addr: std::net::SocketAddr,
        ca: &[u8],
    ) -> tokio_rustls::client::TlsStream<TcpStream> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.to_vec())).unwrap();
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
        loop {
            if hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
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
        let _ack = read_ctrl(&mut tls).await;
        let (_p1, lcp1_data) = read_ppp(&mut tls).await;
        let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
        let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_req
            .extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
        send_data(&mut tls, &lcp_req).await;
        let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
        let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
        assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
        let mut lcp_ackb = p::PROTO_LCP.to_be_bytes().to_vec();
        lcp_ackb.extend_from_slice(
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        );
        send_data(&mut tls, &lcp_ackb).await;
        tls
    }

    // Case 1: disabled=true alias with correct password present.
    let (addr, ca, dir1) = setup_case(|t| {
        *t = t.replace("enabled = true", "enabled = true\ndisabled = true");
    })
    .await;
    let mut tls = connect_lcp(addr, &ca).await;
    send_data(&mut tls, &pap_frame(5, "alice", "clientPass")).await;
    let (proto, pay) = tokio::time::timeout(Duration::from_secs(20), read_ppp(&mut tls))
        .await
        .expect("PAP response within timeout");
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Nak { id: 5 }),
        "disabled=true user must be rejected by PAP"
    );
    let _ = std::fs::remove_dir_all(&dir1);

    // Case 2: WSTP-only user (no SSTP credential) rejected by PAP.
    let (addr, ca, dir2) = setup_case(|t| {
        // Drop the password_hash line; add WSTP-only shape.
        let kept: Vec<&str> = t
            .lines()
            .filter(|l| !l.trim_start().starts_with("password_hash"))
            .collect();
        let fake_spki = format!("302a300506032b6570032100{}", "00".repeat(32));
        *t = kept.join("\n") + &format!("\ngrants = [\"socks5-e1\"]\nkeys = [\"{fake_spki}\"]\n");
    })
    .await;
    let mut tls = connect_lcp(addr, &ca).await;
    send_data(&mut tls, &pap_frame(5, "alice", "clientPass")).await;
    let (proto, pay) = tokio::time::timeout(Duration::from_secs(20), read_ppp(&mut tls))
        .await
        .expect("PAP response within timeout");
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Nak { id: 5 }),
        "WSTP-only user must be rejected by PAP"
    );
    let _ = std::fs::remove_dir_all(&dir2);
}

#[cfg(all(feature = "insecure-debug-pap", debug_assertions))]
async fn connect_lcp(
    addr: std::net::SocketAddr,
    ca: &[u8],
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca.to_vec())).unwrap();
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
    loop {
        if hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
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
    let _ack = read_ctrl(&mut tls).await;
    let (_p1, lcp1_data) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1_data).unwrap();
    let mut lcp_req = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_req.extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
    send_data(&mut tls, &lcp_req).await;
    let (_p2, lcp_ack_data) = read_ppp(&mut tls).await;
    let lcp_ack = p::parse_lcp(&lcp_ack_data).unwrap();
    assert_eq!(lcp_ack.code, p::LcpCode::ConfigureAck as u8);
    let mut lcp_ackb = p::PROTO_LCP.to_be_bytes().to_vec();
    lcp_ackb.extend_from_slice(
        &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
    );
    send_data(&mut tls, &lcp_ackb).await;
    tls
}

/// Super Crazy mode (AGENDA §10.2.6): pap_debug_plaintext requires
/// the explicit startup acknowledgement flag; with it, dummy
/// plaintext PAP auth succeeds (debug builds only). Run with:
///   cargo test --features insecure-debug-pap --test pap_auth super_crazy
#[cfg(all(feature = "insecure-debug-pap", debug_assertions))]
#[tokio::test]
async fn pap_super_crazy_requires_flag_and_authenticates() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-supercrazy-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate_with_auth(
        &InitOptions {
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
        },
        AuthMode::PapArgon2id,
    )
    .unwrap();
    // Switch to plaintext dummy credential + debug-plaintext mode.
    let users_text = std::fs::read_to_string(&info.users_path).unwrap();
    let kept: Vec<&str> = users_text
        .lines()
        .filter(|l| !l.trim_start().starts_with("password_hash"))
        .collect();
    let new_users = kept.join("\n") + "\npassword_plaintext = \"clientPass\"\n";
    std::fs::write(&info.users_path, &new_users).unwrap();
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    std::fs::write(
        &info.config_path,
        cfg_text.replace("mode = \"pap_argon2id\"", "mode = \"pap_debug_plaintext\""),
    )
    .unwrap();
    let mut cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    assert_eq!(cfg.auth_mode, AuthMode::PapDebugPlaintext);
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let ca = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();

    // Without the flag: startup must be refused.
    assert!(!cfg.super_crazy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err = serve::run_on_managed(listener, store.clone(), cfg.clone())
        .await
        .err()
        .expect("refused without flag");
    assert!(
        err.contains("--i-am-a-crazy-fool-holding-my-own-beer-without-security"),
        "error must name the flag: {err}"
    );

    // With the flag: starts and plaintext PAP authenticates.
    cfg.super_crazy = true;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    let mut tls = connect_lcp(addr, &ca).await;
    send_data(&mut tls, &pap_frame(5, "alice", "clientPass")).await;
    let (proto, pay) = tokio::time::timeout(Duration::from_secs(20), read_ppp(&mut tls))
        .await
        .expect("PAP response within timeout");
    assert_eq!(proto, p::PROTO_PAP);
    assert!(
        matches!(p::parse_pap(&pay).unwrap(), p::PapMessage::Ack { id: 5 }),
        "Super Crazy dummy plaintext must authenticate"
    );
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
