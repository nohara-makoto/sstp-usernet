//! Bridge one registered endpoint to the shared active `TcpStack` (U3 unit 20/21).
//!
//! The stack's bounded output channel carries raw IPv4 packets. They are
//! classified with the existing [`Router::route_ipv4`] -- the same validation
//! and delivery core the PPP/SSTP path uses -- and [`Route::Internal`] means
//! the router has already delivered the packet to the destination session
//! (or answered the router's own address). [`Route::Dropped`] was dropped by
//! the router.
//!
//! This component is intentionally internal-only: `GatewayLocal`, `Vxlan` and
//! `External` are not handled here. There is no NAT/VXLAN/GW fallback and a
//! non-internal route is never treated as a successful delivery.
//!
//! Inbound PPP frames delivered to this endpoint are split to raw IPv4 and
//! fed to the stack. Registration uses the existing RAII [`Registration`], so
//! the endpoint is removed when the bridge is dropped or shut down.
//!
//! Unit 21 makes the endpoint ownership explicit: [`TcpRouterBridge::spawn`]
//! takes one live [`crate::session::Reservation`] and a [`SessionGate`] bound
//! to that exact reservation. The sid, IP, owner and IPAM generation are
//! derived from the reservation (no arbitrary sid/IP arguments), and the
//! registration and IPAM reservation are both owned by the bridge. Normal
//! shutdown stops/joins the tasks and releases the registration before the
//! reservation/IPAM release; a drop or a registration failure follows the same
//! RAII order in reverse (tasks stopped, registration released, reservation
//! dropped last). See docs/u3/U21_OWNED_ACTIVE_ENDPOINT_LIFECYCLE.md.

#[cfg(feature = "wstp")]
use std::net::SocketAddr;
#[cfg(feature = "wstp")]
use std::pin::Pin;
#[cfg(feature = "wstp")]
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use netstack_smoltcp::smoltcp::wire::IpAddress;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

#[cfg(feature = "wstp")]
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(feature = "wstp")]
use wstp_experimental::relay::{
    relay_bidirectional, BoxedStream, EgressPolicy, InternalResolver, RelayLimits, ResolveFuture,
    ResolverContext,
};

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::{Reservation, ReservationIdentity, SessionGate};
#[cfg(feature = "wstp")]
use crate::tcp_buffer::Flow;
use crate::tcp_stack::TcpStack;

/// Bounded grace for one task/stack during a graceful shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Outcome of one task observed during a graceful shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    /// The task returned normally (or its input channel closed cleanly).
    NormalExited,
    /// The task panicked.
    Panicked,
    /// The task missed the bounded grace; it was aborted and joined. This is
    /// not a normal completion and must not be reported as one.
    TimedOutAborted,
}

impl TaskOutcome {
    fn is_normal(self) -> bool {
        matches!(self, TaskOutcome::NormalExited)
    }
}

/// Per-task and stack result of [`TcpRouterBridge::shutdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownReport {
    pub input_task: TaskOutcome,
    pub output_task: TaskOutcome,
    pub stack_clean: bool,
    pub all_clean: bool,
}

/// Immutable identity of the reservation a [`TcpRouterBridge`] owns, captured
/// at spawn from the reservation's registry/IPAM identity (not from mutable
/// reservation fields). This is the association the internal resolver compares
/// against the per-connection context; the WSTP CONNECT sid is kept separate
/// from the IPAM id/generation.
#[cfg_attr(not(feature = "wstp"), allow(dead_code))]
#[derive(Debug, Clone)]
struct ReservationBinding {
    reservation_id: u64,
    generation: u64,
    owner: String,
    ip: std::net::Ipv4Addr,
}

impl ReservationBinding {
    fn from_identity(identity: &ReservationIdentity) -> Self {
        Self {
            reservation_id: identity.session_id(),
            generation: identity.generation(),
            owner: identity.owner().to_string(),
            ip: identity.ip(),
        }
    }
}

/// Active TCP stack bound to one registered virtual endpoint.
///
/// The stack is an ordinary client of the virtual network; the router performs
/// the same anti-spoof, gate, MRU/TTL/checksum and internal delivery checks
/// as for PPP endpoints. No additional socket, policy, default or authorization
/// path is introduced.
///
/// The bridge owns one [`Reservation`] (IP/session-id ownership) and one
/// [`Registration`] (router endpoint). The sid/IP/owner/generation are not
/// independently configurable; they come from the reservation. The gate must
/// be tied to that same reservation.
pub struct TcpRouterBridge {
    stack: TcpStack,
    registration: Option<Registration>,
    input_task: Option<JoinHandle<()>>,
    output_task: Option<JoinHandle<()>>,
    reservation: Option<Reservation>,
    closing_gate: Option<SessionGate>,
    #[cfg_attr(not(feature = "wstp"), allow(dead_code))]
    binding: ReservationBinding,
    max_flows: usize,
}

impl TcpRouterBridge {
    /// Spawn the managed active-TCP endpoint for one live reservation.
    ///
    /// `reservation` supplies the sid, IP, owner and IPAM generation. `gate`
    /// must be tied to that exact reservation (same id, generation and
    /// alive-flag allocation); otherwise the call fails before any socket or
    /// registration is created. The stack MTU is also the endpoint MRU, and
    /// the IPAM generation is used as the stack epoch so flows from a previous
    /// incarnation of the same IP cannot be mixed with a new one.
    ///
    /// Internal only: stack output goes through `Router::route_ipv4` and only
    /// `Route::Internal` is treated as delivered. `GatewayLocal`, `Vxlan` and
    /// `External` are dropped with no fallback and no false success.
    pub async fn spawn(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        mtu: u16,
        max_flows: usize,
        idle_timeout: Duration,
    ) -> Result<Self, String> {
        if !gate.tied_to_reservation(&reservation) {
            return Err("gate is not tied to the reservation".to_string());
        }

        let sid = reservation.session_id();
        let ip = reservation.ip();
        let owner = reservation.username().to_string();
        let generation = reservation.generation();
        // Immutable ownership snapshot for the internal resolver, built from the
        // reservation's registry/IPAM identity (not from mutable fields).
        let binding = ReservationBinding::from_identity(&reservation.identity());
        let ip_octets = ip.octets();
        let client_ip = IpAddress::v4(ip_octets[0], ip_octets[1], ip_octets[2], ip_octets[3]);
        let subnet = router.subnet_cidr();
        let gateway = router.server_ip();
        let mru = mtu as usize;

        let (ppp_tx, ppp_rx) = mpsc::channel::<Vec<u8>>(64);
        let (stack_in_tx, stack_in_rx) = mpsc::channel::<Vec<u8>>(256);
        let (stack_tx, stack_out_rx) = mpsc::channel::<Vec<u8>>(256);
        let notify = Arc::new(Notify::new());

        let stack = TcpStack::spawn(
            client_ip,
            subnet,
            gateway,
            mtu,
            max_flows,
            idle_timeout,
            generation,
            Arc::clone(&notify),
            stack_in_rx,
            stack_tx,
        )
        .map_err(|e| format!("TcpStack::spawn: {e}"))?;

        // Register before exposing the endpoint. On failure the stack is
        // aborted and the reservation (local to this function) is dropped at
        // the end of the error path, so the IP/session id is not leaked.
        let registration = router
            .register(
                sid,
                ip,
                mru,
                mru,
                ppp_tx,
                gate.clone(),
                EntryMeta::new(EntryKind::TcpActive, owner),
            )
            .map_err(|e| {
                stack.abort_sync();
                format!("router register: {e}")
            })?;

        let mut bridge = Self {
            stack,
            registration: Some(registration),
            input_task: None,
            output_task: None,
            reservation: Some(reservation),
            closing_gate: Some(gate),
            binding,
            max_flows,
        };

        let input_task = tokio::spawn(async move {
            let mut rx = ppp_rx;
            let to_stack = stack_in_tx;
            while let Some(frame) = rx.recv().await {
                match ppp::split_ipv4(&frame) {
                    Ok(ipv4) => {
                        if to_stack.send(ipv4.to_vec()).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        // Only IPv4 is delivered to this endpoint by the router;
                        // a non-IPv4 frame is a contract violation and is
                        // dropped rather than reinterpreted.
                        tracing::debug!("tcp_bridge: dropping non-IPv4 frame: {e}");
                    }
                }
            }
        });

        let output_task = tokio::spawn(async move {
            let mut rx = stack_out_rx;
            while let Some(packet) = rx.recv().await {
                match router.route_ipv4(sid, &packet) {
                    // Already delivered by the router (peer or local echo).
                    Route::Internal => {}
                    Route::Dropped => {
                        tracing::debug!("tcp_bridge: router dropped packet");
                    }
                    Route::GatewayLocal { .. } | Route::Vxlan { .. } | Route::External { .. } => {
                        // Internal-only component: no fallback, no success.
                        tracing::debug!("tcp_bridge: non-internal route not handled; dropped");
                    }
                }
            }
        });

        bridge.input_task = Some(input_task);
        bridge.output_task = Some(output_task);
        Ok(bridge)
    }

    /// The shared active stack, for outbound application connections.
    pub fn stack(&self) -> &TcpStack {
        &self.stack
    }

    /// The bridge's flow cap. An internal entry built from this bridge uses it
    /// as its default admission limit so the entry never exceeds the underlying
    /// stack's finite capacity.
    pub fn max_flows(&self) -> usize {
        self.max_flows
    }

    /// Issue the trusted local binding for this bridge-owned reservation.
    ///
    /// This is the issuance boundary for the internal local entry: the principal
    /// must equal the reservation owner captured from the registry/IPAM identity,
    /// and the returned binding is derived from the bridge's immutable identity
    /// (not a live mutable reservation field). The caller must already
    /// legitimately hold this reservation; in the real path that is an
    /// authenticated, ready SSTP session. This function does not authenticate,
    /// mint a reservation, or fabricate PPP/Crypto Binding conditions.
    #[cfg(feature = "wstp")]
    pub fn local_binding(&self, principal: &str) -> Result<LocalBinding, String> {
        if principal != self.binding.owner {
            return Err(format!(
                "local principal '{principal}' does not own reservation '{}'",
                self.binding.owner
            ));
        }
        Ok(LocalBinding::from_reservation_binding(
            &self.binding,
            principal,
        ))
    }

    /// Immutable reservation identity captured at spawn (see
    /// [`ReservationBinding`]). The internal resolver requires an explicit
    /// per-connection association and does not infer ownership from the WSTP
    /// CONNECT sid.
    #[cfg(feature = "wstp")]
    fn reservation_binding(&self) -> &ReservationBinding {
        &self.binding
    }

    /// Open one normal connection from this endpoint's stack to `peer`.
    ///
    /// The returned flow is owned by this bridge's reservation, gate and
    /// registration; no new socket, policy, default route or authorization
    /// path is introduced. Hand it to [`relay_owned_flow`] to pass the
    /// already-owned flow to the existing WSTP relay.
    #[cfg(feature = "wstp")]
    pub async fn connect_internal(
        &self,
        peer: SocketAddr,
        timeout: Duration,
    ) -> std::io::Result<Flow> {
        self.stack()
            .connect(peer, timeout)
            .await
            .map_err(|e| std::io::Error::other(format!("internal TCP connect: {e}")))
    }

    /// Gracefully release the endpoint.
    ///
    /// Order: close the shared gate (no new deliveries) -> release the
    /// registration (the router drops the inbound sender, so the input task
    /// observes channel close and exits normally) -> join the input task ->
    /// stop the stack and wait for its runner to exit cleanly (which drops the
    /// stack output sender) -> join the output task -> drop the reservation
    /// (IP/session-id release last). No task is aborted in the normal path; a
    /// task that misses the bounded grace is aborted and reported as
    /// [`TaskOutcome::TimedOutAborted`].
    pub async fn shutdown(mut self) -> ShutdownReport {
        if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
        }
        // Dropping the registration removes the endpoint and drops the
        // router-side inbound sender, closing the input task's channel.
        self.registration = None;

        let input_task = join_task(self.input_task.take()).await;
        let stack_clean = self.stack.shutdown(SHUTDOWN_GRACE).await;
        let output_task = join_task(self.output_task.take()).await;

        // Release the IP/session id after the endpoint is gone and the tasks
        // are stopped; the gate's alive flag flips with this drop.
        let reservation = self.reservation.take();
        drop(reservation);

        ShutdownReport {
            input_task,
            output_task,
            stack_clean,
            all_clean: input_task.is_normal() && output_task.is_normal() && stack_clean,
        }
    }
}

impl Drop for TcpRouterBridge {
    fn drop(&mut self) {
        // Best-effort release for a panic/early drop path: close the gate,
        // unregister, stop/join tasks with abort only when they do not finish,
        // and drop the reservation last (RAII IPAM release). The graceful
        // `shutdown` path is the one that reports normal completion.
        if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
        }
        self.registration = None;
        if let Some(handle) = self.input_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.output_task.take() {
            handle.abort();
        }
        self.stack.abort_sync();
        self.reservation = None;
    }
}

/// Hand an already-owned internal flow to the existing WSTP relay.
///
/// Minimal adapter: `Flow` already implements `AsyncRead + AsyncWrite`, so
/// this adds no copy, queue, TCP stack or relay loop. The flow is consumed
/// and closed when the relay returns. `peer` is any owned full-duplex stream
/// (in-product, the other endpoint's flow/stream; in tests, a memory duplex).
/// The relay is the existing shared implementation; this boundary only moves
/// the already-owned flow into it.
#[cfg(feature = "wstp")]
pub async fn relay_owned_flow<P>(
    flow: Flow,
    peer: P,
    limits: RelayLimits,
    metrics_conn: u64,
) -> std::io::Result<()>
where
    P: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    relay_bidirectional(flow, peer, limits, metrics_conn).await
}

/// Thin adapter around an already-owned internal [`Flow`] so it can be boxed
/// as the upstream side of the existing WSTP relay.
///
/// `Flow` is already `AsyncRead + AsyncWrite`; this adds only the object-safe
/// `RelayStream` boundary and a non-secret `Debug` (flow id/epoch). It copies
/// no payload, owns no queue and starts no relay loop: the flow's lifetime
/// remains tied to the bridge that owns the reservation/registration.
#[cfg(feature = "wstp")]
struct InternalFlow {
    flow: Flow,
}

#[cfg(feature = "wstp")]
impl std::fmt::Debug for InternalFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InternalFlow")
            .field("id", &self.flow.id)
            .field("epoch", &self.flow.epoch)
            .finish()
    }
}

#[cfg(feature = "wstp")]
impl tokio::io::AsyncRead for InternalFlow {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.flow).poll_read(cx, buf)
    }
}

#[cfg(feature = "wstp")]
impl tokio::io::AsyncWrite for InternalFlow {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut this.flow).poll_write(cx, buf)
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.flow).poll_flush(cx)
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.flow).poll_shutdown(cx)
    }
}

/// Trusted internal resolver that returns a flow from an existing, legitimately
/// reserved/registered [`TcpRouterBridge`] to one pre-declared internal IPv4
/// destination/port.
///
/// This is the smallest adapter between the existing bridge-owned flows and
/// [`connect_egress_with_internal`]/`relay_bidirectional`: it creates a fresh
/// normal connection on the bridge's own stack per resolution (no cached flow,
/// no new relay loop, copy queue, TCP stack or external socket) and fails
/// closed for any other destination. The bridge is the trust boundary: only a
/// component that legitimately owns it can construct this resolver.
///
/// Before connecting, the resolver reuses the caller's already-approved
/// [`EgressPolicy`] (`ctx.policy`) and the explicit per-connection
/// [`SessionBinding`] (`ctx.binding`) and requires all of:
/// - the target is the pre-declared IPv4/port (`allowed`);
/// - the binding's reservation id/generation/owner/IP equal the bridge's
///   immutable [`ReservationBinding`] captured at spawn (not the live mutable
///   `Reservation` fields, and not the WSTP CONNECT sid);
/// - the binding's WSTP sid/principal/authz generation equal the context's
///   connection-time values;
/// - `ctx.policy.is_allowed(target)` (the existing policy decision).
///
/// Any mismatch is `PermissionDenied` with no external fallback. The WSTP
/// CONNECT id is never equated with the IPAM reservation id/generation, and
/// two connections sharing a bridge each carry their own binding record.
///
/// `Ok(None)`/external fallback is intentionally not produced.
///
/// Real `serve` wiring (`internal_resolver`) remains `None` for now; the
/// server passes an unbound binding so a resolver can never be fed a context
/// it cannot authorize. This is a reusable component plus its local memory
/// fixture, not a product path.
#[cfg(test)]
#[cfg(feature = "wstp")]
type FlowObserver = Arc<std::sync::Mutex<Vec<(u64, u64)>>>;

#[cfg(feature = "wstp")]
pub struct InternalFlowResolver {
    bridge: Arc<TcpRouterBridge>,
    allowed: SocketAddr,
    #[cfg(test)]
    observed: Option<FlowObserver>,
}

#[cfg(feature = "wstp")]
impl InternalFlowResolver {
    pub fn new(bridge: Arc<TcpRouterBridge>, allowed: SocketAddr) -> Self {
        Self {
            bridge,
            allowed,
            #[cfg(test)]
            observed: None,
        }
    }

    /// Test-only: records each resolved `(flow id, epoch)` so a fixture can
    /// prove that two connections used distinct flows on the same bridge/epoch.
    #[cfg(test)]
    pub fn with_observer(
        bridge: Arc<TcpRouterBridge>,
        allowed: SocketAddr,
        observed: FlowObserver,
    ) -> Self {
        Self {
            bridge,
            allowed,
            observed: Some(observed),
        }
    }
}

/// Reservation-only identity for the trusted local internal entry.
///
/// Deliberately has no WSTP session id and no WSTP authz generation: the local
/// entry is issued from an existing IPAM reservation (owner = issuer,
/// ip/reservation generation = address/lifetime handle) plus the authenticated
/// local principal. WSTP-specific identity stays with the WSTP binding and is
/// not fabricated for the local entry.
#[cfg(feature = "wstp")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    pub reservation_id: u64,
    pub reservation_generation: u64,
    pub owner: String,
    pub ip: std::net::Ipv4Addr,
    pub principal: String,
}

#[cfg(feature = "wstp")]
impl LocalBinding {
    /// Build a local binding from a bridge's immutable reservation binding.
    /// The caller must already be entitled to that reservation (see
    /// [`TcpRouterBridge::local_binding`]).
    fn from_reservation_binding(
        binding: &ReservationBinding,
        principal: impl Into<String>,
    ) -> Self {
        Self {
            reservation_id: binding.reservation_id,
            reservation_generation: binding.generation,
            owner: binding.owner.clone(),
            ip: binding.ip,
            principal: principal.into(),
        }
    }
}

/// Context for the local-only resolver (no WSTP session/authz fields).
#[cfg(feature = "wstp")]
pub struct LocalResolverContext {
    pub addr: String,
    pub port: u16,
    pub binding: LocalBinding,
    pub policy: EgressPolicy,
    pub deadline: std::time::Instant,
    pub cancel: Arc<AtomicBool>,
}

/// Internal-only resolution hook. Callers treat `Ok(None)` and `Err` as
/// "not served / denied" and stop; this path has no external fallback.
#[cfg(feature = "wstp")]
pub trait LocalResolver: Send + Sync {
    fn resolve_local(&self, ctx: LocalResolverContext) -> ResolveFuture;
}

#[cfg(feature = "wstp")]
impl InternalResolver for InternalFlowResolver {
    fn resolve(&self, ctx: ResolverContext) -> ResolveFuture {
        let bridge = Arc::clone(&self.bridge);
        let allowed = self.allowed;
        let local = LocalBinding {
            reservation_id: ctx.binding.reservation_id,
            reservation_generation: ctx.binding.reservation_generation,
            owner: ctx.binding.owner.clone(),
            ip: ctx.binding.ip,
            principal: ctx.binding.principal.clone(),
        };
        let wstp_identity = ctx.binding.wstp_session_id == ctx.session_id
            && ctx.binding.principal == ctx.principal
            && ctx.binding.authz_generation == ctx.authz_generation;
        let cancel = Arc::clone(&ctx.cancel);
        let deadline = ctx.deadline;
        let policy = ctx.policy.clone();
        let addr = ctx.addr;
        let port = ctx.port;
        #[cfg(test)]
        let observed = self.observed.clone();
        Box::pin(async move {
            if !wstp_identity {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolver WSTP identity does not match the connection binding",
                ));
            }
            let outcome = connect_internal_checked(
                &bridge, allowed, &addr, port, &local, &policy, deadline, &cancel,
            )
            .await;
            match outcome {
                Ok(Some((boxed, observed_flow))) => {
                    #[cfg(test)]
                    if let Some(observed) = &observed {
                        if let Some((flow_id, flow_epoch)) = observed_flow {
                            observed
                                .lock()
                                .expect("flow observer mutex")
                                .push((flow_id, flow_epoch));
                        }
                    }
                    #[cfg(not(test))]
                    let _ = observed_flow;
                    Ok(Some(boxed))
                }
                Ok(other) => Ok(other.map(|(boxed, _)| boxed)),
                Err(e) => Err(e),
            }
        })
    }
}

#[cfg(feature = "wstp")]
impl LocalResolver for InternalFlowResolver {
    fn resolve_local(&self, ctx: LocalResolverContext) -> ResolveFuture {
        let bridge = Arc::clone(&self.bridge);
        let allowed = self.allowed;
        let cancel = Arc::clone(&ctx.cancel);
        let deadline = ctx.deadline;
        let policy = ctx.policy.clone();
        let binding = ctx.binding;
        let addr = ctx.addr;
        let port = ctx.port;
        Box::pin(async move {
            connect_internal_checked(
                &bridge, allowed, &addr, port, &binding, &policy, deadline, &cancel,
            )
            .await
            .map(|outcome| outcome.map(|(stream, _)| stream))
        })
    }
}

/// Internal-only connect shared by the WSTP binding path and the local entry.
///
/// There is no gateway/external argument here: the destination must equal the
/// pre-declared internal address, the local binding must equal this bridge's
/// immutable reservation snapshot, and the caller's policy must allow it.
/// `Ok(None)` is never produced; callers stop on `Ok(None)`/`Err` without an
/// external fallback.
#[allow(clippy::too_many_arguments)]
#[cfg(feature = "wstp")]
async fn connect_internal_checked(
    bridge: &Arc<TcpRouterBridge>,
    allowed: SocketAddr,
    addr: &str,
    port: u16,
    binding: &LocalBinding,
    policy: &EgressPolicy,
    deadline: std::time::Instant,
    cancel: &Arc<AtomicBool>,
) -> std::io::Result<Option<(BoxedStream, Option<(u64, u64)>)>> {
    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "resolver context cancelled",
        ));
    }
    let now = std::time::Instant::now();
    if now >= deadline {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "resolver context deadline exceeded",
        ));
    }
    let target: std::net::IpAddr = addr.parse().map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "resolver context address is not an IP",
        )
    })?;
    if target != allowed.ip() || port != allowed.port() {
        // Pre-declared internal destination only. Fail closed; the caller must
        // not fall back to external on Err.
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "internal destination is not pre-declared",
        ));
    }
    // Bind the per-connection policy/identity to this bridge's immutable
    // reservation snapshot before opening any flow.
    let bridge_binding = bridge.reservation_binding();
    if binding.reservation_id != bridge_binding.reservation_id
        || binding.reservation_generation != bridge_binding.generation
        || binding.owner != bridge_binding.owner
        || binding.ip != bridge_binding.ip
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "resolver binding does not match the bridge reservation",
        ));
    }
    if !policy.is_allowed(target) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "effective egress policy does not allow the internal destination",
        ));
    }
    let flow = bridge.connect_internal(allowed, deadline - now).await?;
    let observed = if cfg!(test) {
        Some((flow.id, flow.epoch))
    } else {
        None
    };
    let boxed: BoxedStream = Box::pin(InternalFlow { flow });
    Ok(Some((boxed, observed)))
}

