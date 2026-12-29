//! E1 client front: loopback-only SOCKS5 (RFC 1928) CONNECT server.
//! One application TCP flow = one SOCKS5 connection = one inner-TLS
//! session (created by the supplied factory) = one Engine.IO session.
//! No-auth only. UDP ASSOCIATE / BIND are refused. Non-CONNECT and
//! unsupported address forms fail closed with a SOCKS5 error reply.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::relay::{encode_connect, STATUS_OK};

/// Create a fresh inner-TLS stream (already handshaken) per flow.
pub trait SessionFactory<S>: Send + Sync + 'static {
    fn create(&self) -> std::pin::Pin<Box<dyn Future<Output = io::Result<S>> + Send>>;
}

impl<S, F, Fut> SessionFactory<S> for F
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = io::Result<S>> + Send + 'static,
    S: Send + 'static,
{
    fn create(&self) -> std::pin::Pin<Box<dyn Future<Output = io::Result<S>> + Send>> {
        Box::pin(self())
    }
}

pub const DEFAULT_MAX_FLOWS: usize = 256;

/// Parsed SOCKS5 destination (RFC 1928 §4): ATYP, address as sent by the
/// client and port. The ATYP is kept so callers can distinguish IPv4 from a
/// domain name without re-parsing (no resolution happens here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Socks5Target {
    pub atyp: u8,
    pub addr: String,
    pub port: u16,
}

/// Result of the SOCKS5 greeting method selection. Distinguishes the accepted
/// no-auth selection from the rejected-method close so callers keep the
/// original termination contract (0xFF reply + clean close) without guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GreetingOutcome {
    Selected,
    Rejected,
}

/// Parsed SOCKS5 request command. `Unsupported`/`BadAddress` are returned as
/// values (not errors) so the caller can send the matching reply and keep the
/// connection open for the close; malformed framing still returns `Err`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Socks5Request {
    Connect(Socks5Target),
    UdpAssociate(Socks5Target),
    /// CMD other than CONNECT (0x01) / UDP ASSOCIATE (0x03).
    Unsupported(u8),
    /// ATYP other than IPv4 (0x01) / domain name (0x03).
    BadAddress,
}

/// Read the greeting (VER=5, NMETHODS, METHODS) and reply 0x00 when the no-auth
/// method is offered, else 0xFF. Framing/timeout errors are returned; a rejected
/// method list is a clean reply, not an error.
pub async fn read_greeting<S>(
    stream: &mut S,
    deadline: tokio::time::Instant,
) -> io::Result<GreetingOutcome>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut head = [0u8; 2];
    read_exact_deadline(stream, &mut head, deadline).await?;
    if head[0] != 5 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not socks5"));
    }
    let nmethods = head[1] as usize;
    if nmethods == 0 || nmethods > 255 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad nmethods"));
    }
    let mut methods = vec![0u8; nmethods];
    read_exact_deadline(stream, &mut methods, deadline).await?;
    if !methods.contains(&0x00) {
        stream.write_all(&[5, 0xFF]).await?;
        return Ok(GreetingOutcome::Rejected);
    }
    stream.write_all(&[5, 0x00]).await?;
    Ok(GreetingOutcome::Selected)
}

