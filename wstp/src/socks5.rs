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

pub async fn run_socks5<S, F>(
    listen: SocketAddr,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    run_socks5_limited(listen, factory, handshake_timeout, DEFAULT_MAX_FLOWS).await
}

/// Loopback-only SOCKS5 server with a global in-flight flow cap.
/// Non-loopback listen addresses are rejected before bind.
pub async fn run_socks5_limited<S, F>(
    listen: SocketAddr,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
    max_flows: usize,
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
        tokio::spawn(async move {
            let _permit = permit;
            let _ = handle_socks5_conn(stream, factory, handshake_timeout).await;
        });
    }
}

// Cloneable factory handle.
pub type ArcOk<F> = std::sync::Arc<F>;

async fn handle_socks5_conn<S, F>(
    mut app: TcpStream,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    // One overall deadline for the whole greeting+request phase.
    let handshake_deadline = tokio::time::Instant::now() + handshake_timeout;
    // Greeting: VER=5, NMETHODS, METHODS...
    let mut head = [0u8; 2];
    read_exact_deadline(&mut app, &mut head, handshake_deadline).await?;
    if head[0] != 5 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not socks5"));
    }
    let nmethods = head[1] as usize;
    if nmethods == 0 || nmethods > 255 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad nmethods"));
    }
    let mut methods = vec![0u8; nmethods];
    read_exact_deadline(&mut app, &mut methods, handshake_deadline).await?;
    if !methods.contains(&0x00) {
        app.write_all(&[5, 0xFF]).await?;
        return Ok(());
    }
    app.write_all(&[5, 0x00]).await?;

    // Request: VER CMD RSV ATYP ...
    let mut req = [0u8; 4];
    read_exact_deadline(&mut app, &mut req, handshake_deadline).await?;
    if req[0] != 5 || req[2] != 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad request"));
    }
    if req[1] != 0x01 {
        // Only CONNECT.
        reply(&mut app, 0x07).await?;
        return Ok(());
    }
    let addr: String = match req[3] {
        0x01 => {
            // IPv4
            let mut b = [0u8; 4];
            read_exact_deadline(&mut app, &mut b, handshake_deadline).await?;
            std::net::Ipv4Addr::from(b).to_string()
        }
        0x03 => {
            // Domain name
            let mut lb = [0u8; 1];
            read_exact_deadline(&mut app, &mut lb, handshake_deadline).await?;
            let mut b = vec![0u8; lb[0] as usize];
            read_exact_deadline(&mut app, &mut b, handshake_deadline).await?;
            String::from_utf8(b)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "domain utf8"))?
        }
        _ => {
            reply(&mut app, 0x08).await?;
            return Ok(());
        }
    };
    let mut pb = [0u8; 2];
    read_exact_deadline(&mut app, &mut pb, handshake_deadline).await?;
    let port = u16::from_be_bytes(pb);

    // Fresh inner-TLS session for this flow.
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
    let _ = crate::relay::relay_bidirectional(app, tls, Duration::from_secs(300)).await;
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

async fn reply(app: &mut TcpStream, code: u8) -> io::Result<()> {
    // VER REP RSV ATYP BND.ADDR BND.PORT (0.0.0.0:0)
    app.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

async fn read_exact_deadline(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: tokio::time::Instant,
) -> io::Result<()> {
    match tokio::time::timeout_at(deadline, stream.read_exact(buf)).await {
        Ok(r) => r.map(|_| ()),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "socks5 handshake read timeout",
        )),
    }
}
