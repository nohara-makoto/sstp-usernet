//! U3 unit39: multi-association internal UDP owner (one reservation/registration).
//!
//! The existing [`crate::udp_internal::InternalUdpAssociation`] is one
//! association per reservation/registration. This owner reuses the same
//! trusted reservation/gate/binding/policy, the existing `Router`
//! registration, and the existing IPv4/UDP packet builder to host several
//! fixed-destination associations behind a single client endpoint:
//!
//! - one `Reservation`/`Registration`/IPAM allocation for the whole owner;
//! - each association has a unique local (virtual source) port and one fixed
//!   destination from the owner's allowed list;
//! - inbound replies are demultiplexed by the client-local UDP port and
//!   validated to come from that association's authorized destination
//!   (address, port, and UDP checksum);
//! - individual association shutdown removes only that association and leaves
//!   the shared registration/IPAM and the other associations alive;
//! - owner shutdown stops the inbound dispatcher, unregisters the endpoint,
//!   and drops the reservation (releasing IPAM) only then.
//!
//! This remains a memory-only component: no listener, no SOCKS5 relay socket,
//! no OS UDP socket, no TUN/VXLAN, no NAT/GW/DNS fallback, and no new
//! authorization/issuance. The allowed destinations and the reservation/binding
//! are caller-supplied trusted parts; the component does not mint them. It is
//! UDP-only; a future common TCP/UDP owner can reuse the association/accounting
//! boundary, but no TCP stack transplant is made here.
//!
//! The owner is finite: at most `MAX_UDP_ASSOCIATIONS` associations, bounded
//! reply/inbound queues, and a maximum payload that keeps the built IPv4/UDP
//! packet within the endpoint MRU (no u16 cast of an oversized length).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use wstp_experimental::relay::EgressPolicy;

use crate::ppp;
use crate::router::{EntryKind, EntryMeta, Registration, Route, Router};
use crate::session::{Reservation, SessionGate};
use crate::tcp_bridge::{join_task, LocalBinding, TaskOutcome};
use crate::udp_internal::{build_udp_packet, MAX_UDP_PAYLOAD};

/// Endpoint MRU for the owner's single client endpoint (same order as the
/// one-association component: no IP fragmentation, small datagrams).
const ENDPOINT_MRU: usize = crate::udp_internal::ENDPOINT_MRU;
/// Bound capacity for the shared inbound queue and each association's reply queue.
const QUEUE_CAP: usize = 64;
/// Fixed upper bound on associations per owner (also the accepted constructor range).
const MAX_ASSOCIATIONS: usize = 64;

/// Per-association counters. Communication success and drops are counted
/// separately from resource lifecycle (association removal/registration
/// release), which is reported by the shutdown handles.
#[derive(Debug, Default)]
pub struct UdpAssocStats {
    sent_datagrams: AtomicU64,
    replied_datagrams: AtomicU64,
    dropped_datagrams: AtomicU64,
}

impl UdpAssocStats {
    pub fn sent_datagrams(&self) -> u64 {
        self.sent_datagrams.load(Ordering::SeqCst)
    }
    pub fn replied_datagrams(&self) -> u64 {
        self.replied_datagrams.load(Ordering::SeqCst)
    }
    pub fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams.load(Ordering::SeqCst)
    }
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.sent_datagrams.load(Ordering::SeqCst),
            self.replied_datagrams.load(Ordering::SeqCst),
            self.dropped_datagrams.load(Ordering::SeqCst),
        )
    }
}

/// Owner-wide counters. These include all associations, including ones removed
/// individually, so shutdown totals are not missing prior activity.
#[derive(Debug, Default)]
pub struct UdpOwnerStats {
    sent_datagrams: AtomicU64,
    replied_datagrams: AtomicU64,
    dropped_datagrams: AtomicU64,
}

