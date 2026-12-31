//! U3 unit33/34/37: trusted internal SOCKS5 CONNECT entry (post-auth, component only).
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
//! is one of the pre-declared internal destinations, resolve it through the
//! existing `InternalFlowResolver` (bridge-owned reservation binding + already-
//! approved policy), then reply 0x00 *after* the internal connection is
//! established and relay with the existing bidirectional relay (EOF propagated
//! in both directions). Every refusal fails closed with 0x01/0x02/0x07/0x08 and
//! leaves no flow behind.
//!
//! Identity/issuance limitation (unit34): the local principal is a caller-supplied
//! trusted record and must equal the binding's principal; the component does not
//! mint WSTP sessions, PPP readiness, or reservation ownership, and does not
//! claim independent authorization. The real local-principal -> reservation
//! issuance/lifetime contract is NOT implemented (see evidence doc); a memory
//! fixture only shows correct operation with trusted parts. `serve` must not be
//! exposed as a product listener until that contract exists.
//!
//! Multi-destination owner (unit37): one owner/reservation/principal/binding and
//! one fixed admission cap can serve a fixed list of explicit IPv4 destinations.
//! The task budget and cap are shared across the destinations; the single-
//! destination [`InternalSocks5Entry`] API is preserved. This remains a component
//! with no listener/serve wiring and no new authorization/issuance path.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use wstp_experimental::relay::{relay_bidirectional, EgressPolicy, RelayLimits};
use wstp_experimental::socks5::{
    read_greeting, read_request, reply, GreetingOutcome, Socks5Request, Socks5Target,
};

use crate::common_owner::{
    CommonOwnerConfig, CommonOwnerResolver, CommonOwnerShutdown, InternalCommonOwner,
};
use crate::router::Router;
use crate::session::{Reservation, SessionGate};
use crate::tcp_bridge::{
    InternalFlowResolver, LocalBinding, LocalResolver, LocalResolverContext, ShutdownReport,
    TcpRouterBridge,
};
#[cfg(test)]
use crate::udp_owner::InternalUdpOwnerReceiver;
use crate::udp_owner::{
    validate_allowed_destinations, InternalUdpOwnerHandle, InternalUdpOwnerSender,
    UdpOwnerAssocShutdown,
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

/// Injected trusted datagram transport for SOCKS5 UDP ASSOCIATE (unit42).
///
/// The transport is explicitly supplied by the caller (memory fixture today;
/// a real loopback/UDP transport later). Its `server_addr` is the BND returned
/// by UDP ASSOCIATE and must not be mistaken for a production UDP listener.
/// The relay never opens a socket itself; it only sends/receives frames through
/// this object and uses the common owner's existing UDP associations for data.
pub trait UdpAssociateTransportFactory: Send + Sync + 'static {
    fn create(&self) -> Box<dyn UdpAssociateTransport>;
    /// Real client-facing transports: bind/connect the UDP socket for the
    /// accepted TCP peer and the client's UDP endpoint (the ASSOCIATE
    /// request source). The default keeps the existing per-control transport
    /// so memory/test factories and the trusted in-memory contract are
    /// unchanged; a real adapter overrides this and must not learn endpoints.
    fn create_for(
        &self,
        _client_peer: SocketAddr,
        _udp_endpoint: SocketAddr,
    ) -> Box<dyn UdpAssociateTransport> {
        let _ = (_client_peer, _udp_endpoint);
        self.create()
    }
}

pub trait UdpAssociateTransport: Send + 'static {
    /// Test/proxy UDP relay address returned as BND in the ASSOCIATE reply.
    fn server_addr(&self) -> SocketAddr;
    /// Send one SOCKS5 UDP relay reply frame to the client's UDP endpoint.
    fn send_reply(
        &mut self,
        frame: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>>;
    /// Receive one client SOCKS5 UDP relay frame.
    fn recv_request(&mut self) -> Pin<Box<dyn Future<Output = io::Result<Vec<u8>>> + Send + '_>>;
}

#[derive(Clone)]
pub struct UdpAssociateSupport {
    factory: Arc<dyn UdpAssociateTransportFactory>,
    event_cap: usize,
    #[cfg(test)]
    close_seam: Option<Arc<UdpCloseSeam>>,
}

impl UdpAssociateSupport {
    pub fn new(factory: Arc<dyn UdpAssociateTransportFactory>) -> Self {
        Self {
            factory,
            event_cap: UDP_FLOW_EVENT_CAP,
            #[cfg(test)]
            close_seam: None,
        }
    }

    /// Test seam: shrink the shared event channel so a fixture can hold
    /// undelivered replies and exercise shutdown with a full queue. Production
    /// keeps the fixed 64 capacity.
    #[cfg(test)]
    pub fn with_event_cap(mut self, cap: usize) -> Self {
        self.event_cap = cap.max(1);
        self
    }

    /// Test seam: allow a fixture to close one UDP flow (normal association
    /// teardown) while the control stays open. Production never sets it.
    #[cfg(test)]
    pub(crate) fn with_close_seam(mut self, seam: Arc<UdpCloseSeam>) -> Self {
        self.close_seam = Some(seam);
        self
    }
}

/// Test-only seam to close one UDP ASSOCIATE flow (association teardown)
/// while the control stays open, exercising normal exit/reap accounting.
#[cfg(test)]
pub(crate) struct UdpCloseSeam {
    tx: mpsc::Sender<SocketAddr>,
    rx: tokio::sync::Mutex<Option<mpsc::Receiver<SocketAddr>>>,
}

#[cfg(test)]
impl UdpCloseSeam {
    pub(crate) fn new() -> (Arc<Self>, mpsc::Sender<SocketAddr>) {
        let (tx, rx) = mpsc::channel::<SocketAddr>(8);
        let seam = Arc::new(Self {
            tx: tx.clone(),
            rx: tokio::sync::Mutex::new(Some(rx)),
        });
        (seam, tx)
    }

    async fn take_rx(&self) -> Option<mpsc::Receiver<SocketAddr>> {
        self.rx.lock().await.take()
    }

    pub(crate) fn close(&self, dst: SocketAddr) {
        let _ = self.tx.try_send(dst);
    }
}

/// Bounded grace for one connection task during owner shutdown. Normal
/// connections are joined; a task that misses this bound is aborted and the
/// shutdown is reported as not clean (never silently successful).
const ENTRY_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Bounded wait after aborting unjoined shutdown tasks. The normal 5 s grace
/// above is unchanged; this only covers observing cancellations/aborts before
/// the bridge is released. If it expires, the bridge/reservation is NOT
/// released and shutdown returns an error (fail closed).
const ENTRY_ABORT_DRAIN_GRACE: Duration = Duration::from_secs(5);

/// Why an owner refused to spawn a connection task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntrySpawnError {
    /// The owner was closed/shut down; no task was created.
    Closed,
    /// The fixed task budget (max_flows + 1) is exhausted.
    AtLimit,
}

/// Per-task outcome accounting for an owner. `completed_ok` and `io_errors`
/// are kept separate so a report can state whether tasks finished normally or
/// ended with an I/O error, and whether that is resource reclamation or
/// communication success (`EntryShutdownReport::all_clean` / `all_ok`).
#[derive(Debug, Clone, Copy, Default)]
struct TaskCounts {
    spawned: usize,
    tracked_at_shutdown: usize,
    completed_ok: usize,
    io_errors: usize,
    panicked: usize,
    timed_out_aborted: usize,
}

impl TaskCounts {
    fn exited(&self) -> usize {
        self.completed_ok + self.io_errors + self.panicked + self.timed_out_aborted
    }
}

/// Fixed JoinSet and counters owned by an entry owner. Completed tasks are
/// reaped opportunistically; shutdown joins within a grace, aborts only what
/// remains, and then waits for the cancellations before releasing the bridge.
struct TaskTracker {
    tasks: JoinSet<io::Result<()>>,
    spawned: usize,
    completed_ok: usize,
    io_errors: usize,
    panicked: usize,
}