/// Join one task with a bounded grace, aborting it on timeout and reporting
/// that this is not a normal completion. Shared by the TCP bridge and the UDP
/// owner/association shutdown accounting so all components use the same
/// NormalExited/Panicked/TimedOutAborted vocabulary.
pub(crate) async fn join_task(handle: Option<JoinHandle<()>>) -> TaskOutcome {
    let Some(mut handle) = handle else {
        return TaskOutcome::NormalExited;
    };
    tokio::select! {
        res = &mut handle => {
            return match res {
                Ok(()) => TaskOutcome::NormalExited,
                Err(_) => TaskOutcome::Panicked,
            };
        }
        _ = tokio::time::sleep(SHUTDOWN_GRACE) => {}
    }
    // The task did not finish inside the grace: abort it and join so the
    // report is explicit that this is not a normal completion.
    handle.abort();
    let _ = handle.await;
    TaskOutcome::TimedOutAborted
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "wstp")]
    use crate::common_owner::{CommonOwnerConfig, CommonOwnerReleaseStep, InternalCommonOwner};
    #[cfg(feature = "wstp")]
    use crate::socks5_internal::{
        shutdown_flows, shutdown_flows_with_deadlines, CommonSocks5Config, EntrySpawnError,
        InternalSocks5CommonOwner, InternalSocks5Entry, InternalSocks5EntryOwner,
        InternalSocks5MultiEntryOwner, LocalPrincipal, UdpAssociateSupport, UdpAssociateTransport,
        UdpAssociateTransportFactory, UdpCloseSeam, UdpFlow,
    };
    #[cfg(feature = "wstp")]
    use crate::udp_internal::{InternalUdpAssociation, MAX_UDP_PAYLOAD};
    #[cfg(feature = "wstp")]
    use crate::udp_owner::{InternalUdpOwner, UdpOwnerReleaseStep};
    #[cfg(feature = "wstp")]
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::pin::Pin;
    #[cfg(feature = "wstp")]
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;
    use std::task::{Context, Poll};
    #[cfg(feature = "wstp")]
    use wstp_experimental::relay::{
        connect_egress_with_internal, AllowList, EgressPolicy, RelayLimits, SessionBinding,
    };

    use futures_util::{SinkExt, StreamExt};
    use netstack_smoltcp::StackBuilder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, watch, Notify};
    use tokio::time::timeout;

    use crate::config::ResolvedConfig;
    use crate::session::{IpAllocator, SessionRegistry};
    use crate::users::UsersFile;

    /// A test-only stream whose first read or write returns a real I/O error,
    /// so an owner task can produce `Ok(Err(_))` without relying on peer EOF
    /// (which is a clean half-close and is intentionally treated as normal).
    struct ErrOnFirstOp {
        inner: tokio::io::DuplexStream,
        failed: bool,
    }

    impl AsyncRead for ErrOnFirstOp {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            if !this.failed {
                this.failed = true;
                return Poll::Ready(Err(std::io::Error::other("injected read error")));
            }
            Pin::new(&mut this.inner).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for ErrOnFirstOp {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            let this = self.get_mut();
            if !this.failed {
                this.failed = true;
                return Poll::Ready(Err(std::io::Error::other("injected write error")));
            }
            Pin::new(&mut this.inner).poll_write(cx, buf)
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_flush(cx)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_shutdown(cx)
        }
    }

    fn router() -> Arc<Router> {
        Router::new(
            Ipv4Addr::new(10, 100, 0, 1),
            Ipv4Addr::new(10, 100, 0, 0),
            24,
            true,
            1400,
        )
    }

    /// A registry with a small dynamic pool, backed by a temporary config.
    /// Same construction pattern as the session tests; no host files are read.
    fn test_registry() -> Arc<SessionRegistry> {
        use std::sync::atomic::{AtomicU64, Ordering};

        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-u21-{}-{}", std::process::id(), id));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 16
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        let users: UsersFile = toml::from_str("").unwrap();
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        SessionRegistry::new(alloc)
    }

    async fn read_exactly<R: AsyncReadExt + Unpin>(
        reader: &mut R,
        buf: &mut [u8],
    ) -> std::io::Result<usize> {
        let mut read = 0;
        while read < buf.len() {
            match reader.read(&mut buf[read..]).await {
                Ok(0) => break,
                Ok(n) => read += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(read)
    }

    #[cfg(feature = "wstp")]
    fn test_ctx(
        addr: SocketAddr,
        principal: &str,
        session_id: u64,
        authz_generation: u64,
        timeout: Duration,
        policy: &EgressPolicy,
        binding: &SessionBinding,
    ) -> ResolverContext {
        ResolverContext {
            addr: addr.ip().to_string(),
            port: addr.port(),
            principal: principal.to_string(),
            session_id,
            authz_generation,
            policy: policy.clone(),
            binding: binding.clone(),
            deadline: std::time::Instant::now() + timeout,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[cfg(feature = "wstp")]
    async fn duplex_round_trip(d: &mut tokio::io::DuplexStream, payload: &[u8]) {
        d.write_all(payload).await.expect("write through relay");
        let mut echoed = vec![0u8; payload.len()];
        read_exactly(d, &mut echoed)
            .await
            .expect("read through relay");
        assert_eq!(echoed, payload, "relayed byte mismatch");
    }

    #[cfg(feature = "wstp")]
    async fn tcp_owner_for(
        router: Arc<Router>,
        owner_res: Reservation,
        peer_ip: Ipv4Addr,
        owner_name: &str,
    ) -> InternalSocks5CommonOwner {
        let owner_sid = owner_res.session_id();
        let owner_gen = owner_res.generation();
        let binding = LocalBinding {
            reservation_id: owner_sid,
            reservation_generation: owner_gen,
            owner: owner_name.to_string(),
            ip: owner_res.ip(),
            principal: owner_name.to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let gate = SessionGate::for_reservation(&owner_res, true, true, true, true);
        InternalSocks5CommonOwner::new(
            router,
            owner_res,
            gate,
            binding,
            policy,
            CommonSocks5Config {
                udp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                max_associations: 8,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new(owner_name),
        )
        .await
        .expect("tcp owner")
    }

    /// Passive netstack peer (B) registered with a reservation-derived sid/IP
    /// and a gate tied to that reservation. It owns the reservation, the
    /// registration and all product tasks; the external netstack runner is
    /// recorded separately (this fixture has no graceful API for it).
    struct PassivePeer {
        reservation: Option<Reservation>,
        registration: Option<Registration>,
        input_task: Option<JoinHandle<()>>,
        output_task: Option<JoinHandle<()>>,
        runner: Option<JoinHandle<std::io::Result<()>>>,
        accept_task: Option<JoinHandle<()>>,
        echo_tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
        shutdown_notify: Arc<Notify>,
    }

    #[derive(Debug)]
    enum RunnerOutcome {
        #[allow(dead_code)] // retained in the shutdown report/Debug output
        Exited(std::io::Result<()>),
        Panicked,
        TimedOutAborted,
        AlreadyDone,
    }

    struct PeerShutdownReport {
        input_task: TaskOutcome,
        output_task: TaskOutcome,
        accept_task: TaskOutcome,
        echo_tasks: Vec<TaskOutcome>,
        runner_result: RunnerOutcome,
    }

    /// Fixture-only peer echo behavior. The delayed variant sends one bounded
    /// reply after observing the client's EOF, then closes, so the unit35 test
    /// can exercise one-way EOF -> peer reply -> client read EOF independently.
    #[derive(Clone, Copy)]
    enum PeerEchoMode {
        Echo,
        DelayedEchoAfterClientEof,
    }

    async fn echo_connection_mode<S>(stream: S, mode: PeerEchoMode)
    where
        S: AsyncReadExt + AsyncWriteExt + Unpin,
    {
        let (mut rd, mut wr) = tokio::io::split(stream);
        let mut buf = [0u8; 4096];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) => {
                    if matches!(mode, PeerEchoMode::DelayedEchoAfterClientEof)
                        && wr.write_all(b"AFTER-CLIENT-EOF-FROM-PEER").await.is_err()
                    {
                        break;
                    }
                    // Dropping the split halves closes both directions; an
                    // explicit write shutdown can block on a peer that has
                    // already stopped reading the upstream, so avoid it here.
                    break;
                }
                Ok(n) => {
                    if wr.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    async fn spawn_passive_peer(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        mtu: u16,
    ) -> Result<PassivePeer, String> {
        spawn_passive_peer_mode(router, reservation, gate, mtu, PeerEchoMode::Echo).await
    }

    async fn spawn_passive_peer_mode(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        mtu: u16,
        mode: PeerEchoMode,
    ) -> Result<PassivePeer, String> {
        let sid = reservation.session_id();
        let ip = reservation.ip();
        let (ppp_tx, ppp_rx) = mpsc::channel::<Vec<u8>>(64);
        let registration = router
            .register(
                sid,
                ip,
                mtu as usize,
                mtu as usize,
                ppp_tx,
                gate.clone(),
                EntryMeta::new(EntryKind::Ppp, "passive-peer"),
            )
            .map_err(|e| format!("register peer: {e}"))?;

        let (server, runner, _udp, tcp_listener) = StackBuilder::default()
            .enable_udp(false)
            .enable_tcp(true)
            .enable_icmp(false)
            .mtu(1400)
            .build()
            .map_err(|e| format!("passive build: {e}"))?;
        let runner = tokio::spawn(runner.expect("passive runner"));
        let (mut server_sink, mut server_stream) = server.split();

        let input_task = tokio::spawn(async move {
            let mut rx = ppp_rx;
            while let Some(frame) = rx.recv().await {
                match ppp::split_ipv4(&frame) {
                    Ok(ipv4) => {
                        if server_sink.send(ipv4.to_vec()).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::debug!("peer: dropping non-IPv4 frame: {e}"),
                }
            }
        });

        let output_task = tokio::spawn(async move {
            while let Some(packet) = server_stream.next().await {
                match packet {
                    Ok(packet) => match router.route_ipv4(sid, &packet[..]) {
                        Route::Internal | Route::Dropped => {}
                        Route::GatewayLocal { .. }
                        | Route::Vxlan { .. }
                        | Route::External { .. } => {
                            // The fixture peer has no NAT/VXLAN path; dropping
                            // a non-internal packet is fail-closed.
                            tracing::debug!("peer: non-internal route dropped");
                        }
                    },
                    Err(_) => break,
                }
            }
        });

        let echo_tasks = Arc::new(Mutex::new(Vec::new()));
        let shutdown_notify = Arc::new(Notify::new());
        let accept_notify = Arc::clone(&shutdown_notify);
        let echo_slot = Arc::clone(&echo_tasks);
        let accept_task = tokio::spawn(async move {
            let mut listener = tcp_listener.expect("tcp listener");
            loop {
                tokio::select! {
                    maybe = listener.next() => {
                        let Some((stream, _local, _remote)) = maybe else {
                            break;
                        };
                        let echo = tokio::spawn(echo_connection_mode(stream, mode));
                        echo_slot.lock().unwrap().push(echo);
                    }
                    _ = accept_notify.notified() => break,
                }
            }
        });

        Ok(PassivePeer {
            reservation: Some(reservation),
            registration: Some(registration),
            input_task: Some(input_task),
            output_task: Some(output_task),
            runner: Some(runner),
            accept_task: Some(accept_task),
            echo_tasks,
            shutdown_notify,
        })
    }

    impl PassivePeer {
        async fn shutdown(mut self) -> PeerShutdownReport {
            // Stop the listener first, then unregister (closing the input
            // channel), then stop the external runner and join the product
            // tasks. The external runner is fixture infrastructure: record
            // its actual join result instead of pretending it is clean.
            self.shutdown_notify.notify_waiters();

            self.registration = None;

            let runner = self.runner.take();
            let runner_result = match runner {
                Some(mut handle) => {
                    let joined = tokio::select! {
                        res = &mut handle => Some(res),
                        _ = tokio::time::sleep(SHUTDOWN_GRACE) => None,
                    };
                    match joined {
                        Some(Ok(res)) => RunnerOutcome::Exited(res),
                        Some(Err(_)) => RunnerOutcome::Panicked,
                        None => {
                            handle.abort();
                            let _ = handle.await;
                            RunnerOutcome::TimedOutAborted
                        }
                    }
                }
                None => RunnerOutcome::AlreadyDone,
            };

            let input_task = join_task(self.input_task.take()).await;
            let output_task = join_task(self.output_task.take()).await;
            let accept_task = join_task(self.accept_task.take()).await;
            let echo_tasks = {
                let mut slot = self.echo_tasks.lock().unwrap();
                slot.drain(..).collect::<Vec<_>>()
            };
            let echo_outcomes =
                futures_util::future::join_all(echo_tasks.into_iter().map(|h| join_task(Some(h))))
                    .await;

            // Reservation/IPAM release last, after the registration and all
            // tasks are stopped.
            let reservation = self.reservation.take();
            drop(reservation);

            PeerShutdownReport {
                input_task,
                output_task,
                accept_task,
                echo_tasks: echo_outcomes,
                runner_result,
            }
        }
    }

    #[tokio::test]
    async fn unit21_active_endpoint_lifecycle_owned_reservation() {
        let reg = test_registry();
        let router = router();

        // A: active endpoint; B: passive echo peer. Both are ordinary
        // reservations from the same SessionRegistry/IPAM.
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        assert_eq!(a.ip(), Ipv4Addr::new(10, 100, 0, 100));
        assert_eq!(b.ip(), Ipv4Addr::new(10, 100, 0, 101));
        // Copy the identity fields before the endpoints move the reservations.
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);
        assert!(gate_a.tied_to_reservation(&a));
        assert!(
            !gate_a.tied_to_reservation(&b),
            "gate must not be swappable"
        );

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let endpoint_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");

        assert_eq!(
            router.entry(a_sid).map(|(ip, _)| ip),
            Some(a_ip),
            "A not registered"
        );
        assert_eq!(
            router.entry(b_sid).map(|(ip, _)| ip),
            Some(b_ip),
            "B not registered"
        );

        // 32 KiB A->B, chunked writes, full byte match, half-close EOF.
        let payload: Vec<u8> = (0..32 * 1024)
            .map(|i: u32| (i.wrapping_mul(31).wrapping_add(7)) as u8)
            .collect();
        let exchange = async {
            let mut flow = endpoint_a
                .stack()
                .connect(
                    SocketAddr::new(IpAddr::V4(b_ip), 12345),
                    Duration::from_secs(5),
                )
                .await
                .expect("A->B internal connect");

            let mut written = 0usize;
            while written < payload.len() {
                let end = (written + 1024).min(payload.len());
                flow.write_all(&payload[written..end])
                    .await
                    .expect("write payload");
                written = end;
                tokio::time::sleep(Duration::from_millis(2)).await;
            }

            let mut echoed = vec![0u8; payload.len()];
            let n = read_exactly(&mut flow, &mut echoed)
                .await
                .expect("read echo");
            assert_eq!(n, payload.len(), "echo length mismatch");
            assert_eq!(echoed, payload, "echo bytes mismatch");

            // Half-close: B's echo sees EOF and closes; A observes clean EOF.
            flow.shutdown().await.expect("flow shutdown");
            let mut tail = [0u8; 1];
            let eof = timeout(Duration::from_secs(5), flow.read(&mut tail))
                .await
                .expect("eof timeout")
                .expect("read eof");
            assert_eq!(eof, 0, "expected clean EOF after half-close");
        };
        tokio::time::timeout(Duration::from_secs(30), exchange)
            .await
            .expect("overall exchange timeout");

        // Non-internal destinations must not be treated as internal success:
        // the bridge drops them (no NAT/GW/VXLAN fallback).
        assert!(
            endpoint_a
                .stack()
                .connect(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 200)), 12345),
                    Duration::from_secs(2),
                )
                .await
                .is_err(),
            "unassigned in-subnet destination must not succeed"
        );
        assert!(
            endpoint_a
                .stack()
                .connect(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53),
                    Duration::from_secs(2),
                )
                .await
                .is_err(),
            "external destination must not succeed without an external path"
        );

        // Normal release A: tasks joined, registration released, IPAM released.
        let report_a = endpoint_a.shutdown().await;
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A flow generation must be rejected after release"
        );

        // IP reuse: C gets A's IP with a new generation; the old generation
        // is rejected and the new one is current.
        let c = reg.reserve("u3", None).expect("reserve C");
        let c_sid = c.session_id();
        let c_ip = c.ip();
        let c_gen = c.generation();
        assert_eq!(c_ip, a_ip, "IP should be reused after A release");
        assert_ne!(c_gen, a_gen, "reuse must get a new generation");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "old flow generation must be rejected"
        );
        assert!(
            reg.deliver_if_current("u3", c_gen, Some(c_ip)).is_ok(),
            "new generation must be current"
        );

        // New active endpoint C on the reused IP: C->B roundtrip.
        let gate_c = SessionGate::for_reservation(&c, true, true, true, true);
        let endpoint_c = TcpRouterBridge::spawn(
            Arc::clone(&router),
            c,
            gate_c,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active C");
        let payload2 = b"SECOND-ENDPOINT-ROUNDTRIP";
        let exchange2 = async {
            let mut flow = endpoint_c
                .stack()
                .connect(
                    SocketAddr::new(IpAddr::V4(b_ip), 12345),
                    Duration::from_secs(5),
                )
                .await
                .expect("C->B internal connect");
            flow.write_all(payload2).await.expect("write C");
            let mut echoed = vec![0u8; payload2.len()];
            let n = read_exactly(&mut flow, &mut echoed)
                .await
                .expect("read echo C");
            assert_eq!(n, payload2.len(), "C echo length mismatch");
            assert_eq!(echoed, payload2, "C echo bytes mismatch");
            flow.shutdown().await.expect("flow shutdown C");
            let mut tail = [0u8; 1];
            let eof = timeout(Duration::from_secs(5), flow.read(&mut tail))
                .await
                .expect("eof timeout C")
                .expect("read eof C");
            assert_eq!(eof, 0, "expected clean EOF C after half-close");
        };
        tokio::time::timeout(Duration::from_secs(30), exchange2)
            .await
            .expect("overall exchange C timeout");

        let report_c = endpoint_c.shutdown().await;
        assert!(report_c.all_clean, "C shutdown not clean: {report_c:?}");
        assert_eq!(router.entry(c_sid), None, "C registration not released");
        assert!(
            reg.deliver_if_current("u3", c_gen, Some(c_ip)).is_err(),
            "C IPAM not released"
        );

        // Normal release B: every product task is joined individually; the
        // external netstack runner result is recorded and not claimed clean.
        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited, TaskOutcome::NormalExited],
            "B echo tasks"
        );
        assert!(
            matches!(
                report_b.runner_result,
                RunnerOutcome::Exited(_) | RunnerOutcome::Panicked | RunnerOutcome::TimedOutAborted
            ),
            "B external runner result must be recorded: {:?}",
            report_b.runner_result
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    #[tokio::test]
    #[cfg(feature = "wstp")]
    async fn unit30_two_connections_same_stack_relayed_roundtrip_and_half_close_independent() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let endpoint_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        assert_eq!(
            router.entry(a_sid).map(|(ip, _)| ip),
            Some(a_ip),
            "A not registered"
        );
        assert_eq!(
            router.entry(b_sid).map(|(ip, _)| ip),
            Some(b_ip),
            "B not registered"
        );

        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);

        async fn round_trip(d: &mut tokio::io::DuplexStream, payload: &[u8]) {
            d.write_all(payload).await.expect("write through relay");
            let mut echoed = vec![0u8; payload.len()];
            read_exactly(d, &mut echoed)
                .await
                .expect("read through relay");
            assert_eq!(echoed, payload, "relayed byte mismatch");
        }

        // Two separate normal connections from the same reservation/stack.
        let flow1 = endpoint_a
            .connect_internal(dest, Duration::from_secs(5))
            .await
            .expect("A connection 1");
        let flow2 = endpoint_a
            .connect_internal(dest, Duration::from_secs(5))
            .await
            .expect("A connection 2");
        assert_ne!(flow1.id, flow2.id, "connections must be distinct flows");
        assert_eq!(flow1.epoch, flow2.epoch, "same stack epoch");

        // Relay each already-owned flow to an independent local memory duplex.
        // The passive peer B echoes on the far side of each flow, so the
        // round trip exercises the real internal path and the existing relay.
        let (mut d1_local, d1_relay) = tokio::io::duplex(16 * 1024);
        let (mut d2_local, d2_relay) = tokio::io::duplex(16 * 1024);
        let relay1 = tokio::spawn(relay_owned_flow(
            flow1,
            d1_relay,
            RelayLimits::disabled(),
            0,
        ));
        let relay2 = tokio::spawn(relay_owned_flow(
            flow2,
            d2_relay,
            RelayLimits::disabled(),
            0,
        ));

        tokio::time::timeout(Duration::from_secs(20), async {
            round_trip(&mut d1_local, b"UNIT30-PAIR-1").await;
            round_trip(&mut d2_local, b"UNIT30-PAIR-2").await;
        })
        .await
        .expect("initial round trips");

        // One normal half-close/EOF on pair 1 must not disturb pair 2.
        d1_local.shutdown().await.expect("half-close pair 1");
        tokio::time::timeout(Duration::from_secs(10), relay1)
            .await
            .expect("relay 1 did not finish")
            .expect("relay 1 task")
            .expect("relay 1 ok");

        round_trip(&mut d2_local, b"UNIT30-PAIR-2-AFTER").await;

        // Final termination of both connections, then endpoint cleanup.
        d2_local.shutdown().await.expect("half-close pair 2");
        tokio::time::timeout(Duration::from_secs(10), relay2)
            .await
            .expect("relay 2 did not finish")
            .expect("relay 2 task")
            .expect("relay 2 ok");

        let report_a = endpoint_a.shutdown().await;
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited, TaskOutcome::NormalExited],
            "B echo tasks"
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    #[tokio::test]
    #[cfg(feature = "wstp")]
    async fn unit31_internal_resolver_flow_to_relay_two_connections() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let endpoint_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        assert_eq!(
            router.entry(a_sid).map(|(ip, _)| ip),
            Some(a_ip),
            "A not registered"
        );
        assert_eq!(
            router.entry(b_sid).map(|(ip, _)| ip),
            Some(b_ip),
            "B not registered"
        );

        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let endpoint_a = Arc::new(endpoint_a);
        let observed = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let resolver = Arc::new(InternalFlowResolver::with_observer(
            Arc::clone(&endpoint_a),
            dest,
            Arc::clone(&observed),
        ));
        let conn_timeout = Duration::from_secs(5);
        let sid = 0x5753545000000001u64;
        let authz = 1u64;

        // Test-only explicit /32 policy for the pre-declared internal peer.
        // The old default allowed only global unicast and did not cover the
        // private virtual LAN. The binding is per connection but points at
        // the same bridge reservation.
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let binding_a = SessionBinding {
            wstp_session_id: sid,
            principal: "u1".to_string(),
            authz_generation: authz,
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
        };
        let binding_b = SessionBinding {
            wstp_session_id: sid + 1,
            ..binding_a.clone()
        };

        let (mut local1, d1) = tokio::io::duplex(16 * 1024);
        let (mut local2, d2) = tokio::io::duplex(16 * 1024);
        let policy1 = policy.clone();
        let binding1 = binding_a.clone();
        let resolver1 = Arc::clone(&resolver);
        let relay1 = tokio::spawn(async move {
            let upstream = connect_egress_with_internal(
                test_ctx(dest, "u1", sid, authz, conn_timeout, &policy1, &binding1),
                &policy1,
                None,
                Some(resolver1.as_ref()),
                conn_timeout,
            )
            .await
            .expect("resolver connection 1");
            relay_bidirectional(d1, upstream, RelayLimits::disabled(), 0)
                .await
                .expect("relay 1");
        });
        let policy2 = policy.clone();
        let binding2 = binding_b.clone();
        let resolver2 = Arc::clone(&resolver);
        let relay2 = tokio::spawn(async move {
            let upstream = connect_egress_with_internal(
                test_ctx(
                    dest,
                    "u1",
                    sid + 1,
                    authz,
                    conn_timeout,
                    &policy2,
                    &binding2,
                ),
                &policy2,
                None,
                Some(resolver2.as_ref()),
                conn_timeout,
            )
            .await
            .expect("resolver connection 2");
            relay_bidirectional(d2, upstream, RelayLimits::disabled(), 0)
                .await
                .expect("relay 2");
        });

        timeout(Duration::from_secs(20), async {
            duplex_round_trip(&mut local1, b"UNIT31-PAIR-1").await;
            duplex_round_trip(&mut local2, b"UNIT31-PAIR-2").await;
        })
        .await
        .expect("initial round trips");

        // Two distinct flows on the same bridge/epoch; the resolver must not
        // cache or merge them. unit30 separately asserts direct flow ids.
        {
            let seen = observed.lock().unwrap();
            assert_eq!(seen.len(), 2, "expected two resolved flows: {seen:?}");
            assert_ne!(seen[0].0, seen[1].0, "flows must be distinct");
            assert_eq!(seen[0].1, seen[1].1, "same stack epoch");
        }

        // Non-allowed destination is fail-closed: resolver Err, no external
        // fallback (the resolver returns before any gateway/external connect).
        let denied = connect_egress_with_internal(
            test_ctx(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53),
                "u1",
                sid,
                authz,
                conn_timeout,
                &policy,
                &binding_a,
            ),
            &policy,
            None,
            Some(resolver.as_ref()),
            conn_timeout,
        )
        .await;
        assert!(denied.is_err(), "non-allowed destination must fail closed");

        // One-sided termination on pair 1: client EOF, clean EOF on the client
        // side, relay 1 exits, and pair 2 continues.
        local1.shutdown().await.expect("half-close pair 1");
        let mut eof = [0u8; 1];
        let n = timeout(Duration::from_secs(10), local1.read(&mut eof))
            .await
            .expect("client EOF timeout")
            .expect("client EOF read");
        assert_eq!(
            n, 0,
            "client must observe clean EOF after one-sided termination"
        );
        timeout(Duration::from_secs(10), relay1)
            .await
            .expect("relay 1 did not finish")
            .expect("relay 1 task");

        duplex_round_trip(&mut local2, b"UNIT31-PAIR-2-AFTER").await;

        // Final termination of pair 2, then endpoint cleanup.
        local2.shutdown().await.expect("half-close pair 2");
        timeout(Duration::from_secs(10), relay2)
            .await
            .expect("relay 2 did not finish")
            .expect("relay 2 task");

        drop(resolver);
        let endpoint_a = match Arc::try_unwrap(endpoint_a) {
            Ok(bridge) => bridge,
            Err(_) => panic!("resolver Arc still held after relay joins"),
        };
        let report_a = endpoint_a.shutdown().await;
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited, TaskOutcome::NormalExited],
            "B echo tasks"
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    #[tokio::test]
    #[cfg(feature = "wstp")]
    async fn unit32_internal_resolver_policy_binding_rejects_mismatch() {
        let reg = test_registry();
        let router = router();

        // Only the active bridge is needed: every unit32 case must fail in
        // the resolver before opening a flow, so no passive peer is required.
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let endpoint_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let endpoint_a = Arc::new(endpoint_a);

        let dest_ip = Ipv4Addr::new(10, 100, 0, 101);
        let dest = SocketAddr::new(IpAddr::V4(dest_ip), 12345);
        let observed = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let resolver = Arc::new(InternalFlowResolver::with_observer(
            Arc::clone(&endpoint_a),
            dest,
            Arc::clone(&observed),
        ));
        let conn_timeout = Duration::from_secs(2);
        let sid = 0x5753545000000001u64;

        let allow_policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(dest_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let deny_policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(dest_ip, 32)]),
            deny_cidrs: vec![(dest_ip, 32)],
            allow_public: false,
        };
        let binding = SessionBinding {
            wstp_session_id: sid,
            principal: "u1".to_string(),
            authz_generation: 1,
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
        };

        // Policy deny wins even with an otherwise matching binding.
        assert!(
            connect_egress_with_internal(
                test_ctx(dest, "u1", sid, 1, conn_timeout, &deny_policy, &binding),
                &deny_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "deny must reject before connect"
        );

        // Binding owner/reservation/WSTP sid/authz mismatches must all fail
        // closed without opening a flow.
        let mut wrong_owner = binding.clone();
        wrong_owner.owner = "u2".to_string();
        assert!(
            connect_egress_with_internal(
                test_ctx(
                    dest,
                    "u1",
                    sid,
                    1,
                    conn_timeout,
                    &allow_policy,
                    &wrong_owner
                ),
                &allow_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "owner mismatch must reject"
        );

        let mut wrong_reservation = binding.clone();
        wrong_reservation.reservation_id = a_sid + 1;
        assert!(
            connect_egress_with_internal(
                test_ctx(
                    dest,
                    "u1",
                    sid,
                    1,
                    conn_timeout,
                    &allow_policy,
                    &wrong_reservation
                ),
                &allow_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "reservation mismatch must reject"
        );

        let mut wrong_sid = binding.clone();
        wrong_sid.wstp_session_id = sid + 1;
        assert!(
            connect_egress_with_internal(
                test_ctx(
                    dest,
                    "u1",
                    sid + 1,
                    1,
                    conn_timeout,
                    &allow_policy,
                    &wrong_sid
                ),
                &allow_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "WSTP sid mismatch must reject"
        );

        let mut wrong_authz = binding.clone();
        wrong_authz.authz_generation = 2;
        assert!(
            connect_egress_with_internal(
                test_ctx(
                    dest,
                    "u1",
                    sid,
                    2,
                    conn_timeout,
                    &allow_policy,
                    &wrong_authz
                ),
                &allow_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "authz generation mismatch must reject"
        );

        // A policy that allows an unrelated global address must still not
        // bypass the pre-declared destination check.
        let public_policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(Ipv4Addr::new(8, 8, 8, 8), 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        assert!(
            connect_egress_with_internal(
                test_ctx(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53),
                    "u1",
                    sid,
                    1,
                    conn_timeout,
                    &public_policy,
                    &binding,
                ),
                &public_policy,
                None,
                Some(resolver.as_ref()),
                conn_timeout,
            )
            .await
            .is_err(),
            "non-pre-declared destination must reject"
        );

        assert!(
            observed.lock().unwrap().is_empty(),
            "no flow may be opened by any rejected binding/policy"
        );

        drop(resolver);
        let endpoint_a = match Arc::try_unwrap(endpoint_a) {
            Ok(bridge) => bridge,
            Err(_) => panic!("resolver Arc still held after rejected attempts"),
        };
        let report_a = endpoint_a.shutdown().await;
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );
    }

    #[tokio::test]
    async fn unit21_rejects_gate_for_other_reservation() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        // A's reservation with B's gate must be refused before any
        // registration; A's reservation is then released (IPAM free).
        let result = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_b,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await;
        assert!(result.is_err(), "cross-reservation gate must be rejected");
        assert_eq!(router.entry(a_sid), None, "must not register A");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A reservation must be released on rejection"
        );
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_ok(),
            "B reservation must remain untouched"
        );
        assert_eq!(
            router.entry(b_sid),
            None,
            "B must not be registered by this call"
        );
    }

    #[tokio::test]
    async fn unit21_registration_failure_releases_reservation() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let (dummy_tx, _dummy_rx) = mpsc::channel::<Vec<u8>>(4);
        let dummy = router
            .register(
                a_sid,
                a_ip,
                1400,
                1400,
                dummy_tx,
                gate_a.clone(),
                EntryMeta::new(EntryKind::Ppp, "dummy"),
            )
            .expect("dummy registration");

        // The bridge owns A and tries to register the same sid/IP twice; it
        // must fail, abort its stack, and drop the reservation (IPAM release).
        let result = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await;
        assert!(result.is_err(), "duplicate sid/IP registration must fail");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "bridge reservation must be released on registration failure"
        );
        // The dummy endpoint is test-owned and still registered; remove it so
        // the test registry does not leak it.
        drop(dummy);
    }

    #[tokio::test]
    async fn unit21_drop_releases_endpoint_and_reservation() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let endpoint = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        assert_eq!(router.entry(a_sid).map(|(ip, _)| ip), Some(a_ip));
        drop(endpoint);
        assert_eq!(
            router.entry(a_sid),
            None,
            "Drop must unregister the endpoint"
        );
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "Drop must release the reservation/IPAM"
        );
    }

    // --- U3 unit33: trusted internal SOCKS5 CONNECT entry (memory fixtures) ---

    #[cfg(feature = "wstp")]
    async fn socks5_greet_no_auth(client: &mut tokio::io::DuplexStream) {
        client.write_all(&[5, 1, 0]).await.expect("socks5 greeting");
        let mut rep = [0u8; 2];
        read_exactly(client, &mut rep)
            .await
            .expect("socks5 greeting reply");
        assert_eq!(rep, [5, 0], "no-auth method must be selected");
    }

    /// IPv4 CONNECT with a raw ATYP/address/port; returns the 10-byte reply.
    #[cfg(feature = "wstp")]
    async fn socks5_connect_raw(
        client: &mut tokio::io::DuplexStream,
        atyp: u8,
        addr: &[u8],
        port: u16,
    ) -> [u8; 10] {
        let mut req = vec![5u8, 1, 0, atyp];
        req.extend_from_slice(addr);
        req.extend_from_slice(&port.to_be_bytes());
        client.write_all(&req).await.expect("socks5 CONNECT write");
        let mut rep = [0u8; 10];
        read_exactly(client, &mut rep)
            .await
            .expect("socks5 CONNECT reply");
        rep
    }

    #[cfg(feature = "wstp")]
    async fn socks5_connect_ipv4(
        client: &mut tokio::io::DuplexStream,
        ip: Ipv4Addr,
        port: u16,
    ) -> [u8; 10] {
        socks5_connect_raw(client, 0x01, &ip.octets(), port).await
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit33_internal_socks5_connect_roundtrip_and_release() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A (bridge owner)");
        let b = reg.reserve("u2", None).expect("reserve B (echo target)");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");

        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        // Test-only explicit /32 policy for the pre-declared internal peer.
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let binding = LocalBinding {
            principal: "u1".to_string(),
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
        };
        let entry = InternalSocks5Entry::new(
            Arc::new(bridge_a),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
        );

        let (mut client, server) = tokio::io::duplex(16 * 1024);
        let entry_task = tokio::spawn({
            let entry = entry.clone();
            async move { entry.serve(server).await }
        });

        socks5_greet_no_auth(&mut client).await;
        let rep = socks5_connect_ipv4(&mut client, b_ip, 12345).await;
        assert_eq!(rep[0], 5, "reply VER");
        assert_eq!(rep[1], 0x00, "CONNECT must succeed after internal connect");
        assert_eq!(rep[2], 0, "reply RSV");
        assert_eq!(rep[3], 1, "reply BND.ATYP IPv4");

        let payload = b"UNIT33-SOCKS5-ROUNDTRIP";
        client.write_all(payload).await.expect("write payload");
        let mut echoed = vec![0u8; payload.len()];
        read_exactly(&mut client, &mut echoed)
            .await
            .expect("read echo");
        assert_eq!(echoed, payload, "relayed byte mismatch");

        // Normal termination: client half-close, entry exits cleanly, then the
        // bridge/registration/IPAM are released.
        client.shutdown().await.expect("client half-close");
        let report = timeout(Duration::from_secs(10), entry_task)
            .await
            .expect("entry did not finish")
            .expect("entry task");
        assert!(report.is_ok(), "entry must exit cleanly");
        assert_eq!(entry.active_flows(), 0, "flow counter must be released");
        assert_eq!(entry.peak_flows(), 1, "peak flow count");

        let report_a = entry.shutdown().await.expect("entry shutdown");
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited],
            "B echo task"
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit33_internal_socks5_rejects_undeclared_udp_and_bad_binding() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);

        // Nothing listens on 12399: an allowed address/port that fails to
        // connect, so a success reply must never be produced.
        let b_ip = Ipv4Addr::new(10, 100, 0, 101);
        let allowed = SocketAddr::new(IpAddr::V4(b_ip), 12399);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let binding = LocalBinding {
            principal: "u1".to_string(),
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
        };
        // 1) allowed address/port, internal connect fails -> 0x01 (no early 0x00).
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn({
                let entry = entry.clone();
                async move { entry.serve(server).await }
            });
            socks5_greet_no_auth(&mut client).await;
            let rep = socks5_connect_ipv4(&mut client, b_ip, 12399).await;
            assert_ne!(rep[1], 0x00, "no success without an internal connection");
            assert_eq!(rep[1], 0x01, "internal connect failure must be 0x01");
            assert_eq!(entry.active_flows(), 0, "refused flow must not be counted");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 2) domain ATYP is not resolved/reachable at this entry -> 0x02.
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            socks5_greet_no_auth(&mut client).await;
            let name = b"internal.example";
            let mut addr = Vec::new();
            addr.push(name.len() as u8);
            addr.extend_from_slice(name);
            let rep = socks5_connect_raw(&mut client, 0x03, &addr, 12399).await;
            assert_eq!(rep[1], 0x02, "domain target must not be resolved");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 3) UDP ASSOCIATE is not part of this unit -> 0x07.
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            socks5_greet_no_auth(&mut client).await;
            let mut req = vec![5u8, 0x03, 0, 0x01];
            req.extend_from_slice(&b_ip.octets());
            req.extend_from_slice(&12399u16.to_be_bytes());
            client.write_all(&req).await.expect("UDP ASSOCIATE write");
            let mut rep = [0u8; 10];
            read_exactly(&mut client, &mut rep)
                .await
                .expect("UDP ASSOCIATE reply");
            assert_eq!(rep[1], 0x07, "UDP ASSOCIATE must be 0x07");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 4) unsupported CMD (BIND 0x02) -> 0x07.
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            socks5_greet_no_auth(&mut client).await;
            let mut req = vec![5u8, 0x02, 0, 0x01];
            req.extend_from_slice(&b_ip.octets());
            req.extend_from_slice(&12399u16.to_be_bytes());
            client.write_all(&req).await.expect("BIND write");
            let mut rep = [0u8; 10];
            read_exactly(&mut client, &mut rep)
                .await
                .expect("BIND reply");
            assert_eq!(rep[1], 0x07, "unsupported CMD must be 0x07");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 5) binding mismatch (reservation id) -> 0x02 before any flow.
        let mut wrong_binding = binding.clone();
        wrong_binding.reservation_id = a_sid + 1;
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                wrong_binding,
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            socks5_greet_no_auth(&mut client).await;
            let rep = socks5_connect_ipv4(&mut client, b_ip, 12399).await;
            assert_eq!(rep[1], 0x02, "binding mismatch must be 0x02");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 6) policy deny wins -> 0x02 before any flow.
        let deny_policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: vec![(b_ip, 32)],
            allow_public: false,
        };
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                deny_policy,
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            socks5_greet_no_auth(&mut client).await;
            let rep = socks5_connect_ipv4(&mut client, b_ip, 12399).await;
            assert_eq!(rep[1], 0x02, "policy deny must be 0x02");
            client.shutdown().await.ok();
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        // 7) no no-auth method -> 0xFF and close; the CONNECT is not processed.
        {
            let (mut client, server) = tokio::io::duplex(4 * 1024);
            let entry = InternalSocks5Entry::new(
                Arc::clone(&bridge_arc),
                allowed,
                LocalPrincipal::new("u1"),
                binding.clone(),
                policy.clone(),
                Duration::from_secs(5),
                Duration::from_secs(2),
                RelayLimits::disabled(),
            );
            let serve = tokio::spawn(async move { entry.serve(server).await });
            client
                .write_all(&[5, 1, 0x02])
                .await
                .expect("greeting write");
            let mut rep = [0u8; 2];
            read_exactly(&mut client, &mut rep)
                .await
                .expect("greeting reply");
            assert_eq!(rep, [5, 0xFF], "rejected method must get 0xFF");
            // The entry must close without reading/answering a CONNECT.
            let mut req = vec![5u8, 1, 0, 0x01];
            req.extend_from_slice(&b_ip.octets());
            req.extend_from_slice(&12399u16.to_be_bytes());
            client.write_all(&req).await.ok();
            let mut tail = [0u8; 1];
            let n = timeout(Duration::from_secs(5), client.read(&mut tail))
                .await
                .expect("close timeout")
                .expect("close read");
            assert_eq!(n, 0, "entry must close after rejecting the method");
            let _ = timeout(Duration::from_secs(10), serve).await;
        }

        let bridge = match Arc::try_unwrap(bridge_arc) {
            Ok(bridge) => bridge,
            Err(_) => panic!("bridge Arc still held after case joins"),
        };
        let report_a = bridge.shutdown().await;
        assert!(report_a.all_clean, "A shutdown not clean: {report_a:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit34_internal_socks5_entry_multi_flow_and_owner_shutdown() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A (bridge owner)");
        let b = reg.reserve("u2", None).expect("reserve B (echo target)");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");

        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let binding = LocalBinding {
            principal: "u1".to_string(),
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
        };
        let entry = InternalSocks5Entry::new(
            Arc::new(bridge_a),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
        );

        // Two CONNECTs through the same entry/owner, concurrently, to the same
        // pre-declared internal destination: distinct flows, one shared entry.
        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        let t1 = tokio::spawn({
            let entry = entry.clone();
            async move { entry.serve(s1).await }
        });
        let t2 = tokio::spawn({
            let entry = entry.clone();
            async move { entry.serve(s2).await }
        });

        socks5_greet_no_auth(&mut c1).await;
        socks5_greet_no_auth(&mut c2).await;
        let r1 = socks5_connect_ipv4(&mut c1, b_ip, 12345).await;
        let r2 = socks5_connect_ipv4(&mut c2, b_ip, 12345).await;
        assert_eq!(r1[1], 0x00, "flow 1 CONNECT");
        assert_eq!(r2[1], 0x00, "flow 2 CONNECT");
        assert_eq!(entry.active_flows(), 2, "two concurrent flows");
        assert_eq!(entry.peak_flows(), 2, "peak flow count");

        let p1 = b"UNIT34-FLOW-ONE";
        let p2 = b"UNIT34-FLOW-TWO-DIFFERENT";
        c1.write_all(p1).await.expect("write flow 1");
        let mut e1 = vec![0u8; p1.len()];
        read_exactly(&mut c1, &mut e1).await.expect("read flow 1");
        assert_eq!(e1, p1, "flow 1 byte mismatch");
        c2.write_all(p2).await.expect("write flow 2");
        let mut e2 = vec![0u8; p2.len()];
        read_exactly(&mut c2, &mut e2).await.expect("read flow 2");
        assert_eq!(e2, p2, "flow 2 byte mismatch");

        // One flow ends normally; the other continues with a new payload and the
        // shared reservation stays alive.
        c1.shutdown().await.expect("flow 1 half-close");
        let r1 = timeout(Duration::from_secs(10), t1)
            .await
            .expect("flow 1 entry did not finish")
            .expect("flow 1 entry task");
        assert!(r1.is_ok(), "flow 1 must exit cleanly");
        assert_eq!(entry.active_flows(), 1, "shared reservation keeps flow 2");
        let p1b = b"AFTER-FLOW-ONE-END";
        c2.write_all(p1b).await.expect("write flow 2 after");
        let mut eb = vec![0u8; p1b.len()];
        read_exactly(&mut c2, &mut eb)
            .await
            .expect("read flow 2 after");
        assert_eq!(eb, p1b, "remaining flow must continue");

        // Second flow ends; both joined, counters released, reservation alive
        // until the entry owner stops.
        c2.shutdown().await.expect("flow 2 half-close");
        let r2 = timeout(Duration::from_secs(10), t2)
            .await
            .expect("flow 2 entry did not finish")
            .expect("flow 2 entry task");
        assert!(r2.is_ok(), "flow 2 must exit cleanly");
        assert_eq!(entry.active_flows(), 0, "all flow counters released");
        assert_eq!(entry.peak_flows(), 2, "peak flow count after both end");
        assert!(
            router.entry(a_sid).is_some(),
            "shared reservation must remain while the entry is alive"
        );

        // Entry owner stop releases the shared reservation/IPAM and the peer.
        let report = entry.shutdown().await.expect("entry shutdown");
        assert!(report.all_clean, "entry shutdown not clean: {report:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited, TaskOutcome::NormalExited],
            "B echo tasks"
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    #[cfg(feature = "wstp")]
    async fn wait_entry_active(owner: &InternalSocks5EntryOwner, expected: usize) {
        for _ in 0..300 {
            if owner.active_flows() == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "active flows did not reach {expected} (got {})",
            owner.active_flows()
        );
    }

    /// unit35: finite entry admission is enforced before the internal connect,
    /// the owner is the shutdown authority (join + bridge/reservation release),
    /// new acceptance stops after close, and the local binding is issued from
    /// the registry/IPAM identity (not a mutable reservation field).
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit35_entry_admission_owner_shutdown_and_identity_binding() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A (bridge owner)");
        let b = reg.reserve("u2", None).expect("reserve B (echo target)");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        let b_gen = b.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);

        // Issuance boundary: the binding must be derived from the bridge's
        // immutable reservation identity and the reservation owner. A foreign
        // principal cannot issue one.
        let binding = bridge_arc
            .local_binding("u1")
            .expect("local binding for reservation owner");
        assert_eq!(binding.reservation_id, a_sid);
        assert_eq!(binding.reservation_generation, a_gen);
        assert_eq!(binding.owner, "u1");
        assert_eq!(binding.ip, a_ip);
        assert!(
            bridge_arc.local_binding("u2").is_err(),
            "foreign principal refused"
        );
        let live = reg.live_identity(a_sid).expect("live identity");
        assert_eq!(binding.reservation_id, live.session_id());
        assert_eq!(binding.reservation_generation, live.generation());
        assert_eq!(binding.owner, live.owner());
        assert_eq!(binding.ip, live.ip());

        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let entry = InternalSocks5Entry::new_limited(
            Arc::clone(&bridge_arc),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        );
        let entry_closed = entry.clone();
        let mut owner = InternalSocks5EntryOwner::new(entry);
        // The owner (and its tracked task clones) owns the bridge; the test's
        // temporary handle must not keep an extra bridge Arc alive at shutdown.
        drop(bridge_arc);

        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        owner.spawn(s1).expect("spawn flow 1");
        owner.spawn(s2).expect("spawn flow 2");

        socks5_greet_no_auth(&mut c1).await;
        socks5_greet_no_auth(&mut c2).await;

        let r1 = socks5_connect_ipv4(&mut c1, b_ip, 12345).await;
        let r2 = socks5_connect_ipv4(&mut c2, b_ip, 12345).await;
        assert_eq!(r1[1], 0x00, "flow 1 CONNECT");
        assert_eq!(r2[1], 0x00, "flow 2 CONNECT");
        assert_eq!(owner.active_flows(), 2, "two admitted flows");
        assert_eq!(owner.peak_flows(), 2, "peak after two flows");

        // Third CONNECT while at the cap: refused with 0x05 before any flow.
        let (mut c3, s3) = tokio::io::duplex(16 * 1024);
        // The fixed task budget is max_flows + 1, so this in-flight handshake
        // is still tracked; it is refused at admission with 0x05.
        owner.spawn(s3).expect("spawn over-cap handshake");
        socks5_greet_no_auth(&mut c3).await;
        let r3 = socks5_connect_ipv4(&mut c3, b_ip, 12345).await;
        assert_eq!(r3[1], 0x05, "admission over cap refused");
        assert_eq!(owner.active_flows(), 2, "refused CONNECT adds no flow");
        assert_eq!(owner.peak_flows(), 2, "refused CONNECT does not raise peak");

        // Individual termination returns the slot; the cap is reused.
        c1.shutdown().await.expect("flow 1 half-close");
        wait_entry_active(&owner, 1).await;
        let (mut c4, s4) = tokio::io::duplex(16 * 1024);
        owner.spawn(s4).expect("spawn slot-reuse flow");
        socks5_greet_no_auth(&mut c4).await;
        let r4 = socks5_connect_ipv4(&mut c4, b_ip, 12345).await;
        assert_eq!(r4[1], 0x00, "slot reused after individual termination");
        assert_eq!(owner.active_flows(), 2, "two active after reuse");
        assert_eq!(owner.peak_flows(), 2, "peak remains max concurrency (2)");

        // Close the remaining flows; all counters release before owner stop.
        c2.shutdown().await.expect("flow 2 half-close");
        c4.shutdown().await.expect("flow 4 half-close");
        wait_entry_active(&owner, 0).await;
        assert_eq!(owner.active_flows(), 0, "all admission slots released");

        // Stop new acceptance: a new connection is closed without a reply.
        owner.close();
        // Refused spawn: the application stream is dropped without a task.
        {
            let (_c_refused, s_refused) = tokio::io::duplex(16 * 1024);
            assert!(
                matches!(owner.spawn(s_refused), Err(EntrySpawnError::Closed)),
                "closed owner must refuse to spawn a task"
            );
        }
        // The entry itself still closes a standalone connection without a reply.
        let (mut c5, s5) = tokio::io::duplex(16 * 1024);
        let closed_task = tokio::spawn(async move { entry_closed.serve(s5).await });
        let mut reply = [0u8; 10];
        let n = timeout(Duration::from_secs(2), c5.read(&mut reply))
            .await
            .expect("closed entry read")
            .expect("closed entry read result");
        assert_eq!(n, 0, "closed entry must not answer CONNECT");
        drop(c5);
        closed_task
            .await
            .expect("closed entry task")
            .expect("closed entry io");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown not clean: {report:?}");
        assert_eq!(report.exited, report.spawned, "all spawned tasks exited");
        assert_eq!(
            report.tracked_at_shutdown, 0,
            "tasks outstanding at shutdown"
        );
        assert_eq!(report.panicked, 0, "no panicked tasks");
        assert_eq!(report.timed_out_aborted, 0, "no aborted tasks");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
        assert_eq!(
            report_b.echo_tasks,
            vec![TaskOutcome::NormalExited; 3],
            "B echo tasks after entry stop"
        );
        assert_eq!(router.entry(b_sid), None, "B registration not released");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM not released"
        );
    }

    /// unit35: one-way client EOF -> peer post-EOF reply -> client read EOF
    /// through the owned internal entry, then owner shutdown releases both
    /// reservations/IPAMs.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit35_one_way_eof_then_peer_reply() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A (entry owner)");
        let c = reg
            .reserve("u2", None)
            .expect("reserve C (delayed echo target)");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let c_sid = c.session_id();
        let c_ip = c.ip();
        let c_gen = c.generation();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_c = SessionGate::for_reservation(&c, true, true, true, true);

        let peer_c = spawn_passive_peer_mode(
            Arc::clone(&router),
            c,
            gate_c,
            1400,
            PeerEchoMode::DelayedEchoAfterClientEof,
        )
        .await
        .expect("passive C");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let dest = SocketAddr::new(IpAddr::V4(c_ip), 12345);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(c_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let entry = InternalSocks5Entry::new_limited(
            Arc::clone(&bridge_arc),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            1,
        );
        let mut owner = InternalSocks5EntryOwner::new(entry);
        drop(bridge_arc);

        let (mut client, server) = tokio::io::duplex(16 * 1024);
        owner.spawn(server).expect("spawn echo entry");
        socks5_greet_no_auth(&mut client).await;
        let rep = socks5_connect_ipv4(&mut client, c_ip, 12345).await;
        assert_eq!(rep[1], 0x00, "CONNECT to delayed echo peer");

        let payload = b"before-client-EOF";
        let reply = b"AFTER-CLIENT-EOF-FROM-PEER";
        client.write_all(payload).await.expect("write payload");
        client.shutdown().await.expect("client half-close");

        let mut got = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match timeout(Duration::from_secs(5), client.read(&mut buf)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => got.extend_from_slice(&buf[..n]),
                Ok(Err(e)) => panic!("read after EOF: {e}"),
                Err(_) => panic!("timeout waiting for peer post-EOF reply/EOF"),
            }
        }
        let mut expected = Vec::new();
        expected.extend_from_slice(payload);
        expected.extend_from_slice(reply);
        assert_eq!(
            got, expected,
            "expected echo, then peer post-EOF reply, then EOF"
        );

        drop(client);
        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown not clean: {report:?}");
        assert_eq!(report.exited, report.spawned, "all spawned tasks exited");
        assert_eq!(
            report.tracked_at_shutdown, 0,
            "tasks outstanding at shutdown"
        );
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        // Let the peer echo task observe the released flow before teardown.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let report_c = peer_c.shutdown().await;
        assert_eq!(report_c.input_task, TaskOutcome::NormalExited, "C input");
        assert_eq!(report_c.output_task, TaskOutcome::NormalExited, "C output");
        assert_eq!(report_c.accept_task, TaskOutcome::NormalExited, "C accept");
        assert_eq!(
            report_c.echo_tasks,
            vec![TaskOutcome::NormalExited],
            "C echo task"
        );
        assert_eq!(router.entry(c_sid), None, "C registration not released");
        assert!(
            reg.deliver_if_current("u2", c_gen, Some(c_ip)).is_err(),
            "C IPAM not released"
        );
    }

    #[cfg(feature = "wstp")]
    trait OwnerState {
        fn reap_completed(&mut self);
        fn active_flows(&self) -> usize;
        fn tracked_tasks(&self) -> usize;
    }

    #[cfg(feature = "wstp")]
    impl OwnerState for InternalSocks5EntryOwner {
        fn reap_completed(&mut self) {
            InternalSocks5EntryOwner::reap_completed(self);
        }
        fn active_flows(&self) -> usize {
            InternalSocks5EntryOwner::active_flows(self)
        }
        fn tracked_tasks(&self) -> usize {
            InternalSocks5EntryOwner::tracked_tasks(self)
        }
    }

    #[cfg(feature = "wstp")]
    impl OwnerState for InternalSocks5MultiEntryOwner {
        fn reap_completed(&mut self) {
            InternalSocks5MultiEntryOwner::reap_completed(self);
        }
        fn active_flows(&self) -> usize {
            InternalSocks5MultiEntryOwner::active_flows(self)
        }
        fn tracked_tasks(&self) -> usize {
            InternalSocks5MultiEntryOwner::tracked_tasks(self)
        }
    }

    #[cfg(feature = "wstp")]
    async fn wait_owner_idle<O: OwnerState>(owner: &mut O) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            owner.reap_completed();
            if owner.active_flows() == 0 && owner.tracked_tasks() == 0 {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "owner did not drain"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[cfg(feature = "wstp")]
    async fn wait_owner_tracked<O: OwnerState>(owner: &mut O, expected: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            owner.reap_completed();
            if owner.tracked_tasks() == expected {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "tracked tasks did not reach {expected} (got {})",
                owner.tracked_tasks()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[cfg(feature = "wstp")]
    async fn wait_active_zero<O: OwnerState>(owner: &O) {
        for _ in 0..300 {
            if owner.active_flows() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("active flows did not reach 0");
    }

    /// unit36: repeated connect/terminate cycles reap completed tasks, and the
    /// owner stays inside a fixed task budget (max_flows + 1) before admission.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit36_repeated_cycles_reap_and_fixed_budget() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A (entry owner)");
        let b = reg.reserve("u2", None).expect("reserve B (echo target)");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_ip = b.ip();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);

        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let entry = InternalSocks5Entry::new_limited(
            Arc::clone(&bridge_arc),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        );
        let mut owner = InternalSocks5EntryOwner::new(entry);
        drop(bridge_arc);

        // Ten sequential cycles: each completes and is reaped before the next,
        // so tracking does not accumulate.
        for i in 0..10 {
            let (mut client, server) = tokio::io::duplex(16 * 1024);
            owner.spawn(server).expect("spawn cycle");
            socks5_greet_no_auth(&mut client).await;
            let rep = socks5_connect_ipv4(&mut client, b_ip, 12345).await;
            assert_eq!(rep[1], 0x00, "cycle {i} CONNECT");
            let payload = format!("cycle-{i}").into_bytes();
            client.write_all(&payload).await.expect("write payload");
            let mut got = vec![0u8; payload.len()];
            client.read_exact(&mut got).await.expect("read echo");
            assert_eq!(got, payload, "cycle {i} echo");
            client.shutdown().await.expect("half-close");
            wait_owner_idle(&mut owner).await;
            assert_eq!(owner.spawned_tasks(), i + 1, "cycle {i} spawned");
            assert_eq!(owner.completed_tasks(), i + 1, "cycle {i} completed");
            assert_eq!(owner.tracked_tasks(), 0, "cycle {i} reaped");
        }

        // Fixed budget before admission: two admitted flows + one in-flight
        // handshake = max_flows + 1; a fourth spawn is refused, not accumulated.
        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        owner.spawn(s1).expect("spawn budget flow 1");
        socks5_greet_no_auth(&mut c1).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c1, b_ip, 12345).await[1],
            0x00,
            "budget flow 1"
        );
        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        owner.spawn(s2).expect("spawn budget flow 2");
        socks5_greet_no_auth(&mut c2).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c2, b_ip, 12345).await[1],
            0x00,
            "budget flow 2"
        );
        assert_eq!(owner.active_flows(), 2, "two budget flows");

        let (mut c3, s3) = tokio::io::duplex(16 * 1024);
        owner.spawn(s3).expect("spawn in-flight handshake slot");
        c3.write_all(&[5, 1, 0]).await.expect("handshake greeting");
        assert_eq!(owner.tracked_tasks(), 3, "max_flows + 1 tasks tracked");
        let (_c4_refused, s4_refused) = tokio::io::duplex(16 * 1024);
        assert!(
            matches!(owner.spawn(s4_refused), Err(EntrySpawnError::AtLimit)),
            "fourth task must be refused by the fixed budget"
        );
        drop(c3);
        wait_owner_tracked(&mut owner, 2).await;
        assert_eq!(owner.spawned_tasks(), 13, "refused spawn not counted");
        assert_eq!(owner.completed_tasks(), 11, "handshake task exited");

        c1.shutdown().await.expect("flow 1 half-close");
        c2.shutdown().await.expect("flow 2 half-close");
        wait_owner_idle(&mut owner).await;
        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown not clean: {report:?}");
        assert_eq!(report.spawned, 13, "all spawned tasks counted");
        assert_eq!(report.exited, 13, "all exited");
        assert_eq!(report.panicked, 0, "no panicked tasks");
        assert_eq!(report.timed_out_aborted, 0, "no aborted tasks");
        assert_eq!(report.tracked_at_shutdown, 0, "no tasks outstanding");
        // Ten normal cycles + two admitted budget flows complete normally
        // (12). The intentionally dropped in-flight handshake (c3) is an I/O
        // error, not a normal completion; resource reclamation is still clean.
        assert_eq!(report.completed_ok, 12, "normal completions");
        assert_eq!(report.io_errors, 1, "dropped in-flight handshake");
        assert_eq!(report.exited, 13, "all spawned tasks exited");
        assert_eq!(report.panicked, 0, "no panicked tasks");
        assert_eq!(report.timed_out_aborted, 0, "no aborted tasks");
        assert_eq!(report.tracked_at_shutdown, 0, "no tasks outstanding");
        assert!(
            !report.all_ok(),
            "one I/O error is not communication success: {report:?}"
        );
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );
        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");
        assert_eq!(report_b.output_task, TaskOutcome::NormalExited, "B output");
        assert_eq!(report_b.accept_task, TaskOutcome::NormalExited, "B accept");
    }

    /// unit36: shutdown counts a completed task (not reaped) as exited, and an
    /// I/O-error task as exited, never as a panic or a timeout.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit36_shutdown_counts_completed_and_io_error_not_timeout() {
        // Case 1: completed but deliberately not reaped before shutdown.
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_ip = b.ip();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);
        let peer_b = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let dest = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let entry = InternalSocks5Entry::new_limited(
            Arc::clone(&bridge_arc),
            dest,
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            1,
        );
        let mut owner = InternalSocks5EntryOwner::new(entry);
        drop(bridge_arc);

        let (mut client, server) = tokio::io::duplex(16 * 1024);
        owner.spawn(server).expect("spawn completed cycle");
        socks5_greet_no_auth(&mut client).await;
        assert_eq!(
            socks5_connect_ipv4(&mut client, b_ip, 12345).await[1],
            0x00,
            "completed cycle CONNECT"
        );
        client.write_all(b"done").await.expect("write");
        let mut got = [0u8; 4];
        client.read_exact(&mut got).await.expect("read echo");
        assert_eq!(&got, b"done");
        client.shutdown().await.expect("half-close");
        wait_active_zero(&owner).await;
        assert_eq!(
            owner.tracked_tasks(),
            1,
            "completed task still tracked before explicit reap"
        );

        let report = owner.shutdown().await.expect("owner shutdown");
        assert_eq!(report.spawned, 1, "one spawned task");
        assert_eq!(report.exited, 1, "completed task counted exited");
        assert_eq!(report.panicked, 0, "not a panic");
        assert_eq!(report.timed_out_aborted, 0, "not a timeout");
        assert_eq!(report.tracked_at_shutdown, 0, "shutdown reaped it first");
        assert!(report.all_clean(), "owner shutdown not clean: {report:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );
        let report_b = peer_b.shutdown().await;
        assert_eq!(report_b.input_task, TaskOutcome::NormalExited, "B input");

        // Case 2: a task whose application stream errors immediately.
        let reg2 = test_registry();
        let router2 = crate::tcp_bridge::tests::router();
        let a2 = reg2.reserve("u3", None).expect("reserve A2");
        let b2 = reg2.reserve("u4", None).expect("reserve B2");
        let a2_sid = a2.session_id();
        let a2_ip = a2.ip();
        let a2_gen = a2.generation();
        let b2_ip = b2.ip();
        let gate_a2 = SessionGate::for_reservation(&a2, true, true, true, true);
        let gate_b2 = SessionGate::for_reservation(&b2, true, true, true, true);
        let peer_b2 = spawn_passive_peer(Arc::clone(&router2), b2, gate_b2, 1400)
            .await
            .expect("passive B2");
        let bridge_a2 = TcpRouterBridge::spawn(
            Arc::clone(&router2),
            a2,
            gate_a2,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A2");
        let bridge_arc2 = Arc::new(bridge_a2);
        let binding2 = bridge_arc2.local_binding("u3").expect("binding2");
        let dest2 = SocketAddr::new(IpAddr::V4(b2_ip), 12345);
        let policy2 = EgressPolicy {
            allow: AllowList::Explicit(vec![(b2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let entry2 = InternalSocks5Entry::new_limited(
            Arc::clone(&bridge_arc2),
            dest2,
            LocalPrincipal::new("u3"),
            binding2,
            policy2,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            1,
        );
        let mut owner2 = InternalSocks5EntryOwner::new(entry2);
        drop(bridge_arc2);

        let (_client2, server2) = tokio::io::duplex(16 * 1024);
        drop(_client2);
        owner2
            .spawn(ErrOnFirstOp {
                inner: server2,
                failed: false,
            })
            .expect("spawn injected-io-error task");

        wait_active_zero(&owner2).await;
        let report2 = owner2.shutdown().await.expect("owner2 shutdown");
        assert_eq!(report2.spawned, 1, "one spawned task");
        assert_eq!(report2.exited, 1, "I/O-error task counted exited");
        assert_eq!(report2.completed_ok, 0, "no normal completions");
        assert_eq!(report2.io_errors, 1, "I/O error counted separately");
        assert_eq!(report2.panicked, 0, "not a panic");
        assert_eq!(report2.timed_out_aborted, 0, "not a timeout");
        assert!(
            report2.all_clean(),
            "owner2 resource reclamation not clean: {report2:?}"
        );
        assert!(
            !report2.all_ok(),
            "I/O error must not be reported as communication success"
        );
        assert_eq!(router2.entry(a2_sid), None, "A2 registration not released");
        assert!(
            reg2.deliver_if_current("u3", a2_gen, Some(a2_ip)).is_err(),
            "A2 IPAM not released"
        );
        let report_b2 = peer_b2.shutdown().await;
        assert_eq!(report_b2.input_task, TaskOutcome::NormalExited, "B2 input");
    }

    /// unit37: one owner/reservation/principal/binding and one shared cap serve
    /// two concurrent flows to a fixed destination; a third CONNECT is refused
    /// with 0x05 (no per-destination budget), and closing one flow leaves the
    /// other independent. Normal shutdown reclaims the bridge/reservation/IPAM.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit37_multi_destination_shared_cap_refusal_and_independence() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_ip = b.ip();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);
        let peer = spawn_passive_peer(Arc::clone(&router), b, gate_b, 1400)
            .await
            .expect("passive B");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let mut owner = InternalSocks5MultiEntryOwner::new(
            Arc::clone(&bridge_arc),
            vec![SocketAddr::new(IpAddr::V4(b_ip), 12345)],
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        )
        .expect("multi owner");
        drop(bridge_arc);

        // Two concurrent flows share the fixed cap; a third is refused 0x05
        // rather than getting a per-destination budget.
        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        owner.spawn(s1).expect("spawn flow 1");
        owner.spawn(s2).expect("spawn flow 2");
        socks5_greet_no_auth(&mut c1).await;
        socks5_greet_no_auth(&mut c2).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c1, b_ip, 12345).await[1],
            0x00,
            "flow 1 CONNECT"
        );
        assert_eq!(
            socks5_connect_ipv4(&mut c2, b_ip, 12345).await[1],
            0x00,
            "flow 2 CONNECT"
        );
        assert_eq!(owner.active_flows(), 2, "two shared-cap flows");
        assert_eq!(owner.peak_flows(), 2, "peak shared cap");

        let p1 = b"one".to_vec();
        let p2 = b"two".to_vec();
        c1.write_all(&p1).await.expect("write 1");
        c2.write_all(&p2).await.expect("write 2");
        let mut got1 = [0u8; 3];
        let mut got2 = [0u8; 3];
        c1.read_exact(&mut got1).await.expect("read echo 1");
        c2.read_exact(&mut got2).await.expect("read echo 2");
        assert_eq!(&got1, &p1[..], "flow 1 echo");
        assert_eq!(&got2, &p2[..], "flow 2 echo");

        let (mut c3, s3) = tokio::io::duplex(16 * 1024);
        owner.spawn(s3).expect("spawn over-cap flow");
        socks5_greet_no_auth(&mut c3).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c3, b_ip, 12345).await[1],
            0x05,
            "third flow refused by shared cap"
        );
        drop(c3);
        wait_owner_tracked(&mut owner, 2).await;
        assert_eq!(owner.active_flows(), 2, "cap refusal did not open a flow");

        // Close flow 1; flow 2 must continue independently.
        c1.shutdown().await.expect("half-close 1");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if owner.active_flows() == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "flow 2 did not remain active"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(owner.active_flows(), 1, "flow 2 still active");
        let p3 = b"three";
        c2.write_all(p3).await.expect("write 3 after flow 1 close");
        let mut got3 = [0u8; 5];
        c2.read_exact(&mut got3).await.expect("read echo 3");
        assert_eq!(&got3, p3, "flow 2 continues after flow 1 close");

        c2.shutdown().await.expect("half-close 2");
        wait_owner_idle(&mut owner).await;
        let report = owner.shutdown().await.expect("shutdown");
        assert_eq!(report.spawned, 3, "two flows + one over-cap task");
        assert_eq!(report.completed_ok, 3, "all tasks completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.exited, 3, "all exited");
        assert!(report.all_ok(), "all ok");
        assert_eq!(router.entry(a_sid), None, "A released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        let peer_report = peer.shutdown().await;
        assert_eq!(peer_report.input_task, TaskOutcome::NormalExited, "input");
    }

    /// unit37: two concurrent CONNECTs to two distinct destinations (b1/b2) with
    /// one owner/reservation/principal/binding and one shared cap. Each flow is
    /// independent; closing one leaves the other active, and normal shutdown
    /// reclaims the bridge/reservation/IPAM.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit37_multi_destination_concurrent_two_destinations() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A (bridge owner)");
        let b1 = reg.reserve("u2", None).expect("reserve B1");
        let b2 = reg.reserve("u3", None).expect("reserve B2");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b1_ip = b1.ip();
        let b2_ip = b2.ip();
        assert_ne!(b1_ip, b2_ip, "peer IPs must differ");
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b1 = SessionGate::for_reservation(&b1, true, true, true, true);
        let gate_b2 = SessionGate::for_reservation(&b2, true, true, true, true);
        let peer1 = spawn_passive_peer(Arc::clone(&router), b1, gate_b1, 1400)
            .await
            .expect("passive B1");
        let peer2 = spawn_passive_peer(Arc::clone(&router), b2, gate_b2, 1400)
            .await
            .expect("passive B2");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b1_ip, 32), (b2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let mut owner = InternalSocks5MultiEntryOwner::new(
            Arc::clone(&bridge_arc),
            vec![
                SocketAddr::new(IpAddr::V4(b1_ip), 12345),
                SocketAddr::new(IpAddr::V4(b2_ip), 12345),
            ],
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        )
        .expect("multi owner");
        drop(bridge_arc);

        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        owner.spawn(s1).expect("spawn flow 1");
        owner.spawn(s2).expect("spawn flow 2");
        socks5_greet_no_auth(&mut c1).await;
        socks5_greet_no_auth(&mut c2).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c1, b1_ip, 12345).await[1],
            0x00,
            "flow 1 to B1"
        );
        assert_eq!(
            socks5_connect_ipv4(&mut c2, b2_ip, 12345).await[1],
            0x00,
            "flow 2 to B2"
        );
        assert_eq!(owner.active_flows(), 2, "two concurrent destinations");
        assert_eq!(owner.peak_flows(), 2, "peak shared cap");

        let p1 = b"one".to_vec();
        let p2 = b"two".to_vec();
        c1.write_all(&p1).await.expect("write 1");
        c2.write_all(&p2).await.expect("write 2");
        let mut got1 = [0u8; 3];
        let mut got2 = [0u8; 3];
        c1.read_exact(&mut got1).await.expect("read echo 1");
        c2.read_exact(&mut got2).await.expect("read echo 2");
        assert_eq!(&got1, &p1[..], "flow 1 echo");
        assert_eq!(&got2, &p2[..], "flow 2 echo");

        // Close flow 1; flow 2 to the other destination must continue.
        c1.shutdown().await.expect("half-close 1");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if owner.active_flows() == 1 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "flow 2 did not remain active"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(owner.active_flows(), 1, "flow 2 still active");
        let p3 = b"three";
        c2.write_all(p3).await.expect("write 3 after flow 1 close");
        let mut got3 = [0u8; 5];
        c2.read_exact(&mut got3).await.expect("read echo 3");
        assert_eq!(&got3, p3, "flow 2 continues after flow 1 close");

        c2.shutdown().await.expect("half-close 2");
        wait_owner_idle(&mut owner).await;
        let report = owner.shutdown().await.expect("shutdown");
        assert!(report.all_clean(), "owner shutdown not clean: {report:?}");
        assert_eq!(report.spawned, 2, "two flows");
        assert_eq!(report.exited, 2, "both exited");
        assert_eq!(report.completed_ok, 2, "both completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(report.tracked_at_shutdown, 0, "no tasks outstanding");
        assert!(report.all_ok(), "owner shutdown not all-ok: {report:?}");
        assert_eq!(router.entry(a_sid), None, "A released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        let r1 = peer1.shutdown().await;
        let r2 = peer2.shutdown().await;
        assert_eq!(r1.input_task, TaskOutcome::NormalExited, "B1 input");
        assert_eq!(r2.input_task, TaskOutcome::NormalExited, "B2 input");
    }

    /// unit37: sequential CONNECTs to two explicit destinations (b1 then b2) with
    /// one owner/reservation/principal/binding and one shared cap. Each flow gets
    /// its own task/connection/relay; closing one does not disturb the next, and
    /// normal shutdown reclaims the bridge/reservation/IPAM.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit37_multi_destination_sequential_two_destinations() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A (bridge owner)");
        let b1 = reg.reserve("u2", None).expect("reserve B1");
        let b2 = reg.reserve("u3", None).expect("reserve B2");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b1_ip = b1.ip();
        let b2_ip = b2.ip();
        assert_ne!(b1_ip, b2_ip, "peer IPs must differ");
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b1 = SessionGate::for_reservation(&b1, true, true, true, true);
        let gate_b2 = SessionGate::for_reservation(&b2, true, true, true, true);

        let peer1 = spawn_passive_peer(Arc::clone(&router), b1, gate_b1, 1400)
            .await
            .expect("passive B1");
        let peer2 = spawn_passive_peer(Arc::clone(&router), b2, gate_b2, 1400)
            .await
            .expect("passive B2");
        let bridge_a = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A");
        let bridge_arc = Arc::new(bridge_a);
        let binding = bridge_arc.local_binding("u1").expect("binding");
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b1_ip, 32), (b2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let mut owner = InternalSocks5MultiEntryOwner::new(
            Arc::clone(&bridge_arc),
            vec![
                SocketAddr::new(IpAddr::V4(b1_ip), 12345),
                SocketAddr::new(IpAddr::V4(b2_ip), 12345),
            ],
            LocalPrincipal::new("u1"),
            binding,
            policy,
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        )
        .expect("multi-destination owner");
        drop(bridge_arc);

        // Sequential flows: each closes before the next starts.
        let (mut c1, s1) = tokio::io::duplex(16 * 1024);
        owner.spawn(s1).expect("spawn flow 1 dest1");
        socks5_greet_no_auth(&mut c1).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c1, b1_ip, 12345).await[1],
            0x00,
            "flow 1 dest1"
        );
        let p1 = b"one".to_vec();
        c1.write_all(&p1).await.expect("write p1");
        let mut got1 = [0u8; 3];
        c1.read_exact(&mut got1).await.expect("read p1 echo");
        assert_eq!(&got1, &p1[..], "flow 1 independent data");
        c1.shutdown().await.expect("flow 1 half-close");
        wait_owner_idle(&mut owner).await;
        assert_eq!(owner.active_flows(), 0, "flow 1 released");

        let (mut c2, s2) = tokio::io::duplex(16 * 1024);
        owner.spawn(s2).expect("spawn flow 2 dest2");
        socks5_greet_no_auth(&mut c2).await;
        assert_eq!(
            socks5_connect_ipv4(&mut c2, b2_ip, 12345).await[1],
            0x00,
            "flow 2 dest2"
        );
        let p2 = b"two".to_vec();
        c2.write_all(&p2).await.expect("write p2");
        let mut got2 = [0u8; 3];
        c2.read_exact(&mut got2).await.expect("read p2 echo");
        assert_eq!(&got2, &p2[..], "flow 2 after flow 1 close");
        c2.shutdown().await.expect("flow 2 half-close");
        wait_owner_idle(&mut owner).await;
        let report = owner.shutdown().await.expect("multi owner shutdown");
        assert_eq!(report.spawned, 2, "two sequential flows");
        assert_eq!(report.completed_ok, 2, "all tasks completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(report.exited, 2, "all exited");
        assert_eq!(report.tracked_at_shutdown, 0, "nothing outstanding");
        assert!(
            report.all_clean(),
            "resource reclamation not clean: {report:?}"
        );
        assert!(report.all_ok(), "communication not all-ok: {report:?}");
        assert_eq!(router.entry(a_sid), None, "A registration not released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM not released"
        );

        let report_b1 = peer1.shutdown().await;
        assert_eq!(report_b1.input_task, TaskOutcome::NormalExited, "B1 input");
        assert_eq!(
            report_b1.output_task,
            TaskOutcome::NormalExited,
            "B1 output"
        );
        assert_eq!(
            report_b1.accept_task,
            TaskOutcome::NormalExited,
            "B1 accept"
        );
        let report_b2 = peer2.shutdown().await;
        assert_eq!(report_b2.input_task, TaskOutcome::NormalExited, "B2 input");
        assert_eq!(
            report_b2.output_task,
            TaskOutcome::NormalExited,
            "B2 output"
        );
        assert_eq!(
            report_b2.accept_task,
            TaskOutcome::NormalExited,
            "B2 accept"
        );
    }

    #[cfg(feature = "wstp")]
    #[derive(Clone, Debug)]
    struct UdpObserved {
        src: Ipv4Addr,
        src_port: u16,
        dst: Ipv4Addr,
        dst_port: u16,
        payload: Vec<u8>,
    }

    #[cfg(feature = "wstp")]
    struct UdpPeer {
        reservation: Reservation,
        registration: Registration,
        input_task: Option<JoinHandle<()>>,
    }

    #[cfg(feature = "wstp")]
    impl UdpPeer {
        async fn shutdown(mut self) {
            if let Some(task) = self.input_task.take() {
                task.abort();
                let _ = task.await;
            }
            drop(self.registration);
            drop(self.reservation);
        }
    }

    /// Peer behavior for UDP ASSOCIATE fixtures.
    #[cfg(feature = "wstp")]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum UdpPeerMode {
        /// Echo every datagram (default).
        Echo,
        /// Record but never reply (one-way sink).
        Silent,
        /// Record and reply twice per received datagram (non-1:1 replies).
        EchoBurst,
    }

    #[cfg(feature = "wstp")]
    async fn spawn_udp_peer_mode(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        observed: Arc<Mutex<Vec<UdpObserved>>>,
        mode: UdpPeerMode,
    ) -> Result<UdpPeer, String> {
        let sid = reservation.session_id();
        let ip = reservation.ip();
        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        let registration = router
            .register(
                sid,
                ip,
                1400,
                1400,
                tx,
                gate.clone(),
                EntryMeta::new(EntryKind::UdpActive, "udp-peer"),
            )
            .map_err(|e| format!("udp peer register: {e}"))?;
        let observed_task = Arc::clone(&observed);
        let input_task = tokio::spawn(async move {
            let mut rx = rx;
            let observed = observed_task;
            while let Some(frame) = rx.recv().await {
                let ip_bytes = match crate::ppp::split_ipv4(&frame) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let ip = match Ipv4Packet::new_checked(ip_bytes) {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                if ip.next_header() != IpProtocol::Udp {
                    continue;
                }
                let udp = match UdpPacket::new_checked(ip.payload()) {
                    Ok(u) => u,
                    Err(_) => continue,
                };
                observed.lock().unwrap().push(UdpObserved {
                    src: ip.src_addr(),
                    src_port: udp.src_port(),
                    dst: ip.dst_addr(),
                    dst_port: udp.dst_port(),
                    payload: udp.payload().to_vec(),
                });
                match mode {
                    // One-way sink: record only, never reply.
                    UdpPeerMode::Silent => {}
                    // Echo (or burst): swap endpoints, same payload.
                    UdpPeerMode::Echo | UdpPeerMode::EchoBurst => {
                        let reply = crate::udp_internal::build_udp_packet(
                            ip.dst_addr(),
                            udp.dst_port(),
                            ip.src_addr(),
                            udp.src_port(),
                            udp.payload(),
                        );
                        let _ = router.route_ipv4(sid, &reply);
                        if mode == UdpPeerMode::EchoBurst {
                            // Two replies for one receipt: the relay must
                            // forward every reply without a 1:1 assumption.
                            let _ = router.route_ipv4(sid, &reply);
                        }
                    }
                }
            }
        });
        Ok(UdpPeer {
            reservation,
            registration,
            input_task: Some(input_task),
        })
    }

    #[cfg(feature = "wstp")]
    async fn spawn_udp_peer(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        observed: Arc<Mutex<Vec<UdpObserved>>>,
    ) -> Result<UdpPeer, String> {
        spawn_udp_peer_mode(router, reservation, gate, observed, UdpPeerMode::Echo).await
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit38_udp_association_roundtrip_release_and_independence() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let b_gen = b.generation();
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        assert_ne!(a_ip, b_ip, "client/peer IPs must differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let peer = spawn_udp_peer(Arc::clone(&router), b, gate_b, Arc::clone(&observed))
            .await
            .expect("udp peer");

        let binding = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let mut assoc = InternalUdpAssociation::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            binding,
            policy.clone(),
            SocketAddr::new(IpAddr::V4(b_ip), 12345),
            40000,
        )
        .expect("udp association");

        assoc.send(b"u6-hello").await.expect("send");
        let reply = timeout(Duration::from_secs(2), assoc.recv_reply())
            .await
            .expect("deadline: no reply")
            .expect("reply");
        assert_eq!(reply, b"u6-hello", "echo payload intact");
        assert_eq!(assoc.stats().sent_datagrams(), 1, "one sent");
        assert_eq!(assoc.stats().replied_datagrams(), 1, "one replied");
        assert_eq!(assoc.stats().dropped_datagrams(), 0, "none dropped");

        // The peer observed the exact virtual IP/source port/destination/payload.
        {
            let observed = observed.lock().unwrap();
            assert_eq!(observed.len(), 1, "peer saw one datagram");
            assert_eq!(observed[0].src, a_ip, "source virtual IP");
            assert_eq!(observed[0].src_port, 40000, "source port");
            assert_eq!(observed[0].dst, b_ip, "destination virtual IP");
            assert_eq!(observed[0].dst_port, 12345, "destination port");
            assert_eq!(observed[0].payload, b"u6-hello", "payload intact");
        }

        let report = assoc.shutdown().await.expect("shutdown");
        assert!(report.endpoint_released, "endpoint released");
        assert!(report.reservation_released, "reservation released");
        assert_eq!(report.task, TaskOutcome::NormalExited, "pump normal exit");
        assert_eq!(report.sent_datagrams, 1, "report sent");
        assert_eq!(report.replied_datagrams, 1, "report replied");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        // B (the peer) is still registered and its reservation is alive.
        assert!(router.entry(b_sid).is_some(), "B still registered");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_ok(),
            "B IPAM alive"
        );

        // Independence: a new association with a new client still works after
        // the first one's normal shutdown, and B remains usable.
        let c = reg.reserve("u3", None).expect("reserve C");
        let c_sid = c.session_id();
        let c_ip = c.ip();
        let c_gen = c.generation();
        let gate_c = SessionGate::for_reservation(&c, true, true, true, true);
        let binding_c = LocalBinding {
            reservation_id: c_sid,
            reservation_generation: c_gen,
            owner: "u3".to_string(),
            ip: c_ip,
            principal: "u3".to_string(),
        };
        let mut assoc2 = InternalUdpAssociation::spawn(
            Arc::clone(&router),
            c,
            gate_c,
            binding_c,
            policy.clone(),
            SocketAddr::new(IpAddr::V4(b_ip), 12345),
            40001,
        )
        .expect("second association");
        assoc2.send(b"u6-second").await.expect("send 2");
        let reply2 = timeout(Duration::from_secs(2), assoc2.recv_reply())
            .await
            .expect("deadline: no reply 2")
            .expect("reply 2");
        assert_eq!(reply2, b"u6-second", "second echo");
        assert!(
            router.entry(b_sid).is_some(),
            "B still registered for assoc2"
        );

        let report2 = assoc2.shutdown().await.expect("shutdown 2");
        assert!(report2.endpoint_released && report2.reservation_released);
        assert_eq!(
            report2.task,
            TaskOutcome::NormalExited,
            "pump normal exit 2"
        );
        assert_eq!(router.entry(c_sid), None, "C endpoint released");
        assert!(
            reg.deliver_if_current("u3", c_gen, Some(c_ip)).is_err(),
            "C IPAM released"
        );
        assert!(
            router.entry(b_sid).is_some(),
            "B still registered after C shutdown"
        );

        peer.shutdown().await;
        assert_eq!(router.entry(b_sid), None, "B released after peer shutdown");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM released"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit38_multi_duplicate_anywhere_rejected() {
        let reg = test_registry();
        let router = router();

        // Unique non-adjacent list is accepted (constructor keeps the caller's
        // order; the serve path resolves by exact address).
        let a = reg.reserve("u1", None).expect("reserve A1");
        let b1 = reg.reserve("u2", None).expect("reserve B1");
        let b2 = reg.reserve("u3", None).expect("reserve B2");
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let bridge = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A1");
        let binding = bridge.local_binding("u1").expect("binding");
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b1.ip(), 32), (b2.ip(), 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let b1_addr = SocketAddr::new(IpAddr::V4(b1.ip()), 12345);
        let b2_addr = SocketAddr::new(IpAddr::V4(b2.ip()), 12345);
        let owner = InternalSocks5MultiEntryOwner::new(
            Arc::new(bridge),
            vec![b1_addr, b2_addr],
            LocalPrincipal::new("u1"),
            binding,
            policy.clone(),
            Duration::from_secs(5),
            Duration::from_secs(5),
            RelayLimits::disabled(),
            2,
        )
        .expect("unique list accepted");
        drop(owner);

        // Non-adjacent duplicate (positions 0 and 2) must be rejected; the old
        // windows(2) check missed it.
        let a2 = reg.reserve("u4", None).expect("reserve A2");
        let gate_a2 = SessionGate::for_reservation(&a2, true, true, true, true);
        let bridge2 = TcpRouterBridge::spawn(
            Arc::clone(&router),
            a2,
            gate_a2,
            1400,
            8,
            Duration::from_secs(10),
        )
        .await
        .expect("active A2");
        let binding2 = bridge2.local_binding("u4").expect("binding 2");
        let dup = vec![b1_addr, b2_addr, b1_addr];
        assert!(
            InternalSocks5MultiEntryOwner::new(
                Arc::new(bridge2),
                dup,
                LocalPrincipal::new("u4"),
                binding2,
                policy,
                Duration::from_secs(5),
                Duration::from_secs(5),
                RelayLimits::disabled(),
                2,
            )
            .is_err(),
            "non-adjacent duplicate rejected"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit38_udp_association_rejects_untrusted_inputs() {
        let reg = test_registry();
        let router = router();
        let b = reg.reserve("u2", None).expect("reserve B");
        let b_sid = b.session_id();
        let b_gen = b.generation();
        let b_ip = b.ip();
        let allowed = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let allow_b = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };

        // 1) destination not allowed by the current policy -> Err, no endpoint.
        let a = reg.reserve("u1", None).expect("reserve A1");
        let a_sid = a.session_id();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let binding = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a.generation(),
            owner: "u1".to_string(),
            ip: a.ip(),
            principal: "u1".to_string(),
        };
        let deny = EgressPolicy {
            allow: AllowList::Explicit(vec![("10.100.0.200".parse::<Ipv4Addr>().unwrap(), 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let err = InternalUdpAssociation::spawn(
            Arc::clone(&router),
            a,
            gate_a,
            binding,
            deny,
            allowed,
            40000,
        )
        .unwrap_err();
        assert!(err.contains("not allowed"), "policy deny: {err}");
        assert_eq!(router.entry(a_sid), None, "no endpoint on policy deny");

        // 2) binding not tied to the reservation/gate -> Err, no endpoint.
        let a2 = reg.reserve("u3", None).expect("reserve A2");
        let a2_sid = a2.session_id();
        let gate_a2 = SessionGate::for_reservation(&a2, true, true, true, true);
        let wrong_binding = LocalBinding {
            reservation_id: a2_sid + 1,
            reservation_generation: a2.generation(),
            owner: "u3".to_string(),
            ip: a2.ip(),
            principal: "u3".to_string(),
        };
        let err = InternalUdpAssociation::spawn(
            Arc::clone(&router),
            a2,
            gate_a2,
            wrong_binding,
            allow_b,
            allowed,
            40001,
        )
        .unwrap_err();
        assert!(
            err.contains("binding does not match"),
            "binding mismatch: {err}"
        );
        assert_eq!(
            router.entry(a2_sid),
            None,
            "no endpoint on binding mismatch"
        );

        // 3) destination outside the VPN subnet -> Err, no endpoint.
        let a3 = reg.reserve("u4", None).expect("reserve A3");
        let a3_sid = a3.session_id();
        let gate_a3 = SessionGate::for_reservation(&a3, true, true, true, true);
        let binding3 = LocalBinding {
            reservation_id: a3_sid,
            reservation_generation: a3.generation(),
            owner: "u4".to_string(),
            ip: a3.ip(),
            principal: "u4".to_string(),
        };
        let external_policy = EgressPolicy {
            allow: AllowList::Explicit(vec![("8.8.8.8".parse::<Ipv4Addr>().unwrap(), 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let err = InternalUdpAssociation::spawn(
            Arc::clone(&router),
            a3,
            gate_a3,
            binding3,
            external_policy,
            SocketAddr::new(IpAddr::V4("8.8.8.8".parse().unwrap()), 53),
            40002,
        )
        .unwrap_err();
        assert!(err.contains("inside the VPN subnet"), "external dst: {err}");
        assert_eq!(router.entry(a3_sid), None, "no endpoint on external dst");

        // B remains untouched by the rejected attempts.
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_ok(),
            "B IPAM alive"
        );
        assert_eq!(
            router.entry(b_sid),
            None,
            "B not registered by rejected attempts"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit39_udp_owner_multi_association_release_and_owner_shutdown() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let b_gen = b.generation();
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_sid = b.session_id();
        let b_ip = b.ip();
        assert_ne!(a_ip, b_ip, "client/peer IPs must differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_b = SessionGate::for_reservation(&b, true, true, true, true);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let peer = spawn_udp_peer(Arc::clone(&router), b, gate_b, Arc::clone(&observed))
            .await
            .expect("udp peer");

        let binding = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let b1 = SocketAddr::new(IpAddr::V4(b_ip), 12345);
        let b2 = SocketAddr::new(IpAddr::V4(b_ip), 12346);
        let owner = InternalUdpOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            binding,
            policy.clone(),
            vec![b1, b2],
            2,
        )
        .expect("udp owner");

        let mut a1 = owner.attach(b1, 40000).expect("assoc1");
        let mut a2 = owner.attach(b2, 40001).expect("assoc2");
        assert_eq!(owner.active_associations(), 2, "two associations");

        // Duplicate local port and unauthorized destination are rejected before
        // any association is created; the fixed 2-association limit also holds.
        assert!(
            owner.attach(b1, 40000).is_err(),
            "duplicate local port rejected"
        );
        assert!(
            owner
                .attach(
                    SocketAddr::new(IpAddr::V4("8.8.8.8".parse().unwrap()), 53),
                    40002,
                )
                .is_err(),
            "unauthorized destination rejected"
        );
        assert!(
            owner.attach(b1, 40002).is_err(),
            "association limit reached"
        );
        assert_eq!(owner.active_associations(), 2, "no partial associations");

        a1.send(b"u9-one").await.expect("send a1");
        let r1 = timeout(Duration::from_secs(2), a1.recv_reply())
            .await
            .expect("deadline a1")
            .expect("reply a1");
        assert_eq!(r1, b"u9-one", "a1 echo intact");

        a2.send(b"u9-two").await.expect("send a2");
        let r2 = timeout(Duration::from_secs(2), a2.recv_reply())
            .await
            .expect("deadline a2")
            .expect("reply a2");
        assert_eq!(r2, b"u9-two", "a2 echo intact");

        // The peer saw both associations with distinct source ports/destinations.
        {
            let observed = observed.lock().unwrap();
            assert_eq!(observed.len(), 2, "peer saw two datagrams");
            let one = observed
                .iter()
                .find(|o| o.src_port == 40000 && o.dst_port == 12345 && o.payload == b"u9-one")
                .expect("assoc1 observation");
            assert_eq!(one.src, a_ip, "assoc1 source virtual IP");
            assert_eq!(one.dst, b_ip, "assoc1 destination");
            let two = observed
                .iter()
                .find(|o| o.src_port == 40001 && o.dst_port == 12346 && o.payload == b"u9-two")
                .expect("assoc2 observation");
            assert_eq!(two.src, a_ip, "assoc2 source virtual IP");
            assert_eq!(two.dst, b_ip, "assoc2 destination");
        }

        // Shared registration/IPAM stays alive while both associations exist.
        assert!(router.entry(a_sid).is_some(), "A endpoint registered");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_ok(),
            "A IPAM alive"
        );

        // Individual shutdown removes only assoc1; assoc2 and the shared IPAM
        // remain usable.
        let rep1 = a1.shutdown().await.expect("shutdown a1");
        assert!(rep1.removed, "assoc1 removed");
        assert!(!rep1.owner_closed, "owner still open");
        assert_eq!(rep1.sent_datagrams, 1, "assoc1 sent");
        assert_eq!(rep1.replied_datagrams, 1, "assoc1 replied");
        assert_eq!(rep1.dropped_datagrams, 0, "assoc1 dropped");
        assert_eq!(owner.active_associations(), 1, "assoc1 gone");

        a2.send(b"u9-two-after")
            .await
            .expect("send a2 after a1 shutdown");
        let r2b = timeout(Duration::from_secs(2), a2.recv_reply())
            .await
            .expect("deadline a2 after")
            .expect("reply a2 after");
        assert_eq!(r2b, b"u9-two-after", "assoc2 survives a1 shutdown");
        assert!(router.entry(a_sid).is_some(), "A endpoint still registered");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_ok(),
            "A IPAM still alive"
        );

        // Oversized payload is rejected before the builder/queue; no send count.
        let sent_before = a2.stats().0;
        assert!(
            a2.send(vec![0u8; MAX_UDP_PAYLOAD + 1]).await.is_err(),
            "oversized payload rejected"
        );
        assert_eq!(a2.stats().0, sent_before, "oversized send not counted");

        // Owner shutdown releases the shared registration/IPAM only now.
        let rep_owner = owner.shutdown().await.expect("owner shutdown");
        assert_eq!(
            rep_owner.associations_before, 1,
            "one active at owner shutdown"
        );
        assert_eq!(rep_owner.associations_removed, 1, "assoc2 removed by owner");
        assert!(rep_owner.gate_closed, "gate closed before unregister");
        assert_eq!(
            rep_owner.dispatcher_task,
            TaskOutcome::NormalExited,
            "dispatcher normal exit"
        );
        assert!(rep_owner.endpoint_released, "A endpoint released");
        assert!(
            rep_owner.reservation_released,
            "A reservation/IPAM released"
        );
        assert_eq!(
            rep_owner.release_order,
            vec![
                UdpOwnerReleaseStep::AssociationsCleared,
                UdpOwnerReleaseStep::GateClosed,
                UdpOwnerReleaseStep::EndpointReleased,
                UdpOwnerReleaseStep::DispatcherJoined,
                UdpOwnerReleaseStep::ReservationReleased,
            ],
            "UDP owner release order"
        );
        assert!(rep_owner.all_clean, "owner shutdown clean: {rep_owner:?}");
        assert_eq!(rep_owner.sent_datagrams, 3, "owner sent total");
        assert_eq!(rep_owner.replied_datagrams, 3, "owner replied total");
        assert_eq!(rep_owner.dropped_datagrams, 0, "owner dropped total");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(
            router.entry(b_sid).is_some(),
            "B still registered after A owner shutdown"
        );
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_ok(),
            "B IPAM still alive"
        );

        peer.shutdown().await;
        assert_eq!(router.entry(b_sid), None, "B released after peer shutdown");
        assert!(
            reg.deliver_if_current("u2", b_gen, Some(b_ip)).is_err(),
            "B IPAM released"
        );
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit40_common_owner_tcp_udp_shared_reservation_and_individual_shutdown() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A");
        let b_tcp = reg.reserve("u2", None).expect("reserve B tcp");
        let b_udp = reg.reserve("u3", None).expect("reserve B udp");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();
        let b_udp_sid = b_udp.session_id();
        let b_udp_ip = b_udp.ip();
        assert_ne!(a_ip, b_tcp_ip, "A/B TCP IPs differ");
        assert_ne!(a_ip, b_udp_ip, "A/B UDP IPs differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);
        let gate_udp = SessionGate::for_reservation(&b_udp, true, true, true, true);

        let observed_udp = Arc::new(Mutex::new(Vec::new()));
        let udp_peer = spawn_udp_peer(
            Arc::clone(&router),
            b_udp,
            gate_udp,
            Arc::clone(&observed_udp),
        )
        .await
        .expect("udp peer");
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");

        let binding_a = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_tcp_ip, 32), (b_udp_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let allowed = vec![
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12346),
        ];
        let owner = InternalCommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            binding_a,
            policy,
            CommonOwnerConfig {
                allowed,
                max_associations: 4,
                mtu: 1400,
                max_flows: 8,
                idle_timeout: Duration::from_secs(60),
            },
        )
        .await
        .expect("common owner");

        assert_eq!(owner.sid(), a_sid, "shared sid");
        assert_eq!(owner.client_ip(), a_ip, "shared client IP");
        assert_eq!(owner.active_udp_associations(), 0, "no UDP yet");

        let mut udp1 = owner
            .attach_udp(SocketAddr::new(IpAddr::V4(b_udp_ip), 12345), 40000)
            .expect("udp1");
        let mut tcp1 = owner
            .connect_tcp(
                SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345),
                Duration::from_secs(5),
            )
            .await
            .expect("tcp1");

        tcp1.write_all(b"common-tcp").await.expect("tcp write");
        let mut tcp_buf = [0u8; 10];
        tcp1.read_exact(&mut tcp_buf).await.expect("tcp read");
        assert_eq!(&tcp_buf, b"common-tcp", "tcp echo");

        udp1.send(b"common-udp").await.expect("udp1 send");
        let udp_reply = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("udp1 deadline")
            .expect("udp1 reply");
        assert_eq!(udp_reply, b"common-udp", "udp1 echo");

        {
            let observed = observed_udp.lock().unwrap();
            assert_eq!(observed.len(), 1, "udp peer saw one datagram");
            assert_eq!(observed[0].src, a_ip, "udp source is common owner IP");
            assert_eq!(observed[0].src_port, 40000, "udp source port");
            assert_eq!(observed[0].dst, b_udp_ip, "udp destination IP");
            assert_eq!(observed[0].dst_port, 12345, "udp destination port");
            assert_eq!(observed[0].payload, b"common-udp", "udp payload");
        }

        // Individual UDP shutdown must not affect the shared owner/TCP path.
        let rep1 = udp1.shutdown().await.expect("udp1 shutdown");
        assert!(rep1.removed, "udp1 removed");
        assert!(!rep1.owner_closed, "owner still open");
        assert_eq!(rep1.sent_datagrams, 1, "udp1 sent");
        assert_eq!(rep1.replied_datagrams, 1, "udp1 replied");
        assert_eq!(rep1.dropped_datagrams, 0, "udp1 dropped");

        tcp1.write_all(b"common-tcp-after-udp1")
            .await
            .expect("tcp write after udp1");
        let mut after_buf = [0u8; 21];
        tcp1.read_exact(&mut after_buf)
            .await
            .expect("tcp read after udp1");
        assert_eq!(
            &after_buf, b"common-tcp-after-udp1",
            "tcp survives udp1 shutdown"
        );

        // A second UDP association must survive a normal TCP shutdown.
        let mut udp2 = owner
            .attach_udp(SocketAddr::new(IpAddr::V4(b_udp_ip), 12346), 40001)
            .expect("udp2");
        udp2.send(b"common-udp2").await.expect("udp2 send");
        let reply2 = timeout(Duration::from_secs(2), udp2.recv_reply())
            .await
            .expect("udp2 deadline")
            .expect("udp2 reply");
        assert_eq!(reply2, b"common-udp2", "udp2 echo before tcp shutdown");

        tcp1.shutdown().await.expect("tcp1 shutdown");

        udp2.send(b"common-udp2-after-tcp")
            .await
            .expect("udp2 send after tcp");
        let reply2b = timeout(Duration::from_secs(2), udp2.recv_reply())
            .await
            .expect("udp2 deadline after")
            .expect("udp2 reply after");
        assert_eq!(
            reply2b, b"common-udp2-after-tcp",
            "udp2 survives tcp1 shutdown"
        );

        // Owner shutdown: one-time, ordered release and clean task outcomes.
        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean, "owner shutdown clean: {report:?}");
        assert_eq!(report.associations_before, 1, "one UDP at owner shutdown");
        assert_eq!(report.associations_removed, 1, "UDP2 removed by owner");
        assert!(report.gate_closed, "gate closed");
        assert!(report.endpoint_released, "registration released");
        assert!(report.reservation_released, "reservation released last");
        assert_eq!(report.input_task, TaskOutcome::NormalExited, "input normal");
        assert_eq!(
            report.tcp_output_task,
            TaskOutcome::NormalExited,
            "tcp output normal"
        );
        assert_eq!(
            report.udp_dispatcher_task,
            TaskOutcome::NormalExited,
            "udp dispatcher normal"
        );
        assert!(report.stack_clean, "tcp stack clean");
        assert_eq!(
            report.release_order,
            vec![
                CommonOwnerReleaseStep::GateClosed,
                CommonOwnerReleaseStep::RegistrationReleased,
                CommonOwnerReleaseStep::InputTaskJoined,
                CommonOwnerReleaseStep::TcpStackStopped,
                CommonOwnerReleaseStep::TcpOutputTaskJoined,
                CommonOwnerReleaseStep::UdpDispatcherJoined,
                CommonOwnerReleaseStep::ReservationReleased,
            ],
            "release order"
        );
        assert_eq!(router.entry(a_sid), None, "A shared endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_tcp_sid).is_some(), "B tcp still registered");
        assert!(router.entry(b_udp_sid).is_some(), "B udp still registered");

        tcp_peer.shutdown().await;
        udp_peer.shutdown().await;
        assert_eq!(router.entry(b_tcp_sid), None, "B tcp released");
        assert_eq!(router.entry(b_udp_sid), None, "B udp released");
    }

    #[cfg(feature = "wstp")]
    async fn socks5_connect_client(
        client: &mut tokio::io::DuplexStream,
        target: SocketAddr,
    ) -> std::io::Result<()> {
        client.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut reply = [0u8; 2];
        client.read_exact(&mut reply).await?;
        assert_eq!(reply, [0x05, 0x00], "greeting selects no-auth");
        let SocketAddr::V4(v4) = target else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "test target must be IPv4",
            ));
        };
        let ip = v4.ip().octets();
        let port = target.port();
        client
            .write_all(&[
                0x05,
                0x01,
                0x00,
                0x01,
                ip[0],
                ip[1],
                ip[2],
                ip[3],
                (port >> 8) as u8,
                port as u8,
            ])
            .await?;
        let mut conn_reply = [0u8; 10]; // IPv4 REP/RSV/ATYP/ADDR/PORT
        client.read_exact(&mut conn_reply).await?;
        assert_eq!(
            &conn_reply[..2],
            &[0x05, 0x00],
            "CONNECT established (IPv4 reply)"
        );
        Ok(())
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit41_socks5_connect_on_common_owner_with_udp_and_clean_shutdown() {
        let reg = test_registry();
        let router = router();

        let a = reg.reserve("u1", None).expect("reserve A");
        let b_tcp = reg.reserve("u2", None).expect("reserve B tcp");
        let b_udp = reg.reserve("u3", None).expect("reserve B udp");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();
        let b_udp_sid = b_udp.session_id();
        let b_udp_ip = b_udp.ip();
        assert_ne!(a_ip, b_tcp_ip, "A/B TCP IPs differ");
        assert_ne!(a_ip, b_udp_ip, "A/B UDP IPs differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);
        let gate_udp = SessionGate::for_reservation(&b_udp, true, true, true, true);

        let observed_udp = Arc::new(Mutex::new(Vec::new()));
        let udp_peer = spawn_udp_peer(
            Arc::clone(&router),
            b_udp,
            gate_udp,
            Arc::clone(&observed_udp),
        )
        .await
        .expect("udp peer");
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");

        let binding_a = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_tcp_ip, 32), (b_udp_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let udp_allowed = vec![
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12346),
        ];
        let tcp_allowed = vec![SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345)];

        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            binding_a.clone(),
            policy.clone(),
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed,
                max_associations: 4,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");

        assert_eq!(owner.sid(), a_sid, "shared sid");
        assert_eq!(owner.client_ip(), a_ip, "shared client IP");
        assert_eq!(owner.max_flows(), 8, "flow cap");
        assert_eq!(owner.effective_mtu(), 1400, "effective MTU");

        let b_tcp_addr = SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345);
        let b_udp_addr = SocketAddr::new(IpAddr::V4(b_udp_ip), 12345);

        // TCP CONNECT #1 through the SOCKS5 adapter on the common owner.
        let (server1, mut client1) = tokio::io::duplex(8192);
        owner.spawn(server1).expect("spawn tcp1");
        socks5_connect_client(&mut client1, b_tcp_addr)
            .await
            .expect("socks5 tcp1 connect");
        client1.write_all(b"tcp-one").await.expect("tcp1 write");
        let mut tcp_buf = [0u8; 7];
        client1.read_exact(&mut tcp_buf).await.expect("tcp1 read");
        assert_eq!(&tcp_buf, b"tcp-one", "tcp1 relay echo");

        // A second UDP association on the same owner/IP. This is the existing
        // raw UDP association path, not SOCKS5 UDP ASSOCIATE (next unit).
        let mut udp1 = owner.attach_udp(b_udp_addr, 40000).expect("udp1 attach");
        assert_eq!(owner.active_udp_associations(), 1, "one UDP association");
        udp1.send(b"udp-one").await.expect("udp1 send");
        let udp_reply = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("udp1 deadline")
            .expect("udp1 reply");
        assert_eq!(udp_reply, b"udp-one", "udp1 echo");
        {
            let observed = observed_udp.lock().unwrap();
            assert_eq!(observed.len(), 1, "udp peer saw one datagram");
            assert_eq!(observed[0].src, a_ip, "udp source is common owner IP");
            assert_eq!(observed[0].src_port, 40000, "udp source port");
            assert_eq!(observed[0].dst, b_udp_ip, "udp destination IP");
            assert_eq!(observed[0].dst_port, 12345, "udp destination port");
            assert_eq!(observed[0].payload, b"udp-one", "udp payload");
        }

        // Normal TCP EOF must not affect the shared owner's UDP association.
        client1.shutdown().await.expect("tcp1 client shutdown");
        let mut eof = [0u8; 1];
        let n = timeout(Duration::from_secs(2), client1.read(&mut eof))
            .await
            .expect("tcp1 EOF deadline")
            .expect("tcp1 read");
        assert_eq!(n, 0, "tcp1 peer observed normal EOF");
        udp1.send(b"udp-after-tcp-eof")
            .await
            .expect("udp1 send after tcp EOF");
        let udp_reply2 = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("udp1 deadline after tcp EOF")
            .expect("udp1 reply after tcp EOF");
        assert_eq!(udp_reply2, b"udp-after-tcp-eof", "udp survives tcp EOF");

        // UDP end must not affect a new SOCKS5 TCP CONNECT on the same owner.
        let rep1 = udp1.shutdown().await.expect("udp1 shutdown");
        assert!(rep1.removed, "udp1 removed");
        assert_eq!(owner.active_udp_associations(), 0, "no UDP left");
        let (server2, mut client2) = tokio::io::duplex(8192);
        owner.spawn(server2).expect("spawn tcp2");
        socks5_connect_client(&mut client2, b_tcp_addr)
            .await
            .expect("socks5 tcp2 connect");
        client2.write_all(b"tcp-two").await.expect("tcp2 write");
        let mut tcp_buf2 = [0u8; 7];
        client2.read_exact(&mut tcp_buf2).await.expect("tcp2 read");
        assert_eq!(&tcp_buf2, b"tcp-two", "tcp2 relay echo");

        // Let both connection tasks exit normally, then owner shutdown is a
        // one-time clean release (no aborted task is reported as clean).
        drop(client2);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.completed_tasks() < 2 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        owner.reap_completed();
        assert_eq!(owner.completed_tasks(), 2, "two CONNECT tasks completed");
        assert_eq!(owner.active_flows(), 0, "no active CONNECTs");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_ok(), "adapter shutdown clean/ok: {report:?}");
        assert!(report.owner.all_clean, "shared owner release clean");
        assert_eq!(report.spawned, 2, "two spawned CONNECT tasks");
        assert_eq!(report.completed_ok, 2, "both tasks completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(
            report.owner.associations_before, 0,
            "no UDP at owner shutdown"
        );
        assert_eq!(
            report.owner.associations_removed, 0,
            "no UDP removed by owner"
        );
        assert_eq!(
            report.owner.release_order,
            vec![
                CommonOwnerReleaseStep::GateClosed,
                CommonOwnerReleaseStep::RegistrationReleased,
                CommonOwnerReleaseStep::InputTaskJoined,
                CommonOwnerReleaseStep::TcpStackStopped,
                CommonOwnerReleaseStep::TcpOutputTaskJoined,
                CommonOwnerReleaseStep::UdpDispatcherJoined,
                CommonOwnerReleaseStep::ReservationReleased,
            ],
            "owner release order"
        );
        assert_eq!(router.entry(a_sid), None, "A shared endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_tcp_sid).is_some(), "B tcp still registered");
        assert!(router.entry(b_udp_sid).is_some(), "B udp still registered");

        tcp_peer.shutdown().await;
        udp_peer.shutdown().await;
        assert_eq!(router.entry(b_tcp_sid), None, "B tcp released");
        assert_eq!(router.entry(b_udp_sid), None, "B udp released");
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit41_common_socks5_mtu_effective_cap_1400() {
        for mtu in [576u16, 1200, 1400, 1401, 1500] {
            let reg = test_registry();
            let router = router();
            let a = reg.reserve("u1", None).expect("reserve A");
            let b = reg.reserve("u2", None).expect("reserve B");
            let a_sid = a.session_id();
            let a_ip = a.ip();
            let a_gen = a.generation();
            let b_ip = b.ip();
            let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
            let binding_a = LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            };
            let policy = EgressPolicy {
                allow: AllowList::Explicit(vec![(b_ip, 32)]),
                deny_cidrs: Vec::new(),
                allow_public: false,
            };
            let owner = InternalSocks5CommonOwner::new(
                Arc::clone(&router),
                a,
                gate_a,
                binding_a,
                policy,
                CommonSocks5Config {
                    udp_allowed: vec![SocketAddr::new(IpAddr::V4(b_ip), 12346)],
                    tcp_allowed: vec![SocketAddr::new(IpAddr::V4(b_ip), 12345)],
                    max_associations: 2,
                    max_flows: 4,
                    mtu,
                    idle_timeout: Duration::from_secs(60),
                    handshake_timeout: Duration::from_secs(5),
                    connect_timeout: Duration::from_secs(5),
                    relay_limits: RelayLimits::disabled(),
                },
                LocalPrincipal::new("u1"),
            )
            .await
            .expect("common socks5 owner for mtu");
            assert_eq!(
                owner.effective_mtu(),
                mtu.min(1400),
                "effective MTU for configured {mtu}"
            );
            assert_eq!(owner.max_flows(), 4, "flow cap for configured {mtu}");
            let report = owner.shutdown().await.expect("mtu owner shutdown");
            assert!(
                report.all_clean(),
                "mtu shutdown clean for {mtu}: {report:?}"
            );
        }
    }

    #[cfg(feature = "wstp")]
    struct MemoryUdpAssociateServer {
        server_addr: SocketAddr,
        client_to_server: mpsc::Receiver<Vec<u8>>,
        server_to_client: mpsc::Sender<Vec<u8>>,
    }

    #[cfg(feature = "wstp")]
    impl UdpAssociateTransport for MemoryUdpAssociateServer {
        fn server_addr(&self) -> SocketAddr {
            self.server_addr
        }

        fn send_reply(
            &mut self,
            frame: Vec<u8>,
        ) -> Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + '_>> {
            Box::pin(async move {
                self.server_to_client.send(frame).await.map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "udp associate client closed",
                    )
                })
            })
        }

        fn recv_request(
            &mut self,
        ) -> Pin<Box<dyn std::future::Future<Output = std::io::Result<Vec<u8>>> + Send + '_>>
        {
            Box::pin(async move {
                self.client_to_server.recv().await.ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "udp associate transport closed",
                    )
                })
            })
        }
    }

    #[cfg(feature = "wstp")]
    struct MemoryUdpAssociateClient {
        server_addr: SocketAddr,
        client_to_server: mpsc::Sender<Vec<u8>>,
        server_to_client: mpsc::Receiver<Vec<u8>>,
    }

    #[cfg(feature = "wstp")]
    impl MemoryUdpAssociateClient {
        async fn send_request(&mut self, frame: Vec<u8>) -> std::io::Result<()> {
            self.client_to_server.send(frame).await.map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "udp associate server closed",
                )
            })
        }

        async fn recv_reply(&mut self) -> std::io::Result<Vec<u8>> {
            self.server_to_client.recv().await.ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "udp associate server closed",
                )
            })
        }
    }

    #[cfg(feature = "wstp")]
    #[derive(Clone)]
    struct MemoryUdpAssociateFactory {
        server_addr: SocketAddr,
        clients: Arc<Mutex<Vec<MemoryUdpAssociateClient>>>,
    }

    #[cfg(feature = "wstp")]
    impl MemoryUdpAssociateFactory {
        fn new(server_addr: SocketAddr) -> Self {
            Self {
                server_addr,
                clients: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn take_client(&self) -> Option<MemoryUdpAssociateClient> {
            self.clients.lock().unwrap().pop()
        }
    }

    #[cfg(feature = "wstp")]
    impl UdpAssociateTransportFactory for MemoryUdpAssociateFactory {
        fn create(&self) -> Box<dyn UdpAssociateTransport> {
            let (client_to_server_tx, client_to_server_rx) = mpsc::channel::<Vec<u8>>(64);
            let (server_to_client_tx, server_to_client_rx) = mpsc::channel::<Vec<u8>>(64);
            let client = MemoryUdpAssociateClient {
                server_addr: self.server_addr,
                client_to_server: client_to_server_tx,
                server_to_client: server_to_client_rx,
            };
            self.clients.lock().unwrap().push(client);
            Box::new(MemoryUdpAssociateServer {
                server_addr: self.server_addr,
                client_to_server: client_to_server_rx,
                server_to_client: server_to_client_tx,
            })
        }
    }

    #[cfg(feature = "wstp")]
    async fn socks5_udp_associate_client(
        client: &mut tokio::io::DuplexStream,
        source: SocketAddr,
    ) -> std::io::Result<SocketAddr> {
        client.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut greeting = [0u8; 2];
        client.read_exact(&mut greeting).await?;
        assert_eq!(greeting, [0x05, 0x00], "greeting selects no-auth");
        let SocketAddr::V4(v4) = source else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "test UDP ASSOCIATE source must be IPv4",
            ));
        };
        let ip = v4.ip().octets();
        let port = v4.port();
        client
            .write_all(&[
                0x05,
                0x03,
                0x00,
                0x01,
                ip[0],
                ip[1],
                ip[2],
                ip[3],
                (port >> 8) as u8,
                port as u8,
            ])
            .await?;
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await?;
        assert_eq!(&reply[..2], &[0x05, 0x00], "UDP ASSOCIATE success");
        assert_eq!(reply[3], 0x01, "UDP ASSOCIATE BND is IPv4");
        Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(reply[4], reply[5], reply[6], reply[7])),
            u16::from_be_bytes([reply[8], reply[9]]),
        ))
    }

    #[cfg(feature = "wstp")]
    fn socks_udp_packet(dst: SocketAddr, payload: &[u8]) -> Vec<u8> {
        let SocketAddr::V4(v4) = dst else {
            panic!("test UDP destination must be IPv4");
        };
        let mut out = vec![0u8, 0, 0, 0x01];
        out.extend_from_slice(&v4.ip().octets());
        out.extend_from_slice(&v4.port().to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[cfg(feature = "wstp")]
    /// RFC 1928 §7 UDP datagram: RSV(2)=0, FRAG(1)=0, ATYP(1)=1,
    /// IPv4 ADDR(4), PORT(2), DATA. There is no REP/BND; the source address
    /// and port are the destination that produced the reply.
    fn parse_udp_reply(frame: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        if frame.len() < 10 {
            return None;
        }
        if frame[0] != 0 || frame[1] != 0 || frame[2] != 0 || frame[3] != 0x01 {
            return None;
        }
        let ip = Ipv4Addr::new(frame[4], frame[5], frame[6], frame[7]);
        let port = u16::from_be_bytes([frame[8], frame[9]]);
        Some((SocketAddr::new(IpAddr::V4(ip), port), frame[10..].to_vec()))
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit42_udp_associate_control_and_data_on_common_owner() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b_tcp = reg.reserve("u2", None).expect("reserve B tcp");
        let b_udp = reg.reserve("u3", None).expect("reserve B udp");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();
        let b_udp_sid = b_udp.session_id();
        let b_udp_ip = b_udp.ip();
        assert_ne!(a_ip, b_tcp_ip, "A/B TCP IPs differ");
        assert_ne!(a_ip, b_udp_ip, "A/B UDP IPs differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);
        let gate_udp = SessionGate::for_reservation(&b_udp, true, true, true, true);

        let observed_udp = Arc::new(Mutex::new(Vec::new()));
        let udp_peer = spawn_udp_peer(
            Arc::clone(&router),
            b_udp,
            gate_udp,
            Arc::clone(&observed_udp),
        )
        .await
        .expect("udp peer");
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");

        let binding_a = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_tcp_ip, 32), (b_udp_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let udp_allowed = vec![
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12346),
        ];
        let tcp_allowed = vec![SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345)];
        let factory = Arc::new(MemoryUdpAssociateFactory::new(SocketAddr::new(
            IpAddr::V4(a_ip),
            40000,
        )));
        let support_factory: Arc<dyn UdpAssociateTransportFactory> = Arc::new((*factory).clone());
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            binding_a,
            policy.clone(),
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed,
                max_associations: 4,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        owner = owner
            .with_udp_associate(UdpAssociateSupport::new(support_factory))
            .expect("udp associate support");
        assert_eq!(owner.client_ip(), a_ip, "shared client IP");
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "no UDP before ASSOCIATE"
        );

        // UDP ASSOCIATE control #1: BND is the injected transport test address,
        // not a real UDP socket; the control target is the client source.
        let (server1, mut client1) = tokio::io::duplex(8192);
        owner.spawn(server1).expect("spawn udp control 1");
        let bnd =
            socks5_udp_associate_client(&mut client1, SocketAddr::new(IpAddr::V4(a_ip), 50000))
                .await
                .expect("udp associate handshake");
        assert_eq!(
            bnd,
            SocketAddr::new(IpAddr::V4(a_ip), 40000),
            "BND is the transport test address"
        );
        let mut udp1 = factory.take_client().expect("memory client 1");
        assert_eq!(udp1.server_addr, bnd, "memory client BND");

        // Data to B_udp:12345 and B_udp:12346: one per-destination association,
        // same virtual IP, data/payload preserved.
        udp1.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            b"assoc-1",
        ))
        .await
        .expect("udp1 send 12345");
        let reply1 = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("udp1 reply deadline")
            .expect("udp1 reply");
        let (src1, payload1) = parse_udp_reply(&reply1).expect("udp1 reply header");
        assert_eq!(
            reply1.len(),
            10 + b"assoc-1".len(),
            "udp1 full 10-byte header + payload"
        );
        assert_eq!(
            &reply1[..4],
            &[0x00, 0x00, 0x00, 0x01],
            "udp1 RFC 1928 §7 header"
        );
        assert_eq!(
            src1,
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            "udp1 source"
        );
        assert_eq!(payload1, b"assoc-1", "udp1 payload");
        assert_eq!(
            owner.active_udp_associations(),
            1,
            "one per-destination handle"
        );

        udp1.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12346),
            b"assoc-2",
        ))
        .await
        .expect("udp1 send 12346");
        let reply2 = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("udp2 reply deadline")
            .expect("udp2 reply");
        let (src2, payload2) = parse_udp_reply(&reply2).expect("udp2 reply header");
        assert_eq!(
            reply2.len(),
            10 + b"assoc-2".len(),
            "udp2 full 10-byte header + payload"
        );
        assert_eq!(
            &reply2[..4],
            &[0x00, 0x00, 0x00, 0x01],
            "udp2 RFC 1928 §7 header"
        );
        assert_eq!(
            src2,
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12346),
            "udp2 source"
        );
        assert_eq!(payload2, b"assoc-2", "udp2 payload");
        assert_eq!(
            owner.active_udp_associations(),
            2,
            "two per-destination handles"
        );
        {
            let observed = observed_udp.lock().unwrap();
            assert_eq!(observed.len(), 2, "both UDP destinations observed");
            assert_eq!(observed[0].src, a_ip, "udp1 source IP is common owner");
            assert_eq!(observed[0].dst, b_udp_ip, "udp1 destination IP");
            assert_eq!(observed[0].dst_port, 12345, "udp1 destination port");
            assert_eq!(observed[0].payload, b"assoc-1", "udp1 payload");
            assert_eq!(observed[1].src, a_ip, "udp2 source IP is common owner");
            assert_eq!(observed[1].dst, b_udp_ip, "udp2 destination IP");
            assert_eq!(observed[1].dst_port, 12346, "udp2 destination port");
            assert_eq!(observed[1].payload, b"assoc-2", "udp2 payload");
        }

        // A TCP CONNECT on the same owner coexists with the UDP ASSOCIATE control.
        let (server_tcp, mut client_tcp) = tokio::io::duplex(8192);
        owner.spawn(server_tcp).expect("spawn tcp1");
        socks5_connect_client(
            &mut client_tcp,
            SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345),
        )
        .await
        .expect("tcp connect");
        client_tcp
            .write_all(b"tcp-during-udp")
            .await
            .expect("tcp write");
        let mut tcp_buf = vec![0u8; b"tcp-during-udp".len()];
        client_tcp.read_exact(&mut tcp_buf).await.expect("tcp read");
        assert_eq!(&tcp_buf, b"tcp-during-udp", "tcp coexists with udp control");

        // UDP control #1 EOF releases its two per-destination associations;
        // TCP #1 survives.
        client1.shutdown().await.expect("udp control EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "udp control EOF released its associations"
        );
        client_tcp
            .write_all(b"tcp-after-udp-eof")
            .await
            .expect("tcp2 write");
        let mut tcp_buf2 = vec![0u8; b"tcp-after-udp-eof".len()];
        client_tcp
            .read_exact(&mut tcp_buf2)
            .await
            .expect("tcp2 read");
        assert_eq!(
            &tcp_buf2, b"tcp-after-udp-eof",
            "tcp survives udp control EOF"
        );

        // A new UDP ASSOCIATE control #2 works after the first control EOF.
        let (server2, mut client2) = tokio::io::duplex(8192);
        owner.spawn(server2).expect("spawn udp control 2");
        let bnd2 =
            socks5_udp_associate_client(&mut client2, SocketAddr::new(IpAddr::V4(a_ip), 50001))
                .await
                .expect("udp2 handshake");
        assert_eq!(bnd2, SocketAddr::new(IpAddr::V4(a_ip), 40000));
        let mut udp2 = factory.take_client().expect("memory client 2");
        udp2.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            b"assoc-3",
        ))
        .await
        .expect("udp2 send");
        let reply3 = timeout(Duration::from_secs(2), udp2.recv_reply())
            .await
            .expect("udp2 reply deadline")
            .expect("udp2 reply");
        let (src3, payload3) = parse_udp_reply(&reply3).expect("udp2 reply header");
        assert_eq!(
            reply3.len(),
            10 + b"assoc-3".len(),
            "udp2 full 10-byte header + payload"
        );
        assert_eq!(
            &reply3[..4],
            &[0x00, 0x00, 0x00, 0x01],
            "udp2 RFC 1928 §7 header"
        );
        assert_eq!(
            src3,
            SocketAddr::new(IpAddr::V4(b_udp_ip), 12345),
            "udp2 source"
        );
        assert_eq!(payload3, b"assoc-3", "udp2 payload");
        assert_eq!(
            owner.active_udp_associations(),
            1,
            "one new UDP association"
        );

        // UDP control #2 EOF; TCP #1 still works.
        client2.shutdown().await.expect("udp2 EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "udp control #2 EOF released its association"
        );
        client_tcp
            .write_all(b"tcp-after-udp2")
            .await
            .expect("tcp3 write");
        let mut tcp_buf3 = vec![0u8; b"tcp-after-udp2".len()];
        client_tcp
            .read_exact(&mut tcp_buf3)
            .await
            .expect("tcp3 read");
        assert_eq!(
            &tcp_buf3, b"tcp-after-udp2",
            "tcp survives udp control #2 EOF"
        );

        // Close TCP #1, let all three control tasks finish, then owner shutdown.
        drop(client_tcp);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.completed_tasks() < 3 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        owner.reap_completed();
        assert_eq!(
            owner.completed_tasks(),
            3,
            "three control tasks completed normally"
        );
        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.owner.all_clean, "owner release clean");
        assert_eq!(report.spawned, 3, "three spawned control tasks");
        assert_eq!(report.completed_ok, 3, "three tasks completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(
            report.owner.associations_before, 0,
            "no UDP at owner shutdown"
        );
        assert_eq!(
            report.owner.associations_removed, 0,
            "no UDP removed by owner"
        );
        assert_eq!(router.entry(a_sid), None, "A shared endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_tcp_sid).is_some(), "B tcp still registered");
        assert!(router.entry(b_udp_sid).is_some(), "B udp still registered");
        assert!(
            tcp_peer.registration.is_some(),
            "B tcp peer registration maintained"
        );
        assert!(
            router.entry(b_udp_sid).is_some(),
            "B udp peer registration maintained"
        );

        tcp_peer.shutdown().await;
        udp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit43_attach_udp_after_close_is_refused() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b_udp = reg.reserve("u2", None).expect("reserve B udp");
        let b_tcp = reg.reserve("u3", None).expect("reserve B tcp");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_udp_sid = b_udp.session_id();
        let b_udp_ip = b_udp.ip();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();
        assert_ne!(a_ip, b_udp_ip, "A/B UDP IPs differ");
        assert_ne!(a_ip, b_tcp_ip, "A/B TCP IPs differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");
        let binding_a = LocalBinding {
            reservation_id: a_sid,
            reservation_generation: a_gen,
            owner: "u1".to_string(),
            ip: a_ip,
            principal: "u1".to_string(),
        };
        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_udp_ip, 32), (b_tcp_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            binding_a,
            policy.clone(),
            CommonSocks5Config {
                udp_allowed: vec![SocketAddr::new(IpAddr::V4(b_udp_ip), 12345)],
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345)],
                max_associations: 4,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");

        let observed_udp = Arc::new(Mutex::new(Vec::new()));
        let gate_udp = SessionGate::for_reservation(&b_udp, true, true, true, true);
        let udp_peer = spawn_udp_peer(
            Arc::clone(&router),
            b_udp,
            gate_udp,
            Arc::clone(&observed_udp),
        )
        .await
        .expect("udp peer");

        // Before close: direct attach works and carries data.
        let mut udp1 = owner
            .attach_udp(SocketAddr::new(IpAddr::V4(b_udp_ip), 12345), 40000)
            .expect("udp1 attach before close");
        assert_eq!(owner.active_udp_associations(), 1, "one UDP before close");
        udp1.send(b"pre-close").await.expect("pre-close send");
        let reply = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("pre-close reply deadline")
            .expect("pre-close reply");
        assert_eq!(reply, b"pre-close", "pre-close echo");

        // close() stops new acceptance: a new attach and a new CONNECT are
        // refused, while the existing association is not affected by close.
        owner.close();
        // Post-close attach uses the same allowed destination (12345) with a
        // different local port (40001): the refusal must come from the closed
        // admission, not from a non-allowed destination.
        assert!(
            owner
                .attach_udp(SocketAddr::new(IpAddr::V4(b_udp_ip), 12345), 40001)
                .is_err(),
            "attach after close refused"
        );
        let (app, _peer) = tokio::io::duplex(8);
        assert!(
            matches!(owner.spawn(app), Err(EntrySpawnError::Closed)),
            "spawn after close refused"
        );
        udp1.send(b"after-close").await.expect("after-close send");
        let reply2 = timeout(Duration::from_secs(2), udp1.recv_reply())
            .await
            .expect("after-close reply deadline")
            .expect("after-close reply");
        assert_eq!(
            reply2, b"after-close",
            "existing association survives close"
        );

        // Normal shutdown still releases the existing association exactly once
        // and keeps B alive; the accounting remains finite and clean.
        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "shutdown ok");
        assert_eq!(
            report.owner.associations_before, 1,
            "one UDP before shutdown"
        );
        assert_eq!(
            report.owner.associations_removed, 1,
            "existing UDP removed once"
        );
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_udp_sid).is_some(), "B udp survives");
        assert!(router.entry(b_tcp_sid).is_some(), "B tcp survives");
        assert!(
            tcp_peer.registration.is_some(),
            "B tcp peer registration kept"
        );
        tcp_peer.shutdown().await;
        udp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    /// Receive exactly `expected_len` UDP replies with RFC 1928 §7 framing and
    /// return (destination, payload) pairs. Panics on a short deadline so a
    /// missing/extra reply is a test failure, not a silent pass.
    async fn collect_udp_replies(
        client: &mut MemoryUdpAssociateClient,
        expected_len: usize,
        deadline: Duration,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut got = Vec::new();
        let start = std::time::Instant::now();
        while got.len() < expected_len {
            let remaining = deadline.saturating_sub(start.elapsed());
            assert!(
                !remaining.is_zero(),
                "udp reply deadline: got {got:?}, wanted {expected_len}"
            );
            let frame = timeout(remaining, client.recv_reply())
                .await
                .expect("udp reply deadline")
                .expect("udp reply");
            let (src, payload) = parse_udp_reply(&frame).expect("udp reply header");
            assert_eq!(
                &frame[..4],
                &[0x00, 0x00, 0x00, 0x01],
                "RFC 1928 §7 10-byte header"
            );
            assert_eq!(frame.len(), 10 + payload.len(), "header + payload");
            got.push((src, payload));
        }
        got
    }

    #[cfg(feature = "wstp")]
    /// Assert one reply for `dst`/`payload`, including the BND destination in
    /// the 10-byte header and the exact total length.
    async fn expect_udp_reply(
        client: &mut MemoryUdpAssociateClient,
        dst: SocketAddr,
        payload: &[u8],
        deadline: Duration,
    ) {
        let got = collect_udp_replies(client, 1, deadline).await;
        assert_eq!(got.len(), 1, "exactly one reply");
        assert_eq!(got[0].0, dst, "reply BND destination");
        assert_eq!(got[0].1, payload, "reply payload");
    }

    #[cfg(feature = "wstp")]
    /// Wait until the owner reports `expected` active UDP associations.
    async fn wait_active_associations(
        owner: &mut InternalSocks5CommonOwner,
        expected: usize,
        deadline: Duration,
    ) -> bool {
        let start = std::time::Instant::now();
        loop {
            if owner.active_udp_associations() == expected {
                return true;
            }
            if start.elapsed() >= deadline {
                return false;
            }
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[cfg(feature = "wstp")]
    /// Wait until the observed UDP datagram list reaches `expected` entries.
    async fn wait_observed(
        observed: &Arc<Mutex<Vec<UdpObserved>>>,
        expected: usize,
        deadline: Duration,
    ) -> bool {
        let start = std::time::Instant::now();
        loop {
            if observed.lock().unwrap().len() >= expected {
                return true;
            }
            if start.elapsed() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit44a_udp_associate_async_independence_and_burst() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b_echo = reg.reserve("u2", None).expect("reserve echo peer");
        let b_silent = reg.reserve("u3", None).expect("reserve silent peer");
        let b_burst = reg.reserve("u4", None).expect("reserve burst peer");
        let b_tcp = reg.reserve("u5", None).expect("reserve tcp peer");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_echo_sid = b_echo.session_id();
        let b_echo_ip = b_echo.ip();
        let b_silent_sid = b_silent.session_id();
        let b_silent_ip = b_silent.ip();
        let b_burst_sid = b_burst.session_id();
        let b_burst_ip = b_burst.ip();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();
        assert_ne!(a_ip, b_echo_ip, "A/echo IPs differ");
        assert_ne!(a_ip, b_silent_ip, "A/silent IPs differ");
        assert_ne!(a_ip, b_burst_ip, "A/burst IPs differ");

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_echo = SessionGate::for_reservation(&b_echo, true, true, true, true);
        let gate_silent = SessionGate::for_reservation(&b_silent, true, true, true, true);
        let gate_burst = SessionGate::for_reservation(&b_burst, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);

        let observed_echo = Arc::new(Mutex::new(Vec::new()));
        let observed_silent = Arc::new(Mutex::new(Vec::new()));
        let observed_burst = Arc::new(Mutex::new(Vec::new()));
        let echo_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            b_echo,
            gate_echo,
            Arc::clone(&observed_echo),
            UdpPeerMode::Echo,
        )
        .await
        .expect("echo peer");
        let silent_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            b_silent,
            gate_silent,
            Arc::clone(&observed_silent),
            UdpPeerMode::Silent,
        )
        .await
        .expect("silent peer");
        let burst_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            b_burst,
            gate_burst,
            Arc::clone(&observed_burst),
            UdpPeerMode::EchoBurst,
        )
        .await
        .expect("burst peer");
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![
                (b_echo_ip, 32),
                (b_silent_ip, 32),
                (b_burst_ip, 32),
                (b_tcp_ip, 32),
            ]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let udp_allowed = vec![
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            SocketAddr::new(IpAddr::V4(b_silent_ip), 12346),
            SocketAddr::new(IpAddr::V4(b_burst_ip), 12347),
        ];
        let tcp_allowed = vec![SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345)];
        let factory = Arc::new(MemoryUdpAssociateFactory::new(SocketAddr::new(
            IpAddr::V4(a_ip),
            40000,
        )));
        let support_factory: Arc<dyn UdpAssociateTransportFactory> = Arc::new((*factory).clone());
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy.clone(),
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed,
                max_associations: 8,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        owner = owner
            .with_udp_associate(UdpAssociateSupport::new(support_factory))
            .expect("udp associate support");
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "no UDP before ASSOCIATE"
        );

        let (server, mut client) = tokio::io::duplex(8192);
        owner.spawn(server).expect("spawn udp control");
        socks5_udp_associate_client(&mut client, SocketAddr::new(IpAddr::V4(a_ip), 50000))
            .await
            .expect("udp associate handshake");
        let mut udp = factory.take_client().expect("memory client 1");

        // 1) A one-way flow (silent peer, no reply) must not block or end the
        //    control: the old 1:1/5s design would have timed out here.
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_silent_ip), 12346),
            b"oneway-1",
        ))
        .await
        .expect("send silent datagram");
        assert!(
            wait_active_associations(&mut owner, 1, Duration::from_secs(2)).await,
            "silent association created without any reply"
        );
        assert!(
            wait_observed(&observed_silent, 1, Duration::from_secs(2)).await,
            "silent sink received it"
        );

        // 2) The same control still answers another allowed destination.
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-1",
        ))
        .await
        .expect("send echo datagram");
        expect_udp_reply(
            &mut udp,
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-1",
            Duration::from_secs(2),
        )
        .await;

        // 3) Multiple datagrams on one association all get their own reply,
        //    each with the full 10-byte header and the right payload.
        for p in [b"m1", b"m2", b"m3"] {
            udp.send_request(socks_udp_packet(
                SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
                p,
            ))
            .await
            .expect("send multi datagram");
        }
        let multi = collect_udp_replies(&mut udp, 3, Duration::from_secs(2)).await;
        let mut payloads: Vec<Vec<u8>> = multi.iter().map(|(_, p)| p.clone()).collect();
        payloads.sort();
        let mut expected: Vec<Vec<u8>> = [b"m1", b"m2", b"m3"].iter().map(|p| p.to_vec()).collect();
        expected.sort();
        assert_eq!(
            payloads, expected,
            "one reply per datagram, payloads intact"
        );
        assert!(
            multi
                .iter()
                .all(|(dst, _)| *dst == SocketAddr::new(IpAddr::V4(b_echo_ip), 12345)),
            "all multi replies carry the association destination"
        );

        // 4) A burst peer sends two replies for one receipt; both are forwarded.
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_burst_ip), 12347),
            b"b1",
        ))
        .await
        .expect("send burst datagram");
        let burst = collect_udp_replies(&mut udp, 2, Duration::from_secs(2)).await;
        assert!(
            burst
                .iter()
                .all(|(dst, _)| *dst == SocketAddr::new(IpAddr::V4(b_burst_ip), 12347)),
            "burst replies carry the destination"
        );
        let mut burst_payloads: Vec<Vec<u8>> = burst.iter().map(|(_, p)| p.clone()).collect();
        burst_payloads.sort();
        assert_eq!(
            burst_payloads,
            vec![b"b1".to_vec(), b"b1".to_vec()],
            "both burst replies forwarded"
        );

        // 5) Three associations coexist (silent, echo, burst).
        assert_eq!(
            owner.active_udp_associations(),
            3,
            "three per-destination flows"
        );
        assert!(
            wait_observed(&observed_echo, 4, Duration::from_secs(2)).await,
            "echo peer observed echo-1 + m1/m2/m3"
        );

        // 6) TCP CONNECT on the same owner coexists with all UDP flows.
        let (server_tcp, mut client_tcp) = tokio::io::duplex(8192);
        owner.spawn(server_tcp).expect("spawn tcp");
        socks5_connect_client(
            &mut client_tcp,
            SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345),
        )
        .await
        .expect("tcp connect");
        client_tcp
            .write_all(b"tcp-during-udp")
            .await
            .expect("tcp write");
        let mut tcp_buf = vec![0u8; b"tcp-during-udp".len()];
        client_tcp.read_exact(&mut tcp_buf).await.expect("tcp read");
        assert_eq!(&tcp_buf, b"tcp-during-udp", "tcp coexists with UDP flows");

        // 7) Control EOF releases only its three associations; TCP survives.
        client.shutdown().await.expect("udp control EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "udp control EOF released all three associations"
        );
        client_tcp
            .write_all(b"tcp-after-udp-eof")
            .await
            .expect("tcp2 write");
        let mut tcp_buf2 = vec![0u8; b"tcp-after-udp-eof".len()];
        client_tcp
            .read_exact(&mut tcp_buf2)
            .await
            .expect("tcp2 read");
        assert_eq!(
            &tcp_buf2, b"tcp-after-udp-eof",
            "tcp survives udp control EOF"
        );

        drop(client_tcp);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.completed_tasks() < 2 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        owner.reap_completed();
        assert_eq!(owner.completed_tasks(), 2, "udp control + tcp completed");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.spawned, 2, "two control tasks");
        assert_eq!(report.completed_ok, 2, "two completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(report.owner.associations_before, 0, "no UDP at shutdown");
        assert_eq!(
            report.owner.associations_removed, 0,
            "no UDP removed by owner"
        );
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_echo_sid).is_some(), "echo peer alive");
        assert!(router.entry(b_silent_sid).is_some(), "silent peer alive");
        assert!(router.entry(b_burst_sid).is_some(), "burst peer alive");
        assert!(router.entry(b_tcp_sid).is_some(), "tcp peer alive");

        echo_peer.shutdown().await;
        silent_peer.shutdown().await;
        burst_peer.shutdown().await;
        tcp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit44b_udp_associate_eof_release_and_reuse() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b_echo = reg.reserve("u2", None).expect("reserve echo peer");
        let b_silent = reg.reserve("u3", None).expect("reserve silent peer");
        let b_tcp = reg.reserve("u4", None).expect("reserve tcp peer");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b_echo_sid = b_echo.session_id();
        let b_echo_ip = b_echo.ip();
        let b_silent_sid = b_silent.session_id();
        let b_silent_ip = b_silent.ip();
        let b_tcp_sid = b_tcp.session_id();
        let b_tcp_ip = b_tcp.ip();

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_echo = SessionGate::for_reservation(&b_echo, true, true, true, true);
        let gate_silent = SessionGate::for_reservation(&b_silent, true, true, true, true);
        let gate_tcp = SessionGate::for_reservation(&b_tcp, true, true, true, true);

        let observed_silent = Arc::new(Mutex::new(Vec::new()));
        let echo_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            b_echo,
            gate_echo,
            Arc::new(Mutex::new(Vec::new())),
            UdpPeerMode::Echo,
        )
        .await
        .expect("echo peer");
        let silent_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            b_silent,
            gate_silent,
            Arc::clone(&observed_silent),
            UdpPeerMode::Silent,
        )
        .await
        .expect("silent peer");
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), b_tcp, gate_tcp, 1400)
            .await
            .expect("tcp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b_echo_ip, 32), (b_silent_ip, 32), (b_tcp_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let udp_allowed = vec![
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            SocketAddr::new(IpAddr::V4(b_silent_ip), 12346),
        ];
        let tcp_allowed = vec![SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345)];
        let factory = Arc::new(MemoryUdpAssociateFactory::new(SocketAddr::new(
            IpAddr::V4(a_ip),
            40000,
        )));
        let support_factory: Arc<dyn UdpAssociateTransportFactory> = Arc::new((*factory).clone());
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy.clone(),
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed,
                max_associations: 4,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        owner = owner
            .with_udp_associate(UdpAssociateSupport::new(support_factory))
            .expect("udp associate support");

        // Control 1: a one-way flow exists, then a normal TCP connection is
        // established, then the UDP control EOFs.
        let (server1, mut client1) = tokio::io::duplex(8192);
        owner.spawn(server1).expect("spawn udp control 1");
        socks5_udp_associate_client(&mut client1, SocketAddr::new(IpAddr::V4(a_ip), 50000))
            .await
            .expect("udp1 handshake");
        let mut udp1 = factory.take_client().expect("memory client 1");

        udp1.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_silent_ip), 12346),
            b"oneway-1",
        ))
        .await
        .expect("udp1 send silent");
        udp1.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-1",
        ))
        .await
        .expect("udp1 send echo");
        expect_udp_reply(
            &mut udp1,
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-1",
            Duration::from_secs(2),
        )
        .await;

        let (server_tcp, mut client_tcp) = tokio::io::duplex(8192);
        owner.spawn(server_tcp).expect("spawn tcp");
        socks5_connect_client(
            &mut client_tcp,
            SocketAddr::new(IpAddr::V4(b_tcp_ip), 12345),
        )
        .await
        .expect("tcp connect");
        client_tcp
            .write_all(b"tcp-before-udp-eof")
            .await
            .expect("tcp1 write");
        let mut tcp_buf = vec![0u8; b"tcp-before-udp-eof".len()];
        client_tcp
            .read_exact(&mut tcp_buf)
            .await
            .expect("tcp1 read");
        assert_eq!(&tcp_buf, b"tcp-before-udp-eof", "tcp before udp EOF");

        // Normal EOF of the UDP control: its one-way + echo associations are
        // released quickly, the TCP connection and registrations survive.
        client1.shutdown().await.expect("udp1 EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "udp1 EOF released both associations including the one-way flow"
        );

        client_tcp
            .write_all(b"tcp-after-udp1-eof")
            .await
            .expect("tcp2 write");
        let mut tcp_buf2 = vec![0u8; b"tcp-after-udp1-eof".len()];
        client_tcp
            .read_exact(&mut tcp_buf2)
            .await
            .expect("tcp2 read");
        assert_eq!(
            &tcp_buf2, b"tcp-after-udp1-eof",
            "tcp survives udp control EOF"
        );

        // Control 2 reuses the same allowed destinations (including the
        // one-way peer) with fresh local ports; no stale state leaks in.
        let (server2, mut client2) = tokio::io::duplex(8192);
        owner.spawn(server2).expect("spawn udp control 2");
        socks5_udp_associate_client(&mut client2, SocketAddr::new(IpAddr::V4(a_ip), 50001))
            .await
            .expect("udp2 handshake");
        let mut udp2 = factory.take_client().expect("memory client 2");
        udp2.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_silent_ip), 12346),
            b"oneway-2",
        ))
        .await
        .expect("udp2 send silent");
        udp2.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-2",
        ))
        .await
        .expect("udp2 send echo");
        expect_udp_reply(
            &mut udp2,
            SocketAddr::new(IpAddr::V4(b_echo_ip), 12345),
            b"echo-2",
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(owner.active_udp_associations(), 2, "udp2 two associations");
        assert!(
            wait_observed(&observed_silent, 2, Duration::from_secs(2)).await,
            "silent peer received one datagram per control"
        );

        // Owner shutdown after all controls ended: shared resources released
        // exactly once, accounting clean, other peers/TCP registration kept.
        client2.shutdown().await.expect("udp2 EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "udp2 EOF released its associations"
        );
        drop(client_tcp);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.completed_tasks() < 3 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        owner.reap_completed();
        assert_eq!(owner.completed_tasks(), 3, "three control tasks completed");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.spawned, 3, "three spawned tasks");
        assert_eq!(report.completed_ok, 3, "three completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(report.owner.associations_before, 0, "no UDP at shutdown");
        assert_eq!(
            report.owner.associations_removed, 0,
            "no UDP removed by owner"
        );
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b_echo_sid).is_some(), "echo peer alive");
        assert!(router.entry(b_silent_sid).is_some(), "silent peer alive");
        assert!(router.entry(b_tcp_sid).is_some(), "tcp peer alive");

        echo_peer.shutdown().await;
        silent_peer.shutdown().await;
        tcp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit44c_udp_associate_cap_drops_without_closing_control() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b1 = reg.reserve("u2", None).expect("reserve peer 1");
        let b2 = reg.reserve("u3", None).expect("reserve peer 2");
        let b3 = reg.reserve("u4", None).expect("reserve peer 3");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let b1_sid = b1.session_id();
        let b1_ip = b1.ip();
        let b2_sid = b2.session_id();
        let b2_ip = b2.ip();
        let b3_sid = b3.session_id();
        let b3_ip = b3.ip();

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate1 = SessionGate::for_reservation(&b1, true, true, true, true);
        let gate2 = SessionGate::for_reservation(&b2, true, true, true, true);
        let gate3 = SessionGate::for_reservation(&b3, true, true, true, true);

        let observed3 = Arc::new(Mutex::new(Vec::new()));
        let peer1 = spawn_udp_peer(
            Arc::clone(&router),
            b1,
            gate1,
            Arc::new(Mutex::new(Vec::new())),
        )
        .await
        .expect("peer1");
        let peer2 = spawn_udp_peer(
            Arc::clone(&router),
            b2,
            gate2,
            Arc::new(Mutex::new(Vec::new())),
        )
        .await
        .expect("peer2");
        let peer3 = spawn_udp_peer_mode(
            Arc::clone(&router),
            b3,
            gate3,
            Arc::clone(&observed3),
            UdpPeerMode::Echo,
        )
        .await
        .expect("peer3");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(b1_ip, 32), (b2_ip, 32), (b3_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let udp_allowed = vec![
            SocketAddr::new(IpAddr::V4(b1_ip), 12345),
            SocketAddr::new(IpAddr::V4(b2_ip), 12346),
            SocketAddr::new(IpAddr::V4(b3_ip), 12347),
        ];
        let factory = Arc::new(MemoryUdpAssociateFactory::new(SocketAddr::new(
            IpAddr::V4(a_ip),
            40000,
        )));
        let support_factory: Arc<dyn UdpAssociateTransportFactory> = Arc::new((*factory).clone());
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy.clone(),
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(b1_ip), 12345)],
                // Tight cap: two associations, so the third destination must
                // be dropped without failing the control.
                max_associations: 2,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        owner = owner
            .with_udp_associate(UdpAssociateSupport::new(support_factory))
            .expect("udp associate support");

        let (server, mut client) = tokio::io::duplex(8192);
        owner.spawn(server).expect("spawn udp control");
        socks5_udp_associate_client(&mut client, SocketAddr::new(IpAddr::V4(a_ip), 50000))
            .await
            .expect("udp associate handshake");
        let mut udp = factory.take_client().expect("memory client 1");

        // Fill the owner-wide association cap with this control's first two
        // destinations, then send to a third allowed destination.
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b1_ip), 12345),
            b"cap-1",
        ))
        .await
        .expect("send cap-1");
        expect_udp_reply(
            &mut udp,
            SocketAddr::new(IpAddr::V4(b1_ip), 12345),
            b"cap-1",
            Duration::from_secs(2),
        )
        .await;
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b2_ip), 12346),
            b"cap-2",
        ))
        .await
        .expect("send cap-2");
        assert!(
            wait_active_associations(&mut owner, 2, Duration::from_secs(2)).await,
            "cap reached (1,2)"
        );
        expect_udp_reply(
            &mut udp,
            SocketAddr::new(IpAddr::V4(b2_ip), 12346),
            b"cap-2",
            Duration::from_secs(2),
        )
        .await;

        // The third datagram is dropped (no UDP reply exists), but the control
        // and the first two associations stay alive and usable.
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b3_ip), 12347),
            b"cap-3",
        ))
        .await
        .expect("send cap-3");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            owner.active_udp_associations(),
            2,
            "cap still 2; the third flow was not created"
        );
        assert!(
            observed3.lock().unwrap().is_empty(),
            "non-allowed-by-cap destination never reached the peer"
        );
        udp.send_request(socks_udp_packet(
            SocketAddr::new(IpAddr::V4(b1_ip), 12345),
            b"cap-1-after-drop",
        ))
        .await
        .expect("send cap-1 after drop");
        expect_udp_reply(
            &mut udp,
            SocketAddr::new(IpAddr::V4(b1_ip), 12345),
            b"cap-1-after-drop",
            Duration::from_secs(2),
        )
        .await;

        // EOF and owner shutdown stay clean; the cap is not left dirty.
        client.shutdown().await.expect("udp control EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "EOF released both flows"
        );

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.spawned, 1, "one control task");
        assert_eq!(report.completed_ok, 1, "one completed normally");
        assert_eq!(report.io_errors, 0, "no I/O errors");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.timed_out_aborted, 0, "no aborts");
        assert_eq!(report.owner.associations_before, 0, "no UDP at shutdown");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(b1_sid).is_some(), "peer1 alive");
        assert!(router.entry(b2_sid).is_some(), "peer2 alive");
        assert!(router.entry(b3_sid).is_some(), "peer3 alive");

        peer1.shutdown().await;
        peer2.shutdown().await;
        peer3.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit45a_udp_associate_shutdown_with_pending_events_releases_all() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();

        let peer_count = 8usize;
        let mut peer_reservations = Vec::new();
        let mut peer_ips = Vec::new();
        let mut peer_sids = Vec::new();
        for i in 0..peer_count {
            let peer = reg.reserve(&format!("u2-{i}"), None).expect("reserve peer");
            peer_sids.push(peer.session_id());
            peer_ips.push(peer.ip());
            peer_reservations.push(peer);
        }

        let observed_all = Arc::new(Mutex::new(Vec::new()));
        let mut peers = Vec::new();
        for peer in peer_reservations {
            let gate = SessionGate::for_reservation(&peer, true, true, true, true);
            let spawned = spawn_udp_peer_mode(
                Arc::clone(&router),
                peer,
                gate,
                Arc::clone(&observed_all),
                UdpPeerMode::Echo,
            )
            .await
            .expect("udp peer");
            peers.push(spawned);
        }

        let udp_allowed: Vec<SocketAddr> = peer_ips
            .iter()
            .map(|ip| SocketAddr::new(IpAddr::V4(*ip), 12345))
            .collect();
        let tcp_peer_res = reg.reserve("u10", None).expect("reserve tcp peer");
        let tcp_sid = tcp_peer_res.session_id();
        let tcp_ip = tcp_peer_res.ip();
        let tcp_gate = SessionGate::for_reservation(&tcp_peer_res, true, true, true, true);
        let tcp_peer = spawn_passive_peer(Arc::clone(&router), tcp_peer_res, tcp_gate, 1400)
            .await
            .expect("tcp peer");
        let tcp_allowed = vec![SocketAddr::new(IpAddr::V4(tcp_ip), 12345)];

        let allow: Vec<(Ipv4Addr, u8)> = peer_ips
            .iter()
            .map(|ip| (*ip, 32))
            .chain(std::iter::once((tcp_ip, 32)))
            .collect();
        let policy = EgressPolicy {
            allow: AllowList::Explicit(allow),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let factory = Arc::new(MemoryUdpAssociateFactory::new(SocketAddr::new(
            IpAddr::V4(a_ip),
            40000,
        )));
        let support_factory: Arc<dyn UdpAssociateTransportFactory> = Arc::new((*factory).clone());
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let mut owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy.clone(),
            CommonSocks5Config {
                udp_allowed: udp_allowed.clone(),
                tcp_allowed,
                max_associations: 16,
                max_flows: 16,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        owner = owner
            .with_udp_associate(UdpAssociateSupport::new(support_factory).with_event_cap(4))
            .expect("udp associate support");

        // Parked event pump with a 4-slot queue: 8 flows produce replies that
        // backpressure the receiver tasks while the control stays open.
        let (server, mut client) = tokio::io::duplex(8192);
        let control = owner.spawn_udp_associate_parked(server);
        socks5_udp_associate_client(&mut client, SocketAddr::new(IpAddr::V4(a_ip), 50000))
            .await
            .expect("udp associate handshake");
        let mut udp = factory.take_client().expect("memory client 1");
        for (i, dst) in udp_allowed.iter().enumerate() {
            udp.send_request(socks_udp_packet(*dst, format!("pending-{i}").as_bytes()))
                .await
                .expect("send pending datagram");
        }
        assert!(
            wait_active_associations(&mut owner, peer_count, Duration::from_secs(2)).await,
            "8 flows created"
        );
        assert!(
            wait_observed(&observed_all, peer_count, Duration::from_secs(2)).await,
            "all peers received their datagram"
        );

        // Normal control EOF with replies still queued in the 4-slot event
        // channel and receiver tasks blocked on it.
        client.shutdown().await.expect("control EOF");
        let report = timeout(Duration::from_secs(5), control)
            .await
            .expect("parked control join deadline")
            .expect("parked control result")
            .expect("shutdown report");
        assert!(report.clean, "clean shutdown: {}", report.summary());
        assert_eq!(report.flows, peer_count, "8 flows tracked");
        assert_eq!(report.joined, peer_count, "all joined");
        assert_eq!(report.aborted, 0, "no aborts");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.unobserved, 0, "no unobserved cancellations");
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "all UDP associations released"
        );

        // Sibling TCP and a second normal UDP control keep working, including
        // local-port reuse after the parked control.
        let (server_tcp, mut client_tcp) = tokio::io::duplex(8192);
        owner.spawn(server_tcp).expect("spawn tcp sibling");
        socks5_connect_client(&mut client_tcp, SocketAddr::new(IpAddr::V4(tcp_ip), 12345))
            .await
            .expect("tcp sibling connect");
        client_tcp
            .write_all(b"tcp-after-parked-eof")
            .await
            .expect("tcp sibling write");
        let mut tcp_buf = vec![0u8; b"tcp-after-parked-eof".len()];
        client_tcp
            .read_exact(&mut tcp_buf)
            .await
            .expect("tcp sibling read");
        assert_eq!(&tcp_buf, b"tcp-after-parked-eof", "TCP sibling survived");
        client_tcp.shutdown().await.expect("tcp sibling EOF");

        let (server2, mut client2) = tokio::io::duplex(8192);
        owner.spawn(server2).expect("spawn udp control 2");
        socks5_udp_associate_client(&mut client2, SocketAddr::new(IpAddr::V4(a_ip), 50001))
            .await
            .expect("second udp associate handshake");
        let mut udp2 = factory.take_client().expect("memory client 2");
        udp2.send_request(socks_udp_packet(udp_allowed[0], b"reuse-1"))
            .await
            .expect("send reuse datagram");
        expect_udp_reply(
            &mut udp2,
            udp_allowed[0],
            b"reuse-1",
            Duration::from_secs(2),
        )
        .await;
        client2.shutdown().await.expect("second control EOF");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.active_udp_associations() != 0 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "second control released its association"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while owner.completed_tasks() < 2 && std::time::Instant::now() < deadline {
            owner.reap_completed();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner.completed_tasks(),
            2,
            "sibling TCP and second UDP controls completed"
        );

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.timed_out_aborted, 0, "no owner aborts");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        for sid in &peer_sids {
            assert!(router.entry(*sid).is_some(), "udp peer alive");
        }
        assert!(router.entry(tcp_sid).is_some(), "tcp peer alive");

        for peer in peers {
            peer.shutdown().await;
        }
        tcp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    struct UdpFlowFixture {
        owner: InternalSocks5CommonOwner,
        dsts: Vec<SocketAddr>,
    }

    #[cfg(feature = "wstp")]
    async fn udp_flow_fixture(peers: usize) -> UdpFlowFixture {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let mut peer_ips = Vec::new();
        for i in 0..peers {
            let peer = reg.reserve(&format!("u2-{i}"), None).expect("reserve peer");
            peer_ips.push(peer.ip());
        }
        let a_sid = a.session_id();
        let a_gen = a.generation();
        let a_ip = a.ip();
        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let tcp_peer = reg.reserve("u3-tcp", None).expect("reserve tcp peer");
        let tcp_ip = tcp_peer.ip();
        let udp_allowed: Vec<SocketAddr> = peer_ips
            .iter()
            .enumerate()
            .map(|(i, ip)| SocketAddr::new(IpAddr::V4(*ip), 12345 + i as u16))
            .collect();
        let allow: Vec<(Ipv4Addr, u8)> = peer_ips
            .iter()
            .map(|ip| (*ip, 32))
            .chain(std::iter::once((tcp_ip, 32)))
            .collect();
        let policy = EgressPolicy {
            allow: AllowList::Explicit(allow),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed,
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(tcp_ip), 12345)],
                max_associations: 32,
                max_flows: 32,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        let dsts = peer_ips
            .iter()
            .enumerate()
            .map(|(i, ip)| SocketAddr::new(IpAddr::V4(*ip), 12345 + i as u16))
            .collect();
        UdpFlowFixture { owner, dsts }
    }

    /// Build a flow with a real owner sender/shutdown pair and a test-chosen
    /// join, dropping the receiver so no real association task is awaited.
    #[cfg(feature = "wstp")]
    fn make_flow(
        owner: &InternalSocks5CommonOwner,
        dst: SocketAddr,
        port: u16,
        join: tokio::task::JoinHandle<()>,
    ) -> UdpFlow {
        let (sender, receiver) = owner
            .attach_udp_split_for_test(dst, port)
            .expect("attach udp association");
        drop(receiver);
        let (shutdown, _rx) = tokio::sync::watch::channel(false);
        UdpFlow {
            sender,
            shutdown,
            join,
        }
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit46a_shutdown_shared_deadline_not_per_flow() {
        let fx = udp_flow_fixture(6).await;
        let mut flows: HashMap<SocketAddr, UdpFlow> = HashMap::new();
        let mut exited: Vec<UdpFlow> = Vec::new();
        for (i, dst) in fx.dsts.iter().enumerate() {
            let join = tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
            let flow = make_flow(&fx.owner, *dst, 40000 + i as u16, join);
            if i % 3 == 2 {
                exited.push(flow);
            } else {
                flows.insert(*dst, flow);
            }
        }
        let (_event_tx, events) = mpsc::channel(1);
        let start = std::time::Instant::now();
        let report = shutdown_flows_with_deadlines(
            &mut flows,
            &mut exited,
            events,
            Duration::from_millis(300),
            Duration::from_millis(300),
        )
        .await;
        let elapsed = start.elapsed();

        assert_eq!(report.flows, 6, "both buckets counted");
        assert_eq!(report.joined, 0, "no normal joins");
        assert_eq!(report.aborted, 6, "all six aborted and observed");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.unobserved, 0, "all cancellations observed");
        assert!(!report.clean, "aborts are not clean");
        assert!(
            elapsed < Duration::from_secs(1_200),
            "one shared deadline, not per flow: {elapsed:?}"
        );

        let _ = fx.owner.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit46a_shutdown_counts_exited_flows_in_total() {
        let fx = udp_flow_fixture(2).await;
        let mut flows: HashMap<SocketAddr, UdpFlow> = HashMap::new();

        let completed = make_flow(&fx.owner, fx.dsts[0], 40000, tokio::spawn(async {}));
        let blocked_join = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let blocked = make_flow(&fx.owner, fx.dsts[1], 40001, blocked_join);
        let mut exited = vec![completed, blocked];

        let (_event_tx, events) = mpsc::channel(1);
        let report = shutdown_flows_with_deadlines(
            &mut flows,
            &mut exited,
            events,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await;

        assert_eq!(report.flows, 2, "exited flows are in the total");
        assert_eq!(report.joined, 1, "completed exited flow joined");
        assert_eq!(report.aborted, 1, "blocked exited flow aborted");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.unobserved, 0, "cancellation observed");
        assert!(!report.clean, "one abort is not clean");

        let _ = fx.owner.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit46a_shutdown_joined_exited_flow_within_grace_is_clean() {
        let fx = udp_flow_fixture(1).await;
        let mut flows: HashMap<SocketAddr, UdpFlow> = HashMap::new();
        let join = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        let mut exited = vec![make_flow(&fx.owner, fx.dsts[0], 40000, join)];

        let (_event_tx, events) = mpsc::channel(1);
        let report = shutdown_flows_with_deadlines(
            &mut flows,
            &mut exited,
            events,
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await;

        assert_eq!(report.flows, 1);
        assert_eq!(report.joined, 1, "late normal completion is a join");
        assert_eq!(report.aborted, 0, "not aborted");
        assert!(report.clean, "normal completion within grace is clean");

        let _ = fx.owner.shutdown().await;
    }

    /// Real client-facing UDP transport for the loopback fixture: a dedicated
    /// 127.0.0.1 ephemeral UDP socket connected to the client's UDP endpoint,
    /// so send/reply can only reach that explicit peer. The internal side
    /// still uses the owner's virtual-IP associations (memory peer).
    #[cfg(feature = "wstp")]
    struct LoopbackUdpAssociateTransport {
        socket: tokio::net::UdpSocket,
    }

    #[cfg(feature = "wstp")]
    impl UdpAssociateTransport for LoopbackUdpAssociateTransport {
        fn server_addr(&self) -> SocketAddr {
            self.socket.local_addr().expect("loopback udp local addr")
        }

        fn send_reply(
            &mut self,
            frame: Vec<u8>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + '_>>
        {
            Box::pin(async move {
                self.socket.send(&frame).await.map(|_| ())?;
                Ok(())
            })
        }

        fn recv_request(
            &mut self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<Vec<u8>>> + Send + '_>,
        > {
            Box::pin(async move {
                let mut buf = vec![0u8; 65535];
                let (n, _) = self.socket.recv_from(&mut buf).await?;
                buf.truncate(n);
                Ok(buf)
            })
        }
    }

    #[cfg(feature = "wstp")]
    #[derive(Clone, Default)]
    struct LoopbackUdpAssociateFactory;

    #[cfg(feature = "wstp")]
    impl UdpAssociateTransportFactory for LoopbackUdpAssociateFactory {
        fn create(&self) -> Box<dyn UdpAssociateTransport> {
            panic!("loopback transport requires create_for(client_peer, udp_endpoint)");
        }

        fn create_for(
            &self,
            client_peer: SocketAddr,
            udp_endpoint: SocketAddr,
        ) -> Box<dyn UdpAssociateTransport> {
            assert_eq!(
                client_peer.ip(),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                "loopback fixture TCP peer must be loopback"
            );
            assert_eq!(
                udp_endpoint.ip(),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                "loopback fixture UDP endpoint must be loopback"
            );
            assert_ne!(udp_endpoint.port(), 0, "UDP endpoint port must be non-zero");
            let std_sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind loopback udp");
            std_sock
                .connect(udp_endpoint)
                .expect("connect loopback udp to client endpoint");
            std_sock
                .set_nonblocking(true)
                .expect("set loopback udp nonblocking");
            let socket = tokio::net::UdpSocket::from_std(std_sock).expect("tokio loopback udp");
            Box::new(LoopbackUdpAssociateTransport { socket })
        }
    }

    #[cfg(feature = "wstp")]
    async fn socks5_udp_associate_client_tcp(
        client: &mut tokio::net::TcpStream,
        source: SocketAddr,
    ) -> std::io::Result<SocketAddr> {
        client.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut greeting = [0u8; 2];
        client.read_exact(&mut greeting).await?;
        assert_eq!(greeting, [0x05, 0x00], "greeting selects no-auth");
        let SocketAddr::V4(v4) = source else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "test UDP ASSOCIATE source must be IPv4",
            ));
        };
        let ip = v4.ip().octets();
        let port = v4.port();
        client
            .write_all(&[
                0x05,
                0x03,
                0x00,
                0x01,
                ip[0],
                ip[1],
                ip[2],
                ip[3],
                (port >> 8) as u8,
                port as u8,
            ])
            .await?;
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await?;
        assert_eq!(&reply[..2], &[0x05, 0x00], "UDP ASSOCIATE success");
        assert_eq!(reply[3], 0x01, "UDP ASSOCIATE BND is IPv4");
        Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(reply[4], reply[5], reply[6], reply[7])),
            u16::from_be_bytes([reply[8], reply[9]]),
        ))
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit46b_udp_associate_real_loopback_transport() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let peer = reg.reserve("u2", None).expect("reserve peer");
        let tcp_peer = reg.reserve("u3-tcp", None).expect("reserve tcp peer");
        let peer2 = reg.reserve("u2b", None).expect("reserve peer B");
        let a_sid = a.session_id();
        let a_gen = a.generation();
        let a_ip = a.ip();
        let peer_ip = peer.ip();
        let peer_addr = SocketAddr::new(IpAddr::V4(peer_ip), 12345);
        let tcp_ip = tcp_peer.ip();
        let tcp_addr = SocketAddr::new(IpAddr::V4(tcp_ip), 12345);
        let peer2_ip = peer2.ip();
        let peer2_addr = SocketAddr::new(IpAddr::V4(peer2_ip), 12345);
        let udp_dst = SocketAddr::new(IpAddr::V4(peer_ip), 12345);

        let observed = Arc::new(Mutex::new(Vec::new()));
        let peer_gate = SessionGate::for_reservation(&peer, true, true, true, true);
        let udp_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer,
            peer_gate,
            Arc::clone(&observed),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer");
        let observed2 = Arc::new(Mutex::new(Vec::new()));
        let peer2_gate = SessionGate::for_reservation(&peer2, true, true, true, true);
        let udp_peer2 = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer2,
            peer2_gate,
            Arc::clone(&observed2),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer B");
        let tcp_gate = SessionGate::for_reservation(&tcp_peer, true, true, true, true);
        let tcp_peer_handle = spawn_passive_peer(Arc::clone(&router), tcp_peer, tcp_gate, 1400)
            .await
            .expect("tcp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32), (tcp_ip, 32), (peer2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let a_gate = SessionGate::for_reservation(&a, true, true, true, true);
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            a_gate,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed: vec![peer_addr, peer2_addr],
                tcp_allowed: vec![tcp_addr],
                max_associations: 8,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        let mut owner = owner
            .with_udp_associate(UdpAssociateSupport::new(Arc::new(
                LoopbackUdpAssociateFactory,
            )))
            .expect("udp associate support");

        // Real isolated loopback TCP control: the accepted peer address is a
        // real 127.0.0.1 ephemeral port, not a virtual binding IP.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback tcp listener");
        let mut client_tcp =
            tokio::net::TcpStream::connect(listener.local_addr().expect("tcp local"))
                .await
                .expect("connect loopback tcp");
        let (server_tcp, peer_addr) = listener.accept().await.expect("accept loopback tcp");
        assert_eq!(peer_addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

        // Client-side real UDP endpoint; the ASSOCIATE request source is this
        // address (loopback IP, non-zero port).
        let client_udp = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind loopback client udp");
        let udp_endpoint = client_udp.local_addr().expect("client udp local");
        assert_ne!(udp_endpoint.port(), 0);

        let control = owner.spawn_udp_associate_with_peer(server_tcp, peer_addr);
        let bnd = socks5_udp_associate_client_tcp(&mut client_tcp, udp_endpoint)
            .await
            .expect("udp associate handshake");
        assert_eq!(
            bnd.ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            "BND is real loopback UDP"
        );
        assert_eq!(
            bnd.ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            "BND is real loopback UDP"
        );
        assert_ne!(bnd.port(), 0, "BND is bound");
        assert_ne!(
            bnd, udp_endpoint,
            "BND is the relay's own UDP socket, not the client endpoint"
        );

        for (i, payload) in [b"one".as_slice(), b"two".as_slice()]
            .into_iter()
            .enumerate()
        {
            client_udp
                .send_to(&socks_udp_packet(udp_dst, payload), bnd)
                .await
                .expect("send udp datagram");
            let mut buf = [0u8; 2048];
            let (n, from) = timeout(Duration::from_secs(3), client_udp.recv_from(&mut buf))
                .await
                .expect("recv udp reply timeout")
                .expect("recv udp reply");
            assert_eq!(from, bnd, "reply came from the real transport BND");
            let (dst, data) = parse_udp_reply(&buf[..n]).expect("valid SOCKS5 UDP reply");
            assert_eq!(dst, udp_dst, "reply destination preserved");
            assert_eq!(data, payload, "payload {i} echoed");
        }
        assert_eq!(
            observed.lock().unwrap().len(),
            2,
            "internal memory peer saw both datagrams"
        );

        // B: a flow that exits normally before the control EOF must still be
        // retained and accounted in the control-wide shutdown report.
        client_udp
            .send_to(&socks_udp_packet(peer2_addr, b"three"), bnd)
            .await
            .expect("send udp datagram to peer B");
        let mut buf = [0u8; 2048];
        let (n, from) = timeout(Duration::from_secs(3), client_udp.recv_from(&mut buf))
            .await
            .expect("recv udp reply from peer B")
            .expect("recv udp reply");
        assert_eq!(from, bnd, "peer B reply came from the real transport BND");
        let (dst2, data2) = parse_udp_reply(&buf[..n]).expect("valid SOCKS5 UDP reply B");
        assert_eq!(dst2, peer2_addr, "peer B reply destination preserved");
        assert_eq!(data2, b"three", "peer B payload echoed");
        assert_eq!(
            observed2.lock().unwrap().len(),
            1,
            "peer B saw the datagram"
        );

        // Stop peer B so its flow exits normally while the control is still
        // open; the relay must retain that exited flow and join/account it.
        udp_peer2.shutdown().await;
        for _ in 0..150 {
            if owner.active_udp_associations() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Normal control EOF: the exited peer B flow and the live peer A flow
        // must both be joined and released.
        client_tcp.shutdown().await.expect("control TCP EOF");
        let report = timeout(Duration::from_secs(5), control)
            .await
            .expect("parked control join deadline")
            .expect("parked control result")
            .expect("shutdown report");
        assert!(report.clean, "clean shutdown: {}", report.summary());
        assert_eq!(
            report.flows, 2,
            "both flows tracked, including the one that exited before EOF"
        );
        assert_eq!(report.joined, 2, "both flows joined");
        assert_eq!(report.aborted, 0, "no aborts");
        assert_eq!(owner.active_udp_associations(), 0, "associations released");

        // A sibling TCP CONNECT on the same owner still works after the UDP
        // control ended and its associations were released.
        let (server_tcp2, mut client_tcp2) = tokio::io::duplex(8192);
        owner.spawn(server_tcp2).expect("spawn tcp sibling");
        socks5_connect_client(&mut client_tcp2, tcp_addr)
            .await
            .expect("tcp sibling connect");
        client_tcp2
            .write_all(b"tcp-after-udp")
            .await
            .expect("tcp sibling write");
        let mut tcp_buf = vec![0u8; b"tcp-after-udp".len()];
        client_tcp2
            .read_exact(&mut tcp_buf)
            .await
            .expect("tcp sibling read");
        assert_eq!(&tcp_buf, b"tcp-after-udp", "TCP sibling survived");
        client_tcp2.shutdown().await.expect("tcp sibling EOF");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.timed_out_aborted, 0, "no owner aborts");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");

        udp_peer.shutdown().await;
        tcp_peer_handle.shutdown().await;
    }

    async fn udp_roundtrip(
        client_udp: &tokio::net::UdpSocket,
        bnd: SocketAddr,
        dst: SocketAddr,
        payload: &str,
    ) -> Vec<u8> {
        client_udp
            .send_to(&socks_udp_packet(dst, payload.as_bytes()), bnd)
            .await
            .expect("send udp datagram");
        let mut buf = [0u8; 2048];
        let (n, from) = timeout(Duration::from_secs(3), client_udp.recv_from(&mut buf))
            .await
            .expect("recv udp reply timeout")
            .expect("recv udp reply");
        assert_eq!(from, bnd, "reply came from the real transport BND");
        let (reply_dst, data) = parse_udp_reply(&buf[..n]).expect("valid SOCKS5 UDP reply");
        assert_eq!(reply_dst, dst, "reply destination preserved");
        data.to_vec()
    }

    /// unit47c: close one UDP flow through the test seam (normal association
    /// teardown) while the control stays open, wait for the association to be
    /// released, then re-attach the same destination with a fresh flow and a
    /// new reply; repeat for the second flow, then shut down and assert the
    /// full flow accounting (four flows across two closes and two re-attaches).
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit47c_udp_seam_close_sequential_reattach() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let peer = reg.reserve("u2", None).expect("reserve peer");
        let peer2 = reg.reserve("u2b", None).expect("reserve peer B");
        let tcp_peer = reg.reserve("u3-tcp", None).expect("reserve tcp peer");
        let a_sid = a.session_id();
        let a_gen = a.generation();
        let a_ip = a.ip();
        let peer_ip = peer.ip();
        let peer2_ip = peer2.ip();
        let tcp_ip = tcp_peer.ip();
        let peer_addr = SocketAddr::new(IpAddr::V4(peer.ip()), 12345);
        let peer2_addr = SocketAddr::new(IpAddr::V4(peer2.ip()), 12345);
        let tcp_addr = SocketAddr::new(IpAddr::V4(tcp_peer.ip()), 12345);

        let observed = Arc::new(Mutex::new(Vec::new()));
        let observed2 = Arc::new(Mutex::new(Vec::new()));
        let peer_gate = SessionGate::for_reservation(&peer, true, true, true, true);
        let udp_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer,
            peer_gate,
            Arc::clone(&observed),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer");
        let peer2_gate = SessionGate::for_reservation(&peer2, true, true, true, true);
        let udp_peer2 = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer2,
            peer2_gate,
            Arc::clone(&observed2),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer B");
        let tcp_gate = SessionGate::for_reservation(&tcp_peer, true, true, true, true);
        let tcp_peer_handle = spawn_passive_peer(Arc::clone(&router), tcp_peer, tcp_gate, 1400)
            .await
            .expect("tcp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32), (tcp_ip, 32), (peer2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let a_gate = SessionGate::for_reservation(&a, true, true, true, true);
        let (close_seam, _close_tx) = UdpCloseSeam::new();
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            a_gate,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed: vec![peer_addr, peer2_addr],
                tcp_allowed: vec![tcp_addr],
                max_associations: 8,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        let owner = owner
            .with_udp_associate(
                UdpAssociateSupport::new(Arc::new(LoopbackUdpAssociateFactory))
                    .with_close_seam(close_seam.clone()),
            )
            .expect("udp associate support");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback tcp listener");
        let mut client_tcp =
            tokio::net::TcpStream::connect(listener.local_addr().expect("tcp local"))
                .await
                .expect("connect loopback tcp");
        let (server_tcp, control_peer) = listener.accept().await.expect("accept loopback tcp");
        let client_udp = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind loopback client udp");
        let udp_endpoint = client_udp.local_addr().expect("client udp local");
        let control = owner.spawn_udp_associate_with_peer(server_tcp, control_peer);
        let bnd = socks5_udp_associate_client_tcp(&mut client_tcp, udp_endpoint)
            .await
            .expect("udp associate handshake");

        async fn wait_active(owner: &InternalSocks5CommonOwner, want: usize, what: &str) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let active = owner.active_udp_associations();
                if active == want {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{what}: active={active} want={want}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer_addr, "seq0").await,
            b"seq0"
        );
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer2_addr, "seq1").await,
            b"seq1"
        );
        assert_eq!(owner.active_udp_associations(), 2, "two active flows");

        // Close flow0 through the seam while the control stays open; the
        // relay must reap it and release the association, then re-attach the
        // same destination with a fresh flow and a new reply.
        close_seam.close(peer_addr);
        wait_active(&owner, 1, "after closing flow0").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer_addr, "seq2").await,
            b"seq2"
        );
        assert_eq!(
            owner.active_udp_associations(),
            2,
            "re-attach added a fresh flow without exceeding the cap"
        );

        close_seam.close(peer2_addr);
        wait_active(&owner, 1, "after closing flow1").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer2_addr, "seq3").await,
            b"seq3"
        );
        assert_eq!(
            owner.active_udp_associations(),
            2,
            "second re-attach added a fresh flow"
        );

        client_tcp.shutdown().await.expect("control TCP EOF");
        let report = timeout(Duration::from_secs(5), control)
            .await
            .expect("control join deadline")
            .expect("control result")
            .expect("shutdown report");
        assert!(report.clean, "clean shutdown: {}", report.summary());
        assert_eq!(report.flows, 4, "four flows across closes/reattaches");
        assert_eq!(report.joined, 4, "all four flows joined");
        assert_eq!(report.aborted, 0, "no aborts");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.unobserved, 0, "no unobserved");
        assert_eq!(owner.active_udp_associations(), 0, "associations released");

        let owner_report = owner.shutdown().await.expect("owner shutdown");
        assert!(
            owner_report.all_clean() && owner_report.all_ok(),
            "owner shutdown clean/ok: {owner_report:?}"
        );
        assert_eq!(router.entry(a_sid), None, "A endpoint released");

        udp_peer.shutdown().await;
        udp_peer2.shutdown().await;
        tcp_peer_handle.shutdown().await;
    }

    /// unit47a: bounded exited-flow accounting and prompt reap. The owner cap is
    /// two; six sequential flows (four exited, two live at EOF) exceed the
    /// active cap cumulatively while never exceeding it concurrently. Each
    /// exit is observed through the test seam and re-attached, and the final
    /// report must account all six flows with clean joins.
    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit47a_udp_exited_flows_bounded_prompt_reap() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let peer = reg.reserve("u2", None).expect("reserve peer");
        let peer2 = reg.reserve("u2b", None).expect("reserve peer B");
        let tcp_peer = reg.reserve("u3-tcp", None).expect("reserve tcp peer");
        let a_sid = a.session_id();
        let a_gen = a.generation();
        let a_ip = a.ip();
        let peer_ip = peer.ip();
        let peer2_ip = peer2.ip();
        let tcp_ip = tcp_peer.ip();
        let peer_addr = SocketAddr::new(IpAddr::V4(peer_ip), 12345);
        let peer2_addr = SocketAddr::new(IpAddr::V4(peer2_ip), 12345);
        let tcp_addr = SocketAddr::new(IpAddr::V4(tcp_ip), 12345);

        let observed = Arc::new(Mutex::new(Vec::new()));
        let observed2 = Arc::new(Mutex::new(Vec::new()));
        let peer_gate = SessionGate::for_reservation(&peer, true, true, true, true);
        let udp_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer,
            peer_gate,
            Arc::clone(&observed),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer");
        let peer2_gate = SessionGate::for_reservation(&peer2, true, true, true, true);
        let udp_peer2 = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer2,
            peer2_gate,
            Arc::clone(&observed2),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer B");
        let tcp_gate = SessionGate::for_reservation(&tcp_peer, true, true, true, true);
        let tcp_peer_handle = spawn_passive_peer(Arc::clone(&router), tcp_peer, tcp_gate, 1400)
            .await
            .expect("tcp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32), (tcp_ip, 32), (peer2_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let a_gate = SessionGate::for_reservation(&a, true, true, true, true);
        let (close_seam, _close_tx) = UdpCloseSeam::new();
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            a_gate,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed: vec![peer_addr, peer2_addr],
                tcp_allowed: vec![tcp_addr],
                max_associations: 2,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");
        let owner = owner
            .with_udp_associate(
                UdpAssociateSupport::new(Arc::new(LoopbackUdpAssociateFactory))
                    .with_close_seam(close_seam.clone()),
            )
            .expect("udp associate support");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback tcp listener");
        let mut client_tcp =
            tokio::net::TcpStream::connect(listener.local_addr().expect("tcp local"))
                .await
                .expect("connect loopback tcp");
        let (server_tcp, control_peer) = listener.accept().await.expect("accept loopback tcp");
        let client_udp = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind loopback client udp");
        let udp_endpoint = client_udp.local_addr().expect("client udp local");
        let control = owner.spawn_udp_associate_with_peer(server_tcp, control_peer);
        let bnd = socks5_udp_associate_client_tcp(&mut client_tcp, udp_endpoint)
            .await
            .expect("udp associate handshake");

        async fn wait_active(owner: &InternalSocks5CommonOwner, want: usize, what: &str) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let active = owner.active_udp_associations();
                if active == want {
                    return;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{what}: active={active} want={want}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        // Four exited flows and two live flows at EOF: cumulative exits (4)
        // exceed the active cap (2), while concurrency never does. Each exit
        // is reaped/accounted promptly so the same destination can re-attach.
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer_addr, "seq0").await,
            b"seq0"
        );
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer2_addr, "seq1").await,
            b"seq1"
        );
        assert_eq!(owner.active_udp_associations(), 2, "two active flows");

        close_seam.close(peer_addr);
        wait_active(&owner, 1, "after closing f0").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer_addr, "seq2").await,
            b"seq2"
        );
        assert_eq!(owner.active_udp_associations(), 2, "f0 re-attached");

        close_seam.close(peer2_addr);
        wait_active(&owner, 1, "after closing f1").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer2_addr, "seq3").await,
            b"seq3"
        );
        assert_eq!(owner.active_udp_associations(), 2, "f1 re-attached");

        close_seam.close(peer_addr);
        wait_active(&owner, 1, "after closing f0'").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer_addr, "seq4").await,
            b"seq4"
        );
        assert_eq!(owner.active_udp_associations(), 2, "f0' re-attached");

        close_seam.close(peer2_addr);
        wait_active(&owner, 1, "after closing f1'").await;
        assert_eq!(
            udp_roundtrip(&client_udp, bnd, peer2_addr, "seq5").await,
            b"seq5"
        );
        assert_eq!(owner.active_udp_associations(), 2, "f1' re-attached");

        client_tcp.shutdown().await.expect("control TCP EOF");
        let report = timeout(Duration::from_secs(5), control)
            .await
            .expect("control join deadline")
            .expect("control result")
            .expect("shutdown report");
        assert!(report.clean, "clean shutdown: {}", report.summary());
        assert_eq!(report.flows, 6, "four exited + two live flows accounted");
        assert_eq!(report.joined, 6, "all six flows joined");
        assert_eq!(report.aborted, 0, "no aborts");
        assert_eq!(report.panicked, 0, "no panics");
        assert_eq!(report.unobserved, 0, "no unobserved");
        assert_eq!(owner.active_udp_associations(), 0, "associations released");

        let owner_report = owner.shutdown().await.expect("owner shutdown");
        assert!(
            owner_report.all_clean() && owner_report.all_ok(),
            "owner shutdown clean/ok: {owner_report:?}"
        );
        assert_eq!(router.entry(a_sid), None, "A endpoint released");

        udp_peer.shutdown().await;
        udp_peer2.shutdown().await;
        tcp_peer_handle.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit46c_owner_preservation_after_control_shutdown() {
        let reg = test_registry();
        let router = router();
        let o1 = reg.reserve("o1", None).expect("reserve o1");
        let p1 = reg.reserve("p1", None).expect("reserve p1");
        let o2 = reg.reserve("o2", None).expect("reserve o2");
        let p2 = reg.reserve("p2", None).expect("reserve p2");
        let o1_sid = o1.session_id();
        let o2_sid = o2.session_id();
        let p1_ip = p1.ip();
        let p2_ip = p2.ip();

        let p1_gate = SessionGate::for_reservation(&p1, true, true, true, true);
        let p1_peer = spawn_passive_peer_mode(
            Arc::clone(&router),
            p1,
            p1_gate,
            1400,
            PeerEchoMode::DelayedEchoAfterClientEof,
        )
        .await
        .expect("p1 peer");
        let p2_gate = SessionGate::for_reservation(&p2, true, true, true, true);
        let p2_peer = spawn_passive_peer_mode(
            Arc::clone(&router),
            p2,
            p2_gate,
            1400,
            PeerEchoMode::DelayedEchoAfterClientEof,
        )
        .await
        .expect("p2 peer");

        let mut owner1 = tcp_owner_for(Arc::clone(&router), o1, p1_ip, "o1").await;
        let addr1 = SocketAddr::new(IpAddr::V4(p1_ip), 12345);
        let (server1, mut client1) = tokio::io::duplex(8192);
        owner1.spawn(server1).expect("spawn o1 tcp");
        socks5_connect_client(&mut client1, addr1)
            .await
            .expect("o1 connect");
        client1.write_all(b"o1").await.expect("o1 write");
        let mut buf = [0u8; 2];
        client1.read_exact(&mut buf).await.expect("o1 read");
        assert_eq!(&buf, b"o1", "o1 echo");
        client1.shutdown().await.expect("o1 EOF");
        let r1 = owner1.shutdown().await.expect("o1 shutdown");
        assert!(r1.all_clean() && r1.all_ok(), "o1 clean: {r1:?}");
        assert_eq!(router.entry(o1_sid), None, "o1 endpoint released");

        // owner2 must remain fully functional after owner1's complete shutdown.
        let mut owner2 = tcp_owner_for(Arc::clone(&router), o2, p2_ip, "o2").await;
        let addr2 = SocketAddr::new(IpAddr::V4(p2_ip), 12345);
        let (server2, mut client2) = tokio::io::duplex(8192);
        owner2.spawn(server2).expect("spawn o2 tcp");
        socks5_connect_client(&mut client2, addr2)
            .await
            .expect("o2 connect after o1 shutdown");
        client2.write_all(b"o2").await.expect("o2 write");
        client2.read_exact(&mut buf).await.expect("o2 read");
        assert_eq!(&buf, b"o2", "o2 echo after owner1 shutdown");
        client2.shutdown().await.expect("o2 EOF");
        for _ in 0..200 {
            if owner2.active_flows() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            owner2.active_flows(),
            0,
            "first o2 flow released before owner2 shutdown"
        );

        let r2 = owner2.shutdown().await.expect("o2 shutdown");
        assert!(r2.all_clean() && r2.all_ok(), "o2 clean: {r2:?}");
        assert_eq!(router.entry(o2_sid), None, "o2 endpoint released");
        p1_peer.shutdown().await;
        p2_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit45b_split_sender_generation_blocks_after_port_reuse() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let peer = reg.reserve("u2", None).expect("reserve peer");
        let peer_sid = peer.session_id();
        let peer_ip = peer.ip();

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_peer = SessionGate::for_reservation(&peer, true, true, true, true);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let udp_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer,
            gate_peer,
            Arc::clone(&observed),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                max_associations: 8,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");

        let peer_addr = SocketAddr::new(IpAddr::V4(peer_ip), 12345);
        let (sender_a, mut receiver_a) = owner
            .attach_udp_split_for_test(peer_addr, 40000)
            .expect("attach A");
        sender_a.send(b"first").await.expect("A send");
        let reply = timeout(Duration::from_secs(2), receiver_a.recv_reply())
            .await
            .expect("A reply deadline")
            .expect("A reply");
        assert_eq!(reply, b"first", "A echo intact");
        let removed_a = receiver_a.shutdown().await;
        assert!(removed_a.removed, "A association removed once");
        assert_eq!(owner.active_udp_associations(), 0, "A released");

        // Reuse the same local port for a new association. The old sender must
        // be bound to A's generation and fail instead of mixing into B.
        let (sender_b, mut receiver_b) = owner
            .attach_udp_split_for_test(peer_addr, 40000)
            .expect("attach B on reused port");
        assert_eq!(owner.active_udp_associations(), 1, "B active");
        assert!(
            sender_a.send(b"stale").await.is_err(),
            "old sender rejected after port reuse"
        );
        sender_b.send(b"second").await.expect("B send");
        let reply_b = timeout(Duration::from_secs(2), receiver_b.recv_reply())
            .await
            .expect("B reply deadline")
            .expect("B reply");
        assert_eq!(reply_b, b"second", "B traffic normal after reuse");

        let removed_b = receiver_b.shutdown().await;
        assert!(removed_b.removed, "B removed once");
        assert_eq!(owner.active_udp_associations(), 0, "B released");

        let report = owner.shutdown().await.expect("owner shutdown");
        assert!(report.all_clean(), "owner shutdown clean/ok: {report:?}");
        assert!(report.all_ok(), "owner shutdown ok");
        assert_eq!(report.timed_out_aborted, 0, "no owner aborts");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(peer_sid).is_some(), "peer alive");
        udp_peer.shutdown().await;
    }

    #[cfg(feature = "wstp")]
    #[tokio::test]
    async fn unit45c_udp_associate_abort_is_not_clean() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let a_sid = a.session_id();
        let a_ip = a.ip();
        let a_gen = a.generation();
        let peer = reg.reserve("u2", None).expect("reserve peer");
        let peer_sid = peer.session_id();
        let peer_ip = peer.ip();

        let gate_a = SessionGate::for_reservation(&a, true, true, true, true);
        let gate_peer = SessionGate::for_reservation(&peer, true, true, true, true);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let udp_peer = spawn_udp_peer_mode(
            Arc::clone(&router),
            peer,
            gate_peer,
            Arc::clone(&observed),
            UdpPeerMode::Echo,
        )
        .await
        .expect("udp peer");

        let policy = EgressPolicy {
            allow: AllowList::Explicit(vec![(peer_ip, 32)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let owner = InternalSocks5CommonOwner::new(
            Arc::clone(&router),
            a,
            gate_a,
            LocalBinding {
                reservation_id: a_sid,
                reservation_generation: a_gen,
                owner: "u1".to_string(),
                ip: a_ip,
                principal: "u1".to_string(),
            },
            policy,
            CommonSocks5Config {
                udp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                tcp_allowed: vec![SocketAddr::new(IpAddr::V4(peer_ip), 12345)],
                max_associations: 4,
                max_flows: 8,
                mtu: 1400,
                idle_timeout: Duration::from_secs(60),
                handshake_timeout: Duration::from_secs(5),
                connect_timeout: Duration::from_secs(5),
                relay_limits: RelayLimits::disabled(),
            },
            LocalPrincipal::new("u1"),
        )
        .await
        .expect("common socks5 owner");

        let peer_addr = SocketAddr::new(IpAddr::V4(peer_ip), 12345);
        // One association exists, but its flow join is a test-only never-exiting
        // future. The shared shutdown deadline must abort it and the report must
        // be unclean; a normal join is the only clean path.
        let (blocked_sender, blocked_receiver) = owner
            .attach_udp_split_for_test(peer_addr, 40000)
            .expect("attach blocked association");
        drop(blocked_receiver);
        let (blocked_shutdown, _blocked_rx) = watch::channel(false);
        let blocked_join = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let mut flows = HashMap::new();
        flows.insert(
            peer_addr,
            UdpFlow {
                sender: blocked_sender,
                shutdown: blocked_shutdown,
                join: blocked_join,
            },
        );
        let (_event_tx, events) = mpsc::channel(1);

        let report = shutdown_flows(&mut flows, &mut Vec::new(), events).await;
        assert_eq!(report.flows, 1, "one blocked flow");
        assert_eq!(report.joined, 0, "blocked flow never joins normally");
        assert_eq!(report.aborted, 1, "blocked flow aborted and observed");
        assert_eq!(report.panicked, 0, "no panic");
        assert_eq!(report.unobserved, 0, "abort completion observed");
        assert!(!report.clean, "aborted flow must not be clean");
        assert_eq!(
            owner.active_udp_associations(),
            0,
            "blocked association released"
        );

        let report2 = owner.shutdown().await.expect("owner shutdown");
        assert!(report2.all_clean(), "owner shutdown clean/ok: {report2:?}");
        assert!(report2.all_ok(), "owner shutdown ok");
        assert_eq!(report2.timed_out_aborted, 0, "no owner aborts");
        assert_eq!(router.entry(a_sid), None, "A endpoint released");
        assert!(
            reg.deliver_if_current("u1", a_gen, Some(a_ip)).is_err(),
            "A IPAM released"
        );
        assert!(router.entry(peer_sid).is_some(), "peer alive");
        udp_peer.shutdown().await;
    }
}
