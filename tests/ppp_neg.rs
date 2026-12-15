//! R04c negative tests: drive the real serve handshake with deviations and
//! assert the server rejects / does not open the data path. Uses our modules
//! (scripted client, not independent — the independent fixed-bytes test is
//! tests/serve_handshake.rs).

use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response};
use sstp_usernet::ppp as p;
use sstp_usernet::serve;
use sstp_usernet::sstp::{build_control, build_data, parse_frame, Attribute, Frame, MessageType};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

type Client = tokio_rustls::client::TlsStream<TcpStream>;

async fn read_raw(tls: &mut Client) -> (Vec<u8>, bool) {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(3), tls.read_exact(&mut hdr))
        .await
        .unwrap()
        .unwrap();
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(3), tls.read_exact(&mut rest))
        .await
        .unwrap()
        .unwrap();
    let mut raw = hdr.to_vec();
    raw.extend_from_slice(&rest);
    (raw, hdr[1] & 0x01 != 0)
}
async fn read_ppp(tls: &mut Client) -> (u16, Vec<u8>) {
    let (raw, ctl) = read_raw(tls).await;
    assert!(!ctl, "expected data");
    let (f, _) = parse_frame(&raw).unwrap();
    let d = match f {
        Frame::Data(d) => d,
        _ => panic!(),
    };
    let (proto, pl) = p::split(&d).unwrap();
    (proto, pl.to_vec())
}
async fn read_ctrl(tls: &mut Client) -> ControlPacket2 {
    let (raw, ctl) = read_raw(tls).await;
    assert!(ctl, "expected control");
    let (f, _) = parse_frame(&raw).unwrap();
    match f {
        Frame::Control(c) => c,
        _ => panic!(),
    }
}
type ControlPacket2 = sstp_usernet::sstp::ControlPacket;

async fn try_read_raw(tls: &mut Client) -> Option<(Vec<u8>, bool)> {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(3), tls.read_exact(&mut hdr))
        .await
        .ok()?
        .ok()?;
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    if len < 4 {
        return None;
    }
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(3), tls.read_exact(&mut rest))
        .await
        .ok()?
        .ok()?;
    let mut raw = hdr.to_vec();
    raw.extend_from_slice(&rest);
    Some((raw, hdr[1] & 0x01 != 0))
}
async fn try_read_ppp(tls: &mut Client) -> Option<(u16, Vec<u8>)> {
    let (raw, ctl) = try_read_raw(tls).await?;
    if ctl {
        return None;
    }
    let (f, _) = parse_frame(&raw).ok()?;
    let d = match f {
        Frame::Data(d) => d,
        _ => return None,
    };
    let (proto, pl) = p::split(&d).ok()?;
    Some((proto, pl.to_vec()))
}
async fn send_data(tls: &mut Client, ppp: &[u8]) {
    let pkt = build_data(ppp).unwrap();
    tls.write_all(&pkt).await.unwrap();
    tls.flush().await.unwrap();
}

struct Env {
    addr: std::net::SocketAddr,
    ca: std::path::PathBuf,
    cert: std::path::PathBuf,
    pool_start: std::net::Ipv4Addr,
    dir: std::path::PathBuf,
}

async fn setup() -> Env {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-neg-{}-{}", std::process::id(), id));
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
    Env {
        addr,
        ca: info.test_ca_path.unwrap(),
        cert: info.cert_path,
        pool_start: cfg.pool_start,
        dir,
    }
}

async fn connect(env: &Env) -> (Client, Vec<u8>, [u8; 32]) {
    let ca = std::fs::read(&env.ca).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca)).unwrap();
    let ccfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = TcpStream::connect(env.addr).await.unwrap();
    let mut tls = TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let leaf =
        <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::pem_file_iter(
            &env.cert,
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .as_ref()
        .to_vec();
    // HTTP + 200
    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
    tls.write_all(head).await.unwrap();
    tls.flush().await.unwrap();
    let mut hbuf = Vec::new();
    while !hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut t = [0u8; 1024];
        let r = tls.read(&mut t).await.unwrap();
        hbuf.extend_from_slice(&t[..r]);
    }
    // Call Connect Request + Ack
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
    (tls, leaf, nonce)
}

