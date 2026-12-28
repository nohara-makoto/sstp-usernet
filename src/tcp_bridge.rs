//! Bridge one registered endpoint to the shared active `TcpStack` (U3 unit 20).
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

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use netstack_smoltcp::smoltcp::wire::{IpAddress, IpCidr};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::SessionGate;
use crate::tcp_stack::TcpStack;

/// Active TCP stack bound to one registered virtual endpoint.
///
/// The stack is an ordinary client of the virtual network; the router performs
/// the same anti-spoof, gate, MRU/TTL/checksum and internal delivery checks
/// as for PPP endpoints. No additional socket, policy, default or authorization
/// path is introduced.
pub struct TcpRouterBridge {
    stack: TcpStack,
    registration: Option<Registration>,
    input_task: Option<JoinHandle<()>>,
    output_task: Option<JoinHandle<()>>,
}

impl TcpRouterBridge {
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn(
        router: Arc<Router>,
        sid: u64,
        ip: Ipv4Addr,
        owner: String,
        recv_mru: usize,
        inbound_mru: usize,
        gate: SessionGate,
        client_ip: IpAddress,
        subnet: IpCidr,
        gateway: Ipv4Addr,
        mtu: u16,
        max_flows: usize,
        idle_timeout: Duration,
        epoch: u64,
    ) -> Result<Self, String> {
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
            epoch,
            Arc::clone(&notify),
            stack_in_rx,
            stack_tx,
        )
        .map_err(|e| format!("TcpStack::spawn: {e}"))?;

        // Register before exposing the endpoint: a failed registration must not
        // leave a stack that believes it is reachable.
        let registration = router
            .register(
                sid,
                ip,
                recv_mru,
                inbound_mru,
                ppp_tx,
                gate,
                EntryMeta::new(EntryKind::TcpActive, owner),
            )
            .map_err(|e| {
                stack.abort_sync();
                format!("router register: {e}")
            })?;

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

        Ok(Self {
            stack,
            registration: Some(registration),
            input_task: Some(input_task),
            output_task: Some(output_task),
        })
    }

    /// The shared active stack, for outbound application connections.
    pub fn stack(&self) -> &TcpStack {
        &self.stack
    }

    /// Release the registration, stop the tasks and shut the stack down.
    ///
    /// The registration is released first so no new packet is enqueued to the
    /// endpoint; the tasks are then stopped and reaped and the stack is shut
    /// down with a bounded grace. Returns the stack's clean-shutdown result.
    pub async fn shutdown(mut self) -> bool {
        // Dropping the registration unregisters the endpoint and drops the
        // router-side delivery channel.
        self.registration = None;
        let input = self.input_task.take();
        let output = self.output_task.take();
        if let Some(handle) = input {
            handle.abort();
            let _ = handle.await;
        }
        if let Some(handle) = output {
            handle.abort();
            let _ = handle.await;
        }
        self.stack.shutdown(Duration::from_secs(2)).await
    }
}

impl Drop for TcpRouterBridge {
    fn drop(&mut self) {
        // Best-effort release for a panic/early drop path: unregister and stop
        // tasks/stack without awaiting. The RAII registration is the
        // correctness mechanism; this only avoids leaking tasks/sockets.
        self.registration = None;
        if let Some(handle) = self.input_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.output_task.take() {
            handle.abort();
        }
        self.stack.abort_sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, SocketAddr};
    use std::time::Duration;

    use netstack_smoltcp::smoltcp::wire::{IpAddress, IpCidr};
    use netstack_smoltcp::StackBuilder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;

    use futures_util::{SinkExt, StreamExt};

    fn router() -> Arc<Router> {
        Router::new(
            Ipv4Addr::new(10, 100, 0, 1),
            Ipv4Addr::new(10, 100, 0, 0),
            24,
            true,
            1400,
        )
    }

    /// Passive netstack peer (B) registered in the router. Its input PPP
    /// frames are split to IPv4 and injected into the passive stack; its
    /// output IPv4 is classified by the router back into the virtual network.
    /// Accepted TCP connections are echoed in memory (no host socket).
    struct PassivePeer {
        registration: Registration,
        input_task: JoinHandle<()>,
        output_task: JoinHandle<()>,
        runner: JoinHandle<Result<(), std::io::Error>>,
        accept_task: JoinHandle<()>,
    }

    impl PassivePeer {
        async fn shutdown(self) {
            let Self {
                input_task,
                output_task,
                runner,
                accept_task,
                registration,
            } = self;
            drop(registration);
            input_task.abort();
            output_task.abort();
            accept_task.abort();
            let _ = runner.await;
        }
    }

