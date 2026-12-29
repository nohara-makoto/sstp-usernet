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
use wstp_experimental::relay::{relay_bidirectional, EgressPolicy, RelayLimits};
use wstp_experimental::socks5::{
    read_greeting, read_request, reply, GreetingOutcome, Socks5Request,
};

use crate::tcp_bridge::{
    InternalFlowResolver, LocalBinding, LocalResolver, LocalResolverContext, ShutdownReport,
    TcpRouterBridge,
};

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

/// Bounded grace for one connection task during owner shutdown. Normal
/// connections are joined; a task that misses this bound is aborted and the
/// shutdown is reported as not clean (never silently successful).
const ENTRY_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Shared admission/closed state of an entry. All connection handles share it,
/// so the owner can stop new acceptance and count active flows consistently.
#[derive(Default)]
struct EntryShared {
    active: AtomicUsize,
    peak: AtomicUsize,
    closed: AtomicBool,
}

/// Outcome of [`InternalSocks5EntryOwner::shutdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryShutdownReport {
    pub tasks: usize,
    pub exited: usize,
    pub panicked: usize,
    pub timed_out_aborted: usize,
    pub bridge: ShutdownReport,
}

impl EntryShutdownReport {
    /// True only when every tracked task exited (normal or connection I/O
    /// completion) without panic/timeout and the bridge shutdown was clean.
    pub fn all_clean(&self) -> bool {
        self.panicked == 0 && self.timed_out_aborted == 0 && self.bridge.all_clean
    }
}

/// A trusted internal SOCKS5 CONNECT entry owner: reusable configuration plus
/// the bridge/reservation it serves, the admission limit, and the connection
/// tasks it tracks. The owner is the shutdown authority; [`InternalSocks5Entry`]
/// remains the per-connection handle (cloneable, serve-only).
///
/// One entry may serve many CONNECTs concurrently; each CONNECT gets its own
/// internal flow and relay. Stopping the owner stops new acceptance, joins its
/// tracked tasks within a bounded grace, then shuts the bridge down, which
/// releases the reservation/IPAM through the existing bridge ownership.
pub struct InternalSocks5EntryOwner {
    entry: InternalSocks5Entry,
    tasks: Vec<tokio::task::JoinHandle<io::Result<()>>>,
}

impl InternalSocks5EntryOwner {
    pub fn new(entry: InternalSocks5Entry) -> Self {
        Self {
            entry,
            tasks: Vec::new(),
        }
    }

    /// Spawn one connection and track it in the owner. The owner retains the
    /// task so `shutdown` can join it; new connections after `close`/`shutdown`
    /// start are refused by the entry (no flow, no reply).
    pub fn spawn<S>(&mut self, app: S)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let entry = self.entry.clone();
        let handle = tokio::spawn(async move { entry.serve(app).await });
        self.tasks.push(handle);
    }

    /// Stop new acceptance without joining/stopping tracked tasks yet.
    pub fn close(&self) {
        self.entry.close();
    }

    /// Currently open CONNECTs tracked by the owner (observability).
    pub fn active_flows(&self) -> usize {
        self.entry.active_flows()
    }

    /// Highest concurrent CONNECT count observed by the owner.
    pub fn peak_flows(&self) -> usize {
        self.entry.peak_flows()
    }

    /// Stop new acceptance, join all tracked tasks within
    /// [`ENTRY_SHUTDOWN_GRACE`], then release the bridge/reservation/IPAM.
    /// A task that misses the grace is aborted and counted, and the result is
    /// not clean. Consumes the owner (it is the shutdown authority).
    pub async fn shutdown(mut self) -> Result<EntryShutdownReport, String> {
        self.entry.close();
        let task_count = self.tasks.len();
        let deadline = tokio::time::Instant::now() + ENTRY_SHUTDOWN_GRACE;
        let mut exited = 0usize;
        let mut panicked = 0usize;
        let mut timed_out = 0usize;
        let tasks = std::mem::take(&mut self.tasks);
        let mut pending = tasks;
        while let Some(mut handle) = pending.pop() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                handle.abort();
                let _ = handle.await;
                timed_out += 1;
                continue;
            }
            match tokio::time::timeout(remaining, &mut handle).await {
                Ok(Ok(Ok(()))) => exited += 1,
                // A connection task ending with an I/O error is a normal task
                // completion for shutdown accounting (the connection itself is
                // closed); it is not a panic or an admission failure.
                Ok(Ok(Err(_))) => exited += 1,
                Ok(Err(_)) => panicked += 1,
                Err(_) => {
                    handle.abort();
                    let _ = handle.await;
                    timed_out += 1;
                }
            }
        }
        debug_assert_eq!(exited + panicked + timed_out, task_count);
        let bridge = self.entry.shutdown().await?;
        Ok(EntryShutdownReport {
            tasks: task_count,
            exited,
            panicked,
            timed_out_aborted: timed_out,
            bridge,
        })
    }
}