impl UdpOwnerStats {
    pub fn sent_datagrams(&self) -> u64 {
        self.sent_datagrams.load(Ordering::SeqCst)
    }
    pub fn replied_datagrams(&self) -> u64 {
        self.replied_datagrams.load(Ordering::SeqCst)
    }
    pub fn dropped_datagrams(&self) -> u64 {
        self.dropped_datagrams.load(Ordering::SeqCst)
    }
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.sent_datagrams.load(Ordering::SeqCst),
            self.replied_datagrams.load(Ordering::SeqCst),
            self.dropped_datagrams.load(Ordering::SeqCst),
        )
    }
}

/// Result of [`InternalUdpOwnerHandle::shutdown`] (one association).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpOwnerAssocShutdown {
    pub local_port: u16,
    /// True when this call removed the association from the owner.
    pub removed: bool,
    /// True when the owner itself has already shut down (nothing left to remove).
    pub owner_closed: bool,
    pub sent_datagrams: u64,
    pub replied_datagrams: u64,
    pub dropped_datagrams: u64,
}

/// Ordered resource-release steps for [`UdpOwnerShutdown`], matching the
/// TCP owner's common contract: associations, gate, endpoint, dispatcher,
/// reservation/IPAM last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UdpOwnerReleaseStep {
    AssociationsCleared,
    GateClosed,
    EndpointReleased,
    DispatcherJoined,
    ReservationReleased,
}

/// Result of [`InternalUdpOwner::shutdown`] (the whole owner).
#[derive(Debug, Clone)]
pub struct UdpOwnerShutdown {
    /// Associations present when shutdown started, before the map is cleared.
    pub associations_before: usize,
    /// Associations removed from the owner during shutdown.
    pub associations_removed: usize,
    /// The shared gate was closed before the registration was dropped.
    pub gate_closed: bool,
    /// The inbound dispatcher task outcome, using the same
    /// NormalExited/Panicked/TimedOutAborted vocabulary as the TCP bridge.
    pub dispatcher_task: TaskOutcome,
    /// The shared client endpoint registration was removed from the router.
    pub endpoint_released: bool,
    /// The reservation was dropped, releasing its IP/session id (IPAM authority).
    pub reservation_released: bool,
    /// Ordered release steps, including the final reservation/IPAM release.
    pub release_order: Vec<UdpOwnerReleaseStep>,
    /// True only when every release step completed and the dispatcher exited
    /// normally; this is the resource-recovery verdict, separate from the
    /// sent/replied/dropped communication counts.
    pub all_clean: bool,
    pub sent_datagrams: u64,
    pub replied_datagrams: u64,
    pub dropped_datagrams: u64,
}

struct UdpAssoc {
    generation: u64,
    allowed: SocketAddr,
    dst_ip: Ipv4Addr,
    reply_tx: mpsc::Sender<Vec<u8>>,
    stats: UdpAssocStats,
    active: AtomicBool,
}

pub(crate) struct UdpOwnerInner {
    router: Arc<Router>,
    sid: u64,
    client_ip: Ipv4Addr,
    allowed: Arc<[SocketAddr]>,
    max_associations: usize,
    associations: RwLock<HashMap<u16, Arc<UdpAssoc>>>,
    next_generation: AtomicU64,
    pub(crate) closed: AtomicBool,
    stats: UdpOwnerStats,
}

/// A trusted multi-association internal UDP endpoint: one reservation, one
/// registration/IPAM allocation, and up to `max_associations` individual
/// fixed-destination associations identified by a unique local UDP port.
///
/// This is a component, not a listener: the caller supplies the trusted
/// reservation/gate/binding/policy and creates associations explicitly. It
/// opens no new socket and has no external fallback.
pub struct InternalUdpOwner {
    inner: Arc<UdpOwnerInner>,
    reservation: Option<Reservation>,
    registration: Option<Registration>,
    closing_gate: Option<SessionGate>,
    dispatcher: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for InternalUdpOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InternalUdpOwner")
            .field("sid", &self.inner.sid)
            .field("client_ip", &self.inner.client_ip)
            .field("max_associations", &self.inner.max_associations)
            .finish_non_exhaustive()
    }
}

