//! U4 unit40: shared TCP/UDP internal owner boundary (one reservation/registration).
//!
//! The common owner owns one [`Reservation`] and one [`Registration`] and
//! exposes a normal TCP connection path plus a fixed-destination UDP
//! association path. A single input task reads the shared endpoint and
//! demultiplexes IPv4 TCP to the smoltcp TCP stack and IPv4 UDP to the UDP
//! dispatcher. Both paths use the same client virtual IP/sid and the same
//! router/gate/policy; no second registration or different IP is introduced.
//!
//! This is still an in-memory component: no listener, OS UDP/TCP socket,
//! external NAT/GW/DNS target, new auth/ACL, or TUN/VXLAN. Existing single
//! TCP/UDP calls (`TcpRouterBridge`, `InternalUdpAssociation`,
//! `InternalUdpOwner`) remain available.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use netstack_smoltcp::smoltcp::wire::{IpAddress, IpProtocol, Ipv4Packet};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use wstp_experimental::relay::{BoxedStream, EgressPolicy, ResolveFuture};

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::{Reservation, SessionGate};
use crate::tcp_bridge::{
    join_task, LocalBinding, LocalResolver, LocalResolverContext, TaskOutcome,
};
use crate::tcp_buffer::Flow;
use crate::tcp_stack::TcpStack;
use crate::udp_owner::{
    active_udp_associations, attach_udp_split_to_inner, attach_udp_to_inner,
    clear_udp_associations, new_udp_owner_inner, udp_owner_dispatcher, validate_owner,
    InternalUdpOwnerHandle, InternalUdpOwnerReceiver, InternalUdpOwnerSender, UdpOwnerInner,
};

/// Shared endpoint MRU (same as the TCP/UDP components: no fragmentation).
const ENDPOINT_MRU: usize = 1400;
/// Shared registration inbound channel capacity.
const INBOUND_CAP: usize = 256;
/// TCP stack input/output channel capacities.
const STACK_CAP: usize = 256;
/// UDP dispatcher input channel capacity.
const UDP_IN_CAP: usize = 64;
/// Bounded grace for the TCP stack shutdown and task joins.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// Ordered resource-release steps reported by [`InternalCommonOwner::shutdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommonOwnerReleaseStep {
    GateClosed,
    RegistrationReleased,
    InputTaskJoined,
    TcpStackStopped,
    TcpOutputTaskJoined,
    UdpDispatcherJoined,
    ReservationReleased,
}

/// Shutdown result for the common owner. Communication success is reported by
/// the fixture/tests before shutdown; this report covers lifecycle/task
/// outcomes separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonOwnerShutdown {
    pub associations_before: usize,
    pub associations_removed: usize,
    pub gate_closed: bool,
    pub endpoint_released: bool,
    pub reservation_released: bool,
    pub input_task: TaskOutcome,
    pub tcp_output_task: TaskOutcome,
    pub udp_dispatcher_task: TaskOutcome,
    pub stack_clean: bool,
    pub release_order: Vec<CommonOwnerReleaseStep>,
    pub all_clean: bool,
}

/// One shared TCP/UDP internal endpoint: one reservation, one registration,
/// one gate, one TCP stack, and up to `max_associations` UDP associations.
pub struct InternalCommonOwner {
    sid: u64,
    client_ip: Ipv4Addr,
    reservation: Option<Reservation>,
    registration: Option<Registration>,
    closing_gate: Option<SessionGate>,
    input_task: Option<JoinHandle<()>>,
    tcp_output_task: Option<JoinHandle<()>>,
    udp_dispatcher: Option<JoinHandle<()>>,
    stack: TcpStack,
    udp_inner: Arc<UdpOwnerInner>,
    /// Fixed UDP association allowed destinations (the UDP side of the shared
    /// endpoint; a SOCKS5 adapter may use a separate TCP CONNECT list, and
    /// both lists are validated against the same binding/policy).
    allowed: Arc<[SocketAddr]>,
    max_flows: usize,
    /// Effective TCP stack MTU: config.mtu capped at the shared 1400
    /// UDP/registration endpoint MRU (see the constructor comment).
    effective_mtu: u16,
    binding: LocalBinding,
    policy: EgressPolicy,
    closed: AtomicBool,
}