/// Read the request header (VER CMD RSV ATYP) and, for CONNECT/UDP ASSOCIATE,
/// the address/port. Returns `Unsupported`/`BadAddress` for non-CONNECT
/// commands and unsupported ATYP so the caller can reply 0x07/0x08. Bad VER/RSV
/// and framing/timeout errors are returned.
pub async fn read_request<S>(
    stream: &mut S,
    deadline: tokio::time::Instant,
) -> io::Result<Socks5Request>
where
    S: AsyncRead + Unpin,
{
    let mut req = [0u8; 4];
    read_exact_deadline(stream, &mut req, deadline).await?;
    if req[0] != 5 || req[2] != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad request"));
    }
    let cmd = req[1];
    if cmd != 0x01 && cmd != 0x03 {
        // Only CONNECT (0x01) and UDP ASSOCIATE (0x03).
        return Ok(Socks5Request::Unsupported(cmd));
    }
    let target = match req[3] {
        0x01 => {
            // IPv4
            let mut b = [0u8; 4];
            read_exact_deadline(stream, &mut b, deadline).await?;
            Socks5Target {
                atyp: 0x01,
                addr: std::net::Ipv4Addr::from(b).to_string(),
                port: 0,
            }
        }
        0x03 => {
            // Domain name
            let mut lb = [0u8; 1];
            read_exact_deadline(stream, &mut lb, deadline).await?;
            let mut b = vec![0u8; lb[0] as usize];
            read_exact_deadline(stream, &mut b, deadline).await?;
            let addr = String::from_utf8(b)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "domain utf8"))?;
            Socks5Target {
                addr,
                port: 0,
                atyp: 0x03,
            }
        }
        _ => return Ok(Socks5Request::BadAddress),
    };
    let mut pb = [0u8; 2];
    read_exact_deadline(stream, &mut pb, deadline).await?;
    let mut target = target;
    target.port = u16::from_be_bytes(pb);
    Ok(match cmd {
        0x01 => Socks5Request::Connect(target),
        _ => Socks5Request::UdpAssociate(target),
    })
}

/// Credit-relay configuration for the client front, when the optional
/// `relay-credits` feature is enabled. `()` when the feature is off so the
/// legacy code paths compile unchanged.
#[cfg(feature = "relay-credits")]
type CreditCfg = crate::relay_credit::Config;
#[cfg(not(feature = "relay-credits"))]
type CreditCfg = ();

pub async fn run_socks5<S, F>(
    listen: SocketAddr,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    run_socks5_limited(
        listen,
        factory,
        handshake_timeout,
        DEFAULT_MAX_FLOWS,
        None,
        false,
        crate::relay::RelayLimits::disabled(),
    )
    .await
}

/// Loopback-only SOCKS5 server with a global in-flight flow cap.
/// Non-loopback listen addresses are rejected before bind.
pub async fn run_socks5_limited<S, F>(
    listen: SocketAddr,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
    max_flows: usize,
    credit: Option<CreditCfg>,
    yamux: bool,
    limits: crate::relay::RelayLimits,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    if !listen.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socks5 listener must be loopback",
        ));
    }
    let semaphore = Arc::new(tokio::sync::Semaphore::new(max_flows.max(1)));
    let listener = TcpListener::bind(listen).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let permit = match semaphore.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                // Flow cap reached: refuse immediately (fail-closed).
                drop(stream);
                continue;
            }
        };
        let factory = factory.clone();
        // Clone per connection: Option<()> is Copy in default builds but
        // Option<CreditCfg> is not with --features relay-credits.
        #[allow(clippy::clone_on_copy)]
        let credit = credit.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ =
                handle_socks5_conn(stream, factory, handshake_timeout, credit, yamux, limits).await;
        });
    }
}

// Cloneable factory handle.
pub type ArcOk<F> = std::sync::Arc<F>;

