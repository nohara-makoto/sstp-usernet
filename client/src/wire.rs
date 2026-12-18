//! C1.2 wire client: TLS + SSTP HTTP/frames + PPP LCP/MS-CHAPv2/Crypto
//! Binding/IPCP against a controlled SSTP server, with the fail-closed
//! session gate and cleanup.
//!
//! This is a research PoC increment, not a product client. The password is
//! held in memory (`Zeroizing`) and is never logged; production must retrieve
//! it from a credential store/TTY, not from this API's plain `String` config.
//! The normal path never sends a tampered Crypto Binding; the corruption hook
//! exists only for negative tests and is explicit/test-only.
//!
//! The data path is not exposed here: `WireSession` is returned only after the
//! full handshake reaches `Ready` (IPCP Ack). Any failure closes the session
//! and returns `Err`; no independent Ready state is created.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use smoltcp::wire::{IpAddress, IpCidr};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{crypto, version, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use zeroize::Zeroizing;

use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash, random_bytes};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response, verify_authenticator_response};
use sstp_usernet::ppp;
use sstp_usernet::sstp::{
    build_control, build_data, parse_frame, Attribute, Frame, MessageType, ATTR_CRYPTO_BINDING,
    ATTR_CRYPTO_BINDING_REQ, ATTR_ENCAPSULATED_PROTOCOL_ID, ENCAPSULATED_PROTOCOL_PPP,
    MAX_PACKET_LEN,
};
use sstp_usernet::tls::sha256;

use crate::datapath::{DataConfig, DataPath};
use crate::session::Session;
use crate::tcp_buffer::Flow;

type Tls = TlsStream<TcpStream>;

#[derive(Debug)]
pub struct WireError {
    message: String,
}

impl WireError {
    pub fn new<S: Into<String>>(message: S) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WireError {}

/// Test-only Crypto Binding corruption. The normal path is `None`; this exists
/// so negative tests can prove the server rejects a bad nonce/cert hash/MAC
/// without weakening the production code path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CbCorruption {
    None,
    Mac,
    Nonce,
    CertHash,
}

pub struct WireConfig {
    pub server: SocketAddr,
    pub server_name: String,
    /// DER-encoded trusted CA (the generated test CA, or an operational trust
    /// source materialized as DER). Production should use a proper trust store.
    pub ca_der: Vec<u8>,
    pub username: String,
    pub password: Zeroizing<String>,
    pub timeout: Duration,
    /// C1.3 data-path network parameters. Defaults match the v0.1 server
    /// (10.100.0.0/24, gateway 10.100.0.1, MRU 1400, 64 flows, 300 s idle).
    pub subnet: IpCidr,
    pub gateway: Ipv4Addr,
    pub mtu: u16,
    pub max_flows: usize,
    pub idle_timeout: Duration,
    /// Test-only; must be `None` outside negative tests.
    pub cb_corruption: Option<CbCorruption>,
}

impl WireConfig {
    pub fn new(
        server: SocketAddr,
        server_name: impl Into<String>,
        ca_der: Vec<u8>,
        username: impl Into<String>,
        password: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            server,
            server_name: server_name.into(),
            ca_der,
            username: username.into(),
            password: Zeroizing::new(password.into()),
            timeout,
            subnet: IpCidr::new(IpAddress::v4(10, 100, 0, 0), 24),
            gateway: Ipv4Addr::new(10, 100, 0, 1),
            mtu: 1400,
            max_flows: 64,
            idle_timeout: Duration::from_secs(300),
            cb_corruption: None,
        }
    }
}

pub struct WireSession {
    data: Arc<DataPath>,
    session: Session,
    assigned_ip: Option<Ipv4Addr>,
}

impl WireSession {
    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn assigned_ip(&self) -> Option<Ipv4Addr> {
        self.assigned_ip
    }

    pub fn is_ready(&self) -> bool {
        self.session.allow_ip()
    }

    /// True only when the session is Ready and its data path is still open.
    /// The fronts use this before accepting/relaying; closing either side
    /// makes new connections fail closed.
    pub fn is_usable(&self) -> bool {
        self.session.allow_ip() && !self.data.is_closed()
    }