impl std::fmt::Debug for InternalCommonOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InternalCommonOwner")
            .field("sid", &self.sid)
            .field("client_ip", &self.client_ip)
            .finish_non_exhaustive()
    }
}

/// Constructor inputs for [`InternalCommonOwner`] (grouped so the
/// public constructor stays below the clippy argument limit).
pub struct CommonOwnerConfig {
    /// Fixed duplicate-free UDP destination allow list.
    pub allowed: Vec<SocketAddr>,
    /// Maximum concurrent UDP associations (1..=MAX_ASSOCIATIONS).
    pub max_associations: usize,
    /// Endpoint/TCP stack MTU (576..=1500).
    pub mtu: u16,
    /// TCP stack maximum flows (non-zero).
    pub max_flows: usize,
    /// TCP stack idle timeout.
    pub idle_timeout: Duration,
}

impl InternalCommonOwner {
    /// Build and start the common owner. Validates the shared
    /// reservation/gate/binding/policy and the fixed UDP allowed list, then
    /// registers one endpoint, starts the TCP stack and UDP dispatcher, and
    /// spawns the shared input demultiplexer. Any early failure leaves no
    /// partial registration/task.
    pub async fn new(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        binding: LocalBinding,
        policy: EgressPolicy,
        config: CommonOwnerConfig,
    ) -> Result<Self, String> {
        validate_owner(
            &router,
            &reservation,
            &gate,
            &binding,
            &policy,
            &config.allowed,
            config.max_associations,
        )?;
        if !(576..=1500).contains(&config.mtu) {
            return Err("common owner MTU must be 576..=1500".into());
        }
        if config.max_flows == 0 {
            return Err("common owner max_flows must be non-zero".into());
        }

        // The shared endpoint/UDP registration contract is fixed at 1400
        // (see udp_internal::ENDPOINT_MRU/MAX_UDP_PAYLOAD). The TCP stack is
        // clamped to the same ceiling so a configured 1401..=1500 cannot
        // create a TCP path above the finite endpoint MRU; 576..=1400 uses
        // the configured value. The router registration and UDP associations
        // remain the fixed 1400 contract.
        let tcp_mtu = config.mtu.min(ENDPOINT_MRU as u16);
        let allowed: Arc<[SocketAddr]> = Arc::from(config.allowed);

        let sid = reservation.session_id();
        let client_ip = reservation.ip();
        let owner = reservation.username().to_string();

        let (inbound_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(INBOUND_CAP);
        let registration = router
            .register(
                sid,
                client_ip,
                ENDPOINT_MRU,
                ENDPOINT_MRU,
                inbound_tx,
                gate.clone(),
                EntryMeta::new(EntryKind::TcpActive, owner),
            )
            .map_err(|e| format!("common owner register: {e}"))?;

        let udp_inner = new_udp_owner_inner(
            Arc::clone(&router),
            sid,
            client_ip,
            Arc::clone(&allowed),
            config.max_associations,
        );
        let (udp_tx, udp_rx) = mpsc::channel::<Vec<u8>>(UDP_IN_CAP);
        let udp_dispatcher = tokio::spawn(udp_owner_dispatcher(Arc::clone(&udp_inner), udp_rx));

        let (stack_in_tx, stack_in_rx) = mpsc::channel::<Vec<u8>>(STACK_CAP);
        let (stack_tx, stack_out_rx) = mpsc::channel::<Vec<u8>>(STACK_CAP);
        let notify = Arc::new(Notify::new());
        let client_ip_addr = IpAddress::v4(
            client_ip.octets()[0],
            client_ip.octets()[1],
            client_ip.octets()[2],
            client_ip.octets()[3],
        );
        let stack = match TcpStack::spawn(
            client_ip_addr,
            router.subnet_cidr(),
            router.server_ip(),
            tcp_mtu,
            config.max_flows,
            config.idle_timeout,
            reservation.generation(),
            Arc::clone(&notify),
            stack_in_rx,
            stack_tx,
        ) {
            Ok(stack) => stack,
            Err(e) => {
                udp_dispatcher.abort();
                let _ = udp_dispatcher.await;
                drop(registration);
                drop(gate);
                drop(reservation);
                return Err(format!("common owner tcp stack: {e}"));
            }
        };

        let input_task = tokio::spawn(common_input_task(inbound_rx, stack_in_tx, udp_tx));
        let tcp_output_task = tokio::spawn(tcp_output_task(stack_out_rx, Arc::clone(&router), sid));

        Ok(Self {
            sid,
            client_ip,
            reservation: Some(reservation),
            registration: Some(registration),
            closing_gate: Some(gate),
            input_task: Some(input_task),
            tcp_output_task: Some(tcp_output_task),
            udp_dispatcher: Some(udp_dispatcher),
            stack,
            udp_inner,
            allowed,
            max_flows: config.max_flows,
            effective_mtu: tcp_mtu,
            binding,
            policy,
            closed: AtomicBool::new(false),
        })
    }

    /// Open one normal internal TCP connection from this shared endpoint's
    /// stack to `peer`. The flow is owned by this owner's reservation/registration;
    /// no new socket or authorization path is introduced.
    pub async fn connect_tcp(&self, peer: SocketAddr, timeout: Duration) -> std::io::Result<Flow> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "common owner closed",
            ));
        }
        self.stack
            .connect(peer, timeout)
            .await
            .map_err(|e| std::io::Error::other(format!("common owner tcp connect: {e}")))
    }

    /// Attach one fixed-destination UDP association to the shared UDP side.
    /// The destination must be in the fixed allowed list and the local port
    /// must be unique/non-zero; the limit is the constructor max.
    pub fn attach_udp(
        &self,
        destination: SocketAddr,
        local_port: u16,
    ) -> Result<InternalUdpOwnerHandle, String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("common owner closed".into());
        }
        attach_udp_to_inner(&self.udp_inner, destination, local_port)
    }

    /// Attach one UDP association and split it into a cloneable send-only
    /// sender and a receiver that owns the reply channel (unit44: the UDP
    /// ASSOCIATE relay sends and receives independently per destination).
    pub fn attach_udp_split(
        &self,
        destination: SocketAddr,
        local_port: u16,
    ) -> Result<(InternalUdpOwnerSender, InternalUdpOwnerReceiver), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("common owner closed".into());
        }
        attach_udp_split_to_inner(&self.udp_inner, destination, local_port)
    }

    /// Number of active UDP associations (observability; no I/O).
    pub fn active_udp_associations(&self) -> usize {
        active_udp_associations(&self.udp_inner)
    }

    /// Maximum concurrent UDP associations (constructor bound), used for the
    /// relay's admission pre-check so a full cap is not retried per port.
    pub fn max_udp_associations(&self) -> usize {
        self.udp_inner.max_associations()
    }

    /// The shared reservation sid (both the TCP stack and UDP dispatcher use it).
    pub fn sid(&self) -> u64 {
        self.sid
    }

    /// The shared client virtual IP (TCP stack and UDP associations use it).
    pub fn client_ip(&self) -> Ipv4Addr {
        self.client_ip
    }

    /// The fixed UDP association allowed destinations (same list used by the
    /// UDP side; a SOCKS5 TCP CONNECT list is separate and validated against
    /// the same binding/policy by the adapter).
    pub fn allowed(&self) -> &[SocketAddr] {
        &self.allowed
    }

    /// The TCP/UDP flow cap fixed at construction (the TCP stack cap and the
    /// SOCKS5 admission cap of an adapter built on this owner).
    pub fn max_flows(&self) -> usize {
        self.max_flows
    }

    /// Effective TCP stack MTU: the configured MTU capped at the shared 1400
    /// endpoint/UDP MRU. 1401..=1500 requests are effective 1400.
    pub fn effective_mtu(&self) -> u16 {
        self.effective_mtu
    }

    /// The trusted reservation binding this endpoint was constructed with.
    pub fn binding(&self) -> &LocalBinding {
        &self.binding
    }

    /// The trusted egress policy this endpoint was constructed with.
    pub fn policy(&self) -> &EgressPolicy {
        &self.policy
    }

    /// Gracefully release the shared owner. Order: stop new work/clear UDP
    /// associations -> close the shared gate -> drop the registration (shared
    /// inbound sender EOF) -> join the input task -> stop the TCP stack ->
    /// join the TCP output task -> join the UDP dispatcher -> drop the
    /// reservation last. The ordered `release_order` and per-task outcomes are
    /// reported; a timeout/abort is not reported as normal.
    pub async fn shutdown(mut self) -> Result<CommonOwnerShutdown, String> {
        self.closed.store(true, Ordering::SeqCst);
        self.udp_inner.closed.store(true, Ordering::SeqCst);
        let associations_before = active_udp_associations(&self.udp_inner);
        let associations_removed = clear_udp_associations(&self.udp_inner);

        let mut release_order = Vec::new();

        let gate_closed = if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
            release_order.push(CommonOwnerReleaseStep::GateClosed);
            true
        } else {
            false
        };

        let endpoint_released = self.registration.is_some();
        self.registration = None;
        release_order.push(CommonOwnerReleaseStep::RegistrationReleased);

        let input_task = join_task(self.input_task.take()).await;
        release_order.push(CommonOwnerReleaseStep::InputTaskJoined);

        let stack_clean = self.stack.shutdown(SHUTDOWN_GRACE).await;
        release_order.push(CommonOwnerReleaseStep::TcpStackStopped);

        let tcp_output_task = join_task(self.tcp_output_task.take()).await;
        release_order.push(CommonOwnerReleaseStep::TcpOutputTaskJoined);

        let udp_dispatcher_task = join_task(self.udp_dispatcher.take()).await;
        release_order.push(CommonOwnerReleaseStep::UdpDispatcherJoined);

        let reservation_released = true;
        drop(self.reservation.take());
        release_order.push(CommonOwnerReleaseStep::ReservationReleased);

        let expected = [
            CommonOwnerReleaseStep::GateClosed,
            CommonOwnerReleaseStep::RegistrationReleased,
            CommonOwnerReleaseStep::InputTaskJoined,
            CommonOwnerReleaseStep::TcpStackStopped,
            CommonOwnerReleaseStep::TcpOutputTaskJoined,
            CommonOwnerReleaseStep::UdpDispatcherJoined,
            CommonOwnerReleaseStep::ReservationReleased,
        ];
        let order_ok = release_order == expected;
        let all_clean = gate_closed
            && endpoint_released
            && reservation_released
            && stack_clean
            && matches!(input_task, TaskOutcome::NormalExited)
            && matches!(tcp_output_task, TaskOutcome::NormalExited)
            && matches!(udp_dispatcher_task, TaskOutcome::NormalExited)
            && order_ok;

        Ok(CommonOwnerShutdown {
            associations_before,
            associations_removed,
            gate_closed,
            endpoint_released,
            reservation_released,
            input_task,
            tcp_output_task,
            udp_dispatcher_task,
            stack_clean,
            release_order,
            all_clean,
        })
    }
}