impl InternalUdpOwner {
    /// Build and start the owner. Validates the reservation/gate/binding and
    /// the fixed allowed-destination list before registering the single client
    /// endpoint, so any failure leaves no partial registration/task.
    ///
    /// `allowed` is the fixed, duplicate-free list of IPv4:destination ports
    /// this owner may use. `max_associations` is fixed at construction and
    /// bounded by `MAX_ASSOCIATIONS`. Each [`Self::attach`] adds one
    /// association with a unique local port and one allowed destination.
    pub fn new(
        router: Arc<Router>,
        reservation: Reservation,
        gate: SessionGate,
        binding: LocalBinding,
        policy: EgressPolicy,
        allowed: Vec<SocketAddr>,
        max_associations: usize,
    ) -> Result<Self, String> {
        validate_owner(
            &router,
            &reservation,
            &gate,
            &binding,
            &policy,
            &allowed,
            max_associations,
        )?;

        let sid = reservation.session_id();
        let client_ip = reservation.ip();
        let owner = reservation.username().to_string();

        let (inbound_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(QUEUE_CAP);
        let registration = router
            .register(
                sid,
                client_ip,
                ENDPOINT_MRU,
                ENDPOINT_MRU,
                inbound_tx,
                gate.clone(),
                EntryMeta::new(EntryKind::UdpActive, owner),
            )
            .map_err(|e| format!("udp owner register: {e}"))?;

        let inner = Arc::new(UdpOwnerInner {
            router: Arc::clone(&router),
            sid,
            client_ip,
            allowed: Arc::from(allowed),
            max_associations,
            associations: RwLock::new(HashMap::new()),
            next_generation: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            stats: UdpOwnerStats::default(),
        });
        let dispatcher = tokio::spawn(udp_owner_dispatcher(Arc::clone(&inner), inbound_rx));

        Ok(Self {
            inner,
            reservation: Some(reservation),
            registration: Some(registration),
            closing_gate: Some(gate),
            dispatcher: Some(dispatcher),
        })
    }

    /// Add one association for `destination` (must be in the fixed allowed
    /// list) with a unique non-zero local (virtual source) port. The local
    /// port is the demultiplexing key for replies from that destination.
    ///
    /// Returns an error without creating an association when the owner is
    /// closed, the destination is not allowed, the local port is zero/already
    /// used, or the fixed association limit is reached.
    pub fn attach(
        &self,
        destination: SocketAddr,
        local_port: u16,
    ) -> Result<InternalUdpOwnerHandle, String> {
        attach_udp_to_inner(&self.inner, destination, local_port)
    }

    /// Number of currently active associations (observability; no I/O).
    pub fn active_associations(&self) -> usize {
        let map = self
            .inner
            .associations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        map.len()
    }

    /// Owner-wide counters (all associations, including individually removed ones).
    pub fn stats(&self) -> UdpOwnerStats {
        self.inner.stats.snapshot().into()
    }

    /// Stop the owner: close new associations, remove all association state,
    /// close the shared gate (no new deliveries), unregister the shared
    /// endpoint, join/abort the inbound dispatcher within a bounded wait, and
    /// only then drop the reservation (IPAM release last). The endpoint/IPAM
    /// are released only here, never by individual association shutdown. The
    /// dispatcher outcome is reported as NormalExited/Panicked/
    /// TimedOutAborted; a timeout/abort is not reported as normal.
    pub async fn shutdown(mut self) -> Result<UdpOwnerShutdown, String> {
        self.inner.closed.store(true, Ordering::SeqCst);
        let associations_before = self.active_associations();
        let associations_removed = {
            let mut map = self
                .inner
                .associations
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let n = map.len();
            map.clear();
            n
        };

        let mut release_order = Vec::with_capacity(5);
        release_order.push(UdpOwnerReleaseStep::AssociationsCleared);

        // Close the shared gate, then unregister the endpoint (this drops the
        // router-side inbound sender, so the dispatcher observes EOF).
        let gate_closed = if let Some(mut gate) = self.closing_gate.take() {
            gate.close();
            true
        } else {
            false
        };
        release_order.push(UdpOwnerReleaseStep::GateClosed);
        self.registration = None;
        let endpoint_released = self.inner.router.entry(self.inner.sid).is_none();
        release_order.push(UdpOwnerReleaseStep::EndpointReleased);

        // Collect the dispatcher task before releasing IPAM.
        let dispatcher_task = join_task(self.dispatcher.take()).await;
        release_order.push(UdpOwnerReleaseStep::DispatcherJoined);

        // Release the reservation/IP/session id last.
        let reservation_released = self.reservation.is_some();
        drop(self.reservation);
        release_order.push(UdpOwnerReleaseStep::ReservationReleased);

        let (sent, replied, dropped) = self.inner.stats.snapshot();
        let all_clean = gate_closed
            && endpoint_released
            && reservation_released
            && associations_removed == associations_before
            && dispatcher_task == TaskOutcome::NormalExited;
        Ok(UdpOwnerShutdown {
            associations_before,
            associations_removed,
            gate_closed,
            dispatcher_task,
            endpoint_released,
            reservation_released,
            release_order,
            all_clean,
            sent_datagrams: sent,
            replied_datagrams: replied,
            dropped_datagrams: dropped,
        })
    }
}

impl From<(u64, u64, u64)> for UdpOwnerStats {
    fn from((sent, replied, dropped): (u64, u64, u64)) -> Self {
        Self {
            sent_datagrams: AtomicU64::new(sent),
            replied_datagrams: AtomicU64::new(replied),
            dropped_datagrams: AtomicU64::new(dropped),
        }
    }
}

/// Send side of one UDP association: cloneable and send-only. It carries the
/// same owner/client-IP/local-port identity as [`InternalUdpOwnerHandle`] but
/// not the reply receiver, so a receiver task and the caller can drive one
/// association concurrently (unit44 async UDP ASSOCIATE relay).
#[derive(Clone)]
pub struct InternalUdpOwnerSender {
    inner: Arc<UdpOwnerInner>,
    local_port: u16,
    generation: u64,
}

impl InternalUdpOwnerSender {
    /// Send one payload to this association's fixed destination from the
    /// owner's client IP/local port. Same payload bound and failure behavior
    /// as [`InternalUdpOwnerHandle::send`].
    pub async fn send(&self, payload: impl Into<Vec<u8>>) -> Result<(), String> {
        send_payload(&self.inner, self.local_port, self.generation, payload).await
    }