    /// Open an active flow through this session (C1.3). The caller must
    /// authorize the target; this method does not infer policy. The flow is
    /// returned only after the TCP handshake completes.
    pub async fn connect_flow(
        &self,
        target: SocketAddr,
        timeout: Duration,
    ) -> Result<Flow, String> {
        self.data
            .connect(target, timeout)
            .await
            .map_err(|e| e.to_string())
    }

    /// Orderly-ish close: send Call Disconnect, stop the pumps/stack, and mark
    /// the shared session gate closed. The stack teardown is confirmed; the
    /// reader/writer tasks are bounded and forcibly aborted if they do not
    /// exit in time (the TCP/TLS socket is then closed by the drop).
    pub async fn close(&self) -> Result<(), WireError> {
        let ok = self.data.close().await;
        self.session.close_complete();
        if ok {
            Ok(())
        } else {
            Err(WireError::new("session data teardown incomplete"))
        }
    }
}

impl Drop for WireSession {
    fn drop(&mut self) {
        // Best-effort synchronous cleanup; the async close path is preferred.
        self.data.abort_sync();
        self.session.close_complete();
    }
}

struct SessionGuard(Option<Session>);

impl SessionGuard {
    fn new(session: Session) -> Self {
        Self(Some(session))
    }

    fn session(&self) -> &Session {
        self.0.as_ref().expect("session guard active")
    }

    fn disarm(&mut self) -> Session {
        self.0.take().expect("session guard active")
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if let Some(s) = &self.0 {
            s.close_complete();
        }
    }
}

fn http_head(server_name: &str) -> Vec<u8> {
    format!(
        "SSTP_DUPLEX_POST /sra_{{BA195980-CD49-458b-9E23-C84EE0ADCD75}}/ HTTP/1.1\r\n\
         Host: {server_name}\r\n\
         Content-Length: 18446744073709551615\r\n\
         \r\n"
    )
    .into_bytes()
}

async fn read_http_head<R>(r: &mut R) -> Result<(), WireError>
where
    R: AsyncRead + Unpin,
{
    // Byte-at-a-time so no bytes after the blank line are consumed; rustls
    // retains any TLS record bytes for the following SSTP frame reads.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 {
            return Err(WireError::new("HTTP head too large"));
        }
        r.read_exact(&mut byte)
            .await
            .map_err(|e| WireError::new(format!("HTTP head read: {e}")))?;
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let status = text.lines().next().unwrap_or("");
    if !status.contains(" 200 ") {
        return Err(WireError::new(format!("unexpected HTTP status: {status}")));
    }
    Ok(())
}

pub(crate) async fn read_sstp_frame<R>(r: &mut R) -> Result<Frame, WireError>
where
    R: AsyncRead + Unpin,
{
    let mut hdr = [0u8; 4];
    r.read_exact(&mut hdr)
        .await
        .map_err(|e| WireError::new(format!("SSTP header read: {e}")))?;
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    if !(4..=MAX_PACKET_LEN).contains(&len) {
        return Err(WireError::new(format!("invalid SSTP length {len}")));
    }
    let mut raw = Vec::with_capacity(len);
    raw.extend_from_slice(&hdr);
    let mut rest = vec![0u8; len - 4];
    r.read_exact(&mut rest)
        .await
        .map_err(|e| WireError::new(format!("SSTP payload read: {e}")))?;
    raw.extend_from_slice(&rest);
    let (frame, used) =
        parse_frame(&raw).map_err(|e| WireError::new(format!("SSTP parse: {e:?}")))?;
    if used != raw.len() {
        return Err(WireError::new("SSTP frame consumed an unexpected length"));
    }
    Ok(frame)
}

async fn read_ctrl<R>(r: &mut R) -> Result<sstp_usernet::sstp::ControlPacket, WireError>
where
    R: AsyncRead + Unpin,
{
    match read_sstp_frame(r).await? {
        Frame::Control(c) => Ok(c),
        Frame::Data(_) => Err(WireError::new("expected SSTP control packet")),
    }
}