/// Newtype adapting the common owner's [`Flow`] to the relay stream
/// boundary. `Flow` intentionally has no Debug/Display output (it carries
/// buffered flow state), so the adapter exposes only non-secret flow ids and
/// delegates AsyncRead/AsyncWrite including half-close.
struct CommonFlow(Flow);

impl std::fmt::Debug for CommonFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommonFlow")
            .field("id", &self.0.id)
            .field("epoch", &self.0.epoch)
            .finish()
    }
}

impl AsyncRead for CommonFlow {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl AsyncWrite for CommonFlow {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}

/// Local resolver adapter for one fixed TCP CONNECT destination served by an
/// existing [`InternalCommonOwner`]. It reuses the owner's single reservation,
/// gate, binding, egress policy and TCP stack; it does not mint a second
/// registration/IP or open an external path. The per-connection binding and
/// policy must equal the owner's trusted values, and the destination must be
/// the pre-declared CONNECT address, before any flow is opened.
pub struct CommonOwnerResolver {
    owner: Arc<InternalCommonOwner>,
    allowed: SocketAddr,
}

impl CommonOwnerResolver {
    pub fn new(owner: Arc<InternalCommonOwner>, allowed: SocketAddr) -> Self {
        Self { owner, allowed }
    }
}

fn same_policy(a: &EgressPolicy, b: &EgressPolicy) -> bool {
    a.allow == b.allow && a.deny_cidrs == b.deny_cidrs && a.allow_public == b.allow_public
}

impl LocalResolver for CommonOwnerResolver {
    fn resolve_local(&self, ctx: LocalResolverContext) -> ResolveFuture {
        let owner = Arc::clone(&self.owner);
        let allowed = self.allowed;
        let binding = ctx.binding;
        let policy = ctx.policy;
        let addr = ctx.addr;
        let port = ctx.port;
        let deadline = ctx.deadline;
        let cancel = Arc::clone(&ctx.cancel);
        Box::pin(async move {
            if cancel.load(Ordering::SeqCst) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "resolver context cancelled",
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "resolver context deadline exceeded",
                ));
            }
            let target: IpAddr = addr.parse().map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "resolver context address is not an IP",
                )
            })?;
            if target != allowed.ip() || port != allowed.port() {
                // Pre-declared internal CONNECT destination only. Fail closed;
                // the caller must not fall back to external on Err.
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "internal destination is not pre-declared",
                ));
            }
            if binding != *owner.binding() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolver binding does not match the common owner reservation",
                ));
            }
            if !same_policy(&policy, owner.policy()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "resolver policy does not match the common owner policy",
                ));
            }
            if !owner.policy().is_allowed(target) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "effective egress policy does not allow the internal destination",
                ));
            }
            let flow = owner.connect_tcp(allowed, deadline - now).await?;
            Ok(Some(Box::pin(CommonFlow(flow)) as BoxedStream))
        })
    }
}

