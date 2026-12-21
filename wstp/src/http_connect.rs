//! E3 local front: HTTP CONNECT listener (loopback only), forwarding
//! each CONNECT through a fresh inner-TLS session (shared
//! `socks5::open_tunnel`). Only CONNECT is accepted; there is no
//! unauthenticated plaintext fallback and no route switching on error.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::socks5::{open_tunnel, SessionFactory};

#[cfg(feature = "relay-credits")]
use crate::socks5::open_tunnel_credits;

/// Credit-relay configuration for the HTTP CONNECT front, when the optional
/// `relay-credits` feature is enabled.
#[cfg(feature = "relay-credits")]
type CreditCfg = crate::relay_credit::Config;
#[cfg(not(feature = "relay-credits"))]
type CreditCfg = ();

const MAX_HEADER: usize = 16 * 1024;

pub async fn run_http_connect<S, F>(
    listen: SocketAddr,
    factory: Arc<F>,
    handshake_timeout: Duration,
    max_flows: usize,
    credit: Option<CreditCfg>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    if !listen.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "http-connect listener must be loopback",
        ));
    }
    let semaphore = Arc::new(tokio::sync::Semaphore::new(max_flows.max(1)));
    let listener = TcpListener::bind(listen).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let permit = match semaphore.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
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
            let _ = handle_conn(stream, factory, handshake_timeout, credit).await;
        });
    }
}

async fn handle_conn<S, F>(
    mut app: TcpStream,
    factory: Arc<F>,
    handshake_timeout: Duration,
    credit: Option<CreditCfg>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    #[cfg(not(feature = "relay-credits"))]
    let _ = credit;
    // Read request header block (bounded, timed).
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    // Overall header deadline (slow-loris resistant), in addition to
    // the per-read timeout implied by it.
    let deadline = tokio::time::Instant::now() + handshake_timeout;
    let header_end = loop {
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER {
            respond(&mut app, 431, "Request Header Fields Too Large").await?;
            return Ok(());
        }
        let n = match tokio::time::timeout_at(deadline, app.read(&mut chunk)).await {
            Ok(r) => r?,
            Err(_) => return Ok(()),
        };
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method != "CONNECT" || !(version.starts_with("HTTP/1.0") || version.starts_with("HTTP/1.1"))
    {
        respond(&mut app, 405, "Method Not Allowed").await?;
        return Ok(());
    }
    // Proxy-Authorization is not silently ignored: this PoC front has
    // no HTTP proxy auth, so reject explicitly (fail-closed).
    for line in lines {
        if let Some((name, _)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Proxy-Authorization") {
                respond(&mut app, 407, "Proxy Authentication Required").await?;
                return Ok(());
            }
        }
    }
    // Any pipelined bytes after the header block beyond the CONNECT
    // request itself would be tunneled data only after 200; clients
    // must wait for 200, so extra buffered bytes are an error.
    if buf.len() > header_end {
        respond(&mut app, 400, "Bad Request").await?;
        return Ok(());
    }
    let (host, port) = match parse_authority(target) {
        Some(v) => v,
        None => {
            respond(&mut app, 400, "Bad Request").await?;
            return Ok(());
        }
    };
    #[cfg(feature = "relay-credits")]
    let (tls, pre_opt) = if let Some(cfg) = credit.as_ref() {
        match open_tunnel_credits(
            factory.as_ref(),
            &host,
            port,
            handshake_timeout,
            cfg.clone(),
        )
        .await
        {
            Ok((tls, pre)) => (tls, Some(pre)),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                respond(&mut app, 403, "Forbidden").await?;
                return Ok(());
            }
            Err(_) => {
                respond(&mut app, 502, "Bad Gateway").await?;
                return Ok(());
            }
        }
    } else {
        match open_tunnel(factory.as_ref(), &host, port, handshake_timeout).await {
            Ok(s) => (s, None),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                respond(&mut app, 403, "Forbidden").await?;
                return Ok(());
            }
            Err(_) => {
                respond(&mut app, 502, "Bad Gateway").await?;
                return Ok(());
            }
        }
    };
    #[cfg(not(feature = "relay-credits"))]
    let tls = match open_tunnel(factory.as_ref(), &host, port, handshake_timeout).await {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            respond(&mut app, 403, "Forbidden").await?;
            return Ok(());
        }
        Err(_) => {
            respond(&mut app, 502, "Bad Gateway").await?;
            return Ok(());
        }
    };
    app.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    #[cfg(feature = "relay-credits")]
    match (credit, pre_opt) {
        (Some(cfg), Some(pre)) => {
            if let Err(e) = crate::relay_credit::credit_bridge(tls, app, true, &cfg, &pre).await {
                eprintln!("wstp-http-connect: credit relay ended: {e}");
            }
        }
        _ => {
            if let Err(e) =
                crate::relay::relay_bidirectional_half_close(
                tls,
                app,
                crate::relay::RelayLimits::disabled(),
            )
                    .await
            {
                eprintln!("wstp-http-connect: relay ended: {e}");
            }
        }
    }
    #[cfg(not(feature = "relay-credits"))]
    {
        if let Err(e) =
            crate::relay::relay_bidirectional_half_close(
                tls,
                app,
                crate::relay::RelayLimits::disabled(),
            )
                    .await
        {
            eprintln!("wstp-http-connect: relay ended: {e}");
        }
    }
    Ok(())
}

fn parse_authority(target: &str) -> Option<(String, u16)> {
    let (host, port_s) = target.rsplit_once(':')?;
    if host.is_empty() || port_s.is_empty() {
        return None;
    }
    let port: u16 = port_s.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some((host.to_string(), port))
}

async fn respond(app: &mut TcpStream, code: u16, reason: &str) -> io::Result<()> {
    let resp =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    app.write_all(resp.as_bytes()).await
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