    /// Local port of this association (its identity in the owner map).
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

/// Receive side of one UDP association: owns the reply channel and the
/// association removal contract (shutdown or drop removes it exactly once).
pub struct InternalUdpOwnerReceiver {
    inner: Arc<UdpOwnerInner>,
    local_port: u16,
    generation: u64,
    reply_rx: mpsc::Receiver<Vec<u8>>,
    shut_down: bool,
}

impl InternalUdpOwnerReceiver {
    /// Receive one reply payload, or `None` when the association/owner is
    /// closed or the reply channel ended.
    pub async fn recv_reply(&mut self) -> Option<Vec<u8>> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return None;
        }
        // A stale receiver must not consume/deliver a reused port's replies.
        let current = {
            let map = self
                .inner
                .associations
                .read()
                .unwrap_or_else(|e| e.into_inner());
            matches!(
                map.get(&self.local_port),
                Some(assoc) if assoc.generation == self.generation
            )
        };
        if !current {
            return None;
        }
        self.reply_rx.recv().await
    }

    /// Remove this association from the owner only. The shared
    /// reservation/registration/IPAM and other associations remain usable.
    /// Returns the association counters and whether removal happened. This
    /// removal cannot fail, so the return is the report itself (the single-handle
    /// API keeps its `Result` for compatibility).
    pub async fn shutdown(mut self) -> UdpOwnerAssocShutdown {
        self.shut_down = true;
        self.inner
            .remove_association(self.local_port, self.generation)
    }