impl Drop for InternalCommonOwner {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.udp_inner.closed.store(true, Ordering::SeqCst);
        clear_udp_associations(&self.udp_inner);
        if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
        }
        self.registration = None;
        if let Some(handle) = self.input_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.tcp_output_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.udp_dispatcher.take() {
            handle.abort();
        }
        self.stack.abort_sync();
        drop(self.reservation.take());
    }
}

async fn common_input_task(
    mut inbound: mpsc::Receiver<Vec<u8>>,
    tcp_in: mpsc::Sender<Vec<u8>>,
    udp_tx: mpsc::Sender<Vec<u8>>,
) {
    while let Some(frame) = inbound.recv().await {
        let Ok(ipv4) = ppp::split_ipv4(&frame) else {
            continue;
        };
        let Ok(ip) = Ipv4Packet::new_checked(ipv4) else {
            continue;
        };
        match ip.next_header() {
            IpProtocol::Tcp => {
                if tcp_in.send(ipv4.to_vec()).await.is_err() {
                    break;
                }
            }
            IpProtocol::Udp => {
                let sent = udp_tx.send(frame.clone()).await;
                if sent.is_err() {
                    break;
                }
            }
            // Internal-only: no ICMP/other protocol path in this component.
            _ => {}
        }
    }
}

async fn tcp_output_task(mut rx: mpsc::Receiver<Vec<u8>>, router: Arc<Router>, sid: u64) {
    while let Some(packet) = rx.recv().await {
        match router.route_ipv4(sid, &packet) {
            // Already delivered by the router (peer or local echo).
            Route::Internal => {}
            Route::Dropped => {}
            Route::GatewayLocal { .. } | Route::Vxlan { .. } | Route::External { .. } => {
                // Internal-only component: no fallback and no false success.
            }
        }
    }
}