impl TaskTracker {
    fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            spawned: 0,
            completed_ok: 0,
            io_errors: 0,
            panicked: 0,
        }
    }

    /// Remove completed tasks from tracking and count them. Safe to call
    /// between connections; bounded (never waits).
    fn reap_completed(&mut self) {
        while let Some(res) = self.tasks.try_join_next() {
            match res {
                Ok(Ok(())) => self.completed_ok += 1,
                Ok(Err(_)) => self.io_errors += 1,
                Err(_) => self.panicked += 1,
            }
        }
    }

    /// Reap completed tasks, then spawn one tracked task if the fixed budget
    /// allows. The budget is `max_flows + 1` (one extra slot for a transient
    /// handshake/refusal), not the data-flow cap.
    fn try_spawn<F>(&mut self, max_slots: usize, task: F) -> Result<(), EntrySpawnError>
    where
        F: Future<Output = io::Result<()>> + Send + 'static,
    {
        self.reap_completed();
        if self.tasks.len() >= max_slots {
            return Err(EntrySpawnError::AtLimit);
        }
        self.tasks.spawn(task);
        self.spawned += 1;
        Ok(())
    }

    fn tracked(&self) -> usize {
        self.tasks.len()
    }

    fn spawned(&self) -> usize {
        self.spawned
    }

    /// Total tasks that exited (normally, with an I/O error, panicked, or were
    /// cancelled/aborted).
    fn exited(&self) -> usize {
        self.completed_ok + self.io_errors + self.panicked
    }

    /// Stop tracking, join within `grace`, and only if anything remains abort
    /// it and wait for the cancellations to be observed. Returns the counts and
    /// the number genuinely outstanding when shutdown started (after reap).
    ///
    /// If the abort drain expires, returns Err without releasing the bridge:
    /// the caller must not treat unjoined work as reclaimed. The bridge/reservation
    /// release is the owner's next step and is skipped on this error.
    async fn shutdown(mut self, grace: Duration) -> Result<(TaskCounts, usize), String> {
        self.reap_completed();
        let tracked_at_shutdown = self.tasks.len();
        let total = self.spawned;
        let deadline = tokio::time::Instant::now() + grace;
        let mut counts = TaskCounts {
            spawned: total,
            tracked_at_shutdown,
            completed_ok: self.completed_ok,
            io_errors: self.io_errors,
            panicked: self.panicked,
            timed_out_aborted: 0,
        };

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, self.tasks.join_next()).await {
                Ok(Some(Ok(Ok(())))) => counts.completed_ok += 1,
                Ok(Some(Ok(Err(_)))) => counts.io_errors += 1,
                Ok(Some(Err(e))) if e.is_cancelled() => counts.timed_out_aborted += 1,
                Ok(Some(Err(_))) => counts.panicked += 1,
                Ok(None) => break,
                Err(_) => break, // grace expired: abort the remainder below
            }
        }

        if counts.exited() < total {
            // Abort anything still tracked, then wait for the JoinSet to drain.
            // Aborting does not by itself guarantee the tasks have been
            // observed as cancelled; bridge shutdown would otherwise race them.
            self.tasks.abort_all();
            let drain_deadline = tokio::time::Instant::now() + ENTRY_ABORT_DRAIN_GRACE;
            loop {
                let remaining =
                    drain_deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(
                        "shutdown aborted tasks but did not join them before the drain deadline; \
                         bridge/reservation not released"
                            .into(),
                    );
                }
                match tokio::time::timeout(remaining, self.tasks.join_next()).await {
                    Ok(Some(Ok(Ok(())))) => counts.completed_ok += 1,
                    Ok(Some(Ok(Err(_)))) => counts.io_errors += 1,
                    Ok(Some(Err(e))) if e.is_cancelled() => counts.timed_out_aborted += 1,
                    Ok(Some(Err(_))) => counts.panicked += 1,
                    Ok(None) => break,
                    Err(_) => {
                        return Err(
                            "shutdown abort drain expired before all tasks were joined; \
                             bridge/reservation not released"
                                .into(),
                        )
                    }
                }
            }
        }

        debug_assert_eq!(counts.exited(), total);
        Ok((counts, tracked_at_shutdown))
    }
}

/// Outcome of [`InternalSocks5EntryOwner::shutdown`] (and the multi-destination
/// owner with the same shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryShutdownReport {
    /// Total tasks spawned by the owner (monotonic, includes completed ones).
    pub spawned: usize,
    /// Tasks still tracked when shutdown started, after completed tasks were
    /// reaped (i.e. genuinely outstanding at that point).
    pub tracked_at_shutdown: usize,
    /// Tasks that returned `Ok(())` (normal completion, including a clean
    /// relay/EOF end).
    pub completed_ok: usize,
    /// Tasks that returned `Err` (connection I/O error) but were not panics or
    /// aborts.
    pub io_errors: usize,
    pub panicked: usize,
    pub timed_out_aborted: usize,
    /// Total tasks that exited (`completed_ok + io_errors + panicked +
    /// timed_out_aborted`); kept as the total for existing callers/tests.
    pub exited: usize,
    pub bridge: ShutdownReport,
}

impl EntryShutdownReport {
    /// Resource-reclamation clean: every spawned task has exited (normally or
    /// with an I/O error), nothing panicked or was aborted, and the bridge
    /// shutdown was clean. This does NOT imply every CONNECT succeeded; use
    /// [`Self::all_ok`] when communication success is required.
    pub fn all_clean(&self) -> bool {
        self.panicked == 0
            && self.timed_out_aborted == 0
            && self.exited == self.spawned
            && self.completed_ok + self.io_errors == self.exited
            && self.bridge.all_clean
    }

    /// Clean and successful: [`Self::all_clean`] and no task ended with an I/O
    /// error, i.e. every spawned connection task returned `Ok`.
    pub fn all_ok(&self) -> bool {
        self.all_clean() && self.io_errors == 0
    }