async fn read_ppp<R>(r: &mut R) -> Result<(u16, Vec<u8>), WireError>
where
    R: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match read_sstp_frame(r).await? {
            Frame::Data(ppp_frame) => {
                let (proto, payload) = ppp::split(&ppp_frame)
                    .map_err(|e| WireError::new(format!("PPP split: {e}")))?;
                return Ok((proto, payload.to_vec()));
            }
            Frame::Control(c) => {
                if c.msg_type == MessageType::EchoRequest {
                    let out = build_control(MessageType::EchoResponse, &[])
                        .map_err(|e| WireError::new(format!("Echo Response build: {e}")))?;
                    r.write_all(&out)
                        .await
                        .map_err(|e| WireError::new(e.to_string()))?;
                    r.flush().await.map_err(|e| WireError::new(e.to_string()))?;
                    continue;
                }
                return Err(WireError::new("unexpected SSTP control in data stream"));
            }
        }
    }
}

pub(crate) async fn write_ppp<R>(r: &mut R, proto: u16, payload: &[u8]) -> Result<(), WireError>
where
    R: AsyncWrite + Unpin,
{
    let mut frame = proto.to_be_bytes().to_vec();
    frame.extend_from_slice(payload);
    let pkt = build_data(&frame).map_err(|e| WireError::new(format!("PPP data build: {e}")))?;
    r.write_all(&pkt)
        .await
        .map_err(|e| WireError::new(e.to_string()))?;
    r.flush().await.map_err(|e| WireError::new(e.to_string()))?;
    Ok(())
}

pub(crate) async fn write_raw<R>(r: &mut R, bytes: &[u8]) -> Result<(), WireError>
where
    R: AsyncWrite + Unpin,
{
    r.write_all(bytes)
        .await
        .map_err(|e| WireError::new(format!("SSTP write: {e}")))?;
    r.flush().await.map_err(|e| WireError::new(e.to_string()))
}

fn peer_leaf_der(tls: &Tls) -> Option<Vec<u8>> {
    let (_tcp, conn) = tls.get_ref();
    let certs = conn.peer_certificates()?;
    certs.first().map(|c| c.as_ref().to_vec())
}

fn extract_nonce(ack: &sstp_usernet::sstp::ControlPacket) -> Result<[u8; 32], WireError> {
    let v = ack
        .attributes
        .iter()
        .find(|a| a.id == ATTR_CRYPTO_BINDING_REQ)
        .ok_or_else(|| WireError::new("Call Connect Ack missing Crypto Binding Request"))?
        .value
        .as_slice();
    let nonce = v
        .get(4..36)
        .ok_or_else(|| WireError::new("short CB Request nonce"))?;
    nonce
        .try_into()
        .map_err(|_| WireError::new("bad CB Request nonce length"))
}

fn parse_auth_response(message: &[u8]) -> Option<[u8; 20]> {
    let text = std::str::from_utf8(message).ok()?;
    let trimmed = text.trim();
    let hex = trimmed.strip_prefix("S=")?.get(..40)?;
    let bytes = hex::decode(hex).ok()?;
    bytes.try_into().ok()
}

async fn lcp_negotiate(tls: &mut Tls, session: &Session) -> Result<(), WireError> {
    let (proto, payload) = read_ppp(tls).await?;
    if proto != ppp::PROTO_LCP {
        return Err(WireError::new("expected initial LCP packet"));
    }
    let initial =
        ppp::parse_lcp(&payload).map_err(|e| WireError::new(format!("LCP parse: {e}")))?;
    if initial.code != ppp::LcpCode::ConfigureRequest as u8 {
        return Err(WireError::new("expected LCP Configure Request"));
    }

    let cr = ppp::build_lcp(ppp::LcpCode::ConfigureRequest as u8, 9, &[])
        .map_err(|e| WireError::new(format!("LCP Configure Request: {e}")))?;
    write_ppp(tls, ppp::PROTO_LCP, &cr).await?;

    let (proto2, payload2) = read_ppp(tls).await?;
    if proto2 != ppp::PROTO_LCP {
        return Err(WireError::new("expected LCP response"));
    }
    let resp =
        ppp::parse_lcp(&payload2).map_err(|e| WireError::new(format!("LCP response: {e}")))?;
    match resp.code {
        c if c == ppp::LcpCode::ConfigureAck as u8 => {}
        c if c == ppp::LcpCode::ConfigureNak as u8 || c == ppp::LcpCode::ConfigureReject as u8 => {
            return Err(WireError::new("LCP negotiated Nak/Reject"));
        }
        _ => return Err(WireError::new("unexpected LCP response")),
    }

    let ca = ppp::build_lcp(ppp::LcpCode::ConfigureAck as u8, initial.id, &initial.data)
        .map_err(|e| WireError::new(format!("LCP Configure Ack: {e}")))?;
    write_ppp(tls, ppp::PROTO_LCP, &ca).await?;
    session.lcp_opened().map_err(WireError::new)
}

