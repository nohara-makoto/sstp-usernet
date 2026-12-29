//! U3 unit33/34: trusted internal SOCKS5 CONNECT entry (post-auth, component only).
//!
//! Not a listener: it operates on one already-accepted application stream and
//! must only be invoked after the caller has authorized the local principal and
//! holds a legitimately owned bridge plus the matching reservation binding. It
//! performs no authentication itself, opens no listener and no new socket, and
//! has no gateway/external path at all: the internal resolver is consulted
//! directly and `Ok(None)`/errors terminate without any fallback.
//!
//! Flow: read the existing SOCKS5 greeting/request (RFC 1928 via the reused
//! `wstp` parser), accept only an explicit IPv4 CONNECT whose ATYP/address/port
//! is the pre-declared internal destination, resolve it through the existing
//! `InternalFlowResolver` (bridge-owned reservation binding + already-approved
//! policy), then reply 0x00 *after* the internal connection is established and
//! relay with the existing bidirectional relay (EOF propagated in both
//! directions). Every refusal fails closed with 0x01/0x02/0x07/0x08 and leaves
//! no flow behind.
//!
//! Identity/issuance limitation (unit34): the local principal is a caller-supplied
//! trusted record and must equal the binding's principal; the component does not
//! mint WSTP sessions, PPP readiness, or reservation ownership, and does not
//! claim independent authorization. The real local-principal -> reservation
//! issuance/lifetime contract is NOT implemented (see evidence doc); a memory
//! fixture only shows correct operation with trusted parts. `serve` must not be
//! exposed as a product listener until that contract exists.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use wstp_experimental::relay::{
    relay_bidirectional, EgressPolicy, InternalResolver, RelayLimits, ResolverContext,
    SessionBinding,
};
use wstp_experimental::socks5::{
    read_greeting, read_request, reply, GreetingOutcome, Socks5Request,
};

use crate::tcp_bridge::{InternalFlowResolver, ShutdownReport, TcpRouterBridge};

/// Caller-supplied local principal for a trusted entry. The component does not
/// authenticate or mint it; it must equal the binding's principal for the
/// connection, otherwise the CONNECT is refused. Deliberately separate from any
/// WSTP-specific binding record (see module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPrincipal(String);