    fn from_counts(counts: TaskCounts, bridge: ShutdownReport) -> Self {
        Self {
            spawned: counts.spawned,
            tracked_at_shutdown: counts.tracked_at_shutdown,
            completed_ok: counts.completed_ok,
            io_errors: counts.io_errors,
            panicked: counts.panicked,
            timed_out_aborted: counts.timed_out_aborted,
            exited: counts.exited(),
            bridge,
        }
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
/// tracked tasks within a bounded grace (aborting and draining only what
/// remains), then shuts the bridge down, which releases the reservation/IPAM
/// through the existing bridge ownership.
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
    tracker: TaskTracker,
}

impl InternalSocks5EntryOwner {
    pub fn new(entry: InternalSocks5Entry) -> Self {
        Self {
            entry,
            tracker: TaskTracker::new(),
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
        if self.entry.is_closed() {
            return Err(EntrySpawnError::Closed);
        }
        let entry = self.entry.clone();
        let max_slots = self.entry.max_task_slots();
        self.tracker
            .try_spawn(max_slots, async move { entry.serve(app).await })
    }

    /// Remove completed tasks from tracking and count them. Safe to call
    /// between connections; bounded (never waits).
    pub fn reap_completed(&mut self) {
        self.tracker.reap_completed();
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
        self.tracker.tracked()
    }

    /// Total tasks spawned (monotonic, includes completed tasks).
    pub fn spawned_tasks(&self) -> usize {
        self.tracker.spawned()
    }

    /// Tasks that exited (normally or with an I/O error) before shutdown.
    pub fn completed_tasks(&self) -> usize {
        self.tracker.exited()
    }

    /// Stop accepting new connections without joining/stopping tracked tasks yet.
    pub fn close(&self) {
        self.entry.close();
    }

    /// Stop new acceptance, reap completed tasks, join the rest within
    /// [`ENTRY_SHUTDOWN_GRACE`], abort/drain only any remainder, then release
    /// the bridge/reservation/IPAM. A task that misses the grace is aborted and
    /// counted; if the abort drain expires, the bridge/reservation is not
    /// released and an error is returned (fail closed). Consumes the owner (it
    /// is the shutdown authority).
    pub async fn shutdown(self) -> Result<EntryShutdownReport, String> {
        // Join/abort tracked tasks before closing the entry: closing first can
        // let an in-flight task observe `closed` and return a clean Ok before
        // its real termination is observed, hiding an I/O error or leak in the
        // accounting. The owner is consumed here, so no new spawns can arrive.
        let (counts, _tracked_at_shutdown) = self.tracker.shutdown(ENTRY_SHUTDOWN_GRACE).await?;
        self.entry.close();
        let bridge = self.entry.shutdown().await?;
        Ok(EntryShutdownReport::from_counts(counts, bridge))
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
    /// Finite admission cap, fixed at construction and never larger than the
    /// bridge/TcpStack cap. Every clone sees the same value; there is no
    /// post-construction per-clone change.
    max_flows: usize,
    shared: Arc<EntryShared>,
}

/// Shared admission/closed state of an entry. All connection handles share it,
/// so the owner can stop new acceptance and count active flows consistently.
#[derive(Default)]
struct EntryShared {
    active: AtomicUsize,
    peak: AtomicUsize,
    closed: AtomicBool,
}

/// Builds the per-destination resolver for the bridge-backed entry. The
/// bridge is captured once; each CONNECT gets a resolver bound to its
/// pre-declared destination (the existing internal check path).
type ResolverFactory = dyn Fn(SocketAddr) -> Arc<dyn LocalResolver + Send + Sync> + Send + Sync;
type ResolverFactoryHandle = Arc<ResolverFactory>;

fn bridge_resolver_factory(bridge: Arc<TcpRouterBridge>) -> ResolverFactoryHandle {
    Arc::new(move |allowed| Arc::new(InternalFlowResolver::new(Arc::clone(&bridge), allowed)))
}

/// Builds the per-destination resolver for the common-owner adapter. Each
/// CONNECT gets a resolver bound to the same owner (one reservation/stack) and
/// its pre-declared destination; the resolver re-checks the binding/policy
/// before opening the flow.
fn common_resolver_factory(owner: Arc<InternalCommonOwner>) -> ResolverFactoryHandle {
    Arc::new(move |allowed| Arc::new(CommonOwnerResolver::new(Arc::clone(&owner), allowed)))
}

/// The immutable serve context shared by the single-destination and multi-
/// destination paths. It contains no I/O and is cheap to clone per task.
struct ServeContext {
    resolver_for: ResolverFactoryHandle,
    principal: LocalPrincipal,
    binding: LocalBinding,
    policy: EgressPolicy,
    handshake_timeout: Duration,
    connect_timeout: Duration,
    relay_limits: RelayLimits,
    max_flows: usize,
    shared: Arc<EntryShared>,
    /// unit42: common owner and injected UDP ASSOCIATE transport, present only
    /// on the common-owner adapter configured with UDP ASSOCIATE support.
    common_owner: Option<Arc<InternalCommonOwner>>,
    udp_associate: Option<UdpAssociateSupport>,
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

    fn context(&self) -> ServeContext {
        ServeContext {
            resolver_for: bridge_resolver_factory(Arc::clone(&self.bridge)),
            principal: self.principal.clone(),
            binding: self.binding.clone(),
            policy: self.policy.clone(),
            handshake_timeout: self.handshake_timeout,
            connect_timeout: self.connect_timeout,
            relay_limits: self.relay_limits,
            max_flows: self.max_flows,
            shared: Arc::clone(&self.shared),
            common_owner: None,
            udp_associate: None,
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

/// Admission slot for one connection. Acquired after the SOCKS5 greeting/request
/// and the destination/principal checks, immediately before the internal
/// connection; it is held through the internal connect and relay and dropped on
/// every exit. The pre-admission greeting/request does not hold the cap (and the
/// owner's extra task slot bounds an in-flight handshake).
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

/// Serve one CONNECT whose target is one of `allowed`. The greeting/request is
/// read from `app`; only an explicit IPv4 CONNECT matching a pre-declared
/// address/port is admitted. The existing resolver/relay path is used unchanged;
/// there is no DNS, external route, NAT/GW fallback, or new authorization.
async fn serve_allowed_list<S>(
    mut app: S,
    allowed: &[SocketAddr],
    ctx: &ServeContext,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if ctx.shared.closed.load(Ordering::SeqCst) {
        // Stopped: close without reading a request or opening a flow.
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + ctx.handshake_timeout;
    if read_greeting(&mut app, deadline).await? != GreetingOutcome::Selected {
        // 0xFF already sent; no request is read and no flow is opened.
        return Ok(());
    }

    let target = match read_request(&mut app, deadline).await? {
        Socks5Request::Connect(target) => target,
        Socks5Request::UdpAssociate(target) => {
            return serve_udp_associate(app, target, ctx).await;
        }
        Socks5Request::Unsupported(_) => {
            reply(&mut app, 0x07).await?;
            return Ok(());
        }
        Socks5Request::BadAddress => {
            reply(&mut app, 0x08).await?;
            return Ok(());
        }
    };

    let matched = allowed.iter().copied().find(|candidate| {
        target.atyp == 0x01
            && target
                .addr
                .parse::<Ipv4Addr>()
                .map(|ip| ip == candidate.ip())
                .unwrap_or(false)
            && target.port == candidate.port()
    });
    let Some(allowed) = matched else {
        reply(&mut app, 0x02).await?;
        return Ok(());
    };
    // Local principal must be the binding's principal for this connection.
    if ctx.principal.as_str() != ctx.binding.principal {
        reply(&mut app, 0x02).await?;
        return Ok(());
    }

    // Finite admission, checked before starting the internal connection. The
    // CAS loop makes the cap hold across concurrent CONNECTs; on refusal the
    // SOCKS5 reply is 0x05 (ruleset) and no flow is opened. The permit is
    // held for the internal connect + relay and dropped on every exit.
    let Some(_permit) = AdmissionPermit::try_acquire(&ctx.shared, ctx.max_flows) else {
        reply(&mut app, 0x05).await?;
        return Ok(());
    };

    // Internal-only call boundary: the dedicated local resolver
    // (`LocalResolver::resolve_local`) is consulted directly. It has no
    // gateway/external argument and never returns Ok(None) with a fallback,
    // so a non-internal/unassigned destination terminates here.
    let resolver_ctx = LocalResolverContext {
        addr: allowed.ip().to_string(),
        port: allowed.port(),
        binding: ctx.binding.clone(),
        policy: ctx.policy.clone(),
        deadline: std::time::Instant::now() + ctx.connect_timeout,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let resolver = (ctx.resolver_for)(allowed);
    let upstream = match resolver.resolve_local(resolver_ctx).await {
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
        Ok(()) => relay_bidirectional(app, upstream, ctx.relay_limits, 0).await,
        Err(e) => Err(e),
    };
    // _flow_guard releases the admission slot on every return path.
    relayed
}

/// RFC 1928 §7 SOCKS5 UDP relay frames. Request: RSV(2)=0, FRAG(1)=0,
/// ATYP(1)=1, DST.ADDR(4), DST.PORT(2), DATA. The UDP datagram has no
/// REP/BND fields; the reply to a client request uses the same header layout
/// with the source address/port of the received datagram. (The TCP ASSOCIATE
/// reply is a different command-reply frame.) The 10-byte header is distinct
/// from the UDP payload; the common owner endpoint MRU 1400 leaves 1372 bytes.
const UDP_ASSOCIATE_FIRST_LOCAL_PORT: u16 = 40100;
const MAX_UDP_ASSOCIATE_PAYLOAD: usize = 1372;

fn parse_udp_data_frame(frame: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
    if frame.len() < 10 {
        return None;
    }
    if frame[0] != 0 || frame[1] != 0 || frame[2] != 0 || frame[3] != 0x01 {
        return None;
    }
    let ip = Ipv4Addr::new(frame[4], frame[5], frame[6], frame[7]);
    let port = u16::from_be_bytes([frame[8], frame[9]]);
    if port == 0 {
        return None;
    }
    let payload = frame.get(10..)?.to_vec();
    if payload.len() > MAX_UDP_ASSOCIATE_PAYLOAD {
        return None;
    }
    Some((SocketAddr::new(IpAddr::V4(ip), port), payload))
}

fn udp_reply_frame(ip: Ipv4Addr, port: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    // RFC 1928 §7: RSV(2)=0, FRAG(1)=0, ATYP(1)=1, ADDR(4), PORT(2), DATA.
    out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    out.extend_from_slice(&ip.octets());
    out.extend_from_slice(&port.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn is_allowed_udp_dst(
    dst: &SocketAddr,
    allowed: &[SocketAddr],
    policy: &EgressPolicy,
    client_ip: Ipv4Addr,
) -> bool {
    dst.port() != 0 && dst.ip() != client_ip && allowed.contains(dst) && policy.is_allowed(dst.ip())
}

/// Upper bound on events (replies/exit reports) queued from per-destination
/// association tasks to the relay. The relay is the only reader; a full queue
/// backpressures the producing task instead of growing without bound. UDP is
/// lossy by design, so a saturated queue stalls that path rather than
/// allocating more memory.
const UDP_FLOW_EVENT_CAP: usize = 64;
/// Shared absolute deadline for joining all association tasks after the
/// control ended, including flows whose receiver already reported Exited.
/// Remaining tasks are aborted and the cancellations observed; an abort is
/// never reported as clean.
const UDP_FLOW_SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// One shared window for observing cancellations after aborting the tasks
/// that missed the normal-join deadline. It is not per flow: observing each
/// pending task with its own window would make the shutdown wait grow with
/// the number of flows.
const UDP_FLOW_ABORT_OBSERVE_GRACE: Duration = Duration::from_secs(1);

/// Outcome of observing one association task's join.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowJoinOutcome {
    /// Completed normally (including a late completion observed in the
    /// abort phase).
    Joined,
    /// Completion observed after the task was aborted.
    Aborted,
    /// The task panicked.
    Panicked,
    /// Still running when the shared deadline expired.
    Unobserved,
}

/// Await one flow's join against a single absolute deadline. The handle stays
/// owned by the flow on timeout, so a later abort can still observe the task;
/// it is never dropped without being joined or aborted.
async fn await_flow_join(flow: &mut UdpFlow, deadline: Instant) -> FlowJoinOutcome {
    let now = Instant::now();
    if now >= deadline {
        return FlowJoinOutcome::Unobserved;
    }
    match timeout(deadline - now, &mut flow.join).await {
        Ok(Ok(())) => FlowJoinOutcome::Joined,
        Ok(Err(err)) if err.is_cancelled() => FlowJoinOutcome::Aborted,
        Ok(Err(_)) => FlowJoinOutcome::Panicked,
        Err(_) => FlowJoinOutcome::Unobserved,
    }
}

/// One destination association of a UDP ASSOCIATE control: a cloneable
/// send-only owner handle plus a receiver task that owns the reply channel and
/// removes the association on exit. Sending and receiving are independent, so
/// a silent or bursty peer never gates the control (unit44).
pub(crate) struct UdpFlow {
    pub(crate) sender: InternalUdpOwnerSender,
    pub(crate) shutdown: watch::Sender<bool>,
    pub(crate) join: JoinHandle<()>,
}

/// Fixed ceiling on incomplete exited JoinHandles retained by one control.
/// Normal exits are reaped as soon as their receiver reports Exited; this
/// bound only covers handles that are still running when the cap is reached.
/// Overflow is counted unobserved (fail-closed) rather than growing without
/// limit across a long-lived control.
const UDP_EXITED_RETENTION_CAP: usize = 16;

/// Bounded accounting for flows that reported Exited but whose JoinHandle is
/// not finished yet. Cumulative counts are constant-size; only the pending
/// handles are retained, and only up to `cap`.
pub(crate) struct UdpExitedFlows {
    pending: VecDeque<UdpFlow>,
    cap: usize,
    total: usize,
    joined: usize,
    aborted: usize,
    panicked: usize,
    unobserved: usize,
}

impl UdpExitedFlows {
    fn new(cap: usize) -> Self {
        Self {
            pending: VecDeque::new(),
            cap: cap.max(1),
            total: 0,
            joined: 0,
            aborted: 0,
            panicked: 0,
            unobserved: 0,
        }
    }

    fn push(&mut self, flow: UdpFlow) {
        self.total += 1;
        if self.pending.len() >= self.cap {
            // Retain only a finite number of incomplete handles. The flow is
            // exiting; dropping the handle detaches it while the task still
            // removes its association and ends. Account the overflow as
            // unobserved instead of growing this control's retention.
            self.unobserved += 1;
            drop(flow);
            return;
        }
        self.pending.push_back(flow);
    }

    /// Join every retained handle that has already completed, classifying it
    /// exactly once. A handle that is still running is kept for the next pass.
    async fn reap_finished(&mut self) {
        let mut finished = Vec::new();
        let mut keep = VecDeque::new();
        while let Some(flow) = self.pending.pop_front() {
            if flow.join.is_finished() {
                finished.push(flow);
            } else {
                keep.push_back(flow);
            }
        }
        self.pending = keep;
        for mut flow in finished {
            match (&mut flow.join).await {
                Ok(()) => self.joined += 1,
                Err(err) if err.is_cancelled() => self.aborted += 1,
                Err(_) => self.panicked += 1,
            }
        }
    }

    fn take_pending(&mut self) -> Vec<UdpFlow> {
        self.pending.drain(..).collect()
    }

    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn classified(&self) -> (usize, usize, usize, usize) {
        (self.joined, self.aborted, self.panicked, self.unobserved)
    }
}

/// Events a per-destination association task reports to the relay.
pub(crate) enum UdpFlowEvent {
    /// A datagram reply, tagged with the destination it belongs to.
    Reply(SocketAddr, Vec<u8>),
    /// The association was removed (or was already gone) with its counters.
    Exited(SocketAddr, UdpOwnerAssocShutdown),
}

struct UdpAssociateRelay<'a> {
    owner: Arc<InternalCommonOwner>,
    transport: Box<dyn UdpAssociateTransport>,
    ctx: &'a ServeContext,
    flows: HashMap<SocketAddr, UdpFlow>,
    /// Flows whose receiver already reported Exited. They were removed from
    /// the routing map (so a later datagram attaches a new association and
    /// never reuses the old handle) but their JoinHandles are retained in a
    /// bounded queue and joined/accounted promptly, so a long-lived control
    /// does not accumulate one handle per exited flow.
    exited: UdpExitedFlows,
    next_local_port: u16,
    events: mpsc::Receiver<UdpFlowEvent>,
    event_tx: mpsc::Sender<UdpFlowEvent>,
    event_park: bool,
    #[cfg(test)]
    close_seam: Option<Arc<UdpCloseSeam>>,
}

/// Create one destination association and its receiver task.
///
/// The owner-wide association cap is checked first. When it is reached the
/// datagram is dropped (RFC 1928 §7 has no UDP error reply) rather than
/// failing the control. Local-port collisions with other controls are retried
/// across the port span; if no port is available the caller drops the
/// datagram. The returned next port is the first free candidate for the next
/// destination.
fn spawn_flow(
    owner: &InternalCommonOwner,
    dst: SocketAddr,
    first_port: u16,
    event_tx: mpsc::Sender<UdpFlowEvent>,
) -> Result<(UdpFlow, u16), String> {
    if owner.active_udp_associations() >= owner.max_udp_associations() {
        return Err("udp association limit reached".to_string());
    }
    let mut port = first_port;
    let mut attached = None;
    for _ in 0..1024 {
        match owner.attach_udp_split(dst, port) {
            Ok(pair) => {
                attached = Some(pair);
                break;
            }
            Err(_) => port = port.wrapping_add(1).max(1),
        }
    }
    let Some((sender, receiver)) = attached else {
        return Err("udp associate local port allocation failed".to_string());
    };
    let next_port = port.wrapping_add(1).max(1);

    // The receiver task owns the reply channel; the relay keeps the
    // cloneable sender and sends without waiting for a reply.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let join = tokio::spawn(async move {
        let mut receiver = receiver;
        let mut shutdown = shutdown_rx;
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                reply = receiver.recv_reply() => match reply {
                    Some(reply) => {
                        if event_tx
                            .send(UdpFlowEvent::Reply(dst, reply))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    None => break,
                },
            }
        }
        // Remove this association exactly once and report its counters before
        // the task ends, including when the relay or owner went away first.
        let removed = receiver.shutdown().await;
        let _ = event_tx.send(UdpFlowEvent::Exited(dst, removed)).await;
    });

    Ok((
        UdpFlow {
            sender,
            shutdown: shutdown_tx,
            join,
        },
        next_port,
    ))
}

impl<'a> UdpAssociateRelay<'a> {
    /// Pump one UDP ASSOCIATE control until the control TCP EOF. Each data
    /// frame is validated, routed through a per-destination common-owner UDP
    /// association, and replied with a SOCKS5 UDP header.
    ///
    /// Sending and receiving are independent: a datagram is queued to its
    /// destination association without waiting for a reply, and replies from
    /// any association are written as they arrive. A one-way flow therefore
    /// does not end the control, and multiple datagrams/replies per
    /// association are handled without a 1:1 assumption (unit44). On exit the
    /// relay stops the per-destination tasks (each removes its own association
    /// once) and leaves the shared owner/IPAM for other controls/TCP CONNECTs.
    async fn run<S>(self, mut app: S) -> Result<UdpAssociateShutdownReport, io::Error>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let Self {
            owner,
            mut transport,
            ctx,
            mut flows,
            mut exited,
            mut next_local_port,
            mut events,
            event_tx,
            event_park,
            #[cfg(test)]
            close_seam,
        } = self;
        let mut result: io::Result<()> = Ok(());

        #[cfg(test)]
        let mut close_rx = match close_seam.as_ref() {
            Some(seam) => seam.take_rx().await,
            None => None,
        };
        #[cfg(test)]
        let mut close_enabled = close_rx.is_some();

        loop {
            let control_read = {
                let app = &mut app;
                async move {
                    let mut buf = [0u8; 1];
                    match app.read(&mut buf).await {
                        Ok(0) => Ok(false),
                        Ok(_) => Ok(true),
                        Err(e) => Err(e),
                    }
                }
            };

            let close_wait = async {
                #[cfg(test)]
                {
                    match close_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<SocketAddr>>().await,
                    }
                }
                #[cfg(not(test))]
                {
                    std::future::pending::<Option<SocketAddr>>().await
                }
            };

            // Reap any retained exited handle that completed while this
            // iteration was busy, keeping retention bounded and accounting
            // normal exits during activity rather than at shutdown.
            exited.reap_finished().await;

            tokio::select! {
                read = control_read => match read {
                    // Normal control EOF or an unexpected post-associate
                    // command: this one-command connection ends and its
                    // per-destination associations are reclaimed below.
                    Ok(false) | Ok(true) => break,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                },
                frame = transport.recv_request() => {
                    let frame = match frame {
                        Ok(frame) => frame,
                        Err(e) => {
                            result = Err(io::Error::other(format!(
                                "udp associate transport recv: {e}"
                            )));
                            break;
                        }
                    };
                    let (dst, payload) = match parse_udp_data_frame(&frame) {
                        Some(value) => value,
                        None => continue,
                    };
                    let SocketAddr::V4(_) = dst else {
                        continue;
                    };
                    if ctx.shared.closed.load(Ordering::SeqCst) {
                        break;
                    }
                    if !is_allowed_udp_dst(&dst, owner.allowed(), &ctx.policy, ctx.binding.ip) {
                        // RFC 1928 §7 has no UDP error response. A transfer
                        // that is not permitted is dropped (fail closed) with
                        // no UDP reply; TCP ASSOCIATE replies are separate.
                        continue;
                    }
                    let flow = match flows.entry(dst) {
                        std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            match spawn_flow(&owner, dst, next_local_port, event_tx.clone()) {
                                Ok((flow, next_port)) => {
                                    next_local_port = next_port;
                                    slot.insert(flow)
                                }
                                Err(_) => {
                                    // Association cap reached or no free local
                                    // port: drop this datagram and keep the
                                    // control alive (no UDP reply exists).
                                    continue;
                                }
                            }
                        }
                    };
                    if let Err(e) = flow.sender.send(payload).await {
                        result = Err(io::Error::other(e));
                        break;
                    }
                }
                event = events.recv(), if !event_park => match event {
                    Some(UdpFlowEvent::Reply(dst, reply)) => {
                        let SocketAddr::V4(addr_v4) = dst else {
                            continue;
                        };
                        if let Err(e) = transport
                            .send_reply(udp_reply_frame(*addr_v4.ip(), addr_v4.port(), &reply))
                            .await
                        {
                            result = Err(e);
                            break;
                        }
                    }
                    Some(UdpFlowEvent::Exited(dst, _removed)) => {
                        // The receiver task already removed the association
                        // and is about to end. Move the flow out of the routing
                        // map instead of dropping its JoinHandle: the handle is
                        // retained in exited_flows and joined/accounted during
                        // shutdown, so a normally exited flow still counts in
                        // the control-wide totals and clean decision. A later
                        // datagram for dst creates a new association (new
                        // generation); the old handle is never reused.
                        if let Some(flow) = flows.remove(&dst) {
                            exited.push(flow);
                            // Reap immediately when the receiver task has
                            // already finished; otherwise it stays bounded
                            // and is reaped at the top of the next iteration.
                            exited.reap_finished().await;
                        }
                    }
                    None => break,
                },
                _close = close_wait => {
                    #[cfg(test)]
                    if close_enabled {
                        match _close {
                            Some(dst) => {
                                // Normal association teardown for one flow
                                // while the control stays open; the receiver
                                // exits and the usual Exited/shutdown path
                                // accounts it.
                                if let Some(flow) = flows.get_mut(&dst) {
                                    let _ = flow.shutdown.send(true);
                                }
                            }
                            None => close_enabled = false,
                        }
                    }
                }
            }
        }

        let report = shutdown_exited_flows(
            &mut flows,
            &mut exited,
            events,
            UDP_FLOW_SHUTDOWN_GRACE,
            UDP_FLOW_ABORT_OBSERVE_GRACE,
        )
        .await;
        match (result, report.clean) {
            (Ok(()), true) => Ok(report),
            (Ok(()), false) => Err(io::Error::other(format!(
                "udp associate normal shutdown incomplete: {}",
                report.summary()
            ))),
            (Err(e), _) => Err(io::Error::other(format!(
                "udp associate error: {e}; shutdown: {}",
                report.summary()
            ))),
        }
    }
}

/// Result of shutting down one UDP ASSOCIATE relay's per-destination tasks.
///
/// `clean` is true only when every receiver task was joined and exited
/// normally before the shared deadline, with no abort, panic, or unobserved
/// cancellation. An abort is never reported as clean/normal.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UdpAssociateShutdownReport {
    pub flows: usize,
    pub joined: usize,
    pub aborted: usize,
    pub panicked: usize,
    pub unobserved: usize,
    pub clean: bool,
}

impl UdpAssociateShutdownReport {
    pub(crate) fn summary(&self) -> String {
        format!(
            "flows={} joined={} aborted={} panicked={} unobserved={} clean={}",
            self.flows, self.joined, self.aborted, self.panicked, self.unobserved, self.clean
        )
    }
}

/// Stop the relay's per-destination receiver tasks and reclaim their UDP
/// associations.
///
/// The event channel is closed before the tasks are signaled: a task blocked
/// in `event_tx.send` then fails instead of waiting for the relay to drain,
/// so resource recovery never depends on event delivery. Flows that already
/// reported Exited are in `exited` (removed from the routing map so a later
/// datagram attaches a new association); their JoinHandles are kept here and
/// joined/accounted like any other flow, so the report covers every task the
/// relay owns. All tasks are joined against one shared absolute deadline;
/// remaining tasks are aborted first and their cancellations observed against
/// one short shared deadline. A flow that was aborted, panicked, or unobserved
/// makes the report unclean; an abort is never reported as clean/normal.
#[cfg(test)]
pub(crate) async fn shutdown_flows(
    flows: &mut HashMap<SocketAddr, UdpFlow>,
    exited: &mut Vec<UdpFlow>,
    events: mpsc::Receiver<UdpFlowEvent>,
) -> UdpAssociateShutdownReport {
    shutdown_flows_with_deadlines(
        flows,
        exited,
        events,
        UDP_FLOW_SHUTDOWN_GRACE,
        UDP_FLOW_ABORT_OBSERVE_GRACE,
    )
    .await
}

/// Shutdown entry for a relay using bounded exited accounting. The pending
/// exited handles are joined with the active flows under one shared deadline;
/// counts already classified in `UdpExitedFlows` are folded into the report so
/// `flows = joined + aborted + panicked + unobserved` still holds.
async fn shutdown_exited_flows(
    flows: &mut HashMap<SocketAddr, UdpFlow>,
    exited: &mut UdpExitedFlows,
    events: mpsc::Receiver<UdpFlowEvent>,
    grace: Duration,
    abort_grace: Duration,
) -> UdpAssociateShutdownReport {
    let pending_count = exited.pending_len();
    let mut pending = exited.take_pending();
    let mut report =
        shutdown_flows_with_deadlines(flows, &mut pending, events, grace, abort_grace).await;
    let (joined, aborted, panicked, unobserved) = exited.classified();
    report.flows += exited.total - pending_count;
    report.joined += joined;
    report.aborted += aborted;
    report.panicked += panicked;
    report.unobserved += unobserved;
    report.clean = report.joined == report.flows
        && report.aborted == 0
        && report.panicked == 0
        && report.unobserved == 0;
    report
}

/// Same shutdown with injectable windows so the shared-deadline contract can
/// be asserted without a 3-second production wait.
pub(crate) async fn shutdown_flows_with_deadlines(
    flows: &mut HashMap<SocketAddr, UdpFlow>,
    exited: &mut Vec<UdpFlow>,
    events: mpsc::Receiver<UdpFlowEvent>,
    grace: Duration,
    abort_grace: Duration,
) -> UdpAssociateShutdownReport {
    // Drain both sets into owned flows so the JoinHandles stay alive until
    // they have been joined or aborted.
    let mut all: Vec<UdpFlow> = flows.drain().map(|(_, flow)| flow).collect();
    all.append(exited);
    let flows_total = all.len();

    drop(events);
    for flow in &all {
        let _ = flow.shutdown.send(true);
    }

    // One absolute deadline for the whole normal-join phase: the wait does
    // not grow with the number of flows.
    let normal_deadline = Instant::now() + grace;
    let mut pending: Vec<UdpFlow> = Vec::new();
    let mut joined = 0usize;
    let mut aborted = 0usize;
    let mut panicked = 0usize;
    let mut unobserved = 0usize;

    for mut flow in all {
        match await_flow_join(&mut flow, normal_deadline).await {
            FlowJoinOutcome::Joined => joined += 1,
            FlowJoinOutcome::Panicked => panicked += 1,
            // Terminal outcome: classify it once and do not re-await it in
            // the abort phase (a cancelled JoinHandle would otherwise be
            // polled a second time and double-classified).
            FlowJoinOutcome::Aborted => aborted += 1,
            // Still running: only these go to the abort phase.
            FlowJoinOutcome::Unobserved => pending.push(flow),
        }
    }

    // Abort every flow that missed the shared normal deadline, then observe
    // each cancellation/terminal outcome exactly once against one shared
    // deadline. A per-flow observe window would make the total wait scale
    // with the flow count.
    let abort_deadline = Instant::now() + abort_grace;
    for mut flow in pending {
        flow.join.abort();
        match await_flow_join(&mut flow, abort_deadline).await {
            FlowJoinOutcome::Joined => joined += 1,
            FlowJoinOutcome::Aborted => aborted += 1,
            FlowJoinOutcome::Panicked => panicked += 1,
            FlowJoinOutcome::Unobserved => unobserved += 1,
        }
    }

    UdpAssociateShutdownReport {
        flows: flows_total,
        joined,
        aborted,
        panicked,
        unobserved,
        clean: joined == flows_total && aborted == 0 && panicked == 0 && unobserved == 0,
    }
}

/// Serve one UDP ASSOCIATE control: validate the client source (the request
/// ADDR/PORT is the client UDP source, not a data destination), reply with the
/// injected transport's BND, and pump the relay until the control TCP EOF.
async fn serve_udp_associate<S>(app: S, target: Socks5Target, ctx: &ServeContext) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_udp_associate_inner(app, target, ctx, false, None)
        .await
        .map(|_| ())
}