async fn authenticate_and_ipcp(
    tls: &mut Tls,
    session: &Session,
    nonce: &[u8; 32],
    cfg: &WireConfig,
) -> Result<Ipv4Addr, WireError> {
    let (proto, payload) = read_ppp(tls).await?;
    if proto != ppp::PROTO_CHAP {
        return Err(WireError::new("expected CHAP Challenge"));
    }
    let chap = ppp::parse_chap(&payload).map_err(|e| WireError::new(format!("CHAP parse: {e}")))?;
    let (challenge_id, server_challenge) = match chap {
        ppp::Chap::ChallengeResponse(c) => {
            let v: [u8; 16] = c
                .value
                .get(..16)
                .ok_or_else(|| WireError::new("short CHAP challenge"))?
                .try_into()
                .map_err(|_| WireError::new("bad CHAP challenge length"))?;
            (c.id, v)
        }
        ppp::Chap::Message(_) => return Err(WireError::new("expected CHAP Challenge")),
    };

    session.authentication_started().map_err(WireError::new)?;

    let peer = random_bytes::<16>();
    let nt = nt_password_hash(&cfg.password);
    let ch = challenge_hash(&peer, &server_challenge, &cfg.username);
    let ntr = challenge_response(&ch, &nt);

    let mut val = Vec::with_capacity(49);
    val.extend_from_slice(&peer);
    val.extend_from_slice(&[0u8; 8]);
    val.extend_from_slice(&ntr);
    val.push(0);
    let mut resp = Vec::with_capacity(5 + 49 + cfg.username.len());
    resp.push(ppp::CHAP_RESPONSE);
    resp.push(challenge_id);
    resp.extend_from_slice(&[0, 0]);
    resp.push(49);
    resp.extend_from_slice(&val);
    resp.extend_from_slice(cfg.username.as_bytes());
    let len = u16::try_from(resp.len()).map_err(|_| WireError::new("CHAP response too long"))?;
    resp[2..4].copy_from_slice(&len.to_be_bytes());
    write_ppp(tls, ppp::PROTO_CHAP, &resp).await?;

    let (proto2, payload2) = read_ppp(tls).await?;
    if proto2 != ppp::PROTO_CHAP {
        return Err(WireError::new("expected CHAP Success/Failure"));
    }
    match ppp::parse_chap(&payload2).map_err(|e| WireError::new(format!("CHAP result: {e}")))? {
        ppp::Chap::Message(m) if m.code == ppp::CHAP_SUCCESS => {
            let auth = parse_auth_response(&m.message)
                .ok_or_else(|| WireError::new("CHAP Success missing authenticator response"))?;
            if !verify_authenticator_response(
                &cfg.password,
                &ntr,
                &peer,
                &server_challenge,
                &cfg.username,
                &auth,
            ) {
                return Err(WireError::new(
                    "server CHAP authenticator verification failed",
                ));
            }
            session.authentication_succeeded().map_err(WireError::new)?;
        }
        ppp::Chap::Message(m) if m.code == ppp::CHAP_FAILURE => {
            let _ = m;
            return Err(WireError::new("CHAP authentication failed"));
        }
        _ => return Err(WireError::new("unexpected CHAP response")),
    }

    let nt_hash_hash = nt_password_hash_hash(&nt);
    let master = mppe::master_key(&nt_hash_hash, &ntr);
    let hlak = mppe::client_hlak(&master).map_err(|e| WireError::new(format!("HLAK: {e}")))?;
    let leaf = peer_leaf_der(tls)
        .ok_or_else(|| WireError::new("no peer certificate for Crypto Binding"))?;
    let cert_hash = sha256(&leaf);

    let mut cb = Vec::with_capacity(100);
    cb.extend_from_slice(&2u32.to_be_bytes());
    cb.extend_from_slice(nonce);
    cb.extend_from_slice(&cert_hash);
    cb.extend_from_slice(&[0u8; 32]);
    if let Some(corr) = cfg.cb_corruption {
        match corr {
            CbCorruption::None => {}
            CbCorruption::Nonce => {
                if let Some(b) = cb.get_mut(4..36) {
                    b.fill(0xAA);
                }
            }
            CbCorruption::CertHash => {
                if let Some(b) = cb.get_mut(36..68) {
                    b.fill(0xAA);
                }
            }
            CbCorruption::Mac => {}
        }
    }

    let mut cc = build_control(
        MessageType::CallConnected,
        &[Attribute {
            id: ATTR_CRYPTO_BINDING,
            value: cb,
        }],
    )
    .map_err(|e| WireError::new(format!("Call Connected build: {e}")))?;
    if cc.len() != 112 {
        return Err(WireError::new(format!(
            "Call Connected must be 112 bytes, got {}",
            cc.len()
        )));
    }
    let cmk = cmk_sha256(&hlak);
    let mac = compound_mac_sha256(&cmk, &cc);
    match cfg.cb_corruption {
        Some(CbCorruption::Mac) => {
            let mut bad = mac;
            bad[0] ^= 0xFF;
            cc[80..112].copy_from_slice(&bad);
        }
        _ => cc[80..112].copy_from_slice(&mac),
    }
    write_raw(tls, &cc).await?;
    session.crypto_binding_verified().map_err(WireError::new)?;

    // IPCP: Ack the server request, ask for an address, use the offered/NAKed
    // address, then Ack the final request.
    let (proto3, payload3) = read_ppp(tls).await?;
    if proto3 != ppp::PROTO_IPCP {
        return Err(WireError::new("expected IPCP Configure Request"));
    }
    let req = ppp::parse_ipcp_configure(&payload3)
        .map_err(|e| WireError::new(format!("IPCP parse: {e}")))?;
    let ack = ppp::build_ipcp_ack(req.id, &req.options)
        .map_err(|e| WireError::new(format!("IPCP Ack: {e}")))?;
    write_ppp(tls, ppp::PROTO_IPCP, &ack).await?;

    let req0 = ppp::build_ipcp_request(7, &[(ppp::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])])
        .map_err(|e| WireError::new(format!("IPCP Request 0.0.0.0: {e}")))?;
    write_ppp(tls, ppp::PROTO_IPCP, &req0).await?;

    let (proto4, payload4) = read_ppp(tls).await?;
    if proto4 != ppp::PROTO_IPCP {
        return Err(WireError::new("expected IPCP response"));
    }
    let resp = ppp::parse_ipcp_configure(&payload4)
        .map_err(|e| WireError::new(format!("IPCP response: {e}")))?;
    let assigned = match resp.code {
        ppp::IPCP_NAK => {
            let opt = resp
                .options
                .iter()
                .find(|(t, _)| *t == ppp::IPCP_OPT_IP_ADDRESS)
                .ok_or_else(|| WireError::new("IPCP NAK without IP"))?;
            let b: [u8; 4] = opt
                .1
                .get(..4)
                .ok_or_else(|| WireError::new("short IPCP IP"))?
                .try_into()
                .map_err(|_| WireError::new("bad IPCP IP length"))?;
            Ipv4Addr::from(b)
        }
        ppp::IPCP_ACK => {
            let opt = resp
                .options
                .iter()
                .find(|(t, _)| *t == ppp::IPCP_OPT_IP_ADDRESS)
                .ok_or_else(|| WireError::new("IPCP Ack without IP"))?;
            let b: [u8; 4] = opt
                .1
                .get(..4)
                .ok_or_else(|| WireError::new("short IPCP IP"))?
                .try_into()
                .map_err(|_| WireError::new("bad IPCP IP length"))?;
            Ipv4Addr::from(b)
        }
        _ => return Err(WireError::new("unexpected IPCP response code")),
    };

    let req1 =
        ppp::build_ipcp_request(8, &[(ppp::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())])
            .map_err(|e| WireError::new(format!("IPCP Request assigned: {e}")))?;
    write_ppp(tls, ppp::PROTO_IPCP, &req1).await?;

    let (proto5, payload5) = read_ppp(tls).await?;
    if proto5 != ppp::PROTO_IPCP {
        return Err(WireError::new("expected final IPCP response"));
    }
    let final_resp = ppp::parse_ipcp_configure(&payload5)
        .map_err(|e| WireError::new(format!("final IPCP: {e}")))?;
    if final_resp.code != ppp::IPCP_ACK {
        return Err(WireError::new("IPCP did not reach Ack"));
    }
    session.ipcp_opened().map_err(WireError::new)?;
    Ok(assigned)
}

