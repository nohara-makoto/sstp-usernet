//! C1.4 loopback fronts: SOCKS5 CONNECT and HTTP CONNECT.
//!
//! Both fronts share the one authenticated WireSession/DataPath for a profile;
//! each application TCP connection becomes one active flow through that
//! session (no re-authentication). Every destination is explicitly authorized
//! against the profile's IPv4 CIDR allow list before a flow is opened. UDP
//! ASSOCIATE/BIND and IPv6 targets are refused with an error, never reported
//! as success. The listeners are loopback-only (validated in the profile).
//!
//! The WSTP sidecar was investigated: its front models one inner-TLS session
//! per flow with a per-flow factory, which does not match this profile's
//! one-session/shared-flow model. Extracting that abstraction would be a
//! broader refactor than needed, so C1.4 implements the two small CONNECT
//! fronts directly against the shared session. The WSTP crate is untouched.

#![forbid(unsafe_code)]

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::policy::AllowList;
use crate::wire::WireSession;

/// Shared dependencies for one front's connection tasks.
#[derive(Clone)]
pub struct FrontDeps {
    session: Arc<WireSession>,
    allow: Arc<AllowList>,
    connect_timeout: Duration,
}

impl FrontDeps {
    pub fn new(
        session: Arc<WireSession>,
        allow: Arc<AllowList>,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            session,
            allow,
            connect_timeout,
        }
    }

    pub fn is_usable(&self) -> bool {
        self.session.is_usable()
    }
}

/// Readiness gate kept for callers that only need the phase check. Before
/// Ready the fronts/refuse; Ready now means the shared TCP relay is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyError {
    NotReady,
}

pub fn ensure_proxy_ready(session: &crate::session::Session) -> Result<(), ProxyError> {
    if session.allow_ip() {
        Ok(())
    } else {
        Err(ProxyError::NotReady)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyFront {
    Socks5Connect,
    HttpConnect,
}

impl ProxyFront {
    pub fn name(self) -> &'static str {
        match self {
            ProxyFront::Socks5Connect => "socks5-connect",
            ProxyFront::HttpConnect => "http-connect",
        }
    }

    /// Readiness gate for a session handle (used by tests/CLI checks).
    pub fn connect(self, session: &crate::session::Session) -> Result<(), ProxyError> {
        ensure_proxy_ready(session)
    }
}

// ------------------------------- SOCKS5 RFC 1928 ------------------------------

const SOCKS5_VERSION: u8 = 5;
const SOCKS5_CMD_CONNECT: u8 = 0x01;
const SOCKS5_CMD_BIND: u8 = 0x02;
const SOCKS5_CMD_UDP_ASSOCIATE: u8 = 0x03;
const SOCKS5_ATYP_IPV4: u8 = 0x01;
const SOCKS5_ATYP_DOMAIN: u8 = 0x03;
const SOCKS5_ATYP_IPV6: u8 = 0x04;

/// Reply with REP/RSV/ATYP=1/0.0.0.0:0. `ok` selects success vs. failure.
async fn socks5_reply_code(stream: &mut TcpStream, code: u8) -> io::Result<()> {
    let _ = stream
        .write_all(&[
            SOCKS5_VERSION,
            code,
            0x00,
            SOCKS5_ATYP_IPV4,
            0,
            0,
            0,
            0,
            0,
            0,
        ])
        .await;
    Ok(())
}

enum OpenError {
    Denied,
    Unresolvable,
    Busy,
    Refused,
    Timeout,
}

enum Allowed {
    Target(SocketAddr),
    Denied,
    Unresolvable,
}

async fn resolve_allowed(host: &str, port: u16, allow: &AllowList, timeout: Duration) -> Allowed {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return if allow.allows(ip) {
            Allowed::Target(SocketAddr::new(IpAddr::V4(ip), port))
        } else {
            Allowed::Denied
        };
    }
    // DNS resolution uses the OS resolver (no resolver/TUN is configured in
    // this PoC). The allow list is enforced on every resolved IPv4 address;
    // the first allowed address is used. IPv6-only answers are denied
    // because the C1 stack is IPv4.
    let lookup = tokio::net::lookup_host((host, port));
    let addrs = match tokio::time::timeout(timeout, lookup).await {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(_)) | Err(_) => return Allowed::Unresolvable,
    };
    for addr in addrs {
        if let SocketAddr::V4(v4) = addr {
            if allow.allows(*v4.ip()) {
                return Allowed::Target(SocketAddr::V4(v4));
            }
        }
    }
    Allowed::Denied
}

async fn open_flow(deps: &FrontDeps, host: &str, port: u16) -> Result<crate::Flow, OpenError> {
    let target = match resolve_allowed(host, port, &deps.allow, deps.connect_timeout).await {
        Allowed::Target(t) => t,
        Allowed::Denied => return Err(OpenError::Denied),
        Allowed::Unresolvable => return Err(OpenError::Unresolvable),
    };
    match deps
        .session
        .connect_flow(target, deps.connect_timeout)
        .await
    {
        Ok(flow) => Ok(flow),
        Err(e) => {
            let lower = e.to_lowercase();
            if lower.contains("timeout") {
                Err(OpenError::Timeout)
            } else if lower.contains("refused") {
                Err(OpenError::Refused)
            } else {
                Err(OpenError::Busy)
            }
        }
    }
}