async fn handle_socks5_conn<S, F>(
    mut app: TcpStream,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
    credit: Option<CreditCfg>,
    yamux: bool,
    limits: crate::relay::RelayLimits,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    // One overall deadline for the whole greeting+request phase.
    let handshake_deadline = tokio::time::Instant::now() + handshake_timeout;
    if read_greeting(&mut app, handshake_deadline).await? == GreetingOutcome::Rejected {
        // 0xFF already sent; original contract: clean close, no request read.
        return Ok(());
    }

    let target = match read_request(&mut app, handshake_deadline).await? {
        Socks5Request::Unsupported(_) => {
            // Only CONNECT (0x01) and UDP ASSOCIATE (0x03).
            reply(&mut app, 0x07).await?;
            return Ok(());
        }
        Socks5Request::BadAddress => {
            reply(&mut app, 0x08).await?;
            return Ok(());
        }
        Socks5Request::UdpAssociate(_) => {
            return handle_udp_associate(app, factory, handshake_timeout, credit).await;
        }
        Socks5Request::Connect(target) => target,
    };
    let addr = target.addr;
    let port = target.port;

    // R35 PoC: Yamux direct integration (one stream per CONNECT, no credit prelude).
    #[cfg(feature = "yamux-poc")]
    if yamux {
        let tls = match open_tunnel(factory.as_ref(), &addr, port, handshake_timeout).await {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                reply(&mut app, 0x02).await?;
                return Ok(());
            }
            Err(_) => {
                reply(&mut app, 0x01).await?;
                return Ok(());
            }
        };
        reply(&mut app, 0x00).await?;
        let session_token = tokio_util::sync::CancellationToken::new();
        if let Err(e) = crate::yamux_poc::run_session(tls, app, false, limits, session_token).await
        {
            eprintln!("wstp-socks5: yamux relay ended: {e}");
        }
        return Ok(());
    }
    #[cfg(not(feature = "yamux-poc"))]
    if yamux {
        reply(&mut app, 0x01).await?;
        return Ok(());
    }
    // Fresh inner-TLS session for this flow.
    #[cfg(feature = "relay-credits")]
    if let Some(cfg) = credit {
        match open_tunnel_credits(
            factory.as_ref(),
            &addr,
            port,
            handshake_timeout,
            cfg.clone(),
        )
        .await
        {
            Ok((tls, pre)) => {
                reply(&mut app, 0x00).await?;
                if let Err(e) = crate::relay_credit::credit_bridge(tls, app, true, &cfg, &pre).await
                {
                    eprintln!("wstp-socks5: credit relay ended: {e}");
                }
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                reply(&mut app, 0x02).await?;
                return Ok(());
            }
            Err(_) => {
                reply(&mut app, 0x01).await?;
                return Ok(());
            }
        }
    }
    let tls = match open_tunnel(factory.as_ref(), &addr, port, handshake_timeout).await {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            reply(&mut app, 0x02).await?;
            return Ok(());
        }
        Err(_) => {
            reply(&mut app, 0x01).await?;
            return Ok(());
        }
    };
    reply(&mut app, 0x00).await?;
    // Raw relay with half-close propagation and idle timeouts.
    #[cfg(feature = "r39-layer-metrics")]
    let metrics_conn = {
        static FRONT_CONN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        FRONT_CONN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    };
    #[cfg(not(feature = "r39-layer-metrics"))]
    let metrics_conn = 0u64;
    if let Err(e) =
        crate::relay::relay_bidirectional_half_close(app, tls, limits, metrics_conn).await
    {
        eprintln!("wstp-socks5: relay ended: {e}");
    }
    Ok(())
}

/// Establish one inner-TLS session via the factory and request the
/// CONNECT target. `PermissionDenied` = server-side policy denial;
/// other errors = transport/handshake/protocol failure. Shared by the
/// SOCKS5 and HTTP CONNECT local fronts.
pub async fn open_tunnel<S, F>(
    factory: &F,
    addr: &str,
    port: u16,
    handshake_timeout: Duration,
) -> io::Result<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    let mut tls = tokio::time::timeout(handshake_timeout, factory.create())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "session create timeout"))??;
    tls.write_all(&encode_connect(addr, port))
        .await
        .map_err(|e| io::Error::new(e.kind(), format!("send CONNECT: {e}")))?;
    let _ = tls.flush().await;
    let mut st = [0u8; 1];
    tokio::time::timeout(handshake_timeout, tls.read_exact(&mut st))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "status read timeout"))??;
    if st[0] == STATUS_OK {
        Ok(tls)
    } else if st[0] == crate::relay::STATUS_DENIED {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "egress denied by server policy",
        ))
    } else {
        Err(io::Error::other(format!("CONNECT failed status={}", st[0])))
    }
}

pub async fn reply<S>(stream: &mut S, code: u8) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    // VER REP RSV ATYP BND.ADDR BND.PORT (0.0.0.0:0)
    stream.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

pub(crate) async fn read_exact_deadline<S>(
    stream: &mut S,
    buf: &mut [u8],
    deadline: tokio::time::Instant,
) -> io::Result<()>
where
    S: AsyncRead + Unpin,
{
    match tokio::time::timeout_at(deadline, stream.read_exact(buf)).await {
        Ok(r) => r.map(|_| ()),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "socks5 handshake read timeout",
        )),
    }
}