async fn connect_inner(cfg: &WireConfig, session: &Session) -> Result<(Tls, Ipv4Addr), WireError> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(cfg.ca_der.clone()))
        .map_err(|e| WireError::new(format!("invalid CA certificate: {e}")))?;
    let provider = Arc::new(crypto::aws_lc_rs::default_provider());
    let tls_cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS12, &version::TLS13])
        .map_err(|e| WireError::new(format!("TLS versions: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();

    let tcp = TcpStream::connect(cfg.server)
        .await
        .map_err(|e| WireError::new(format!("TCP connect: {e}")))?;
    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let server_name = ServerName::try_from(cfg.server_name.clone())
        .map_err(|_| WireError::new("invalid server name"))?;
    let mut tls = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| WireError::new(format!("TLS handshake: {e}")))?;

    let head = http_head(&cfg.server_name);
    tls.write_all(&head)
        .await
        .map_err(|e| WireError::new(format!("HTTP write: {e}")))?;
    tls.flush()
        .await
        .map_err(|e| WireError::new(e.to_string()))?;
    read_http_head(&mut tls).await?;

    let ccr = build_control(
        MessageType::CallConnectRequest,
        &[Attribute {
            id: ATTR_ENCAPSULATED_PROTOCOL_ID,
            value: ENCAPSULATED_PROTOCOL_PPP.to_be_bytes().to_vec(),
        }],
    )
    .map_err(|e| WireError::new(format!("Call Connect Request: {e}")))?;
    write_raw(&mut tls, &ccr).await?;

    let ack = read_ctrl(&mut tls).await?;
    let nonce = extract_nonce(&ack)?;

    lcp_negotiate(&mut tls, session).await?;
    let assigned = authenticate_and_ipcp(&mut tls, session, &nonce, cfg).await?;
    Ok((tls, assigned))
}

/// Connect and complete the full SSTP/PPP/MS-CHAPv2/Crypto Binding/IPCP
/// handshake. Returns a `WireSession` only when the session is `Ready`; on any
/// error/timeout the session gate is closed and the socket is dropped.
pub async fn connect(cfg: WireConfig) -> Result<WireSession, WireError> {
    let session = Session::new();
    let mut guard = SessionGuard::new(session);
    let fut = connect_inner(&cfg, guard.session());
    match tokio::time::timeout(cfg.timeout, fut).await {
        Ok(Ok((tls, ip))) => {
            let session = guard.disarm();
            let data_cfg = DataConfig {
                subnet: cfg.subnet,
                gateway: cfg.gateway,
                mtu: cfg.mtu,
                max_flows: cfg.max_flows,
                idle_timeout: cfg.idle_timeout,
            };
            let data = match DataPath::new(tls, session.clone(), ip, data_cfg, next_epoch()) {
                Ok(data) => data,
                Err(e) => {
                    // Fail closed: no data path, no Ready session.
                    session.close_complete();
                    return Err(WireError::new(format!("data path setup: {e}")));
                }
            };
            Ok(WireSession {
                data,
                session,
                assigned_ip: Some(ip),
            })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err(WireError::new("handshake timed out")),
    }
}

fn next_epoch() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    n ^ nanos
}