/// Test seam: run the same UDP ASSOCIATE path but keep the event pump parked
/// so a fixture can hold undelivered replies when the control EOFs. Returns
/// the shutdown report for assertions. Production never uses this mode.
#[cfg(test)]
async fn serve_udp_associate_parked_connection<S>(
    app: S,
    ctx: &ServeContext,
) -> Result<UdpAssociateShutdownReport, io::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_udp_associate_connection(app, ctx, None, true).await
}

/// Test seam: live (non-parked) control with an explicit real TCP peer, used
/// by the loopback transport fixture so events are forwarded normally.
#[cfg(test)]
async fn serve_udp_associate_live_connection<S>(
    app: S,
    ctx: &ServeContext,
    client_peer: SocketAddr,
) -> Result<UdpAssociateShutdownReport, io::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_udp_associate_connection(app, ctx, Some(client_peer), false).await
}

#[cfg(test)]
async fn serve_udp_associate_connection<S>(
    mut app: S,
    ctx: &ServeContext,
    client_peer: Option<SocketAddr>,
    park_events: bool,
) -> Result<UdpAssociateShutdownReport, io::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + ctx.handshake_timeout;
    if read_greeting(&mut app, deadline).await? != GreetingOutcome::Selected {
        return Ok(clean_shutdown_report());
    }
    let target = match read_request(&mut app, deadline).await? {
        Socks5Request::UdpAssociate(target) => target,
        _ => {
            reply(&mut app, 0x07).await?;
            return Ok(clean_shutdown_report());
        }
    };
    serve_udp_associate_inner(app, target, ctx, park_events, client_peer).await
}