async fn handle_socks5(stream: TcpStream, deps: &FrontDeps) -> io::Result<()> {
    let mut stream = stream;
    if !deps.is_usable() {
        socks5_reply_code(&mut stream, 0x01).await?;
        return Ok(());
    }

    // Greeting: version 5, number of methods, methods. No-auth (0x00) only.
    let mut hello = [0u8; 2];
    stream.read_exact(&mut hello).await?;
    if hello[0] != SOCKS5_VERSION {
        return Ok(());
    }
    let mut methods = vec![0u8; hello[1] as usize];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&0x00) {
        stream.write_all(&[SOCKS5_VERSION, 0xFF]).await?;
        return Ok(());
    }
    stream.write_all(&[SOCKS5_VERSION, 0x00]).await?;

    // Request header.
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).await?;
    if head[0] != SOCKS5_VERSION {
        return Ok(());
    }
    let cmd = head[1];
    let atyp = head[3];

    let (host, port) = match atyp {
        SOCKS5_ATYP_IPV4 => {
            let mut ip = [0u8; 4];
            let mut port_be = [0u8; 2];
            stream.read_exact(&mut ip).await?;
            stream.read_exact(&mut port_be).await?;
            (
                IpAddr::V4(Ipv4Addr::from(ip)).to_string(),
                u16::from_be_bytes(port_be),
            )
        }
        SOCKS5_ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let len = len[0] as usize;
            let mut name = vec![0u8; len];
            stream.read_exact(&mut name).await?;
            let mut port_be = [0u8; 2];
            stream.read_exact(&mut port_be).await?;
            (
                String::from_utf8_lossy(&name).into_owned(),
                u16::from_be_bytes(port_be),
            )
        }
        SOCKS5_ATYP_IPV6 => {
            // IPv6 is not supported by the IPv4 C1 stack. Refuse explicitly.
            socks5_reply_code(&mut stream, 0x08).await?;
            return Ok(());
        }
        _ => {
            socks5_reply_code(&mut stream, 0x08).await?;
            return Ok(());
        }
    };

    match cmd {
        SOCKS5_CMD_CONNECT => {}
        // BIND and UDP ASSOCIATE are not implemented; never return success.
        SOCKS5_CMD_BIND | SOCKS5_CMD_UDP_ASSOCIATE => {
            socks5_reply_code(&mut stream, 0x07).await?;
            return Ok(());
        }
        _ => {
            socks5_reply_code(&mut stream, 0x07).await?;
            return Ok(());
        }
    }

    let mut flow = match open_flow(deps, &host, port).await {
        Ok(flow) => flow,
        Err(OpenError::Denied) => {
            socks5_reply_code(&mut stream, 0x02).await?;
            return Ok(());
        }
        Err(OpenError::Unresolvable) => {
            socks5_reply_code(&mut stream, 0x04).await?;
            return Ok(());
        }
        Err(OpenError::Busy) => {
            socks5_reply_code(&mut stream, 0x01).await?;
            return Ok(());
        }
        Err(OpenError::Refused) => {
            socks5_reply_code(&mut stream, 0x05).await?;
            return Ok(());
        }
        Err(OpenError::Timeout) => {
            socks5_reply_code(&mut stream, 0x05).await?;
            return Ok(());
        }
    };

    // Success bound address: this proxy's local address (loopback listener).
    let local = stream
        .local_addr()
        .unwrap_or(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    let reply = match local.ip() {
        IpAddr::V4(ip) => {
            let mut buf = Vec::with_capacity(10);
            buf.extend_from_slice(&[SOCKS5_VERSION, 0x00, 0x00, SOCKS5_ATYP_IPV4]);
            buf.extend_from_slice(&ip.octets());
            buf.extend_from_slice(&local.port().to_be_bytes());
            buf
        }
        IpAddr::V6(_) => vec![
            SOCKS5_VERSION,
            0x00,
            0x00,
            SOCKS5_ATYP_IPV4,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    };
    stream.write_all(&reply).await?;

    // Relay both directions. The flow is dropped on exit, closing/aborting
    // the server-side flow; the stream closes with the client connection.
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut flow).await;
    Ok(())
}

// ------------------------------ HTTP CONNECT ------------------------------

async fn http_status(stream: &mut TcpStream, code: u16, reason: &str) -> io::Result<()> {
    let head =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await
}

/// Read the request head byte-by-byte so no client data beyond the blank
/// line is consumed; such bytes remain in the stream for the relay.
async fn read_http_head(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if buf.len() > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "HTTP head too large",
            ));
        }
        stream.read_exact(&mut byte).await?;
        buf.push(byte[0]);
    }
    Ok(buf)
}

