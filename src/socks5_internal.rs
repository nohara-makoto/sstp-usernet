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
use tokio::task::JoinSet;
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
    /// Total tasks spawned by the owner (monotonic, includes completed ones).
    pub spawned: usize,
    /// Tasks still tracked when shutdown started, after completed tasks were
    /// reaped (i.e. genuinely outstanding at that point).
    pub tracked_at_shutdown: usize,
    pub exited: usize,
    pub panicked: usize,
    pub timed_out_aborted: usize,
    pub bridge: ShutdownReport,
}

impl EntryShutdownReport {
    /// True only when every spawned task exited (normal or connection I/O
    /// completion) without panic/timeout, all tracked work was reaped, and the
    /// bridge shutdown was clean.
    pub fn all_clean(&self) -> bool {
        self.panicked == 0
            && self.timed_out_aborted == 0
            && self.exited == self.spawned
            && self.bridge.all_clean
    }
}

/// A trusted internal SOCKS5 CONNECT entry owner: reusable configuration plus
/// the bridge/reservation it serves, the admission/task limits, and the
/// connection tasks it tracks. The owner is the shutdown authority;
/// [`InternalSocks5Entry`] remains the per-connection handle (cloneable,
/// serve-only).
///
/// One entry may serve many CONNECTs concurrently; each CONNECT gets its own
/// internal flow and relay. Stopping the owner stops new acceptance, joins its
/// tracked tasks within a bounded grace, then shuts the bridge down, which
/// releases the reservation/IPAM through the existing bridge ownership.
///
/// Task accounting is finite before admission: the owner tracks a fixed budget
/// of `max_flows + 1` tasks (one extra slot for an in-flight handshake or a
/// connection that will be refused at the admission cap). Completed tasks are
/// reaped opportunistically on every spawn and on shutdown, so repeated
/// connect/terminate cycles do not accumulate tracked handles. Admission itself
/// stays inside the per-connection task and keeps the SOCKS5 0x05 refusal for
/// an over-cap CONNECT; the task budget only bounds how many such handshakes
/// can be outstanding.
pub struct InternalSocks5EntryOwner {
    entry: InternalSocks5Entry,
    tasks: JoinSet<io::Result<()>>,
    spawned: usize,
    exited: usize,
    panicked: usize,
}

impl InternalSocks5EntryOwner {
    pub fn new(entry: InternalSocks5Entry) -> Self {
        Self {
            entry,
            tasks: JoinSet::new(),
            spawned: 0,
            exited: 0,
            panicked: 0,
        }
    }

    /// Spawn one connection and track it in the owner. The owner retains the
    /// task so `shutdown` can join it; new connections after `close`/`shutdown`
    /// start are refused by the entry (no flow, no reply).
    ///
    /// Returns an error instead of spawning when the fixed task budget is
    /// exhausted or the owner is closed; the caller must close the application
    /// stream in that case (no CONNECT/reply is produced).
    pub fn spawn<S>(&mut self, app: S) -> Result<(), EntrySpawnError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        // Reap completed tasks before allocating a new one so the tracked
        // count cannot grow past the fixed budget across repeated cycles.
        self.reap_completed();
        if self.entry.is_closed() {
            return Err(EntrySpawnError::Closed);
        }
        if self.tasks.len() >= self.entry.max_task_slots() {
            return Err(EntrySpawnError::AtLimit);
        }
        let entry = self.entry.clone();
        self.tasks.spawn(async move { entry.serve(app).await });
        self.spawned += 1;
        Ok(())
    }

    /// Remove completed tasks from tracking and count them. Safe to call
    /// between connections; bounded (never waits).
    pub fn reap_completed(&mut self) {
        while let Some(res) = self.tasks.try_join_next() {
            match res {
                Ok(Ok(())) | Ok(Err(_)) => self.exited += 1,
                Err(_) => self.panicked += 1,
            }
        }
    }

    /// Currently open CONNECTs tracked by the owner (observability).
    pub fn active_flows(&self) -> usize {
        self.entry.active_flows()
    }

    /// Highest concurrent CONNECT count observed by the owner.
    pub fn peak_flows(&self) -> usize {
        self.entry.peak_flows()
    }

    /// Tasks currently tracked (running or completed-but-not-yet-reaped).
    pub fn tracked_tasks(&self) -> usize {
        self.tasks.len()
    }

    /// Total tasks spawned (monotonic, includes completed tasks).
    pub fn spawned_tasks(&self) -> usize {
        self.spawned
    }

    /// Tasks that exited (normally or with an I/O error) before shutdown.
    pub fn completed_tasks(&self) -> usize {
        self.exited
    }

    /// Stop new acceptance without joining/stopping tracked tasks yet.
    pub fn close(&self) {
        self.entry.close();
    }

    /// Stop new acceptance, reap completed tasks, join the rest within
    /// [`ENTRY_SHUTDOWN_GRACE`], then release the bridge/reservation/IPAM.
    /// A task that misses the grace is aborted and counted, and the result is
    /// not clean. Consumes the owner (it is the shutdown authority).
    pub async fn shutdown(mut self) -> Result<EntryShutdownReport, String> {
        self.entry.close();
        self.reap_completed();
        let tracked_at_shutdown = self.tasks.len();
        let total_spawned = self.spawned;
        let deadline = tokio::time::Instant::now() + ENTRY_SHUTDOWN_GRACE;
        let mut exited = self.exited;
        let mut panicked = self.panicked;
        let mut timed_out = 0usize;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, self.tasks.join_next()).await {
                Ok(Some(Ok(Ok(())) | Ok(Err(_)))) => exited += 1,
                Ok(Some(Err(_))) => panicked += 1,
                Ok(None) => break,
                Err(_) => break, // grace expired: abort the remainder below
            }
        }

        // Abort anything still tracked, then drain. A task that completed
        // during the abort window is counted as exited, never as a timeout.
        self.tasks.abort_all();
        while let Some(res) = self.tasks.try_join_next() {
            match res {
                Ok(Ok(())) | Ok(Err(_)) => exited += 1,
                Err(e) if e.is_cancelled() => timed_out += 1,
                Err(_) => panicked += 1,
            }
        }
        debug_assert_eq!(exited + panicked + timed_out, total_spawned);
        let bridge = self.entry.shutdown().await?;
        Ok(EntryShutdownReport {
            spawned: total_spawned,
            tracked_at_shutdown,
            exited,
            panicked,
            timed_out_aborted: timed_out,
            bridge,
        })
    }
}