/// A clean shutdown report for a control that never opened a flow (closed or
/// refused before the relay). Zero flows is clean; the review's invariants
/// only apply to tasks that exist.
fn clean_shutdown_report() -> UdpAssociateShutdownReport {
    UdpAssociateShutdownReport {
        flows: 0,
        joined: 0,
        aborted: 0,
        panicked: 0,
        unobserved: 0,
        clean: true,
    }
}

async fn serve_udp_associate_inner<S>(
    mut app: S,
    target: Socks5Target,
    ctx: &ServeContext,
    park_events: bool,
    client_peer: Option<SocketAddr>,
) -> Result<UdpAssociateShutdownReport, io::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    if ctx.shared.closed.load(Ordering::SeqCst) {
        return Ok(clean_shutdown_report());
    }
    if ctx.principal.as_str() != ctx.binding.principal {
        reply(&mut app, 0x02).await?;
        return Ok(clean_shutdown_report());
    }
    if target.atyp != 0x01 {
        reply(&mut app, 0x08).await?;
        return Ok(clean_shutdown_report());
    }
    let src_ip = match target.addr.parse::<Ipv4Addr>() {
        Ok(ip) => ip,
        Err(_) => {
            reply(&mut app, 0x08).await?;
            return Ok(clean_shutdown_report());
        }
    };
    // The control target is the client's UDP source, not the data
    // destination. In the real path it is the accepted TCP peer's IP (the
    // client's UDP source must share that IP and be non-zero); the trusted
    // in-memory path keeps the virtual binding IP check.
    let expected_src_ip: IpAddr = match client_peer {
        Some(peer) => peer.ip(),
        None => IpAddr::V4(ctx.binding.ip),
    };
    if src_ip != expected_src_ip || target.port == 0 {
        reply(&mut app, 0x07).await?;
        return Ok(clean_shutdown_report());
    }
    let Some(support) = ctx.udp_associate.as_ref() else {
        reply(&mut app, 0x07).await?;
        return Ok(clean_shutdown_report());
    };
    let Some(owner) = ctx.common_owner.as_ref() else {
        reply(&mut app, 0x07).await?;
        return Ok(clean_shutdown_report());
    };
    let Some(_permit) = AdmissionPermit::try_acquire(&ctx.shared, ctx.max_flows) else {
        reply(&mut app, 0x05).await?;
        return Ok(clean_shutdown_report());
    };

    let transport = match client_peer {
        Some(peer) => support
            .factory
            .create_for(peer, SocketAddr::new(IpAddr::V4(src_ip), target.port)),
        None => support.factory.create(),
    };
    let bnd = transport.server_addr();
    let SocketAddr::V4(bnd_v4) = bnd else {
        reply(&mut app, 0x07).await?;
        return Ok(clean_shutdown_report());
    };
    let mut rep = vec![5u8, 0, 0, 1];
    rep.extend_from_slice(&bnd_v4.ip().octets());
    rep.extend_from_slice(&bnd_v4.port().to_be_bytes());
    app.write_all(&rep).await?;

    let (event_tx, event_rx) = mpsc::channel::<UdpFlowEvent>(support.event_cap);
    let relay = UdpAssociateRelay {
        owner: Arc::clone(owner),
        transport,
        ctx,
        flows: HashMap::new(),
        exited: UdpExitedFlows::new(UDP_EXITED_RETENTION_CAP),
        next_local_port: UDP_ASSOCIATE_FIRST_LOCAL_PORT,
        events: event_rx,
        event_tx,
        event_park: park_events,
        #[cfg(test)]
        close_seam: ctx
            .udp_associate
            .as_ref()
            .and_then(|support| support.close_seam.clone()),
    };
    relay.run(app).await
}

