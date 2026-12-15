#![allow(dead_code)]
//! Shared scripted SSTP client helpers for teardown tests.
//!
//! Contract: `read_ppp()` returns the IPv4 packet (PPP protocol already
//! stripped). The server is started via `serve::run_on_managed`, which returns
//! a `ServerHandle` so a test can shut the server down and await full teardown.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response};
use sstp_usernet::ppp as p;
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::sstp::{
    build_control, build_data, parse_frame, Attribute, ControlPacket, Frame, MessageType,
};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

pub type Client = tokio_rustls::client::TlsStream<TcpStream>;

/// Resolve the non-loopback IPv4 address used by external-relay tests.
///
/// Resolution order (never hardcodes a host-specific address):
/// 1. `SSTP_TEST_EGRESS_IP` when set: it must parse as IPv4 and be usable as a
///    test peer (bindable + locally reachable). An invalid or unusable explicit
///    value is a hard error (configuration FAIL, never ignored).
/// 2. Otherwise auto-detect the primary outbound non-loopback IPv4 via a UDP
///    `connect()` (no packets are sent) and verify it is usable as a test peer.
///
/// Returns `None` only when auto-detection finds no usable address. Callers
/// must treat `None` as BLOCKED (environment cannot run the test) and return
/// without failing — this is distinct from an actual test FAIL. CI always has a
/// non-loopback address, so these tests really run there.
pub fn egress_ipv4_opt() -> Option<Ipv4Addr> {
    if let Ok(raw) = std::env::var("SSTP_TEST_EGRESS_IP") {
        let raw = raw.trim();
        if !raw.is_empty() {
            let ip = raw.parse::<Ipv4Addr>().unwrap_or_else(|_| {
                panic!("SSTP_TEST_EGRESS_IP={raw:?} is not a valid IPv4 address")
            });
            assert!(
                is_usable_test_peer(ip),
                "SSTP_TEST_EGRESS_IP={ip} is not usable as a test peer \
                 (bind or self-connect failed)"
            );
            return Some(ip);
        }
    }
    let ip = auto_detect_egress_ipv4()?;
    if !is_usable_test_peer(ip) {
        return None;
    }
    Some(ip)
}

/// Convenience wrapper that panics (FAIL) when no address is available.
/// Prefer [`egress_ipv4_opt`] in tests so absence is reported as BLOCKED.
pub fn egress_ipv4() -> Ipv4Addr {
    egress_ipv4_opt().unwrap_or_else(|| {
        panic!("no usable non-loopback IPv4 found; set SSTP_TEST_EGRESS_IP=<ip>")
    })
}

fn is_bindable(ip: Ipv4Addr) -> bool {
    std::net::UdpSocket::bind((ip, 0)).is_ok() && std::net::TcpListener::bind((ip, 0)).is_ok()
}

/// A usable test peer must be bindable AND locally reachable (the relay
/// connects to it from the same host). This proves the address is assigned to
/// a local interface and can actually carry the test's TCP/UDP traffic.
fn is_usable_test_peer(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || !is_bindable(ip) {
        return false;
    }
    let Ok(listener) = std::net::TcpListener::bind((ip, 0)) else {
        return false;
    };
    let Ok(addr) = listener.local_addr() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

fn auto_detect_egress_ipv4() -> Option<Ipv4Addr> {
    // A UDP connect() only selects the outbound route; it transmits nothing.
    // TEST-NET-3 (203.0.113.0/24) is reserved for documentation and never routed.
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("203.0.113.1:9").ok()?;
    let ip = match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) => v4,
        std::net::IpAddr::V6(_) => return None,
    };
    if ip.is_loopback() || ip.is_unspecified() {
        return None;
    }
    Some(ip)
}

pub async fn read_raw(tls: &mut Client) -> (Vec<u8>, bool) {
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

pub async fn read_ppp(tls: &mut Client) -> (u16, Vec<u8>) {
    loop {
        let (raw, ctl) = read_raw(tls).await;
        if ctl {
            // SSTP keepalive: respond to Echo Request and keep reading.
            if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                if c.msg_type == MessageType::EchoRequest {
                    send_ctrl(tls, MessageType::EchoResponse, &[]).await;
                    continue;
                }
            }
            panic!("unexpected control packet in read_ppp");
        }
        let (f, _) = parse_frame(&raw).unwrap();
        let d = match f {
            Frame::Data(d) => d,
            _ => panic!(),
        };
        let (proto, pl) = p::split(&d).unwrap();
        return (proto, pl.to_vec());
    }
}