/// Establish an inner-TLS session in UDP mode: send CONTROL_UDP opcode and
/// require STATUS_OK. Credit variant: prelude first (client sends it), then
/// CONTROL_UDP + STATUS_OK. The UDP data path itself remains the existing raw
/// frame handler (UDP is not credit-framed).
#[cfg(feature = "relay-credits")]
pub async fn open_udp_tunnel_credits<S, F>(
    factory: &F,
    handshake_timeout: Duration,
    cfg: crate::relay_credit::Config,
) -> io::Result<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    let mut tls = tokio::time::timeout(handshake_timeout, factory.create())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "session create timeout"))??;
    crate::relay_credit::exchange_prelude(true, &mut tls, &cfg)
        .await
        .map_err(|e| io::Error::other(format!("credit prelude: {e}")))?;
    tls.write_all(&[crate::relay::CONTROL_UDP])
        .await
        .map_err(|e| io::Error::new(e.kind(), format!("send UDP opcode: {e}")))?;
    let _ = tls.flush().await;
    let mut st = [0u8; 1];
    tokio::time::timeout(handshake_timeout, tls.read_exact(&mut st))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "status read timeout"))??;
    if st[0] == crate::relay::STATUS_OK {
        Ok(tls)
    } else {
        Err(io::Error::other(format!(
            "UDP associate failed status={}",
            st[0]
        )))
    }
}

/// Credit variant of `open_tunnel`: prelude first (client sends it), then
/// CONNECT + STATUS_OK. Returns the stream and the prelude for the bridge.
#[cfg(feature = "relay-credits")]
pub async fn open_tunnel_credits<S, F>(
    factory: &F,
    addr: &str,
    port: u16,
    handshake_timeout: Duration,
    cfg: crate::relay_credit::Config,
) -> io::Result<(S, crate::relay_credit::Prelim)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    let mut tls = tokio::time::timeout(handshake_timeout, factory.create())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "session create timeout"))??;
    let pre = crate::relay_credit::prelude_connect(&mut tls, &cfg, addr, port)
        .await
        .map_err(|e| io::Error::other(format!("credit prelude/connect: {e}")))?;
    Ok((tls, pre))
}

/// Open an inner-TLS session in UDP mode: send CONTROL_UDP opcode and
/// require STATUS_OK.
pub async fn open_udp_tunnel<S, F>(factory: &F, handshake_timeout: Duration) -> io::Result<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    let mut tls = tokio::time::timeout(handshake_timeout, factory.create())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "session create timeout"))??;
    tls.write_all(&[crate::relay::CONTROL_UDP])
        .await
        .map_err(|e| io::Error::new(e.kind(), format!("send UDP opcode: {e}")))?;
    let _ = tls.flush().await;
    let mut st = [0u8; 1];
    tokio::time::timeout(handshake_timeout, tls.read_exact(&mut st))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "status read timeout"))??;
    if st[0] == crate::relay::STATUS_OK {
        Ok(tls)
    } else {
        Err(io::Error::other(format!(
            "UDP associate failed status={}",
            st[0]
        )))
    }
}