    async fn spawn_passive_peer(
        router: Arc<Router>,
        sid: u64,
        ip: Ipv4Addr,
    ) -> Result<PassivePeer, String> {
        let (server, runner, _udp, tcp_listener) = StackBuilder::default()
            .enable_udp(false)
            .enable_tcp(true)
            .enable_icmp(false)
            .mtu(1400)
            .build()
            .map_err(|e| format!("passive build: {e}"))?;
        let runner = tokio::spawn(runner.expect("passive runner"));
        let (mut server_sink, mut server_stream) = server.split();

        let (ppp_tx, ppp_rx) = mpsc::channel::<Vec<u8>>(64);
        let registration = router
            .register(
                sid,
                ip,
                1400,
                1400,
                ppp_tx,
                SessionGate::ready_for_test(),
                EntryMeta::new(EntryKind::Ppp, "test-peer"),
            )
            .map_err(|e| format!("register peer: {e}"))?;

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

        let accept_task = tokio::spawn(async move {
            let mut listener = tcp_listener.expect("tcp listener");
            while let Some((stream, _local, _remote)) = listener.next().await {
                let (mut vr, mut vw) = tokio::io::split(stream);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        match vr.read(&mut buf).await {
                            Ok(0) => break,
                            Ok(n) => {
                                if vw.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let _ = vw.shutdown().await;
                });
            }
        });

        Ok(PassivePeer {
            registration,
            input_task,
            output_task,
            runner,
            accept_task,
        })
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

    #[tokio::test]
    async fn internal_tcp_roundtrip_via_router() {
        let router = router();

        let peer = spawn_passive_peer(Arc::clone(&router), 2, Ipv4Addr::new(10, 100, 0, 11))
            .await
            .expect("passive peer");

        let bridge = TcpRouterBridge::spawn(
            Arc::clone(&router),
            1,
            Ipv4Addr::new(10, 100, 0, 10),
            "test-a".to_string(),
            1400,
            1400,
            SessionGate::ready_for_test(),
            IpAddress::v4(10, 100, 0, 10),
            IpCidr::new(IpAddress::v4(10, 100, 0, 10), 24),
            Ipv4Addr::new(10, 100, 0, 1),
            1400,
            8,
            Duration::from_secs(10),
            1,
        )
        .await
        .expect("bridge A");

        // Both endpoints are explicitly registered before any traffic.
        assert_eq!(
            router.entry(1).map(|(ip, _)| ip),
            Some(Ipv4Addr::new(10, 100, 0, 10))
        );
        assert_eq!(
            router.entry(2).map(|(ip, _)| ip),
            Some(Ipv4Addr::new(10, 100, 0, 11))
        );

        let payload: Vec<u8> = (0u32..32 * 1024)
            .map(|i| (i.wrapping_mul(31).wrapping_add(7)) as u8)
            .collect();
        let mut flow = bridge
            .stack()
            .connect(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 11)), 12345),
                Duration::from_secs(5),
            )
            .await
            .expect("A->B internal connect");

        // Chunked writes exercise TCP segmentation/reassembly across the
        // router; the peer echoes every byte.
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
        let n = tokio::time::timeout(
            Duration::from_secs(10),
            read_exactly(&mut flow, &mut echoed),
        )
        .await
        .expect("echo timeout")
        .expect("read echo");
        assert_eq!(n, payload.len(), "echo length mismatch");
        assert_eq!(echoed, payload, "echo bytes mismatch");

        // Half-close: B's echo app sees EOF and closes; A must observe a clean
        // EOF (not a reset/error) and the flow must complete its shutdown.
        flow.shutdown().await.expect("flow shutdown");
        let mut tail = [0u8; 1];
        let eof = tokio::time::timeout(Duration::from_secs(5), flow.read(&mut tail))
            .await
            .expect("eof timeout")
            .expect("read eof");
        assert_eq!(eof, 0, "expected clean EOF after half-close");

        // Non-internal destinations must not be treated as internal success:
        // the bridge drops them (no NAT/GW/VXLAN fallback), so the connect
        // times out instead of reporting a false success.
        assert!(
            bridge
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
            bridge
                .stack()
                .connect(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 53),
                    Duration::from_secs(2),
                )
                .await
                .is_err(),
            "external destination must not succeed without an external path"
        );

        let clean = bridge.shutdown().await;
        assert!(clean, "bridge shutdown clean");
        // The RAII registration released the endpoint; the peer stays registered.
        assert_eq!(router.entry(1), None, "A endpoint not unregistered");
        assert!(router.entry(2).is_some(), "B endpoint unexpectedly removed");

        peer.shutdown().await;
    }
}
