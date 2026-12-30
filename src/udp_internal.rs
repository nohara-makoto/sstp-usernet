//! U3 unit38: internal UDP ASSOCIATE memory component (Router/packet builder).
//!
//! This is a small, in-memory datagram component for the internal UDP
//! ASSOCIATE path (LOC-06). One instance owns a dedicated client endpoint in
//! the existing `Router` (registered with a gate tied to one live reservation)
//! and relays datagrams between that endpoint and one pre-declared internal
//! IPv4:port destination using the existing direct internal IPv4 path
//! (`Router::route_ipv4`) and smoltcp's wire APIs to build/parse IPv4/UDP.
//!
//! Deliberately NOT in this unit:
//! - no listener, no SOCKS5 relay socket, no OS UDP socket, no TUN/VXLAN;
//! - no NAT/GW/DNS fallback and no external route: only `Route::Internal`
//!   is relayed, everything else is dropped (fail closed);
//! - no new authorization/issuance: the reservation/gate/binding/policy are
//!   caller-supplied trusted parts, the same shape the TCP owner uses. The
//!   destination must be inside the VPN subnet, not the client/server, and
//!   must pass the current `EgressPolicy`;
//! - SOCKS5 wire integration is NOT implemented. The existing UDP ASSOCIATE
//!   request on the CONNECT entry is still answered 0x07; this component is
//!   the IP-packet-level memory component used when the internal UDP asset
//!   is IP packets only (AGENTS.md §15.3 boundary / unit38 scope).
//!
//! Multiple associations are separate instances with separate reservations;
//! one association's normal shutdown releases only its own endpoint
//! registration/reservation and leaves the router and other sessions intact.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use wstp_experimental::relay::EgressPolicy;

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::{Reservation, SessionGate};
use crate::tcp_bridge::LocalBinding;

/// Endpoint MRU for the association's in-memory client endpoint (same order
/// as the TCP bridge fixture: no IP fragmentation, small datagrams).
pub(crate) const ENDPOINT_MRU: usize = 1400;
/// Maximum UDP payload that keeps the built IPv4/UDP packet within the
/// endpoint MRU (20-byte IPv4 header + 8-byte UDP header). Enforced before
/// queueing/builder so the u16 length fields cannot receive an oversized value.
pub(crate) const MAX_UDP_PAYLOAD: usize = ENDPOINT_MRU - 28;
/// Bound channel capacity for the app/reply/endpoint pipes.
const CHANNEL_CAP: usize = 64;

#[derive(Debug, Default)]
pub struct UdpAssociationStats {
    sent_datagrams: AtomicU64,
    replied_datagrams: AtomicU64,
    dropped_datagrams: AtomicU64,
}

impl UdpAssociationStats {
    pub fn sent_datagrams(&self) -> u64 {
        self.sent_datagrams.load(Ordering::SeqCst)
    }
    pub fn replied_datagrams(&self) -> u64 {
        self.replied_datagrams.load(Ordering::SeqCst)
    }
    pub fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams.load(Ordering::SeqCst)
    }
}

/// Result of [`InternalUdpAssociation::shutdown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpAssociationShutdown {
    pub sent_datagrams: u64,
    pub replied_datagrams: u64,
    pub dropped_datagrams: u64,
    /// The client endpoint registration was removed from the router.
    pub endpoint_released: bool,
    /// The reservation was dropped, releasing its IP/session id (IPAM is the
    /// authority; dropping the reservation is the release path).
    pub reservation_released: bool,
    /// The pump task outcome, using the same NormalExited/Panicked/
    /// TimedOutAborted vocabulary as the TCP bridge shutdown accounting.
    pub task: crate::tcp_bridge::TaskOutcome,
}

/// One internal UDP ASSOCIATE association: a dedicated client endpoint plus a
/// fixed internal destination. Owns its reservation/endpoint and is the
/// shutdown authority for them. The application side is an in-memory datagram
/// pipe (no OS socket); replies are delivered to the app as payload-only
/// datagrams in arrival order.
pub struct InternalUdpAssociation {
    reservation: Reservation,
    app_tx: mpsc::Sender<Vec<u8>>,
    reply_rx: mpsc::Receiver<Vec<u8>>,
    registration: Option<Registration>,
    closing_gate: Option<SessionGate>,
    pump: Option<JoinHandle<()>>,
    stats: Arc<UdpAssociationStats>,
}

impl std::fmt::Debug for InternalUdpAssociation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InternalUdpAssociation")
            .field("reservation_id", &self.reservation.session_id())
            .field("client_ip", &self.reservation.ip())
            .finish_non_exhaustive()
    }
}