impl InternalSocks5Entry {
    /// Serve one CONNECT on `app` against this entry's single pre-declared
    /// destination. Success reply (0x00) is written only after the internal TCP
    /// connection is established; the existing bidirectional relay then runs
    /// with EOF propagated in both directions. Refusals reply 0x02 (not
    /// allowed/refused/declared mismatch/principal mismatch) or 0x01 (internal
    /// failure) and return without opening a flow. UDP ASSOCIATE (0x03) and
    /// other CMD are answered 0x07; unsupported ATYP 0x08.
    pub async fn serve<S>(&self, app: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        serve_allowed_list(app, std::slice::from_ref(&self.allowed), &self.context()).await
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

/// Multi-destination owner (unit37): one owner/reservation/principal/binding
/// and one fixed admission cap serving a fixed list of explicit IPv4
/// destinations.
///
/// This is the independent LOC-05 next step: the existing single-destination
/// entry contract is composed without changing it. The cap and the fixed task
/// budget (`max_flows + 1`) are shared across all destinations, so a third
/// concurrent CONNECT is refused by the shared cap (0x05) rather than getting a
/// separate budget per destination. Each flow still gets its own task, internal
/// connection, relay, and data; closing one does not affect another.
///
/// Scope limits: no listener/serve wiring, no DNS, no external route, no
/// NAT/GW fallback, no new authentication/authorization/issuance, no real
/// network. The list is fixed at construction and must be non-empty, IPv4-only,
/// and duplicate-free. The reservation/binding is the caller's existing trusted
/// parts; this component does not mint them.
pub struct InternalSocks5MultiEntryOwner {
    bridge: Arc<TcpRouterBridge>,
    allowed: Arc<[SocketAddr]>,
    principal: LocalPrincipal,
    binding: LocalBinding,
    policy: EgressPolicy,
    handshake_timeout: Duration,
    connect_timeout: Duration,
    relay_limits: RelayLimits,
    max_flows: usize,
    shared: Arc<EntryShared>,
    tracker: TaskTracker,
}

impl InternalSocks5MultiEntryOwner {
    /// Build a multi-destination owner. `allowed` is the fixed explicit IPv4
    /// destination list; `max_flows` is the shared data-flow cap
    /// (1..=bridge TcpStack cap). Returns an error for an empty/non-IPv4/
    /// duplicate list or an out-of-range cap rather than panicking on caller
    /// configuration mistakes.
    ///
    /// The nine trusted parts are explicit so each caller's bridge, destination
    /// list, principal, binding, policy, timeouts, limits, and cap are visible;
    /// the scoped allow is intentional and bounded to this constructor.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bridge: Arc<TcpRouterBridge>,
        allowed: Vec<SocketAddr>,
        principal: LocalPrincipal,
        binding: LocalBinding,
        policy: EgressPolicy,
        handshake_timeout: Duration,
        connect_timeout: Duration,
        relay_limits: RelayLimits,
        max_flows: usize,
    ) -> Result<Self, String> {
        if allowed.is_empty() {
            return Err("multi-destination owner requires at least one allowed destination".into());
        }
        if allowed.iter().any(|addr| addr.ip().is_ipv6()) {
            return Err("multi-destination owner supports explicit IPv4 destinations only".into());
        }
        // Detect duplicates anywhere in the fixed list, not only adjacent
        // entries, while preserving the caller's order (the serve path looks
        // up by exact address, so order does not change the accepted set).
        let mut seen = std::collections::HashSet::with_capacity(allowed.len());
        if allowed.iter().any(|addr| !seen.insert(*addr)) {
            return Err("multi-destination owner allowed list contains duplicates".into());
        }
        if max_flows == 0 || max_flows > bridge.max_flows() {
            return Err("multi-destination max_flows must be in 1..=bridge max_flows".into());
        }
        let shared = Arc::new(EntryShared::default());
        let tracker = TaskTracker::new();
        Ok(Self {
            bridge,
            allowed: Arc::from(allowed),
            principal,
            binding,
            policy,
            handshake_timeout,
            connect_timeout,
            relay_limits,
            max_flows,
            shared,
            tracker,
        })
    }

    fn context(&self) -> ServeContext {
        ServeContext {
            resolver_for: bridge_resolver_factory(Arc::clone(&self.bridge)),
            principal: self.principal.clone(),
            binding: self.binding.clone(),
            policy: self.policy.clone(),
            handshake_timeout: self.handshake_timeout,
            connect_timeout: self.connect_timeout,
            relay_limits: self.relay_limits,
            max_flows: self.max_flows,
            shared: Arc::clone(&self.shared),
            common_owner: None,
            udp_associate: None,
        }
    }

    /// Spawn one connection; the task reads the greeting/request and routes it
    /// to the matching pre-declared destination. The owner is the shutdown
    /// authority and the cap/task budget are shared across destinations.
    pub fn spawn<S>(&mut self, app: S) -> Result<(), EntrySpawnError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(EntrySpawnError::Closed);
        }
        let allowed = Arc::clone(&self.allowed);
        let ctx = self.context();
        let max_slots = self.max_flows.saturating_add(1);
        self.tracker.try_spawn(max_slots, async move {
            serve_allowed_list(app, &allowed, &ctx).await
        })
    }

    /// Remove completed tasks from tracking and count them. Safe to call
    /// between connections; bounded (never waits).
    pub fn reap_completed(&mut self) {
        self.tracker.reap_completed();
    }

    /// Currently open CONNECTs across all destinations (observability).
    pub fn active_flows(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Highest concurrent CONNECT count across all destinations.
    pub fn peak_flows(&self) -> usize {
        self.shared.peak.load(Ordering::SeqCst)
    }

    /// Tasks currently tracked (running or completed-but-not-yet-reaped).
    pub fn tracked_tasks(&self) -> usize {
        self.tracker.tracked()
    }

    /// Total tasks spawned (monotonic, includes completed tasks).
    pub fn spawned_tasks(&self) -> usize {
        self.tracker.spawned()
    }

    /// Tasks that exited (normally or with an I/O error) before shutdown.
    pub fn completed_tasks(&self) -> usize {
        self.tracker.exited()
    }

    /// Stop accepting new CONNECTs across all destinations.
    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
    }

    /// Stop new acceptance, join tracked tasks within the normal grace, abort/
    /// drain only a remainder, then release the bridge/reservation/IPAM. If the
    /// abort drain expires, the bridge/reservation is not released and an error
    /// is returned (fail closed). Consumes the owner (it is the shutdown
    /// authority).
    pub async fn shutdown(self) -> Result<EntryShutdownReport, String> {
        // Join/abort before closing/releasing so an in-flight task's real
        // termination (including an I/O error) is observed, not converted into
        // a clean Ok by the closed flag. See the single-owner note.
        let (counts, _tracked_at_shutdown) = self.tracker.shutdown(ENTRY_SHUTDOWN_GRACE).await?;
        self.shared.closed.store(true, Ordering::SeqCst);
        let bridge = Arc::try_unwrap(self.bridge).map_err(|_| {
            "multi-destination entry still has outstanding bridge Arc clones".to_string()
        })?;
        let bridge_report = bridge.shutdown().await;
        Ok(EntryShutdownReport::from_counts(counts, bridge_report))
    }
}