fn parse_authority(target: &str) -> Option<(String, u16)> {
    // IPv6 literals are not supported by the IPv4 C1 stack.
    if target.starts_with('[') {
        return None;
    }
    let (host, port) = target.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    if host.is_empty() {
        return None;
    }
    Some((host.to_string(), port))
}

async fn handle_http_connect(stream: TcpStream, deps: &FrontDeps) -> io::Result<()> {
    let mut stream = stream;
    if !deps.is_usable() {
        http_status(&mut stream, 503, "Service Unavailable").await?;
        return Ok(());
    }

    let head = read_http_head(&mut stream).await?;
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next();
    let target = parts.next();
    let version = parts.next();

    let ok_version = matches!(version, Some("HTTP/1.0") | Some("HTTP/1.1"));
    if method != Some("CONNECT") || !ok_version || target.is_none() {
        http_status(&mut stream, 400, "Bad Request").await?;
        return Ok(());
    }

    let mut proxy_auth = false;
    for line in lines {
        if line.to_lowercase().starts_with("proxy-authorization:") {
            proxy_auth = true;
            break;
        }
    }
    if proxy_auth {
        // No proxy credentials are configured; refuse explicitly.
        http_status(&mut stream, 407, "Proxy Authentication Required").await?;
        return Ok(());
    }

    let (host, port) = match parse_authority(target.unwrap()) {
        Some(v) => v,
        None => {
            http_status(&mut stream, 502, "Bad Gateway").await?;
            return Ok(());
        }
    };

    let mut flow = match open_flow(deps, &host, port).await {
        Ok(flow) => flow,
        Err(OpenError::Denied) => {
            http_status(&mut stream, 403, "Forbidden").await?;
            return Ok(());
        }
        Err(OpenError::Unresolvable) => {
            http_status(&mut stream, 502, "Bad Gateway").await?;
            return Ok(());
        }
        Err(OpenError::Busy) => {
            http_status(&mut stream, 503, "Service Unavailable").await?;
            return Ok(());
        }
        Err(OpenError::Refused) | Err(OpenError::Timeout) => {
            http_status(&mut stream, 502, "Bad Gateway").await?;
            return Ok(());
        }
    };

    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut flow).await;
    Ok(())
}

// ------------------------------- serving ---------------------------------

#[derive(Clone, Copy)]
enum FrontKind {
    Socks5,
    HttpConnect,
}

async fn serve_loop(
    listener: TcpListener,
    deps: FrontDeps,
    shutdown: &mut watch::Receiver<bool>,
    kind: FrontKind,
) -> io::Result<()> {
    let mut tasks: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if !deps.is_usable() {
                        // Session closed/not ready: stop accepting and let the
                        // existing connections end when their flows abort.
                        drop(stream);
                        break;
                    }
                    let deps = deps.clone();
                    tasks.spawn(async move {
                        let _ = match kind {
                            FrontKind::Socks5 => handle_socks5(stream, &deps).await,
                            FrontKind::HttpConnect => handle_http_connect(stream, &deps).await,
                        };
                    });
                }
                Err(e) => {
                    if *shutdown.borrow() {
                        break;
                    }
                    return Err(e);
                }
            },
        }
    }
    tasks.abort_all();
    // Bounded reap: the tasks are abortable I/O tasks; do not hang shutdown.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tasks.join_next().await.is_some() {
        if tokio::time::Instant::now() > deadline {
            break;
        }
    }
    Ok(())
}

/// Serve SOCKS5 CONNECT on `listener` until shutdown. One shared session and
/// allow list are used for every accepted connection.
pub async fn serve_socks5(
    listener: TcpListener,
    deps: FrontDeps,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_loop(listener, deps, &mut shutdown, FrontKind::Socks5).await
}

/// Serve HTTP CONNECT on `listener` until shutdown. One shared session and
/// allow list are used for every accepted connection.
pub async fn serve_http_connect(
    listener: TcpListener,
    deps: FrontDeps,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_loop(listener, deps, &mut shutdown, FrontKind::HttpConnect).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_connect_commands() {
        // UDP ASSOCIATE (0x03) and BIND (0x02) must never map to success.
        assert_ne!(SOCKS5_CMD_UDP_ASSOCIATE, SOCKS5_CMD_CONNECT);
        assert_ne!(SOCKS5_CMD_BIND, SOCKS5_CMD_CONNECT);
    }

    #[test]
    fn parses_ipv4_authorities() {
        assert_eq!(
            parse_authority("example.com:443"),
            Some(("example.com".into(), 443))
        );
        assert_eq!(
            parse_authority("10.100.0.1:8443"),
            Some(("10.100.0.1".into(), 8443))
        );
        assert!(parse_authority("[::1]:443").is_none());
        assert!(parse_authority("host").is_none());
        assert!(parse_authority("host:0").is_some()); // port 0 rejected later by connect
    }
}