/// LCP + CHAP + CallConnected. `lcp_ack_mode`: 0=correct, 1=missing, 2=mismatch.
/// `password`: password to use. `nonce_ok`/`mac_ok`: crypto binding validity.
async fn lcp_chap_cc(
    tls: &mut Client,
    leaf: &[u8],
    nonce: [u8; 32],
    lcp_ack_mode: u8,
    password: &str,
    nonce_ok: bool,
    mac_ok: bool,
) -> Result<[u8; 32], String> {
    let (proto1, lcp1d) = read_ppp(tls).await;
    if proto1 != p::PROTO_LCP {
        return Err("expected LCP".into());
    }
    let lcp1 = p::parse_lcp(&lcp1d).map_err(|e| e.to_string())?;
    // client ConfigReq
    let mut lreq = p::PROTO_LCP.to_be_bytes().to_vec();
    lreq.extend_from_slice(&p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap());
    send_data(tls, &lreq).await;
    // server Ack of client req
    let (_, ldata) = read_ppp(tls).await;
    let _ = p::parse_lcp(&ldata).map_err(|e| e.to_string())?;
    // LCP Ack of server req (deviation)
    if lcp_ack_mode == 0 {
        let mut a = p::PROTO_LCP.to_be_bytes().to_vec();
        a.extend_from_slice(
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        );
        send_data(tls, &a).await;
    } else if lcp_ack_mode == 2 {
        let mut a = p::PROTO_LCP.to_be_bytes().to_vec();
        a.extend_from_slice(
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &[0xff, 0xff]).unwrap(),
        );
        send_data(tls, &a).await;
    }
    // CHAP challenge (server only sends if LCP opened)
    let (cproto, cp) = match try_read_ppp(tls).await {
        Some(v) => v,
        None => return Err("no CHAP (LCP not opened)".into()),
    };
    if cproto != p::PROTO_CHAP {
        return Err("no CHAP (LCP not opened)".into());
    }
    let (sid, sch) = match p::parse_chap(&cp).map_err(|e| e.to_string())? {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => return Err("expected challenge".into()),
    };
    let peer = sstp_usernet::auth::random_bytes::<16>();
    let nt = nt_password_hash(password);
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
    let mut rf = p::PROTO_CHAP.to_be_bytes().to_vec();
    rf.extend_from_slice(&resp);
    send_data(tls, &rf).await;
    // CHAP success (or close on failure)
    let (sproto, sp) = match try_read_ppp(tls).await {
        Some(v) => v,
        None => return Err("auth failed (no success)".into()),
    };
    if sproto != p::PROTO_CHAP {
        return Err("auth failed (no success)".into());
    }
    match p::parse_chap(&sp).map_err(|e| e.to_string())? {
        p::Chap::Message(m) if m.code == p::CHAP_SUCCESS => {}
        _ => return Err("auth failed".into()),
    }
    let pwh = nt_password_hash_hash(&nt);
    let master = mppe::master_key(&pwh, &ntr);
    let hlak = mppe::client_hlak(&master).unwrap();
    // CallConnected
    let nonce = if nonce_ok {
        nonce
    } else {
        let mut n = nonce;
        n[0] ^= 0xff;
        n
    };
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
    cc[80..112].copy_from_slice(if mac_ok { &mac } else { &[0u8; 32] });
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();
    Ok(nonce)
}

#[tokio::test]
async fn nak_then_renegotiate_then_gate() {
    let env = setup().await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    let _ = lcp_chap_cc(&mut tls, &leaf, nonce, 0, "clientPass", true, true).await;
    // IPCP: server ConfigReq
    let (p1, d1) = read_ppp(&mut tls).await;
    assert_eq!(p1, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&d1).unwrap();
    // Ack server req
    let mut a = p::PROTO_IPCP.to_be_bytes().to_vec();
    a.extend_from_slice(&p::build_ipcp_ack(ipcp1.id, &ipcp1.options).unwrap());
    send_data(&mut tls, &a).await;
    // Request 0.0.0.0 -> expect Nak
    let mut r0 = p::PROTO_IPCP.to_be_bytes().to_vec();
    r0.extend_from_slice(
        &p::build_ipcp_request(7, &[(p::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap(),
    );
    send_data(&mut tls, &r0).await;
    let (_pn, dn) = read_ppp(&mut tls).await;
    let nak = p::parse_ipcp_configure(&dn).unwrap();
    assert_eq!(nak.code, p::IPCP_NAK, "0.0.0.0 must be Nak'd");
    // Re-request assigned -> Ack
    let mut r1 = p::PROTO_IPCP.to_be_bytes().to_vec();
    r1.extend_from_slice(
        &p::build_ipcp_request(
            8,
            &[(p::IPCP_OPT_IP_ADDRESS, env.pool_start.octets().to_vec())],
        )
        .unwrap(),
    );
    send_data(&mut tls, &r1).await;
    let (pa, da) = read_ppp(&mut tls).await;
    let ack = p::parse_ipcp_configure(&da).unwrap();
    assert_eq!(ack.code, p::IPCP_ACK, "correct IP must be Ack'd");
    let _ = pa;
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn wrong_password_rejected() {
    let env = setup().await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    let r = lcp_chap_cc(&mut tls, &leaf, nonce, 0, "wrongPass", true, true).await;
    assert!(r.is_err(), "wrong password must be rejected");
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn lcp_ack_missing_no_chap() {
    let env = setup().await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    // mode 1: do not ack server's LCP ConfigReq
    let r = lcp_chap_cc(&mut tls, &leaf, nonce, 1, "clientPass", true, true).await;
    assert!(r.is_err(), "server must not send CHAP without LCP Ack");
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn lcp_ack_mismatch_no_chap() {
    let env = setup().await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    let r = lcp_chap_cc(&mut tls, &leaf, nonce, 2, "clientPass", true, true).await;
    assert!(r.is_err(), "mismatched LCP Ack must not open LCP");
    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn wrong_nonce_rejected() {
    let env = setup().await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    // nonce_ok=false -> wrong nonce; mac computed over it though, so only nonce fails
    let r = lcp_chap_cc(&mut tls, &leaf, nonce, 0, "clientPass", false, true).await;
    assert!(r.is_ok());
    assert!(
        try_read_ppp(&mut tls).await.is_none(),
        "server must reject wrong nonce"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}