/// Why an owner refused to spawn a connection task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntrySpawnError {
    /// The owner was closed/shut down; no task was created.
    Closed,
    /// The fixed task budget (max_flows + 1) is exhausted.
    AtLimit,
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
    /// Finite admission cap, fixed at construction and never larger than the
    /// bridge/TcpStack cap. Every clone sees the same value; there is no
    /// post-construction per-clone change.
    max_flows: usize,
    shared: Arc<EntryShared>,
}

impl InternalSocks5Entry {
    /// Build an entry with the bridge's TcpStack cap as the admission limit.
    /// The constructor intentionally takes its trusted parts as explicit
    /// arguments (bridge, destination, principal, binding, policy, timeouts,
    /// limits) so every caller makes them visible; the clippy count allow is
    /// scoped to this one trusted constructor only.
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
        Self::new_with_limits(
            bridge,
            allowed,
            principal,
            binding,
            policy,
            handshake_timeout,
            connect_timeout,
            relay_limits,
            max_flows,
        )
    }

    /// Build an entry with an explicit finite admission cap
    /// (1..=bridge TcpStack cap). The cap is fixed here and copied identically
    /// by every clone; use this instead of mutating a clone after construction.
    #[allow(clippy::too_many_arguments)]
    pub fn new_limited(
        bridge: Arc<TcpRouterBridge>,
        allowed: SocketAddr,
        principal: LocalPrincipal,
        binding: LocalBinding,
        policy: EgressPolicy,
        handshake_timeout: Duration,
        connect_timeout: Duration,
        relay_limits: RelayLimits,
        max_flows: usize,
    ) -> Self {
        assert!(
            max_flows > 0 && max_flows <= bridge.max_flows(),
            "entry max_flows must be in 1..=bridge max_flows"
        );
        Self::new_with_limits(
            bridge,
            allowed,
            principal,
            binding,
            policy,
            handshake_timeout,
            connect_timeout,
            relay_limits,
            max_flows,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_limits(
        bridge: Arc<TcpRouterBridge>,
        allowed: SocketAddr,
        principal: LocalPrincipal,
        binding: LocalBinding,
        policy: EgressPolicy,
        handshake_timeout: Duration,
        connect_timeout: Duration,
        relay_limits: RelayLimits,
        max_flows: usize,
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
            max_flows,
            shared: Arc::new(EntryShared::default()),
        }
    }

    /// Fixed task budget: admission cap plus one slot for an in-flight
    /// handshake or a connection that will be refused at the cap. Bounds
    /// tracked tasks before admission.
    pub fn max_task_slots(&self) -> usize {
        self.max_flows.saturating_add(1)
    }

    /// True once new acceptance has been stopped.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// Stop accepting new CONNECTs. In-flight connection tasks are not killed
    /// here; the owner shutdown joins them and then releases the bridge.
    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
    }
}

/// Admission slot for one connection. Owned from before the connection task
/// is spawned (or from the start of a standalone `serve`) until the task ends,
/// including the handshake and relay, so the cap cannot drift between checks.
struct AdmissionPermit {
    shared: Arc<EntryShared>,
}

impl AdmissionPermit {
    fn try_acquire(shared: &Arc<EntryShared>, max_flows: usize) -> Option<Self> {
        let mut current = shared.active.load(Ordering::SeqCst);
        loop {
            if shared.closed.load(Ordering::SeqCst) || current >= max_flows {
                return None;
            }
            match shared.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    shared.peak.fetch_max(current + 1, Ordering::SeqCst);
                    return Some(Self {
                        shared: Arc::clone(shared),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for AdmissionPermit {
    fn drop(&mut self) {
        self.shared.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl InternalSocks5Entry {
    /// Currently open CONNECTs on this entry (test/observability; no I/O).
    pub fn active_flows(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Highest concurrent CONNECT count observed (test/observability).
    pub fn peak_flows(&self) -> usize {
        self.shared.peak.load(Ordering::SeqCst)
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
        // SOCKS5 reply is 0x05 (ruleset) and no flow is opened. The permit is
        // held for the whole task (handshake + relay) and dropped on every exit.
        let Some(_permit) = AdmissionPermit::try_acquire(&self.shared, self.max_flows) else {
            reply(&mut app, 0x05).await?;
            return Ok(());
        };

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