/// Configuration for [`InternalSocks5CommonOwner`]. Two fixed destination
/// lists share one trusted reservation/gate/binding/policy and one common
/// owner/TCP stack: `udp_allowed` for the owner's UDP associations and
/// `tcp_allowed` for SOCKS5 CONNECT. Both are validated by the existing
/// destination checks; neither list is a second authorization identity.
pub struct CommonSocks5Config {
    pub udp_allowed: Vec<SocketAddr>,
    pub tcp_allowed: Vec<SocketAddr>,
    pub max_associations: usize,
    pub max_flows: usize,
    pub mtu: u16,
    pub idle_timeout: Duration,
    pub handshake_timeout: Duration,
    pub connect_timeout: Duration,
    pub relay_limits: RelayLimits,
}

/// Outcome of [`InternalSocks5CommonOwner::shutdown`]: per-task accounting
/// plus the shared owner's ordered release report. The owner is consumed, so
/// the release is one-time by construction; a non-clean result is returned
/// rather than silently ignored.
#[derive(Debug, Clone)]
pub struct CommonEntryShutdownReport {
    pub spawned: usize,
    pub tracked_at_shutdown: usize,
    pub completed_ok: usize,
    pub io_errors: usize,
    pub panicked: usize,
    pub timed_out_aborted: usize,
    pub exited: usize,
    pub owner: CommonOwnerShutdown,
}

impl CommonEntryShutdownReport {
    /// Resource-reclamation clean: every spawned task exited normally or with
    /// an I/O error, nothing panicked/aborted, and the shared owner's release
    /// was clean/ordered. Communication success is `all_ok`.
    pub fn all_clean(&self) -> bool {
        self.panicked == 0
            && self.timed_out_aborted == 0
            && self.exited == self.spawned
            && self.completed_ok + self.io_errors == self.exited
            && self.owner.all_clean
    }

    /// Clean and successful: no task ended with an I/O error.
    pub fn all_ok(&self) -> bool {
        self.all_clean() && self.io_errors == 0
    }
}

/// A trusted internal SOCKS5 CONNECT/UDP ASSOCIATE entry owner backed by one
/// [`InternalCommonOwner`] (one reservation/registration/TCP stack/UDP
/// dispatcher). It reuses the existing SOCKS5 greeting/request parsing,
/// fixed-destination allow-list, principal/binding check, finite admission and
/// TaskTracker; CONNECT resolution goes through the common owner's TCP stack
/// via [`CommonOwnerResolver`].
///
/// UDP ASSOCIATE is available only when
/// [`InternalSocks5CommonOwner::with_udp_associate`] supplies a trusted
/// transport; otherwise it is answered 0x07 as before. The transport is an
/// explicitly injected memory/test object (unit42); this owner has no
/// listener, no new socket/auth/ACL/issuer, and no external/NAT fallback.
pub struct InternalSocks5CommonOwner {
    owner: Arc<InternalCommonOwner>,
    allowed: Arc<[SocketAddr]>,
    principal: LocalPrincipal,
    handshake_timeout: Duration,
    connect_timeout: Duration,
    relay_limits: RelayLimits,
    max_flows: usize,
    shared: Arc<EntryShared>,
    tracker: TaskTracker,
    udp_associate: Option<UdpAssociateSupport>,
}

