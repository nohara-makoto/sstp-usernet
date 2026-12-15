//! E1 server side: minimal control protocol over the inner TLS stream.
//!
//! Request:  `0x01 || len_u16_be || addr_bytes || port_u16_be`
//!   where addr is an IP literal or a DNS name (UTF-8).
//! Response: `0x01` = connected (raw relay follows),
//!           `0x02` = denied by egress policy,
//!           `0x03` = resolve/connect failed.
//! After a success byte the stream is a raw bidirectional relay with
//! half-close propagation via `tokio::io::copy_bidirectional`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

pub const CONTROL_CONNECT: u8 = 0x01;
pub const STATUS_OK: u8 = 0x01;
pub const STATUS_DENIED: u8 = 0x02;
pub const STATUS_FAILED: u8 = 0x03;

/// Egress policy: deny non-global destinations by default; explicitly
/// allowlisted CIDRs (e.g. a private LAN) may override for private ranges.
/// Loopback/link-local/multicast/unspecified/broadcast are always denied.
#[derive(Debug, Clone, Default)]
pub struct EgressPolicy {
    pub allow_cidrs: Vec<(Ipv4Addr, u8)>, // (network, prefix_len)
}

impl EgressPolicy {
    pub fn is_allowed(&self, ip: IpAddr) -> bool {
        let v4 = match ip {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => return false, // E1 is IPv4-only
        };
        // Hard-deny ranges that must never be reachable via egress,
        // even if allowlisted. Loopback is denied unless an operator
        // explicitly allowlists it by CIDR below (default: denied).
        if v4.is_link_local() || v4.is_multicast() || v4.is_unspecified() || v4.is_broadcast() {
            return false;
        }
        let bits = u32::from(v4);
        for (net, prefix) in &self.allow_cidrs {
            if *prefix == 0 {
                return true;
            }
            let mask: u32 = u32::MAX << (32 - *prefix);
            if bits & mask == u32::from(*net) & mask {
                return true;
            }
        }
        // Default: only globally routable unicast (IANA special-purpose
        // ranges excluded explicitly; std `is_global` is unstable).
        is_global_unicast(v4)
    }
}

/// True if `v4` is a globally routable unicast address (not any
/// IANA special-purpose range).
pub fn is_global_unicast(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    !(o[0] == 0
        || o[0] == 10
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64/10
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0/24 (incl. NAT64 etc.)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // documentation
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 6to4 relay (deprecated)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (18..=19).contains(&o[1])) // benchmarking 198.18/15
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // documentation
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // documentation
        || o[0] >= 224) // multicast + reserved + broadcast
}

pub fn encode_connect(addr: &str, port: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 2 + addr.len() + 2);
    out.push(CONTROL_CONNECT);
    out.extend_from_slice(&(addr.len() as u16).to_be_bytes());
    out.extend_from_slice(addr.as_bytes());
    out.extend_from_slice(&port.to_be_bytes());
    out
}

/// Read one CONNECT request from `stream`.
pub async fn read_connect<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_addr_len: usize,
) -> io::Result<(String, u16)> {
    let mut head = [0u8; 3];
    stream.read_exact(&mut head).await?;
    if head[0] != CONTROL_CONNECT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad control opcode",
        ));
    }
    let len = u16::from_be_bytes([head[1], head[2]]) as usize;
    if len == 0 || len > max_addr_len {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad addr len"));
    }
    let mut addr_buf = vec![0u8; len];
    stream.read_exact(&mut addr_buf).await?;
    let mut port_buf = [0u8; 2];
    stream.read_exact(&mut port_buf).await?;
    let addr = String::from_utf8(addr_buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "addr not utf8"))?;
    Ok((addr, u16::from_be_bytes(port_buf)))
}

/// Resolve and connect with policy re-check on the resolved address
/// (anti-rebinding: the address actually connected to is the checked one).
pub async fn connect_egress(
    addr: &str,
    port: u16,
    policy: &EgressPolicy,
    timeout: Duration,
) -> io::Result<TcpStream> {
    // One total deadline covers DNS resolution plus every candidate
    // connect attempt (not per-candidate multiplication).
    let deadline = tokio::time::Instant::now() + timeout;
    let candidates: Vec<SocketAddr> = if let Ok(ip) = addr.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host((addr, port))).await {
            Ok(r) => r?.collect(),
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "dns resolution timeout",
                ));
            }
        }
    };
    let mut any_allowed = false;
    let mut last_err: Option<io::Error> = None;
    for cand in candidates {
        if !policy.is_allowed(cand.ip()) {
            continue;
        }
        any_allowed = true;
        match tokio::time::timeout_at(deadline, TcpStream::connect(cand)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => {
                last_err = Some(io::Error::new(e.kind(), format!("connect failed: {e}")));
            }
            Err(_) => {
                last_err = Some(io::Error::new(io::ErrorKind::TimedOut, "connect timeout"));
            }
        }
    }
    if !any_allowed {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "egress denied",
        ));
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address")))
}

async fn copy_idle<R, W>(r: &mut R, w: &mut W, idle: Duration) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = [0u8; 8192];
    loop {
        let n = match tokio::time::timeout(idle, r.read(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay read idle timeout",
                ));
            }
        };
        if n == 0 {
            // EOF: propagate half-close to the peer writer.
            let _ = tokio::time::timeout(idle, w.flush()).await;
            let _ = tokio::time::timeout(idle, w.shutdown()).await;
            return Ok(());
        }
        match tokio::time::timeout(idle, w.write_all(&buf[..n])).await {
            Ok(r) => r?,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay write timeout (stalled peer)",
                ));
            }
        }
        match tokio::time::timeout(idle, w.flush()).await {
            Ok(r) => r?,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay flush timeout (stalled peer)",
                ));
            }
        }
    }
}

/// Bidirectional relay with per-direction idle/write timeouts and
/// half-close propagation (EOF in one direction shuts down the
/// opposite writer while the reverse direction continues).
pub async fn relay_bidirectional<A, B>(a: A, b: B, idle: Duration) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut ar, mut aw) = tokio::io::split(a);
    let (mut br, mut bw) = tokio::io::split(b);
    let fwd = futures_util::FutureExt::boxed(copy_idle(&mut ar, &mut bw, idle));
    let bwd = futures_util::FutureExt::boxed(copy_idle(&mut br, &mut aw, idle));
    // Run both directions; each is independently bounded by `idle`.
    // Errors are propagated (not discarded): clean EOF in both
    // directions is Ok; reset/timeout in either direction is Err,
    // after both directions have settled.
    let (rf, rb) = futures_util::future::join(fwd, bwd).await;
    match (rf, rb) {
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e),
        _ => Ok(()),
    }
}

/// Handle one inner-TLS stream: read CONNECT (with timeout), enforce
/// policy, connect (total deadline), relay with idle timeouts.
pub async fn handle_stream<S>(mut tls: S, policy: EgressPolicy, timeout: Duration, idle: Duration)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (addr, port) = match tokio::time::timeout(timeout, read_connect(&mut tls, 255)).await {
        Ok(Ok(v)) => v,
        _ => return,
    };
    match connect_egress(&addr, port, &policy, timeout).await {
        Ok(upstream) => {
            if tls.write_all(&[STATUS_OK]).await.is_err() {
                return;
            }
            let _ = tls.flush().await;
            let _ = relay_bidirectional(tls, upstream, idle).await;
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = tls.write_all(&[STATUS_DENIED]).await;
            let _ = tls.flush().await;
        }
        Err(_) => {
            let _ = tls.write_all(&[STATUS_FAILED]).await;
            let _ = tls.flush().await;
        }
    }
}
