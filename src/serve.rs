//! Server accept loop and per-connection SSTP/PPP state machine
//! (AGENTS.md §5, Phase 3 integration).
//!
//! This is the real data path: a non-privileged TCP listener, TLS termination
//! with a per-connection immutable generation, HTTP `SSTP_DUPLEX_POST`, SSTP
//! Call Connect Request/Ack, and (in later steps) PPP LCP/MS-CHAPv2/IPCP with
//! Crypto Binding gated by [`crate::session::SessionGate`].
//!
//! The network data path is opened only when the gate's conditions all hold.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::config::ResolvedConfig;
use crate::sstp::{
    build_control, parse_frame, parse_http_head, validate_message, Attribute, Frame, MessageType,
    ATTR_CRYPTO_BINDING_REQ, MAX_PACKET_LEN,
};
use crate::tls::{spawn_reloader, TlsStore};

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Run the server until the process is aborted.
pub async fn run(cfg: ResolvedConfig) -> Result<(), String> {
    let store = Arc::new(TlsStore::load(
        &cfg.cert_file,
        &cfg.key_file,
        cfg.raw.tls.server_name.as_deref(),
    )?);
    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|e| format!("bind {}: {e}", cfg.listen))?;
    run_on(listener, store, cfg).await
}

/// Accept loop over a pre-bound listener (used by tests).
pub async fn run_on(
    listener: TcpListener,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
) -> Result<(), String> {
    let _reloader = spawn_reloader(
        store.clone(),
        cfg.cert_file.clone(),
        cfg.key_file.clone(),
        cfg.raw.tls.server_name.clone(),
        Duration::from_secs(cfg.raw.tls.reload_interval_sec),
    );

    tracing::info!(listen = %cfg.listen, "sstp-usernet listening");
    loop {
        let (tcp, _peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("accept error: {e}");
                continue;
            }
        };
        let store = store.clone();
        let cfg = cfg.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(tcp, store, &cfg).await {
                tracing::debug!("connection ended: {e}");
            }
        });
    }
    #[allow(unreachable_code)]
    {
        drop(_reloader);
        Ok(())
    }
}

async fn handle_connection(
    tcp: TcpStream,
    store: Arc<TlsStore>,
    _cfg: &ResolvedConfig,
) -> Result<(), String> {
    // Per-connection immutable generation; reject new connections if expired.
    let gen = store.current();
    let now = std::time::SystemTime::now();
    if !gen.is_valid_at(now) {
        return Err("current certificate is not valid; rejecting new connection".into());
    }
    let acceptor = TlsAcceptor::from(gen.config.clone());
    let mut tls = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
        .await
        .map_err(|_| "TLS handshake timeout".to_string())?
        .map_err(|e| format!("TLS handshake: {e}"))?;

    // Read the HTTP head (bounded), preserving any SSTP bytes read with it.
    let mut buf = Vec::new();
    let head = loop {
        match parse_http_head(&buf, MAX_HEADERS, MAX_HEAD) {
            Ok((h, n)) => break (h, n),
            Err(crate::sstp::ParseError::Incomplete) => {
                if buf.len() >= MAX_HEAD {
                    return Err("HTTP head too large".into());
                }
                let mut tmp = [0u8; 4096];
                let r = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.read(&mut tmp))
                    .await
                    .map_err(|_| "HTTP head timeout".to_string())?
                    .map_err(|e| format!("read: {e}"))?;
                if r == 0 {
                    return Err("unexpected EOF before HTTP head".into());
                }
                buf.extend_from_slice(&tmp[..r]);
            }
            Err(e) => return Err(format!("bad HTTP head: {e:?}")),
        }
    };
    let (_head, consumed) = head;
    let mut stream_buf = buf[consumed..].to_vec();

    // Send Call Connect Ack with a fresh nonce + Crypto Binding Request (SHA-256).
    let nonce = crate::auth::random_nonce();
    let mut cb_req = Vec::new();
    cb_req.extend_from_slice(&2u32.to_be_bytes()); // CERT_HASH_PROTOCOL_SHA256
    cb_req.extend_from_slice(&nonce);
    let ack = build_control(
        MessageType::CallConnectAck,
        &[Attribute {
            id: ATTR_CRYPTO_BINDING_REQ,
            value: cb_req,
        }],
    )?;
    tls.write_all(&ack)
        .await
        .map_err(|e| format!("write ack: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;

    // Next: read Call Connected, run PPP LCP/MS-CHAPv2, verify Crypto Binding,
    // negotiate IPCP, reserve IP, then open the data path via SessionGate.
    // (Implemented in the following Phase 3 steps.)
    let _ = &mut stream_buf;
    Err("PPP/Crypto-Binding/IPCP not yet wired".into())
}

/// Read one full SSTP frame from the stream (buffer + socket), bounded.
#[allow(dead_code)]
async fn read_frame(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
) -> Result<(Frame, usize), String> {
    loop {
        match parse_frame(buf) {
            Ok((f, n)) => return Ok((f, n)),
            Err(crate::sstp::ParseError::Incomplete) => {
                if buf.len() > MAX_PACKET_LEN {
                    return Err("frame too large".into());
                }
                let mut tmp = [0u8; 4096];
                let r = tls.read(&mut tmp).await.map_err(|e| format!("read: {e}"))?;
                if r == 0 {
                    return Err("EOF mid-frame".into());
                }
                buf.extend_from_slice(&tmp[..r]);
            }
            Err(e) => return Err(format!("bad frame: {e:?}")),
        }
    }
}

#[allow(dead_code)]
fn validate_control(pkt: &crate::sstp::ControlPacket) -> Result<(), String> {
    validate_message(pkt)
}
