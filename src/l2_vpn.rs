//! Real wiring of one explicit L2 Ethernet port into the existing L3 Router
//! (review 8305215872 B–D).
//!
//! A single bounded actor owns one `EthPortHandle` from the L2 runtime and the
//! adapter state for that port/segment. It moves real Ethernet frames in both
//! directions: egress IPv4 packets from the router are encoded with the
//! adapter (gateway next hop + learned MAC) and handed to the port, whose L2
//! runtime/VXLAN underlay delivers them; ingress frames from the underlay are
//! decoded and, after the adapter policy, delivered to the VPN session that
//! owns the destination via the existing `Router::deliver_to_ip` (MRU/readiness
//! and IP-reuse ownership are the router's, not reimplemented here).
//!
//! ARP is used only for the on-link next hop (the gateway): the actor issues
//! one request, learns only a matching reply (pending-scoped), and holds a
//! bounded queue of packets until the binding exists. No fallback to NAT, no
//! second router/NAT/flow table, no new sockets/permissions/dependencies.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::l2_adapter::{
    build_arp_request, decode_ethernet, encode_ipv4, AdapterConfig, AdapterState, Decoded,
    EncodeError,
};
use crate::l2_runtime::{EthPortHandle, PortSendError};
use crate::router::Router;
use crate::vxlan::{build_arp_reply, parse_arp, ETHERTYPE_ARP};

const TICK: Duration = Duration::from_millis(200);
/// Re-issue the next-hop ARP after this long when still unresolved.
const ARP_RETRY: Duration = Duration::from_secs(5);
/// Hold a packet in the bounded queue at most this long while ARP resolves.
const PENDING_DEADLINE: Duration = Duration::from_secs(3);
const EGRESS_CHANNEL_CAP: usize = 64;
const MAX_PENDING: usize = 32;

/// Outcome of handing one validated IPv4 packet to the L2 port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handoff {
    /// An L2 route covers the destination and the bounded queue accepted it.
    HandedOff,
    /// No L2 route covers the destination; the caller must use its normal path.
    NotCovered,
    /// An L2 route covers the destination but the queue is full/closed.
    /// Fail closed: the caller must not fall back to NAT/VXLAN.
    Failed,
}

/// The router-side handle for one explicit L2 route. Sync by design: encoding
/// and frame enqueue happen in the actor, but the admission check (prefix
/// cover + bounded queue capacity) is synchronous and fail-closed.
pub struct L2Egress {
    tx: mpsc::Sender<Vec<u8>>,
    remote_prefix: (Ipv4Addr, u8),
}

impl L2Egress {
    pub fn new(tx: mpsc::Sender<Vec<u8>>, remote_prefix: (Ipv4Addr, u8)) -> Self {
        Self { tx, remote_prefix }
    }

    pub fn remote_prefix(&self) -> (Ipv4Addr, u8) {
        self.remote_prefix
    }

    pub fn covers(&self, dst: Ipv4Addr) -> bool {
        let (net, prefix) = self.remote_prefix;
        ip_in_subnet(dst, net, prefix)
    }

    /// Hand off `ipv4` (already routed and TTL-decremented by the Router) when
    /// `dst` is covered. Never falls back and never fabricates success.
    pub fn handoff(&self, dst: Ipv4Addr, ipv4: &[u8]) -> Handoff {
        if !self.covers(dst) {
            return Handoff::NotCovered;
        }
        if self.tx.try_send(ipv4.to_vec()).is_ok() {
            Handoff::HandedOff
        } else {
            Handoff::Failed
        }
    }
}

fn ip_in_subnet(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    if prefix > 32 {
        return false;
    }
    let mask: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(net) & mask
}

struct Pending {
    ipv4: Vec<u8>,
    deadline: Instant,
}

/// Running actor for one L2 port. Dropping it detaches the port (best effort);
/// use `shutdown` for an ordered stop and queue reclamation.
pub struct L2PortActor {
    egress: Arc<L2Egress>,
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
}

impl L2PortActor {
    pub fn spawn(
        eth: EthPortHandle,
        adapter: AdapterConfig,
        router: Arc<Router>,
    ) -> (Arc<L2Egress>, Self) {
        let (tx, rx) = mpsc::channel::<Vec<u8>>(EGRESS_CHANNEL_CAP);
        let egress = Arc::new(L2Egress::new(
            tx,
            adapter.remote_prefix.expect("routed adapter"),
        ));
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = tokio::spawn(run_driver(eth, adapter, router, rx, stop_rx));
        (
            egress.clone(),
            Self {
                egress,
                stop: stop_tx,
                handle,
            },
        )
    }