impl InternalSocks5CommonOwner {
    /// Build the shared common owner and the SOCKS5 CONNECT adapter over it.
    /// Both fixed destination lists must satisfy the existing reservation/
    /// gate/binding/policy checks; the principal must equal the binding
    /// principal. Any failure leaves no owner/task behind (the common owner
    /// constructor cleans up its partial resources).
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        binding: LocalBinding,
        policy: EgressPolicy,
        config: CommonSocks5Config,
        principal: LocalPrincipal,
    ) -> Result<Self, String> {
        if principal.as_str() != binding.principal {
            return Err("common socks5 principal does not match the binding principal".into());
        }
        validate_allowed_destinations(
            &router,
            &reservation,
            &gate,
            &binding,
            &policy,
            &config.udp_allowed,
        )
        .map_err(|e| format!("common socks5 UDP allowed: {e}"))?;
        validate_allowed_destinations(
            &router,
            &reservation,
            &gate,
            &binding,
            &policy,
            &config.tcp_allowed,
        )
        .map_err(|e| format!("common socks5 TCP allowed: {e}"))?;

        let owner = InternalCommonOwner::new(
            router,
            reservation,
            gate,
            binding,
            policy,
            CommonOwnerConfig {
                allowed: config.udp_allowed,
                max_associations: config.max_associations,
                mtu: config.mtu,
                max_flows: config.max_flows,
                idle_timeout: config.idle_timeout,
            },
        )
        .await
        .map_err(|e| format!("common socks5 owner: {e}"))?;
        let owner = Arc::new(owner);

        Ok(Self {
            owner,
            allowed: Arc::from(config.tcp_allowed),
            principal,
            handshake_timeout: config.handshake_timeout,
            connect_timeout: config.connect_timeout,
            relay_limits: config.relay_limits,
            max_flows: config.max_flows,
            shared: Arc::new(EntryShared::default()),
            tracker: TaskTracker::new(),
            udp_associate: None,
        })
    }

    /// Attach the injected UDP ASSOCIATE transport factory before any task is
    /// spawned. The common owner is otherwise unchanged; with no support, UDP
    /// ASSOCIATE remains 0x07. Returns an error if a task/flow is already
    /// tracked (the support must be configured before use).
    pub fn with_udp_associate(mut self, support: UdpAssociateSupport) -> Result<Self, String> {
        if self.active_flows() != 0 || self.tracked_tasks() != 0 {
            return Err("udp associate support must be attached before tasks".into());
        }
        self.udp_associate = Some(support);
        Ok(self)
    }

    fn context(&self) -> ServeContext {
        ServeContext {
            resolver_for: common_resolver_factory(Arc::clone(&self.owner)),
            principal: self.principal.clone(),
            binding: self.owner.binding().clone(),
            policy: self.owner.policy().clone(),
            handshake_timeout: self.handshake_timeout,
            connect_timeout: self.connect_timeout,
            relay_limits: self.relay_limits,
            max_flows: self.max_flows,
            shared: Arc::clone(&self.shared),
            common_owner: Some(Arc::clone(&self.owner)),
            udp_associate: self.udp_associate.clone(),
        }
    }

    /// Spawn one SOCKS5 CONNECT task and track it. The fixed allowed list,
    /// admission cap and task budget are shared by all destinations; after
    /// `close`/`shutdown`, new tasks are refused without opening a flow.
    pub fn spawn<S>(&mut self, app: S) -> Result<(), EntrySpawnError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(EntrySpawnError::Closed);
        }
        let allowed = Arc::clone(&self.allowed);
        let ctx = self.context();
        let max_slots = self.max_flows.saturating_add(1);
        self.tracker.try_spawn(max_slots, async move {
            serve_allowed_list(app, &allowed, &ctx).await
        })
    }

    /// Test seam: run one parked UDP ASSOCIATE control and return its shutdown
    /// report. The task is not owner-tracked; the fixture awaits it before the
    /// owner shutdown, so it is complete before release.
    #[cfg(test)]
    pub(crate) fn spawn_udp_associate_parked<S>(
        &self,
        app: S,
    ) -> tokio::task::JoinHandle<Result<UdpAssociateShutdownReport, io::Error>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let ctx = self.context();
        tokio::spawn(async move { serve_udp_associate_parked_connection(app, &ctx).await })
    }

    /// Test seam: live UDP ASSOCIATE control with the real accepted TCP peer,
    /// using the normal (non-parked) event pump. The fixture uses this to
    /// exercise the client-facing transport end to end.
    #[cfg(test)]
    pub(crate) fn spawn_udp_associate_with_peer<S>(
        &self,
        app: S,
        client_peer: SocketAddr,
    ) -> tokio::task::JoinHandle<Result<UdpAssociateShutdownReport, io::Error>>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let ctx = self.context();
        tokio::spawn(
            async move { serve_udp_associate_live_connection(app, &ctx, client_peer).await },
        )
    }

    /// Remove completed tasks from tracking and count them. Safe between
    /// connections; bounded and never waits.
    pub fn reap_completed(&mut self) {
        self.tracker.reap_completed();
    }

    /// Currently open CONNECTs tracked by the owner (observability).
    pub fn active_flows(&self) -> usize {
        self.shared.active.load(Ordering::SeqCst)
    }

    /// Highest concurrent CONNECT count observed by the owner.
    pub fn peak_flows(&self) -> usize {
        self.shared.peak.load(Ordering::SeqCst)
    }

    /// Tasks currently tracked (running or completed-but-not-yet-reaped).
    pub fn tracked_tasks(&self) -> usize {
        self.tracker.tracked()
    }

    /// Total tasks spawned (monotonic, includes completed tasks).
    pub fn spawned_tasks(&self) -> usize {
        self.tracker.spawned()
    }

    /// Tasks that exited (normally or with an I/O error) before shutdown.
    pub fn completed_tasks(&self) -> usize {
        self.tracker.exited()
    }

    /// Stop new acceptance (CONNECT tasks and direct UDP attach) without
    /// joining/stopping tracked tasks or existing associations.
    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
    }

    /// Attach one fixed-destination UDP association to the same common owner.
    /// This is the existing UDP association path, not SOCKS5 UDP ASSOCIATE;
    /// the destination must be in the owner's UDP allowed list and the local
    /// port unique/non-zero. The owner's max associations applies. After
    /// `close`/`shutdown` new attaches are refused (the same admission
    /// contract as `spawn`); existing associations are not affected by
    /// `close` and are released by `shutdown`.
    pub fn attach_udp(
        &self,
        destination: SocketAddr,
        local_port: u16,
    ) -> Result<InternalUdpOwnerHandle, String> {
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err("entry closed".into());
        }
        self.owner.attach_udp(destination, local_port)
    }

    /// Test seam: the split sender/receiver used by the UDP ASSOCIATE relay,
    /// for the unit45 generation/reuse contract. Production uses the relay's
    /// internal attach path; this exposes the same owner operation to tests.
    #[cfg(test)]
    pub fn attach_udp_split_for_test(
        &self,
        destination: SocketAddr,
        local_port: u16,
    ) -> Result<(InternalUdpOwnerSender, InternalUdpOwnerReceiver), String> {
        self.owner.attach_udp_split(destination, local_port)
    }

    /// Number of active UDP associations on the shared owner (observability).
    pub fn active_udp_associations(&self) -> usize {
        self.owner.active_udp_associations()
    }

    /// The shared reservation sid (TCP stack and UDP associations use it).
    pub fn sid(&self) -> u64 {
        self.owner.sid()
    }

    /// The shared client virtual IP (TCP/UDP source address).
    pub fn client_ip(&self) -> Ipv4Addr {
        self.owner.client_ip()
    }

    /// Effective TCP stack MTU (configured MTU capped at 1400).
    pub fn effective_mtu(&self) -> u16 {
        self.owner.effective_mtu()
    }

    /// The shared TCP/UDP flow cap.
    pub fn max_flows(&self) -> usize {
        self.owner.max_flows()
    }

    /// Stop new acceptance, join tracked tasks within the bounded grace,
    /// release the shared owner (UDP associations, gate, registration, TCP
    /// stack, reservation/IPAM) in the owner's fixed order, and report both
    /// the task counts and the owner release. Consumes the owner (shutdown
    /// authority). If the task join/grace fails, the owner is not released
    /// and an error is returned (fail closed).
    pub async fn shutdown(self) -> Result<CommonEntryShutdownReport, String> {
        let (counts, tracked_at_shutdown) = self.tracker.shutdown(ENTRY_SHUTDOWN_GRACE).await?;
        self.shared.closed.store(true, Ordering::SeqCst);
        let owner = Arc::try_unwrap(self.owner)
            .map_err(|_| "common socks5 owner still has outstanding Arc clones".to_string())?;
        let owner_report = owner.shutdown().await?;
        Ok(CommonEntryShutdownReport {
            spawned: counts.spawned,
            tracked_at_shutdown,
            completed_ok: counts.completed_ok,
            io_errors: counts.io_errors,
            panicked: counts.panicked,
            timed_out_aborted: counts.timed_out_aborted,
            exited: counts.exited(),
            owner: owner_report,
        })
    }
}

#[cfg(test)]
mod udp_wire_tests {
    use super::*;

    /// RFC 1928 §7 UDP relay end point: RSV(2)=0, FRAG(1)=0, ATYP(1)=1,
    /// DST.ADDR(4), DST.PORT(2), DATA. It has no REP/BND fields; the
    /// 10-byte header is separate from the payload. The expected bytes are
    /// written independently of the encoder (fixed IPv4/port/payload).
    #[test]
    fn udp_reply_frame_matches_rfc1928_section7() {
        let frame = udp_reply_frame(Ipv4Addr::new(192, 0, 2, 20), 5353, b"hello");
        let mut expected = vec![0x00, 0x00, 0x00, 0x01];
        expected.extend_from_slice(&[192, 0, 2, 20]);
        expected.extend_from_slice(&5353u16.to_be_bytes());
        expected.extend_from_slice(b"hello");
        assert_eq!(frame, expected);
    }
}