/// SOCKS5 UDP ASSOCIATE (E5 PoC): local UDP relay socket bound to
/// loopback; datagrams are framed over the inner-TLS stream of this
/// control connection. Control-connection close tears everything down.
async fn handle_udp_associate<S, F>(
    mut app: TcpStream,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
    credit: Option<CreditCfg>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    use std::collections::HashMap;

    #[cfg(feature = "relay-credits")]
    let tls = if let Some(cfg) = credit {
        match open_udp_tunnel_credits(factory.as_ref(), handshake_timeout, cfg).await {
            Ok(s) => s,
            Err(_) => {
                reply(&mut app, 0x01).await?;
                return Ok(());
            }
        }
    } else {
        match open_udp_tunnel(factory.as_ref(), handshake_timeout).await {
            Ok(s) => s,
            Err(_) => {
                reply(&mut app, 0x01).await?;
                return Ok(());
            }
        }
    };
    #[cfg(not(feature = "relay-credits"))]
    let tls = match open_udp_tunnel(factory.as_ref(), handshake_timeout).await {
        Ok(s) => s,
        Err(_) => {
            reply(&mut app, 0x01).await?;
            return Ok(());
        }
    };
    #[cfg(not(feature = "relay-credits"))]
    let _ = credit;
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let bound = udp.local_addr()?;
    // SOCKS5 reply: success with relay address (loopback IP + port).
    let mut rep = vec![5u8, 0, 0, 1];
    rep.extend_from_slice(
        &bound
            .ip()
            .to_string()
            .parse::<std::net::Ipv4Addr>()
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
            .octets(),
    );
    rep.extend_from_slice(&bound.port().to_be_bytes());
    app.write_all(&rep).await?;

    let (mut tls_read, mut tls_write) = tokio::io::split(tls);
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    let writer = tokio::spawn(async move {
        while let Some(frame) = frame_rx.recv().await {
            if tls_write.write_all(&frame).await.is_err() {
                break;
            }
            if tls_write.flush().await.is_err() {
                break;
            }
        }
    });

    let mut by_app: HashMap<std::net::SocketAddr, u32> = HashMap::new();
    let mut by_flow: HashMap<u32, std::net::SocketAddr> = HashMap::new();
    let mut next_flow: u32 = 1;
    let mut buf = [0u8; 4096];
    loop {
        let mut one = [0u8; 1];
        tokio::select! {
            biased;
            // Control connection closed by the app => tear down UDP relay.
            r = app.read(&mut one) => {
                match r {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            r = udp.recv_from(&mut buf) => {
                let (n, src) = match r { Ok(v) => v, Err(_) => break };
                let pkt = &buf[..n];
                // SOCKS UDP header: RSV RSV FRAG ATYP DST PORT DATA
                if pkt.len() < 10 || pkt[0] != 0 || pkt[1] != 0 || pkt[2] != 0 {
                    continue; // fragmented/oversized headers dropped
                }
                let (dst_ip, hdr_len) = match pkt[3] {
                    0x01 => {
                        if pkt.len() < 10 { continue; }
                        (std::net::Ipv4Addr::new(pkt[4], pkt[5], pkt[6], pkt[7]), 10usize)
                    }
                    0x03 => {
                        let ln = pkt[4] as usize;
                        if pkt.len() < 5 + ln + 2 { continue; }
                        let host = String::from_utf8_lossy(&pkt[5..5 + ln]).to_string();
                        let port = u16::from_be_bytes([pkt[5 + ln], pkt[6 + ln]]);
                        let resolved = tokio::net::lookup_host((host.as_str(), port))
                            .await
                            .ok()
                            .and_then(|mut it| it.find(|a| a.is_ipv4()));
                        match resolved {
                            Some(sa) => (sa.ip().to_string().parse::<std::net::Ipv4Addr>().unwrap_or(std::net::Ipv4Addr::UNSPECIFIED), 5 + ln + 2),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                let dst_port = u16::from_be_bytes([pkt[hdr_len - 2], pkt[hdr_len - 1]]);
                let payload = &pkt[hdr_len..];
                if payload.len() > crate::relay::MAX_UDP_PAYLOAD {
                    continue;
                }
                let flow_id = match by_app.get(&src) {
                    Some(id) => *id,
                    None => {
                        if by_app.len() >= crate::relay::MAX_UDP_FLOWS {
                            continue;
                        }
                        let id = next_flow;
                        next_flow = next_flow.wrapping_add(1).max(1);
                        by_app.insert(src, id);
                        by_flow.insert(id, src);
                        id
                    }
                };
                if let Some(enc) = crate::relay::encode_udp_frame(flow_id, dst_ip, dst_port, payload) {
                    // Bounded queue: full => drop datagram (UDP semantics).
                    let _ = frame_tx.try_send(enc);
                }
            }
            f = crate::relay::read_udp_frame(&mut tls_read) => {
                let frame = match f {
                    Ok(Some(fr)) => fr,
                    _ => break,
                };
                if let Some(app_addr) = by_flow.get(&frame.flow_id) {
                    let mut out = vec![0u8, 0, 0, 1];
                    out.extend_from_slice(&frame.ip.octets());
                    out.extend_from_slice(&frame.port.to_be_bytes());
                    out.extend_from_slice(&frame.payload);
                    let _ = udp.send_to(&out, *app_addr).await;
                }
            }
        }
    }
    drop(frame_tx);
    let _ = writer.await;
    Ok(())
}