/// A trusted internal SOCKS5 CONNECT connection handle.
///
/// Cloneable for per-connection serving; it is not the shutdown authority (use
/// [`InternalSocks5EntryOwner`]). The handle shares admission/closed state with
/// the owner, so closing the owner also stops new accepts on existing handles.
#[derive(Clone)]
pub struct InternalSocks5Entry {
    bridge: Arc<TcpRouterBridge>,
    allowed: SocketAddr,
    principal: LocalPrincipal,
    binding: LocalBinding,
    policy: EgressPolicy,
    handshake_timeout: Duration,
    connect_timeout: Duration,
    relay_limits: RelayLimits,
    /// Finite admission cap, never larger than the bridge/TcpStack cap.
    max_flows: usize,
    shared: Arc<EntryShared>,
}

impl InternalSocks5Entry {
    /// Build an entry. The constructor intentionally takes its trusted parts as
    /// explicit arguments (bridge, destination, principal, binding, policy,
    /// timeouts, limits) so every caller makes them visible; the clippy count
    /// allow is scoped to this one trusted constructor only. The default
    /// admission limit is the bridge's TcpStack max_flows (finite and already
    /// enforced by the stack); use [`Self::with_max_flows`] for a smaller cap.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bridge: Arc<TcpRouterBridge>,
        allowed: SocketAddr,
        principal: LocalPrincipal,
        binding: LocalBinding,
        policy: EgressPolicy,
        handshake_timeout: Duration,
        connect_timeout: Duration,
        relay_limits: RelayLimits,
    ) -> Self {
        let max_flows = bridge.max_flows();
        Self {
            bridge,
            allowed,
            principal,
            binding,
            policy,
            handshake_timeout,
            connect_timeout,
            relay_limits,
            max_flows,
            shared: Arc::new(EntryShared::default()),
        }
    }

    /// Set a smaller explicit admission cap (1..=bridge TcpStack cap).
    /// The cap is checked before a CONNECT starts an internal flow.
    pub fn with_max_flows(mut self, max_flows: usize) -> Self {
        assert!(
            max_flows > 0 && max_flows <= self.max_flows,
            "entry max_flows must be in 1..=bridge max_flows"
        );
        self.max_flows = max_flows;
        self
    }

    /// Stop accepting new CONNECTs. In-flight connection tasks are not killed
    /// here; the owner shutdown joins them and then releases the bridge.
    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
    }

    fn try_acquire(&self) -> bool {
        let mut current = self.shared.active.load(Ordering::SeqCst);
        loop {
            if self.shared.closed.load(Ordering::SeqCst) || current >= self.max_flows {
                return false;
            }
            match self.shared.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    self.shared.peak.fetch_max(current + 1, Ordering::SeqCst);
                    return true;
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Currently open CONNECTs on this entry (test/observability; no I/O).
    pub fn active_flows(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Highest concurrent CONNECT count observed (test/observability).
    pub fn peak_flows(&self) -> usize {
        self.shared.peak.load(Ordering::SeqCst)
    }
}

/// Releases an admission slot on every exit path (including panic/unwind).
struct FlowGuard<'a>(&'a InternalSocks5Entry);

impl Drop for FlowGuard<'_> {
    fn drop(&mut self) {
        self.0.shared.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl InternalSocks5Entry {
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
        if self.shared.closed.load(Ordering::SeqCst) {
            // Stopped: close without reading a request or opening a flow.
            return Ok(());
        }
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

        // Finite admission, checked before starting the internal connection. The
        // CAS loop makes the cap hold under concurrent CONNECTs; on refusal the
        // SOCKS5 reply is 0x05 (ruleset) and no flow is opened.
        if !self.try_acquire() {
            reply(&mut app, 0x05).await?;
            return Ok(());
        }
        let _flow_guard = FlowGuard(self);

        // Internal-only call boundary: the dedicated local resolver
        // (`LocalResolver::resolve_local`) is consulted directly. It has no
        // gateway/external argument and never returns Ok(None) with a fallback,
        // so a non-internal/unassigned destination terminates here.
        let ctx = LocalResolverContext {
            addr: self.allowed.ip().to_string(),
            port: self.allowed.port(),
            binding: self.binding.clone(),
            policy: self.policy.clone(),
            deadline: std::time::Instant::now() + self.connect_timeout,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let resolver = InternalFlowResolver::new(Arc::clone(&self.bridge), self.allowed);
        let result = resolver.resolve_local(ctx).await;

        let upstream = match result {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                reply(&mut app, 0x02).await?;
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
        };

        let relayed = match reply(&mut app, 0x00).await {
            Ok(()) => relay_bidirectional(app, upstream, self.relay_limits, 0).await,
            Err(e) => Err(e),
        };
        // _flow_guard releases the admission slot on every return path.
        relayed
    }

    /// Stop serving and release the owned bridge/reservation/IPAM through the
    /// existing bridge lifecycle. Crate-internal low-level compatibility path:
    /// consumes one entry handle and requires that no other entry clone/task
    /// still holds the bridge (the caller has joined all connection tasks). The
    /// owned shutdown authority is [`InternalSocks5EntryOwner`], which closes new
    /// acceptance, joins tracked tasks, then releases the bridge; this does not
    /// join tasks and is not the public shutdown entry point.
    pub(crate) async fn shutdown(self) -> Result<ShutdownReport, String> {
        self.close();
        let bridge = Arc::try_unwrap(self.bridge)
            .map_err(|_| "entry still has outstanding bridge Arc clones".to_string())?;
        Ok(bridge.shutdown().await)
    }
}
