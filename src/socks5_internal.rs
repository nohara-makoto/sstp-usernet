//! U3 unit33: trusted internal SOCKS5 CONNECT entry (post-auth).
//!
//! This is a *component*, not a listener: it operates on one already-accepted
//! application stream and must only be invoked after the caller has authorized
//! the local principal and holds a legitimately owned bridge plus the matching
//! reservation binding. It performs no authentication itself, opens no listener
//! and no new socket, and never falls back to an external/host connection.
//!
//! Flow: read the existing SOCKS5 greeting/request (RFC 1928 via the reused
//! `wstp` parser), accept only an explicit IPv4 CONNECT whose address/port is
//! the pre-declared internal destination, resolve it through the existing
//! `InternalFlowResolver` (bridge-owned reservation binding + already-approved
//! policy), then reply 0x00 *after* the internal connection is established and
//! relay with the existing bidirectional half-close relay. Every refusal fails
//! closed with 0x01/0x02/0x07/0x08 and leaves no flow behind.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use wstp_experimental::relay::{
    connect_egress_with_internal, relay_bidirectional, EgressPolicy, RelayLimits, ResolverContext,
    SessionBinding,
};
use wstp_experimental::socks5::{read_greeting, read_request, reply, Socks5Request};

use crate::tcp_bridge::{InternalFlowResolver, TcpRouterBridge};

/// One trusted internal SOCKS5 CONNECT entry.
///
/// `bridge` must be owned/registered by the caller and `binding` must be the
/// per-connection identity of that bridge's reservation; a mismatch is refused
/// by the resolver before any flow is opened. `policy` is the caller's
/// already-approved effective policy and is reused verbatim (never widened).
#[derive(Clone)]
pub struct InternalSocks5Config {
    /// Bridge owning the internal path (no listener is created here).
    pub bridge: Arc<TcpRouterBridge>,
    /// Pre-declared internal IPv4/port this entry may reach (explicit only).
    pub allowed: SocketAddr,
    /// Per-connection reservation binding (WSTP sid/principal/authz +
    /// reservation id/generation/owner/IP captured at endpoint spawn).
    pub binding: SessionBinding,
    /// Already-approved effective egress policy, reused as-is.
    pub policy: EgressPolicy,
    /// Deadline for the greeting+request phase.
    pub handshake_timeout: Duration,
    /// Deadline for the internal connect.
    pub connect_timeout: Duration,
    /// Relay limits passed to the existing bidirectional half-close relay.
    pub relay_limits: RelayLimits,
}

/// Serve one SOCKS5 CONNECT request on `app` over the existing internal path.
///
/// Success reply (0x00) is written only after the internal TCP connection is
/// established, then the existing bidirectional relay runs with EOF propagated
/// in both directions (a client close terminates both directions and returns
/// `Ok`). On any refusal the reply is 0x02 (not allowed/refused) or 0x01
/// (internal failure) and the function returns without opening a flow. UDP
/// ASSOCIATE (0x03) and other CMD are answered 0x07 (not required in this
/// unit) and unsupported ATYP 0x08.
pub async fn handle_internal_connect<S>(app: S, config: InternalSocks5Config) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut app = app;
    let deadline = tokio::time::Instant::now() + config.handshake_timeout;
    read_greeting(&mut app, deadline).await?;

    let target = match read_request(&mut app, deadline).await? {
        Socks5Request::Connect(target) => target,
        Socks5Request::UdpAssociate(_) | Socks5Request::Unsupported(_) => {
            reply(&mut app, 0x07).await?;
            return Ok(());
        }
        Socks5Request::BadAddress => {
            reply(&mut app, 0x08).await?;
            return Ok(());
        }
    };

    // Explicit IPv4 destination equal to the pre-declared internal
    // address/port. No DNS resolution and no fallback destination.
    let declared = target
        .addr
        .parse::<Ipv4Addr>()
        .map(|ip| ip == config.allowed.ip())
        .unwrap_or(false);
    if !declared || target.port != config.allowed.port() {
        reply(&mut app, 0x02).await?;
        return Ok(());
    }

    let ctx = ResolverContext {
        addr: config.allowed.ip().to_string(),
        port: config.allowed.port(),
        principal: config.binding.principal.clone(),
        session_id: config.binding.wstp_session_id,
        authz_generation: config.binding.authz_generation,
        policy: config.policy.clone(),
        binding: config.binding.clone(),
        deadline: std::time::Instant::now() + config.connect_timeout,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let resolver = InternalFlowResolver::new(Arc::clone(&config.bridge), config.allowed);
    let upstream = match connect_egress_with_internal(
        ctx,
        &config.policy,
        None,
        Some(&resolver),
        config.connect_timeout,
    )
    .await
    {
        Ok(stream) => stream,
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
    relay_bidirectional(app, upstream, config.relay_limits, 0).await
}