impl LocalPrincipal {
    pub fn new(principal: impl Into<String>) -> Self {
        Self(principal.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A trusted internal SOCKS5 CONNECT entry owner: reusable configuration plus
/// the bridge/reservation it serves and the active/peak flow counters.
///
/// One entry may serve many CONNECTs concurrently; each CONNECT gets its own
/// internal flow and relay. Stopping the entry stops serving new connections
/// and shuts the bridge down, which releases the reservation/IPAM through the
/// existing bridge ownership (unit34: one shared reservation for all flows).
#[derive(Clone)]
pub struct InternalSocks5Entry {
    bridge: Arc<TcpRouterBridge>,
    allowed: SocketAddr,
    principal: LocalPrincipal,
    binding: SessionBinding,
    policy: EgressPolicy,
    handshake_timeout: Duration,
    connect_timeout: Duration,
    relay_limits: RelayLimits,
    active_flows: Arc<AtomicUsize>,
    peak_flows: Arc<AtomicUsize>,
}

impl InternalSocks5Entry {
    /// Build an entry. The constructor intentionally takes its trusted parts as
    /// explicit arguments (bridge, destination, principal, binding, policy,
    /// timeouts, limits) so every caller makes them visible; the clippy count
    /// allow is scoped to this one trusted constructor only.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bridge: Arc<TcpRouterBridge>,
        allowed: SocketAddr,
        principal: LocalPrincipal,
        binding: SessionBinding,
        policy: EgressPolicy,
        handshake_timeout: Duration,
        connect_timeout: Duration,
        relay_limits: RelayLimits,
    ) -> Self {
        Self {
            bridge,
            allowed,
            principal,
            binding,
            policy,
            handshake_timeout,
            connect_timeout,
            relay_limits,
            active_flows: Arc::new(AtomicUsize::new(0)),
            peak_flows: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Currently open CONNECTs on this entry (test/observability; no I/O).
    pub fn active_flows(&self) -> usize {
        self.active_flows.load(Ordering::SeqCst)
    }

    /// Highest concurrent CONNECT count observed (test/observability).
    pub fn peak_flows(&self) -> usize {
        self.peak_flows.load(Ordering::SeqCst)
    }

    /// Serve one CONNECT on `app`. Success reply (0x00) is written only after
    /// the internal TCP connection is established; the existing bidirectional
    /// relay then runs with EOF propagated in both directions. Refusals reply
    /// 0x02 (not allowed/refused/declared mismatch/principal mismatch) or 0x01
    /// (internal failure) and return without opening a flow. UDP ASSOCIATE
    /// (0x03) and other CMD are answered 0x07; unsupported ATYP 0x08.
    pub async fn serve<S>(&self, app: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut app = app;
        let deadline = tokio::time::Instant::now() + self.handshake_timeout;
        if read_greeting(&mut app, deadline).await? != GreetingOutcome::Selected {
            // 0xFF already sent; no request is read and no flow is opened.
            return Ok(());
        }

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

        // Explicit IPv4 ATYP equal to the pre-declared address/port. No DNS
        // resolution and no fallback destination.
        let declared = target.atyp == 0x01
            && target
                .addr
                .parse::<Ipv4Addr>()
                .map(|ip| ip == self.allowed.ip())
                .unwrap_or(false);
        if !declared || target.port != self.allowed.port() {
            reply(&mut app, 0x02).await?;
            return Ok(());
        }
        // Local principal must be the binding's principal for this connection.
        if self.principal.as_str() != self.binding.principal {
            reply(&mut app, 0x02).await?;
            return Ok(());
        }

        self.active_flows.fetch_add(1, Ordering::SeqCst);
        self.peak_flows
            .fetch_max(self.active_flows.load(Ordering::SeqCst), Ordering::SeqCst);

        // Internal-only call boundary: the resolver is consulted directly, so a
        // Ok(None) (not internal) terminates here; there is no gateway argument
        // and therefore no external/NAT fallback path in this component.
        let ctx = ResolverContext {
            addr: self.allowed.ip().to_string(),
            port: self.allowed.port(),
            principal: self.binding.principal.clone(),
            session_id: self.binding.wstp_session_id,
            authz_generation: self.binding.authz_generation,
            policy: self.policy.clone(),
            binding: self.binding.clone(),
            deadline: std::time::Instant::now() + self.connect_timeout,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let resolver = InternalFlowResolver::new(Arc::clone(&self.bridge), self.allowed);
        let result = resolver.resolve(ctx).await;

        let upstream = match result {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                self.active_flows.fetch_sub(1, Ordering::SeqCst);
                reply(&mut app, 0x02).await?;
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.active_flows.fetch_sub(1, Ordering::SeqCst);
                reply(&mut app, 0x02).await?;
                return Ok(());
            }
            Err(_) => {
                self.active_flows.fetch_sub(1, Ordering::SeqCst);
                reply(&mut app, 0x01).await?;
                return Ok(());
            }
        };

        let relayed = match reply(&mut app, 0x00).await {
            Ok(()) => relay_bidirectional(app, upstream, self.relay_limits, 0).await,
            Err(e) => Err(e),
        };
        self.active_flows.fetch_sub(1, Ordering::SeqCst);
        relayed
    }

    /// Stop serving and release the owned bridge/reservation/IPAM through the
    /// existing bridge lifecycle. Consumes the entry; all served connections
    /// must have been joined first (the caller owns their tasks).
    pub async fn shutdown(self) -> Result<ShutdownReport, String> {
        let bridge = Arc::try_unwrap(self.bridge)
            .map_err(|_| "entry still has outstanding bridge Arc clones".to_string())?;
        Ok(bridge.shutdown().await)
    }
}