pub async fn read_ctrl(tls: &mut Client) -> ControlPacket {
    let (raw, ctl) = read_raw(tls).await;
    assert!(ctl);
    let (f, _) = parse_frame(&raw).unwrap();
    match f {
        Frame::Control(c) => c,
        _ => panic!(),
    }
}

/// Send an SSTP control packet with the given message type and attributes.
pub async fn send_ctrl(tls: &mut Client, msg_type: MessageType, attrs: &[Attribute]) {
    let pkt = build_control(msg_type, attrs).unwrap();
    tls.write_all(&pkt).await.unwrap();
    tls.flush().await.unwrap();
}

/// Read one raw SSTP frame with a timeout. Returns `None` on timeout/EOF.
pub async fn try_read_raw(tls: &mut Client, secs: u64) -> Option<(Vec<u8>, bool)> {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(secs), tls.read_exact(&mut hdr))
        .await
        .ok()?
        .ok()?;
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    if len < 4 {
        return None;
    }
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(secs), tls.read_exact(&mut rest))
        .await
        .ok()?
        .ok()?;
    let mut raw = hdr.to_vec();
    raw.extend_from_slice(&rest);
    Some((raw, hdr[1] & 0x01 != 0))
}

/// Read one control packet with a timeout. Returns `None` on timeout/EOF or if
/// the next frame is a data packet.
pub async fn try_read_ctrl(tls: &mut Client, secs: u64) -> Option<ControlPacket> {
    let (raw, ctl) = try_read_raw(tls, secs).await?;
    if !ctl {
        return None;
    }
    let (f, _) = parse_frame(&raw).ok()?;
    match f {
        Frame::Control(c) => Some(c),
        _ => None,
    }
}

/// Read one data packet (PPP frame) with a timeout. Returns `None` on
/// timeout/EOF or if the next frame is a control packet.
pub async fn try_read_ppp(tls: &mut Client, secs: u64) -> Option<(u16, Vec<u8>)> {
    loop {
        let (raw, ctl) = match try_read_raw(tls, secs).await {
            Some(v) => v,
            None => return None,
        };
        if ctl {
            // SSTP keepalive: respond to Echo Request and keep reading.
            if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                if c.msg_type == MessageType::EchoRequest {
                    send_ctrl(tls, MessageType::EchoResponse, &[]).await;
                    continue;
                }
            }
            return None; // unexpected control packet
        }
        let (f, _) = parse_frame(&raw).ok()?;
        let d = match f {
            Frame::Data(d) => d,
            _ => return None,
        };
        let (proto, pl) = p::split(&d).ok()?;
        return Some((proto, pl.to_vec()));
    }
}

pub async fn send_data(tls: &mut Client, ppp: &[u8]) {
    let pkt = build_data(ppp).unwrap();
    tls.write_all(&pkt).await.unwrap();
    tls.flush().await.unwrap();
}

pub fn ppp(proto: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = proto.to_be_bytes().to_vec();
    f.extend_from_slice(payload);
    f
}

/// Shared scripted SSTP client helpers for teardown tests.
///
/// Contract: `read_ppp()` returns the IPv4 packet (PPP protocol already
/// stripped). The server is started via `serve::run_on_managed`, which returns
/// a `ServerHandle` so a test can shut the server down and await full teardown.
///
/// `Env` is `Clone` so multiple concurrent test clients can share the same
/// server address and certificate paths.
#[derive(Clone)]
pub struct Env {
    pub addr: std::net::SocketAddr,
    pub ca: std::path::PathBuf,
    pub cert: std::path::PathBuf,
    pub dir: std::path::PathBuf,
}

/// Start a managed server. Returns the test env and the `ServerHandle` used to
/// shut it down. `allow_cidrs` are added to the egress allow list.
pub async fn setup(external_access: bool, allow_cidrs: &[&str]) -> (Env, ServerHandle) {
    setup_patch(&[], external_access, allow_cidrs).await
}

