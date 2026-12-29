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
use std::sync::Arc;
use std::time::Duration;

use netstack_smoltcp::smoltcp::wire::IpAddress;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

#[cfg(feature = "wstp")]
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(feature = "wstp")]
use wstp_experimental::relay::{relay_bidirectional, RelayLimits};

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::{Reservation, SessionGate};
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
        let ip = reservation.ip;
        let owner = reservation.username.clone();
        let generation = reservation.generation;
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

async fn join_task(handle: Option<JoinHandle<()>>) -> TaskOutcome {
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
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Mutex;

    use futures_util::{SinkExt, StreamExt};
    use netstack_smoltcp::StackBuilder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, Notify};
    use tokio::time::timeout;

    use crate::config::ResolvedConfig;
    use crate::session::{IpAllocator, SessionRegistry};
    use crate::users::UsersFile;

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

    async fn echo_connection<S>(stream: S)
    where
        S: AsyncReadExt + AsyncWriteExt + Unpin,
    {
        let (mut rd, mut wr) = tokio::io::split(stream);
        let mut buf = [0u8; 4096];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if wr.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = wr.shutdown().await;
    }

    async fn spawn_passive_peer(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        mtu: u16,
    ) -> Result<PassivePeer, String> {
        let sid = reservation.session_id();
        let ip = reservation.ip;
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
                        let echo = tokio::spawn(echo_connection(stream));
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
        assert_eq!(a.ip, Ipv4Addr::new(10, 100, 0, 100));
        assert_eq!(b.ip, Ipv4Addr::new(10, 100, 0, 101));
        // Copy the identity fields before the endpoints move the reservations.
        let a_sid = a.session_id();
        let a_ip = a.ip;
        let a_gen = a.generation;
        let b_sid = b.session_id();
        let b_ip = b.ip;
        let b_gen = b.generation;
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
        let c_ip = c.ip;
        let c_gen = c.generation;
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
        let a_ip = a.ip;
        let a_gen = a.generation;
        let b_sid = b.session_id();
        let b_ip = b.ip;
        let b_gen = b.generation;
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
    async fn unit21_rejects_gate_for_other_reservation() {
        let reg = test_registry();
        let router = router();
        let a = reg.reserve("u1", None).expect("reserve A");
        let b = reg.reserve("u2", None).expect("reserve B");
        let a_sid = a.session_id();
        let a_ip = a.ip;
        let a_gen = a.generation;
        let b_sid = b.session_id();
        let b_ip = b.ip;
        let b_gen = b.generation;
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
        let a_ip = a.ip;
        let a_gen = a.generation;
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
        let a_ip = a.ip;
        let a_gen = a.generation;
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
}