    /// Local port of this association (its identity in the owner map).
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl Drop for InternalUdpOwnerReceiver {
    fn drop(&mut self) {
        if !self.shut_down {
            self.inner
                .remove_association(self.local_port, self.generation);
        }
    }
}

/// Shared send path for the handle and its split sender: one payload bound,
/// one owner/association check.
async fn send_payload(
    inner: &UdpOwnerInner,
    local_port: u16,
    generation: u64,
    payload: impl Into<Vec<u8>>,
) -> Result<(), String> {
    let payload = payload.into();
    if payload.len() > MAX_UDP_PAYLOAD {
        return Err(format!(
            "udp payload exceeds {MAX_UDP_PAYLOAD} bytes (endpoint MRU {ENDPOINT_MRU})"
        ));
    }
    inner.send_association(local_port, generation, &payload)
}

/// Handle to one association owned by an [`InternalUdpOwner`].
///
/// The handle is the single ownership/termination handle for that association:
/// [`Self::shutdown`] removes it from the owner without touching the shared
/// reservation/registration or other associations. Dropping the handle without
/// an explicit shutdown also removes it (best-effort resource cleanup).
/// Callers that need to send and receive concurrently (one task per direction)
/// use [`InternalUdpOwnerSender`] + [`InternalUdpOwnerReceiver`] from
/// `attach_udp_split_to_inner`/`InternalCommonOwner::attach_udp_split` instead.
pub struct InternalUdpOwnerHandle {
    inner: Arc<UdpOwnerInner>,
    local_port: u16,
    generation: u64,
    reply_rx: mpsc::Receiver<Vec<u8>>,
    shut_down: bool,
}

impl InternalUdpOwnerHandle {
    /// Send one payload to this association's fixed destination from the
    /// owner's client IP/local port. Rejects payloads larger than
    /// [`MAX_UDP_PAYLOAD`] before any queueing/builder cast. Returns an error
    /// if the owner/association is closed or the association is gone.
    pub async fn send(&self, payload: impl Into<Vec<u8>>) -> Result<(), String> {
        send_payload(&self.inner, self.local_port, self.generation, payload).await
    }

    /// Per-association counters (sent/replied/dropped) for the last lookup;
    /// zeros after the association has been removed or this handle is stale.
    pub fn stats(&self) -> (u64, u64, u64) {
        let map = self
            .inner
            .associations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        match map.get(&self.local_port) {
            Some(assoc) if assoc.generation == self.generation => assoc.stats.snapshot(),
            _ => (0, 0, 0),
        }
    }

    /// Receive one reply payload, or `None` when the association/owner is
    /// closed, this handle is stale, or the reply channel ended.
    pub async fn recv_reply(&mut self) -> Option<Vec<u8>> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return None;
        }
        let current = {
            let map = self
                .inner
                .associations
                .read()
                .unwrap_or_else(|e| e.into_inner());
            matches!(
                map.get(&self.local_port),
                Some(assoc) if assoc.generation == self.generation
            )
        };
        if !current {
            return None;
        }
        self.reply_rx.recv().await
    }

    /// Remove this association from the owner only. The shared
    /// reservation/registration/IPAM and other associations remain usable.
    /// Returns the association counters and whether removal happened. A stale
    /// handle (its association was removed and the port reused) removes
    /// nothing.
    pub async fn shutdown(mut self) -> Result<UdpOwnerAssocShutdown, String> {
        self.shut_down = true;
        Ok(self
            .inner
            .remove_association(self.local_port, self.generation))
    }
}

impl Drop for InternalUdpOwnerHandle {
    fn drop(&mut self) {
        if !self.shut_down {
            self.inner
                .remove_association(self.local_port, self.generation);
        }
    }
}

impl UdpOwnerInner {
    /// Maximum concurrent associations (constructor bound), used for the
    /// pre-check in the caller's attach path so a full cap is not retried
    /// port-by-port.
    pub(crate) fn max_associations(&self) -> usize {
        self.max_associations
    }