/// Like [`setup`], but overrides `server.max_clients` in the generated config.
pub async fn setup_max(
    max_clients: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[("max_clients", max_clients)],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients` and `limits.max_tcp_per_client`.
pub async fn setup_tcp(
    max_clients: usize,
    max_tcp_per_client: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_tcp_per_client", max_tcp_per_client),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients`, `limits.max_tcp_per_client`, and
/// `limits.connect_timeout_sec`.
pub async fn setup_tcp_timeout(
    max_clients: usize,
    max_tcp_per_client: usize,
    connect_timeout_sec: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_tcp_per_client", max_tcp_per_client),
            ("connect_timeout_sec", connect_timeout_sec),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients`, `limits.max_udp_per_client`, and
/// `limits.udp_idle_timeout_sec`.
pub async fn setup_udp(
    max_clients: usize,
    max_udp_per_client: usize,
    udp_idle_timeout_sec: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_udp_per_client", max_udp_per_client),
            ("udp_idle_timeout_sec", udp_idle_timeout_sec),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients`, `limits.max_udp_per_client`,
/// `limits.udp_idle_timeout_sec`, and `network.mru`.
#[allow(clippy::too_many_arguments)]
pub async fn setup_mru_udp(
    max_clients: usize,
    max_udp_per_client: usize,
    udp_idle_timeout_sec: usize,
    mru: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_udp_per_client", max_udp_per_client),
            ("udp_idle_timeout_sec", udp_idle_timeout_sec),
            ("mru", mru),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients` and the SSTP keepalive timings
/// (`limits.sstp_hello_interval_sec`, `limits.sstp_echo_timeout_sec`).
pub async fn setup_hello(
    max_clients: usize,
    hello_interval_sec: usize,
    echo_timeout_sec: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("sstp_hello_interval_sec", hello_interval_sec),
            ("sstp_echo_timeout_sec", echo_timeout_sec),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override `server.max_clients`, the PPP Restart interval
/// (`limits.lcp_restart_interval_sec`), `limits.max_configure_retries`, and
/// `limits.handshake_timeout_sec` (for Restart-timer tests).
#[allow(clippy::too_many_arguments)]
pub async fn setup_restart(
    max_clients: usize,
    restart_interval_sec: usize,
    max_configure_retries: usize,
    handshake_timeout_sec: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("lcp_restart_interval_sec", restart_interval_sec),
            ("max_configure_retries", max_configure_retries),
            ("handshake_timeout_sec", handshake_timeout_sec),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

async fn setup_patch(
    overrides: &[(&str, usize)],
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-tear-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access,
        allow_cidrs: allow_cidrs.iter().map(|s| s.to_string()).collect(),
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    // Patch numeric keys in the generated config.
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    let patched: String = cfg_text
        .lines()
        .map(|l| {
            let t = l.trim_start();
            for (k, v) in overrides {
                if t.starts_with(k) {
                    return format!("{k} = {v}");
                }
            }
            l.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&info.config_path, patched).unwrap();
    let users_path = info.users_path.clone();
    let mut body = std::fs::read_to_string(&users_path).unwrap();
    let bob = nt_password_hash("bobPass");
    body.push_str(&format!(
        "\n[users.bob]\nnt_hash = \"{}\"\nenabled = true\n",
        sstp_usernet::auth::format_nt_hash(&bob)
    ));
    std::fs::write(&users_path, body).unwrap();

    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    (
        Env {
            addr,
            ca: info.test_ca_path.unwrap(),
            cert: info.cert_path,
            dir,
        },
        handle,
    )
}

/// Connect through TCP + TLS (normal verification) + HTTP 200 + Call Connect
/// Request/Ack. Returns the TLS client, the server leaf certificate DER, and the
/// 32-byte nonce. Does NOT start LCP — the caller drives PPP.
pub async fn connect(env: &Env) -> (Client, Vec<u8>, [u8; 32]) {
    connect_inner(env, None).await
}

/// Like [`connect`], but sets SO_RCVBUF on the client TCP socket before
/// connecting. A tiny receive buffer makes the server-side TLS writer block
/// after only a few queued frames once the client stops reading, which is
/// how a slow/blocked downstream consumer manifests on a real network path.
pub async fn connect_rcvbuf(env: &Env, rcvbuf: usize) -> (Client, Vec<u8>, [u8; 32]) {
    connect_inner(env, Some(rcvbuf)).await
}

async fn connect_inner(env: &Env, rcvbuf: Option<usize>) -> (Client, Vec<u8>, [u8; 32]) {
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
    let tcp = match rcvbuf {
        Some(n) => {
            let s = socket2::Socket::new(
                socket2::Domain::IPV4,
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )
            .unwrap();
            s.set_recv_buffer_size(n).unwrap();
            s.connect(&env.addr.into()).unwrap();
            s.set_nonblocking(true).unwrap();
            TcpStream::from_std(s.into()).unwrap()
        }
        None => TcpStream::connect(env.addr).await.unwrap(),
    };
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
    let ack = read_ctrl(&mut tls).await;
    let nonce: [u8; 32] = ack.attributes[0].value[4..36].try_into().unwrap();
    (tls, leaf, nonce)
}

pub async fn handshake(env: &Env, username: &str, password: &str) -> (Client, Ipv4Addr) {
    handshake_with_mru(env, username, password, None).await
}

/// Like [`handshake`], but with a preset client SO_RCVBUF (see
/// [`connect_rcvbuf`]). For reproducing downstream writer blockage.
pub async fn handshake_rcvbuf(
    env: &Env,
    username: &str,
    password: &str,
    rcvbuf: usize,
) -> (Client, Ipv4Addr) {
    let (mut tls, leaf, nonce) = connect_rcvbuf(env, rcvbuf).await;
    let assigned = finish_handshake(&mut tls, &leaf, nonce, username, password, None).await;
    (tls, assigned)
}

/// Like [`handshake`], but advertises a specific PPP LCP receive MRU (option
/// type 1) in the client's Configure-Request. `None` sends no MRU option (the
/// server then applies its RFC 1661 default of 1500 for the peer receive MRU).
pub async fn handshake_with_mru(
    env: &Env,
    username: &str,
    password: &str,
    mru: Option<u16>,
) -> (Client, Ipv4Addr) {
    let (mut tls, leaf, nonce) = connect(env).await;
    let assigned = finish_handshake(&mut tls, &leaf, nonce, username, password, mru).await;
    (tls, assigned)
}

/// Drive LCP -> MS-CHAPv2 -> Call Connected (Crypto Binding) -> IPCP on an
/// already-connected client (after [`connect`]). Returns the assigned IP.
pub async fn finish_handshake(
    tls: &mut Client,
    leaf: &[u8],
    nonce: [u8; 32],
    username: &str,
    password: &str,
    mru: Option<u16>,
) -> Ipv4Addr {
    lcp_handshake(tls, mru).await;
    complete_after_lcp(tls, leaf, nonce, username, password).await
}

/// Drive the LCP Configure exchange (client side) up to LCP Opened.
pub async fn lcp_handshake(tls: &mut Client, mru: Option<u16>) {
    let (_p1, lcp1d) = read_ppp(tls).await;
    let lcp1 = p::parse_lcp(&lcp1d).unwrap();
    // Advertise our receive MRU (option type 1) when requested.
    let lcp_opts: Vec<u8> = match mru {
        Some(m) => {
            let mut o = vec![1u8, 4u8];
            o.extend_from_slice(&m.to_be_bytes());
            o
        }
        None => Vec::new(),
    };
    send_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &lcp_opts).unwrap(),
        ),
    )
    .await;
    let (_p2, _ld) = read_ppp(tls).await;
    send_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        ),
    )
    .await;
}

/// Drive MS-CHAPv2 authentication and Call Connected (Crypto Binding), assuming
/// LCP is already Opened. Stops before IPCP.
pub async fn auth_and_call_connected(
    tls: &mut Client,
    leaf: &[u8],
    nonce: [u8; 32],
    username: &str,
    password: &str,
) {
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
}

/// Drive MS-CHAPv2 -> Call Connected -> IPCP, assuming LCP is already Opened.
/// Returns the assigned IP.
pub async fn complete_after_lcp(
    tls: &mut Client,
    leaf: &[u8],
    nonce: [u8; 32],
    username: &str,
    password: &str,
) -> Ipv4Addr {
    auth_and_call_connected(tls, leaf, nonce, username, password).await;
    let (ip1, ip1d) = read_ppp(tls).await;
    assert_eq!(ip1, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&ip1d).unwrap();
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_ack(ipcp1.id, &ipcp1.options).unwrap(),
        ),
    )
    .await;
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(7, &[(p::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap(),
        ),
    )
    .await;
    let (pn, pnd) = read_ppp(tls).await;
    assert_eq!(pn, p::PROTO_IPCP);
    let nak = p::parse_ipcp_configure(&pnd).unwrap();
    assert_eq!(nak.code, p::IPCP_NAK);
    let a4: [u8; 4] = nak
        .options
        .iter()
        .find(|(t, _)| *t == p::IPCP_OPT_IP_ADDRESS)
        .unwrap()
        .1[..4]
        .try_into()
        .unwrap();
    let assigned = Ipv4Addr::from(a4);
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(8, &[(p::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())])
                .unwrap(),
        ),
    )
    .await;
    let (pa, pad) = read_ppp(tls).await;
    assert_eq!(pa, p::PROTO_IPCP);
    assert_eq!(p::parse_ipcp_configure(&pad).unwrap().code, p::IPCP_ACK);
    assigned
}

pub fn ipv4_udp_ext(src: Ipv4Addr, dst: Ipv4Addr, dport: u16, ttl: u8, payload: &[u8]) -> Vec<u8> {
    ipv4_udp_ext_sport(src, dst, 1234, dport, ttl, payload)
}

/// Like [`ipv4_udp_ext`], with an explicit UDP source port.
pub fn ipv4_udp_ext_sport(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    ttl: u8,
    payload: &[u8],
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpAddress, IpProtocol, Ipv4Packet, UdpPacket};
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Udp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(ttl);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let s: IpAddress = src.into();
        let d: IpAddress = dst.into();
        let mut u = UdpPacket::new_unchecked(&mut buf[20..]);
        u.set_src_port(sport);
        u.set_dst_port(dport);
        u.set_len((8 + payload.len()) as u16);
        u.payload_mut().copy_from_slice(payload);
        u.fill_checksum(&s, &d);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

#[allow(clippy::too_many_arguments)]
pub fn tcp_pkt(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{
        IpAddress, IpProtocol, Ipv4Packet, TcpPacket, TcpSeqNumber,
    };
    let total = 20 + 20 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Tcp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let s: IpAddress = src.into();
        let d: IpAddress = dst.into();
        let mut t = TcpPacket::new_unchecked(&mut buf[20..]);
        t.set_src_port(sport);
        t.set_dst_port(dport);
        t.set_seq_number(TcpSeqNumber(seq as i32));
        t.set_ack_number(TcpSeqNumber(ack as i32));
        t.set_header_len(20);
        t.clear_flags();
        if flags & 0x01 != 0 {
            t.set_fin(true);
        }
        if flags & 0x04 != 0 {
            t.set_rst(true);
        }
        if flags & 0x02 != 0 {
            t.set_syn(true);
        }
        if flags & 0x10 != 0 {
            t.set_ack(true);
        }
        if flags & 0x08 != 0 {
            t.set_psh(true);
        }
        t.set_window_len(65535);
        t.payload_mut().copy_from_slice(payload);
        t.fill_checksum(&s, &d);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

/// Open an external TCP connection through the session (SYN/SYN-ACK/ACK + data)
/// and return the server ISN. Caller must have an echo server on `dst`.
pub async fn open_external_tcp(
    tls: &mut Client,
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    dport: u16,
    payload: &[u8],
) -> u32 {
    open_external_tcp_sport(tls, client_ip, dst, dport, 40000, payload).await
}

/// Like [`open_external_tcp`], but with an explicit TCP source port (so several
/// concurrent flows from one session are distinguishable).
pub async fn open_external_tcp_sport(
    tls: &mut Client,
    client_ip: Ipv4Addr,
    dst: Ipv4Addr,
    dport: u16,
    sport: u16,
    payload: &[u8],
) -> u32 {
    use netstack_smoltcp::smoltcp::wire::TcpPacket;
    let isn = 1000u32;
    send_data(
        tls,
        &ppp(
            0x0021,
            &tcp_pkt(client_ip, dst, sport, dport, isn, 0, 0x02, &[]),
        ),
    )
    .await;
    // Skip stray packets (e.g. FIN/RST from a previous flow) until the SYN-ACK
    // for this source port arrives.
    let mut server_isn = None;
    for _ in 0..16 {
        let (_, r) = read_ppp(tls).await;
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
            let h = TcpPacket::new_checked(ip.payload()).unwrap();
            if h.dst_port() == sport && h.syn() && h.ack() {
                server_isn = Some(h.seq_number().0 as u32);
                break;
            }
        }
    }
    let server_isn = server_isn.expect("expected SYN-ACK");
    send_data(
        tls,
        &ppp(
            0x0021,
            &tcp_pkt(
                client_ip,
                dst,
                sport,
                dport,
                isn + 1,
                server_isn + 1,
                0x10,
                &[],
            ),
        ),
    )
    .await;
    send_data(
        tls,
        &ppp(
            0x0021,
            &tcp_pkt(
                client_ip,
                dst,
                sport,
                dport,
                isn + 1,
                server_isn + 1,
                0x18,
                payload,
            ),
        ),
    )
    .await;
    server_isn
}

/// Result of a bounded raw read, distinguishing a real close from a timeout.
#[derive(Debug)]
pub enum ReadStatus {
    /// A full frame was read (bytes, is_control).
    Got(Vec<u8>, bool),
    /// The peer closed the connection (EOF).
    Closed,
    /// The read timed out (connection still open, no data).
    Timeout,
}

/// Like [`try_read_raw`], but distinguishes EOF (real close) from a timeout.
pub async fn read_raw_status(tls: &mut Client, secs: u64) -> ReadStatus {
    let mut hdr = [0u8; 4];
    match tokio::time::timeout(Duration::from_secs(secs), tls.read_exact(&mut hdr)).await {
        Err(_) => ReadStatus::Timeout,
        Ok(Err(_)) => ReadStatus::Closed, // EOF / connection reset
        Ok(Ok(_)) => {
            let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
            if len < 4 {
                return ReadStatus::Closed;
            }
            let mut rest = vec![0u8; len - 4];
            match tokio::time::timeout(Duration::from_secs(secs), tls.read_exact(&mut rest)).await {
                Err(_) => ReadStatus::Timeout,
                Ok(Err(_)) => ReadStatus::Closed,
                Ok(Ok(_)) => {
                    let mut raw = hdr.to_vec();
                    raw.extend_from_slice(&rest);
                    ReadStatus::Got(raw, hdr[1] & 0x01 != 0)
                }
            }
        }
    }
}

/// TCP + TLS only (normal verification), without HTTP/SSTP. Used to hold a
/// connection in the unauthenticated state.
pub async fn connect_tls(env: &Env) -> Client {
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
    TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap()
}

/// Outcome of a single MS-CHAPv2 authentication attempt.
#[derive(Debug)]
pub enum AuthOutcome {
    Success,
    /// A CHAP Failure was received; `retry` reflects the R bit.
    Failure {
        retry: bool,
    },
}

/// Drive LCP then one MS-CHAPv2 attempt; return the server's Success/Failure.
pub async fn lcp_and_auth_attempt(tls: &mut Client, username: &str, password: &str) -> AuthOutcome {
    lcp_handshake(tls, None).await;
    let (cp, cpay) = read_ppp(tls).await;
    assert_eq!(cp, p::PROTO_CHAP);
    let (sid, sch) = match p::parse_chap(&cpay).unwrap() {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => panic!("expected challenge"),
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
    match p::parse_chap(&spay).unwrap() {
        p::Chap::Message(m) if m.code == p::CHAP_SUCCESS => AuthOutcome::Success,
        p::Chap::Message(m) if m.code == p::CHAP_FAILURE => {
            let s = String::from_utf8_lossy(&m.message);
            let retry = s.contains("R=1");
            AuthOutcome::Failure { retry }
        }
        _ => panic!("unexpected CHAP result"),
    }
}

/// Override `server.max_clients` and `server.max_unauthenticated`.
pub async fn setup_unauth(
    max_clients: usize,
    max_unauthenticated: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_unauthenticated", max_unauthenticated),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Override the auth attempt-limit knobs.
#[allow(clippy::too_many_arguments)]
pub async fn setup_auth(
    max_clients: usize,
    max_attempts: usize,
    lockout_sec: usize,
    global_max_attempts: usize,
    max_tracked_users: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_attempts", max_attempts),
            ("lockout_sec", lockout_sec),
            ("global_max_attempts", global_max_attempts),
            ("max_tracked_users", max_tracked_users),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}

/// Like [`connect_tls`], but returns `None` if the server rejects the
/// connection (e.g. the unauthenticated limit is reached).
pub async fn try_connect_tls(env: &Env) -> Option<Client> {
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
    let tcp = TcpStream::connect(env.addr).await.ok()?;
    TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .ok()
}

/// Override `server.max_clients`, `server.max_unauthenticated`, and
/// `limits.handshake_timeout_sec`.
pub async fn setup_unauth_handshake(
    max_clients: usize,
    max_unauthenticated: usize,
    handshake_timeout_sec: usize,
    external_access: bool,
    allow_cidrs: &[&str],
) -> (Env, ServerHandle) {
    setup_patch(
        &[
            ("max_clients", max_clients),
            ("max_unauthenticated", max_unauthenticated),
            ("handshake_timeout_sec", handshake_timeout_sec),
        ],
        external_access,
        allow_cidrs,
    )
    .await
}