impl InternalUdpAssociation {
    /// Build and start one association. Validates that the gate/binding belong
    /// to the reservation, that the destination is a host inside the VPN
    /// subnet (not the client/server, non-zero ports) and allowed by the
    /// current policy, then registers the client endpoint and starts the pump.
    ///
    /// Returns an error before creating any endpoint/task on any validation
    /// failure (fail closed, no partial registration).
    pub fn spawn(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        binding: LocalBinding,
        policy: EgressPolicy,
        allowed: SocketAddr,
        local_port: u16,
    ) -> Result<Self, String> {
        validate_association(
            &router,
            &reservation,
            &gate,
            &binding,
            &policy,
            allowed,
            local_port,
        )?;

        let sid = reservation.session_id();
        let ip = reservation.ip();
        let owner = reservation.username().to_string();

        let (app_tx, app_rx) = mpsc::channel::<Vec<u8>>(CHANNEL_CAP);
        let (reply_tx, reply_rx) = mpsc::channel::<Vec<u8>>(CHANNEL_CAP);
        let (endpoint_tx, endpoint_rx) = mpsc::channel::<Vec<u8>>(CHANNEL_CAP);

        // Register before exposing the handle; on failure the endpoint channel
        // closes and no session is leaked.
        let registration = router
            .register(
                sid,
                ip,
                ENDPOINT_MRU,
                ENDPOINT_MRU,
                endpoint_tx,
                gate.clone(),
                EntryMeta::new(EntryKind::UdpActive, owner),
            )
            .map_err(|e| format!("udp association register: {e}"))?;

        let stats = Arc::new(UdpAssociationStats::default());
        let dst_ip = match allowed.ip() {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => return Err("udp association destination must be IPv4".into()),
        };
        let endpoint = UdpEndpoint {
            client_sid: sid,
            client_ip: ip,
            client_port: local_port,
            dst_ip,
            dst_port: allowed.port(),
        };
        let pump = tokio::spawn(udp_pump(
            app_rx,
            reply_tx,
            endpoint_rx,
            router,
            endpoint,
            Arc::clone(&stats),
        ));

        Ok(Self {
            reservation,
            app_tx,
            reply_rx,
            registration: Some(registration),
            closing_gate: Some(gate),
            pump: Some(pump),
            stats,
        })
    }

    /// Send one application datagram to the fixed destination. The source is
    /// the association's client virtual IP/port. Returns an error if the
    /// association is shut down or the bounded app pipe is full (backpressure;
    /// the datagram is not silently dropped).
    pub async fn send(&self, payload: impl Into<Vec<u8>>) -> Result<(), String> {
        let payload = payload.into();
        if payload.len() > MAX_UDP_PAYLOAD {
            return Err(format!(
                "udp association payload exceeds {MAX_UDP_PAYLOAD} bytes (endpoint MRU {ENDPOINT_MRU})"
            ));
        }
        self.app_tx
            .send(payload)
            .await
            .map_err(|_| "udp association app pipe closed".to_string())
    }

    /// Receive one reply datagram payload (or `None` when the association is
    /// shut down / the peer side ended).
    pub async fn recv_reply(&mut self) -> Option<Vec<u8>> {
        self.reply_rx.recv().await
    }

    pub fn stats(&self) -> &UdpAssociationStats {
        &self.stats
    }

    /// Stop the pump (bounded join, abort if it does not observe closure),
    /// close the shared gate and unregister the client endpoint, then drop
    /// the reservation last (releasing its IP/session id). Other
    /// sessions/associations are not touched. The endpoint/reservation are
    /// always released here, so the handle is the shutdown authority and
    /// does not leak resources on this path. The pump outcome is reported
    /// separately (NormalExited/Panicked/TimedOutAborted), not inferred from
    /// successful communication.
    pub async fn shutdown(mut self) -> Result<UdpAssociationShutdown, String> {
        // Close the app side so a normal pump exit is possible, then close
        // the shared gate and unregister the endpoint.
        drop(self.app_tx);
        if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
        }
        let endpoint_released = self.registration.is_some();
        self.registration = None;

        let task = crate::tcp_bridge::join_task(self.pump.take()).await;

        // Release the IP/session id after the endpoint is gone and the pump
        // task is joined/aborted; this is the last release step.
        let reservation_released = true;
        drop(self.reservation);

        Ok(UdpAssociationShutdown {
            sent_datagrams: self.stats.sent_datagrams(),
            replied_datagrams: self.stats.replied_datagrams(),
            dropped_datagrams: self.stats.dropped_datagrams(),
            endpoint_released,
            reservation_released,
            task,
        })
    }
}