    fn send_association(
        &self,
        local_port: u16,
        generation: u64,
        payload: &[u8],
    ) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("udp owner closed".into());
        }
        let assoc = {
            let map = self.associations.read().unwrap_or_else(|e| e.into_inner());
            let Some(assoc) = map.get(&local_port) else {
                return Err("udp association not found".into());
            };
            if assoc.generation != generation {
                // The port was reused after this handle's association was
                // removed: never route a stale send into the new association.
                return Err("udp association is stale (local port reused)".into());
            }
            if !assoc.active.load(Ordering::SeqCst) {
                return Err("udp association closed".into());
            }
            Arc::clone(assoc)
        };

        let packet = build_udp_packet(
            self.client_ip,
            local_port,
            assoc.dst_ip,
            assoc.allowed.port(),
            payload,
        );
        match self.router.route_ipv4(self.sid, &packet) {
            Route::Internal => {
                self.stats.sent_datagrams.fetch_add(1, Ordering::SeqCst);
                assoc.stats.sent_datagrams.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            Route::Dropped => {
                self.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                assoc.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            Route::GatewayLocal { .. } | Route::Vxlan { .. } | Route::External { .. } => {
                // Internal-only component: no NAT/GW/VXLAN/external fallback.
                self.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                assoc.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    fn remove_association(&self, local_port: u16, generation: u64) -> UdpOwnerAssocShutdown {
        let assoc = {
            let mut map = self.associations.write().unwrap_or_else(|e| e.into_inner());
            match map.get(&local_port) {
                Some(existing) if existing.generation == generation => map.remove(&local_port),
                _ => None,
            }
        };
        let owner_closed = self.closed.load(Ordering::SeqCst);
        match assoc {
            Some(assoc) => {
                assoc.active.store(false, Ordering::SeqCst);
                let (sent, replied, dropped) = assoc.stats.snapshot();
                UdpOwnerAssocShutdown {
                    local_port,
                    removed: true,
                    owner_closed,
                    sent_datagrams: sent,
                    replied_datagrams: replied,
                    dropped_datagrams: dropped,
                }
            }
            None => UdpOwnerAssocShutdown {
                local_port,
                removed: false,
                owner_closed,
                sent_datagrams: 0,
                replied_datagrams: 0,
                dropped_datagrams: 0,
            },
        }
    }
}

/// Create the shared UDP owner inner used by both the standalone owner and a
/// common TCP/UDP owner. The caller must have validated the allowed list and
/// max; the inner starts empty and closed=false.
pub(crate) fn new_udp_owner_inner(
    router: Arc<Router>,
    sid: u64,
    client_ip: Ipv4Addr,
    allowed: Arc<[SocketAddr]>,
    max_associations: usize,
) -> Arc<UdpOwnerInner> {
    Arc::new(UdpOwnerInner {
        router,
        sid,
        client_ip,
        allowed,
        max_associations,
        associations: RwLock::new(HashMap::new()),
        next_generation: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        stats: UdpOwnerStats::default(),
    })
}

/// Pieces returned by `insert_udp_association`: the shared inner, the
/// assigned local port, the association generation and the reply channel.
/// Both the single handle and the split sender/receiver are built from these.
type UdpAssociationParts = (Arc<UdpOwnerInner>, u16, u64, mpsc::Receiver<Vec<u8>>);

/// Create the association and return the pieces needed by either the single
/// handle or the split sender/receiver. Building both types from these pieces
/// (instead of moving out of a handle that implements `Drop`) keeps one
/// validation/insertion path and preserves the removal contract.
fn insert_udp_association(
    inner: &Arc<UdpOwnerInner>,
    destination: SocketAddr,
    local_port: u16,
) -> Result<UdpAssociationParts, String> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err("udp owner closed".into());
    }
    if local_port == 0 {
        return Err("udp association local port must be non-zero".into());
    }
    if !inner.allowed.contains(&destination) {
        return Err("udp association destination is not in the fixed allowed list".into());
    }

    let (reply_tx, reply_rx) = mpsc::channel::<Vec<u8>>(QUEUE_CAP);
    let mut map = inner
        .associations
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= inner.max_associations {
        return Err("udp association limit reached".into());
    }
    if map.contains_key(&local_port) {
        return Err("udp association local port already in use".into());
    }
    let generation = inner.next_generation.fetch_add(1, Ordering::Relaxed);
    let assoc = Arc::new(UdpAssoc {
        generation,
        allowed: destination,
        dst_ip: match destination.ip() {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => unreachable!("validated IPv4"),
        },
        reply_tx,
        stats: UdpAssocStats::default(),
        active: AtomicBool::new(true),
    });
    map.insert(local_port, assoc);

    Ok((Arc::clone(inner), local_port, generation, reply_rx))
}

/// Attach one association to an existing UDP owner inner and return the
/// single-handle form. The caller must have validated the inner/allowed/max;
/// this is the shared attach path for the standalone owner and a common
/// TCP/UDP owner. It returns the same handle type and accounting as the
/// standalone owner.
pub(crate) fn attach_udp_to_inner(
    inner: &Arc<UdpOwnerInner>,
    destination: SocketAddr,
    local_port: u16,
) -> Result<InternalUdpOwnerHandle, String> {
    let (inner, local_port, generation, reply_rx) =
        insert_udp_association(inner, destination, local_port)?;
    Ok(InternalUdpOwnerHandle {
        inner,
        local_port,
        generation,
        reply_rx,
        shut_down: false,
    })
}

/// Attach one UDP association and split it into a cloneable send-only sender
/// and a receiver that owns the reply channel (unit44: the UDP ASSOCIATE relay
/// sends and receives independently per destination).
pub(crate) fn attach_udp_split_to_inner(
    inner: &Arc<UdpOwnerInner>,
    destination: SocketAddr,
    local_port: u16,
) -> Result<(InternalUdpOwnerSender, InternalUdpOwnerReceiver), String> {
    let (inner, local_port, generation, reply_rx) =
        insert_udp_association(inner, destination, local_port)?;
    Ok((
        InternalUdpOwnerSender {
            inner: Arc::clone(&inner),
            local_port,
            generation,
        },
        InternalUdpOwnerReceiver {
            inner,
            local_port,
            generation,
            reply_rx,
            shut_down: false,
        },
    ))
}

/// Number of active UDP associations for an existing owner inner.
pub(crate) fn active_udp_associations(inner: &UdpOwnerInner) -> usize {
    inner
        .associations
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .len()
}

/// Remove all UDP associations from an existing owner inner, marking each
/// inactive. Returns the number removed. Used by a common owner shutdown.
pub(crate) fn clear_udp_associations(inner: &UdpOwnerInner) -> usize {
    let mut map = inner
        .associations
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for assoc in map.values() {
        assoc.active.store(false, Ordering::SeqCst);
    }
    let n = map.len();
    map.clear();
    n
}

pub(crate) async fn udp_owner_dispatcher(
    inner: Arc<UdpOwnerInner>,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(frame) = rx.recv().await {
        // The frame is a raw IPv4 packet delivered to the owner's single
        // client endpoint. Demux by the destination (client-local) UDP port,
        // then require the reply to come from that association's authorized
        // destination with a valid UDP checksum.
        let Some(ip_bytes) = ppp::split_ipv4(&frame).ok() else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        };
        let Ok(ip) = Ipv4Packet::new_checked(ip_bytes) else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        };
        if ip.next_header() != IpProtocol::Udp {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let Ok(udp) = UdpPacket::new_checked(ip.payload()) else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        };
        let local_port = udp.dst_port();
        let assoc = {
            let map = inner.associations.read().unwrap_or_else(|e| e.into_inner());
            map.get(&local_port).cloned()
        };
        let Some(assoc) = assoc else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        };
        if !assoc.active.load(Ordering::SeqCst) {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let Some(payload) = parse_owner_reply(&frame, inner.client_ip, assoc.allowed, local_port)
        else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            continue;
        };
        if assoc.reply_tx.try_send(payload).is_ok() {
            inner.stats.replied_datagrams.fetch_add(1, Ordering::SeqCst);
            assoc.stats.replied_datagrams.fetch_add(1, Ordering::SeqCst);
        } else {
            inner.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
            assoc.stats.dropped_datagrams.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Validate one reply frame as `expected -> client_ip:local_port` (IPv4/UDP,
/// exact addresses/ports, valid UDP checksum) and return its payload.
fn parse_owner_reply(
    frame: &[u8],
    client_ip: Ipv4Addr,
    expected: SocketAddr,
    local_port: u16,
) -> Option<Vec<u8>> {
    let ip_bytes = ppp::split_ipv4(frame).ok()?;
    let ip = Ipv4Packet::new_checked(ip_bytes).ok()?;
    if ip.next_header() != IpProtocol::Udp {
        return None;
    }
    if ip.src_addr() != expected.ip() || ip.dst_addr() != client_ip {
        return None;
    }
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    if udp.src_port() != expected.port() || udp.dst_port() != local_port {
        return None;
    }
    let src: netstack_smoltcp::smoltcp::wire::IpAddress = ip.src_addr().into();
    let dst: netstack_smoltcp::smoltcp::wire::IpAddress = ip.dst_addr().into();
    if !udp.verify_checksum(&src, &dst) {
        return None;
    }
    Some(udp.payload().to_vec())
}

/// Validate a fixed destination list against the existing trusted
/// reservation/gate/binding/policy. This is the shared check for UDP
/// associations and the SOCKS5 TCP CONNECT adapter; it does not create any
/// registration/association and never falls back to external.
pub(crate) fn validate_allowed_destinations(
    router: &Router,
    reservation: &Reservation,
    gate: &SessionGate,
    binding: &LocalBinding,
    policy: &EgressPolicy,
    allowed: &[SocketAddr],
) -> Result<(), String> {
    if !gate.tied_to_reservation(reservation) {
        return Err("udp owner gate is not tied to the reservation".into());
    }
    if binding.reservation_id != reservation.session_id()
        || binding.reservation_generation != reservation.generation()
        || binding.owner != reservation.username()
        || binding.ip != reservation.ip()
        || binding.principal != reservation.username()
    {
        return Err("udp owner binding does not match the reservation".into());
    }
    if allowed.is_empty() {
        return Err("udp owner requires at least one allowed destination".into());
    }

    let mut seen = std::collections::HashSet::with_capacity(allowed.len());
    for destination in allowed {
        if !seen.insert(*destination) {
            return Err("udp owner allowed list contains duplicates".into());
        }
        let IpAddr::V4(dst_ip) = destination.ip() else {
            return Err("udp owner destinations must be IPv4".into());
        };
        if !router.is_in_subnet(dst_ip) || dst_ip == router.server_ip() {
            return Err("udp owner destination must be a host inside the VPN subnet".into());
        }
        if dst_ip == reservation.ip() {
            return Err("udp owner destination must not be the client itself".into());
        }
        if destination.port() == 0 {
            return Err("udp owner destination port must be non-zero".into());
        }
        if !policy.is_allowed(destination.ip()) {
            return Err("udp owner destination is not allowed by the current policy".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_owner(
    router: &Router,
    reservation: &Reservation,
    gate: &SessionGate,
    binding: &LocalBinding,
    policy: &EgressPolicy,
    allowed: &[SocketAddr],
    max_associations: usize,
) -> Result<(), String> {
    validate_allowed_destinations(router, reservation, gate, binding, policy, allowed)?;
    if max_associations == 0 || max_associations > MAX_ASSOCIATIONS {
        return Err(format!(
            "udp owner max_associations must be in 1..={MAX_ASSOCIATIONS}"
        ));
    }
    Ok(())
}