    pub fn egress(&self) -> Arc<L2Egress> {
        self.egress.clone()
    }

    /// Ordered stop: ask the driver to exit, then release the port (detach and
    /// reclaim queues). Bounded: a driver that does not finish in 5 s is
    /// aborted; the runtime port lease is then reclaimed by dropping the handle.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        if tokio::time::timeout(Duration::from_secs(5), &mut self.handle)
            .await
            .is_err()
        {
            self.handle.abort();
        }
    }
}

/// Best-effort ordered stop on drop: the driver exits and its `EthPortHandle`
/// is dropped, which detaches the port (ReleaseGuard). No async work in Drop.
impl Drop for L2PortActor {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.handle.abort();
    }
}

async fn run_driver(
    mut eth: EthPortHandle,
    adapter: AdapterConfig,
    router: Arc<Router>,
    mut rx: mpsc::Receiver<Vec<u8>>,
    mut stop: watch::Receiver<bool>,
) {
    let mut state = AdapterState::new(adapter.clone());
    let started = Instant::now();
    let mut pending: std::collections::VecDeque<Pending> = std::collections::VecDeque::new();
    let mut last_arp = started;

    loop {
        tokio::select! {
            _ = stop.changed() => {
                if *stop.borrow() {
                    break;
                }
            }
            frame = eth.recv() => match frame {
                Some(frame) => {
                    let now = started.elapsed().as_secs();
                    if let Some(reply) = ingress_action(&mut state, &router, &adapter, &frame, now)
                    {
                        let _ = eth.try_send(reply);
                    }
                }
                None => break,
            },
            packet = rx.recv() => match packet {
                Some(ipv4) => {
                    if pending.len() >= MAX_PENDING {
                        // Bounded admission: drop the oldest rather than grow
                        // without limit; the new packet still gets a slot.
                        pending.pop_front();
                    }
                    pending.push_back(Pending {
                        ipv4,
                        deadline: Instant::now() + PENDING_DEADLINE,
                    });
                    let now = Instant::now();
                    drain_pending(
                        &mut eth,
                        &mut state,
                        &mut pending,
                        &mut last_arp,
                        now,
                        started.elapsed().as_secs(),
                    );
                }
                None => break,
            },
            _ = tokio::time::sleep(TICK) => {
                let now = Instant::now();
                let secs = started.elapsed().as_secs();
                state.expire(secs);
                if state.lookup(adapter.gateway_ip, secs).is_none()
                    && now.saturating_duration_since(last_arp) >= ARP_RETRY
                {
                    last_arp = now;
                    let _ = eth.try_send(arp_request_frame(&adapter));
                }
                drain_pending(
                    &mut eth,
                    &mut state,
                    &mut pending,
                    &mut last_arp,
                    now,
                    secs,
                );
            }
        }
    }

    // Normal stop/close: release the exclusive port (detach + reclaim queues).
    // A closed port returns Closed, which is the expected end state.
    let _ = eth.release().await;
}

/// Ingress frame: deliver IPv4 to the owning VPN session, or answer an ARP
/// request for the router with a reply frame. Returns the frame to send.
fn ingress_action(
    state: &mut AdapterState,
    router: &Router,
    adapter: &AdapterConfig,
    frame: &[u8],
    now: u64,
) -> Option<Vec<u8>> {
    match decode_ethernet(state, frame, &[], now) {
        Ok(Decoded::Ipv4(packet)) => {
            let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
            // The router enforces destination ownership/readiness/MRU and IP
            // reuse; this path never guesses a session and never falls back.
            if let Err(e) = router.deliver_to_ip(dst, &packet) {
                tracing::debug!(dst = %dst, "l2_vpn: ingress delivery refused: {e}");
            }
            None
        }
        Ok(Decoded::Arp(info)) => {
            if !info.is_reply && info.accepted {
                // A request for the router is answered; the requester is not
                // learned from the request itself (adapter policy).
                return arp_reply_frame(frame, adapter);
            }
            None
        }
        Err(e) => {
            tracing::debug!(?e, "l2_vpn: dropped frame");
            None
        }
    }
}

fn arp_request_frame(adapter: &AdapterConfig) -> Vec<u8> {
    let req = build_arp_request(adapter.link_mac, adapter.router_ip, adapter.gateway_ip);
    let mut frame = Vec::with_capacity(14 + req.len());
    frame.extend_from_slice(&[0xff; 6]);
    frame.extend_from_slice(&adapter.link_mac);
    frame.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
    frame.extend_from_slice(&req);
    frame
}