fn validate_association(
    router: &Router,
    reservation: &Reservation,
    gate: &SessionGate,
    binding: &LocalBinding,
    policy: &EgressPolicy,
    allowed: SocketAddr,
    local_port: u16,
) -> Result<(), String> {
    if !gate.tied_to_reservation(reservation) {
        return Err("udp association gate is not tied to the reservation".into());
    }
    if binding.reservation_id != reservation.session_id()
        || binding.reservation_generation != reservation.generation()
        || binding.owner != reservation.username()
        || binding.ip != reservation.ip()
        || binding.principal != reservation.username()
    {
        return Err("udp association binding does not match the reservation".into());
    }
    let dst_ip = match allowed.ip() {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(_) => return Err("udp association destination must be IPv4".into()),
    };
    if !router.is_in_subnet(dst_ip) || dst_ip == router.server_ip() {
        return Err("udp association destination must be a host inside the VPN subnet".into());
    }
    if dst_ip == reservation.ip() {
        return Err("udp association destination must not be the client itself".into());
    }
    if !policy.is_allowed(allowed.ip()) {
        return Err("udp association destination is not allowed by the current policy".into());
    }
    if allowed.port() == 0 || local_port == 0 {
        return Err("udp association ports must be non-zero".into());
    }
    Ok(())
}

/// Fixed one-way NAT endpoint of a UDP association: the client's local
/// endpoint and the destination, plus the session identity used for routing.
struct UdpEndpoint {
    client_sid: u64,
    client_ip: Ipv4Addr,
    client_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
}

async fn udp_pump(
    mut app_rx: mpsc::Receiver<Vec<u8>>,
    reply_tx: mpsc::Sender<Vec<u8>>,
    mut endpoint_rx: mpsc::Receiver<Vec<u8>>,
    router: Arc<Router>,
    endpoint: UdpEndpoint,
    stats: Arc<UdpAssociationStats>,
) {
    loop {
        tokio::select! {
            maybe = app_rx.recv() => match maybe {
                Some(payload) => {
                    let packet = build_udp_packet(
                        endpoint.client_ip,
                        endpoint.client_port,
                        endpoint.dst_ip,
                        endpoint.dst_port,
                        &payload,
                    );
                    match router.route_ipv4(endpoint.client_sid, &packet) {
                        Route::Internal => {
                            stats.sent_datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                        Route::Dropped => {
                            stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                        Route::GatewayLocal { .. }
                        | Route::Vxlan { .. }
                        | Route::External { .. } => {
                            // Internal-only component: no NAT/GW/fallback.
                            stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
                None => break,
            },
            maybe = endpoint_rx.recv() => match maybe {
                Some(frame) => match parse_reply(&frame, endpoint.client_ip, endpoint.client_port, endpoint.dst_ip, endpoint.dst_port) {
                    Some(payload) => {
                        stats.replied_datagrams.fetch_add(1, Ordering::SeqCst);
                        if reply_tx.send(payload).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                    }
                },
                None => break,
            },
        }
    }
}

/// Validate one router-delivered frame as a reply from `allowed` to this
/// association's client endpoint: IPv4/UDP, exact addresses/ports, valid
/// IPv4/UDP checksums, and return the payload. Anything else is dropped.
fn parse_reply(
    frame: &[u8],
    client_ip: Ipv4Addr,
    client_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
) -> Option<Vec<u8>> {
    let ip_bytes = ppp::split_ipv4(frame).ok()?;
    let ip = Ipv4Packet::new_checked(ip_bytes).ok()?;
    if ip.next_header() != IpProtocol::Udp {
        return None;
    }
    if ip.src_addr() != dst_ip || ip.dst_addr() != client_ip {
        return None;
    }
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    if udp.src_port() != dst_port || udp.dst_port() != client_port {
        return None;
    }
    let src: netstack_smoltcp::smoltcp::wire::IpAddress = ip.src_addr().into();
    let dst: netstack_smoltcp::smoltcp::wire::IpAddress = ip.dst_addr().into();
    if !udp.verify_checksum(&src, &dst) {
        return None;
    }
    Some(udp.payload().to_vec())
}

/// Build a checksum-correct IPv4/UDP packet (raw IPv4, no PPP wrapper).
/// Crate-internal so the UDP fixture/test peer reuses the same builder.
pub(crate) fn build_udp_packet(
    src: Ipv4Addr,
    src_port: u16,
    dst: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_ident(0);
        ip.clear_flags();
        ip.set_dont_frag(true);
        ip.set_hop_limit(64);
        ip.set_next_header(IpProtocol::Udp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_checksum(0);
        ip.fill_checksum();
    }
    {
        let src_ip: netstack_smoltcp::smoltcp::wire::IpAddress = src.into();
        let dst_ip: netstack_smoltcp::smoltcp::wire::IpAddress = dst.into();
        let mut udp = UdpPacket::new_unchecked(&mut buf[20..]);
        udp.set_src_port(src_port);
        udp.set_dst_port(dst_port);
        udp.set_len((8 + payload.len()) as u16);
        udp.payload_mut().copy_from_slice(payload);
        udp.fill_checksum(&src_ip, &dst_ip);
    }
    buf
}
