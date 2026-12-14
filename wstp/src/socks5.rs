//! E1 client front: loopback-only SOCKS5 (RFC 1928) CONNECT server.
//! One application TCP flow = one SOCKS5 connection = one inner-TLS
//! session (created by the supplied factory) = one Engine.IO session.
//! No-auth only. UDP ASSOCIATE / BIND are refused. Non-CONNECT and
//! unsupported address forms fail closed with a SOCKS5 error reply.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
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

pub async fn run_socks5<S, F>(
    listen: SocketAddr,
    factory: ArcOk<F>,
    handshake_timeout: Duration,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: SessionFactory<S>,
{
    let listener = TcpListener::bind(listen).await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let factory = factory.clone();
        tokio::spawn(async move {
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
    // Greeting: VER=5, NMETHODS, METHODS...
    let mut head = [0u8; 2];
    app.read_exact(&mut head).await?;
    if head[0] != 5 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not socks5"));
    }
    let nmethods = head[1] as usize;
    if nmethods == 0 || nmethods > 255 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad nmethods"));
    }
    let mut methods = vec![0u8; nmethods];
    app.read_exact(&mut methods).await?;
    if !methods.contains(&0x00) {
        app.write_all(&[5, 0xFF]).await?;
        return Ok(());
    }
    app.write_all(&[5, 0x00]).await?;

    // Request: VER CMD RSV ATYP ...
    let mut req = [0u8; 4];
    app.read_exact(&mut req).await?;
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
            app.read_exact(&mut b).await?;
            std::net::Ipv4Addr::from(b).to_string()
        }
        0x03 => {
            // Domain name
            let mut lb = [0u8; 1];
            app.read_exact(&mut lb).await?;
            let mut b = vec![0u8; lb[0] as usize];
            app.read_exact(&mut b).await?;
            String::from_utf8(b)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "domain utf8"))?
        }
        _ => {
            reply(&mut app, 0x08).await?;
            return Ok(());
        }
    };
    let mut pb = [0u8; 2];
    app.read_exact(&mut pb).await?;
    let port = u16::from_be_bytes(pb);

    // Fresh inner-TLS session for this flow.
    let mut tls = match tokio::time::timeout(handshake_timeout, factory.create()).await {
        Ok(Ok(s)) => s,
        _ => {
            reply(&mut app, 0x01).await?;
            return Ok(());
        }
    };
    if tls.write_all(&encode_connect(&addr, port)).await.is_err() {
        reply(&mut app, 0x01).await?;
        return Ok(());
    }
    let _ = tls.flush().await;
    let mut st = [0u8; 1];
    match tls.read_exact(&mut st).await {
        Ok(_) if st[0] == STATUS_OK => {}
        Ok(_) => {
            reply(&mut app, 0x02).await?;
            return Ok(());
        }
        Err(_) => {
            reply(&mut app, 0x01).await?;
            return Ok(());
        }
    }
    reply(&mut app, 0x00).await?;
    // Raw relay with half-close propagation.
    let _ = tokio::io::copy_bidirectional(&mut app, &mut tls).await;
    Ok(())
}

async fn reply(app: &mut TcpStream, code: u8) -> io::Result<()> {
    // VER REP RSV ATYP BND.ADDR BND.PORT (0.0.0.0:0)
    app.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}