/// Build the ARP reply frame for a request addressed to the router, or `None`.
fn arp_reply_frame(frame: &[u8], adapter: &AdapterConfig) -> Option<Vec<u8>> {
    if frame.len() < 14 + 28 {
        return None;
    }
    let request = parse_arp(&frame[14..]).ok()?;
    if request.opcode != 1 {
        return None;
    }
    let target_ip = Ipv4Addr::from(request.target_ip);
    if target_ip != adapter.router_ip {
        return None;
    }
    let sender_mac: [u8; 6] = frame.get(6..12)?.try_into().ok()?;
    let sender_ip = Ipv4Addr::from(request.sender_ip);
    if sender_ip == adapter.router_ip || sender_ip == adapter.router_vpn_ip {
        return None;
    }
    let reply = build_arp_reply(&request, adapter.link_mac, adapter.router_ip.octets());
    let mut out = Vec::with_capacity(14 + reply.len());
    out.extend_from_slice(&sender_mac);
    out.extend_from_slice(&adapter.link_mac);
    out.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
    out.extend_from_slice(&reply);
    Some(out)
}

fn drain_pending(
    eth: &mut EthPortHandle,
    state: &mut AdapterState,
    pending: &mut std::collections::VecDeque<Pending>,
    last_arp: &mut Instant,
    now: Instant,
    secs: u64,
) {
    while let Some(first) = pending.front() {
        if first.deadline <= now {
            pending.pop_front();
            continue;
        }
        let now_secs = secs;
        match encode_ipv4(state, &first.ipv4, &[], now_secs) {
            Ok(frame) => match eth.try_send(frame) {
                Ok(()) => {
                    pending.pop_front();
                }
                Err(PortSendError::Full(_)) | Err(PortSendError::Closed(_)) => break,
                Err(PortSendError::Oversized { .. }) => {
                    pending.pop_front();
                }
            },
            Err(EncodeError::NeighborUnknown) => {
                // Re-arm ARP when the retry window allows; the packet stays
                // queued (bounded) until its deadline.
                if now.saturating_duration_since(*last_arp) >= ARP_RETRY {
                    *last_arp = now;
                    let _ = eth.try_send(arp_request_frame(state.config()));
                }
                break;
            }
            Err(_) => {
                // Malformed/forbidden packet: drop it (fail closed) and keep
                // processing the queue.
                pending.pop_front();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_covers_only_the_routed_prefix_and_fails_closed_when_full() {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(1);
        let e = L2Egress::new(tx, ("10.20.0.0".parse().unwrap(), 16));
        assert!(e.covers("10.20.0.3".parse().unwrap()));
        assert!(!e.covers("10.21.0.3".parse().unwrap()));
        assert!(!e.covers("10.100.0.10".parse().unwrap()));
        assert!(!e.covers("10.0.0.2".parse().unwrap()));

        assert_eq!(
            e.handoff("10.20.0.3".parse().unwrap(), b"pkt"),
            Handoff::HandedOff
        );
        assert_eq!(rx.try_recv().unwrap(), b"pkt".to_vec());
        assert_eq!(
            e.handoff("10.20.0.4".parse().unwrap(), b"p2"),
            Handoff::HandedOff
        );
        // Bounded queue full: fail closed, never claim success.
        assert_eq!(
            e.handoff("10.20.0.5".parse().unwrap(), b"p3"),
            Handoff::Failed
        );
        // Outside the route is NotCovered even when the queue is full.
        assert_eq!(
            e.handoff("10.100.0.10".parse().unwrap(), b"x"),
            Handoff::NotCovered
        );
    }

    #[test]
    fn subnet_boundaries_are_inclusive() {
        assert!(ip_in_subnet(
            "10.20.0.0".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            24
        ));
        assert!(ip_in_subnet(
            "10.20.0.255".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            24
        ));
        assert!(ip_in_subnet(
            "10.20.255.255".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            16
        ));
        assert!(!ip_in_subnet(
            "10.21.0.0".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            24
        ));
        assert!(ip_in_subnet(
            "10.20.0.0".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            32
        ));
        assert!(!ip_in_subnet(
            "10.20.0.1".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            32
        ));
        assert!(!ip_in_subnet(
            "10.20.0.1".parse().unwrap(),
            "10.20.0.0".parse().unwrap(),
            33
        ));
    }
}
