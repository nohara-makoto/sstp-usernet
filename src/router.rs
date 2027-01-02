//! Virtual IPv4 router (AGENTS.md §6.1/6.2).
//!
//! Forwards validated IPv4 packets between authenticated sessions (L3), handles
//! the router's own address (ICMP Echo), and never leaks unassigned/reserved
//! addresses or (when client_to_client=false) inter-client traffic to the
//! external usernet. No Ethernet/ARP/DHCP, no kernel routing, no external
//! sockets for internal traffic.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::session::SessionGate;
use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpAddress, IpCidr, Ipv4Packet};
use tokio::sync::mpsc;

/// Maximum IPv4 packet size that can be carried in one SSTP data frame.
///
/// An SSTP data packet is a 4-byte SSTP header + a PPP frame, and a PPP frame
/// is a 2-byte Protocol Field + the IPv4 packet (AGENTS.md §5.2, MS-SSTP
/// §2.2.1). With the 12-bit SSTP length field (max 4095) this leaves
/// 4095 - 4 - 2 = 4089 bytes for the IPv4 packet. No session may send or
/// receive a larger IPv4 packet regardless of the configured MRU.
pub const SSTP_MAX_IPV4: usize = 4089;

/// Maximum ICMP errors generated per second (router-wide, RFC 1812 §4.3.2.7).
const ICMP_ERR_RATE: u32 = 10;

/// Per-session endpoint: the session id, its assigned IP, the MRU it advertised
/// (the largest IPv4 packet it can receive, already capped to
/// [`SSTP_MAX_IPV4`]), a channel to deliver outbound PPP frames to that
/// session's SSTP stream, and the entry metadata recorded at registration.
struct Endpoint {
    ip: Ipv4Addr,
    /// Descriptive registration metadata (entry kind + owning account).
    /// Not consulted by any forwarding/ownership/access decision.
    meta: EntryMeta,
    tx: mpsc::Sender<Vec<u8>>,
    /// Largest IPv4 packet this session can RECEIVE from the server (the
    /// server's confirmed per-session receive MRU). Inbound frames are
    /// validated against this, not a global value.
    inbound_mru: usize,
    /// Largest IPv4 packet this session can receive from a peer (the peer's
    /// advertised MRU). Outbound delivery is validated against this.
    recv_mru: usize,
    /// The destination session's gate. Delivery is refused once it is no longer
    /// ready (session invalidated / closing), so no new packet is enqueued.
    gate: SessionGate,
}

struct Inner {
    by_ip: BTreeMap<Ipv4Addr, u64>,
    eps: BTreeMap<u64, Endpoint>,
}

/// Fixed-window rate limiter for ICMP error generation (RFC 1812 §4.3.2.7).
#[derive(Default)]
struct IcmpErrWindow {
    start: Option<Instant>,
    count: u32,
}

/// The virtual router.
/// Shared slot for the real L2 egress (review 8305215872 B–D).
type L2EgressSlot = Arc<std::sync::Mutex<Option<Arc<crate::l2_vpn::L2Egress>>>>;

pub struct Router {
    inner: Mutex<Inner>,
    server_ip: Ipv4Addr,
    /// Virtual subnet as (network, mask); destinations inside it are internal
    /// (assigned or not) and must never be relayed externally.
    subnet: (u32, u32),
    client_to_client: bool,
    /// Explicitly allowed local TCP/UDP ports reachable via the virtual gateway.
    gateway_tcp_ports: Arc<std::collections::HashSet<u16>>,
    gateway_udp_ports: Arc<std::collections::HashSet<u16>>,
    /// The configured default receive MRU (advertised to clients that do not
    /// negotiate one). Per-session inbound validation uses each session's
    /// confirmed MRU (see [`Endpoint::inbound_mru`]); this is the fallback.
    #[allow(dead_code)]
    local_recv_mru: usize,
    /// Rate limiter for ICMP error generation (bounded per second).
    icmp_err: Mutex<IcmpErrWindow>,
    /// Explicit VXLAN routes (destination CIDRs). Empty = VXLAN disabled.
    vxlan_routes: Vec<(Ipv4Addr, u8)>,
    /// Inner MTU toward VXLAN (underlay_mtu - 50), when VXLAN is enabled.
    vxlan_inner_mtu: Option<usize>,
    /// VXLAN control link CIDR: VPN clients must never reach it (not even
    /// via NAT); destinations inside it are dropped at classification.
    vxlan_link: Option<(Ipv4Addr, u8)>,
    /// Real L2 port→Router wiring (review 8305215872 B–D); None when disabled.
    l2_egress: L2EgressSlot,
}

/// Outcome of routing one inbound PPP frame (AGENTS.md §6.2, R07a).
///
/// The three cases are deliberately distinct so that an invalid packet can
/// never fall through to the external NAT:
/// - [`Route::Internal`]: handled inside the virtual network (router itself or
///   a peer session). No external socket is created.
/// - [`Route::External`]: a **fully validated** IPv4 packet whose destination is
///   outside the virtual network. The caller must still apply `external_access`
///   and the egress ACL before relaying it.
/// - [`Route::Dropped`]: bad IPv4, bad checksum, fragment, TTL, source spoof,
///   unassigned/reserved destination, or client-to-client disabled.
#[derive(Debug)]
pub enum Route {
    Internal,
    /// Virtual-gateway-destined TCP/UDP on an explicitly allowed local port.
    /// The NAT relays it to 127.0.0.1:<port> inside the server's namespace.
    /// Carries the SAME fully-validated IPv4 packet as [`Route::External`]
    /// (PPP protocol field / AC prefix already stripped by `ppp::split`), so
    /// callers must inject `ipv4` verbatim -- never re-slice the PPP frame.
    GatewayLocal {
        port: u16,
        ipv4: Vec<u8>,
    },
    External {
        dst: Ipv4Addr,
        ipv4: Vec<u8>,
    },
    /// Destination matches an explicit VXLAN route. The packet has already
    /// had its TTL decremented by the router; the caller must still apply
    /// the egress ACL and must NOT fall back to NAT on any failure.
    Vxlan {
        dst: Ipv4Addr,
        ipv4: Vec<u8>,
    },
    Dropped,
}

/// How a registered endpoint entered the virtual network (AGENTS.md §3.1).
///
/// `Ppp` is the existing production entry; `TcpActive` names the shared
/// active-stack bridge (U3 unit 20). The enum exists so the registration
/// interface can name its entry type without further signature changes when
/// future entries (WSTP / SOCKS5 server ingress) are added. This is
/// descriptive metadata only: no routing, ownership, or access decision
/// consults it (review 8124526253 keeps all checks unchanged).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A PPP session over SSTP (the existing, unchanged production entry).
    Ppp,
    /// A shared active `TcpStack` bound to a registered endpoint (U3 unit 20,
    /// internal-only bridge).
    TcpActive,
    /// A managed active UDP ASSOCIATE endpoint (U3 unit38 memory component;
    /// no listener/socket in this unit).
    UdpActive,
}

/// Registration metadata naming the entry type and the owning account.
///
/// The owner is the already-authenticated account of the session (the
/// `users.toml` identity that reserved the IP) — the only trusted source
/// today. It is recorded for future per-entry policy and introspection; it
/// does not replace or weaken any existing gate, anti-spoof, or ACL check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryMeta {
    kind: EntryKind,
    owner: String,
}

impl EntryMeta {
    pub fn new(kind: EntryKind, owner: impl Into<String>) -> Self {
        Self {
            kind,
            owner: owner.into(),
        }
    }

    pub fn kind(&self) -> &EntryKind {
        &self.kind
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }
}

/// RAII guard that unregisters the session on drop.
pub struct Registration {
    router: Arc<Router>,
    session_id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.router.unregister(self.session_id);
    }
}

impl Router {
    pub fn new(
        server_ip: Ipv4Addr,
        subnet: Ipv4Addr,
        subnet_prefix: u8,
        client_to_client: bool,
        local_recv_mru: usize,
    ) -> Arc<Self> {
        Self::new_with_gateway(
            server_ip,
            subnet,
            subnet_prefix,
            client_to_client,
            local_recv_mru,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_gateway(
        server_ip: Ipv4Addr,
        subnet: Ipv4Addr,
        subnet_prefix: u8,
        client_to_client: bool,
        local_recv_mru: usize,
        gateway_tcp_ports: Vec<u16>,
        gateway_udp_ports: Vec<u16>,
        vxlan_routes: Vec<(Ipv4Addr, u8)>,
        vxlan_inner_mtu: Option<usize>,
        vxlan_link: Option<(Ipv4Addr, u8)>,
    ) -> Arc<Self> {
        let mask = if subnet_prefix == 0 {
            0
        } else {
            u32::MAX << (32 - subnet_prefix)
        };
        Arc::new(Self {
            inner: Mutex::new(Inner {
                by_ip: BTreeMap::new(),
                eps: BTreeMap::new(),
            }),
            server_ip,
            subnet: (u32::from(subnet) & mask, mask),
            client_to_client,
            gateway_tcp_ports: Arc::new(gateway_tcp_ports.into_iter().collect()),
            gateway_udp_ports: Arc::new(gateway_udp_ports.into_iter().collect()),
            local_recv_mru: local_recv_mru.min(SSTP_MAX_IPV4),
            icmp_err: Mutex::new(IcmpErrWindow::default()),
            vxlan_routes,
            vxlan_inner_mtu,
            vxlan_link,
            // Real L2 port→Router wiring (review 8305215872 B–D); None when
            // disabled. The mutex is only touched at startup/handoff, never
            // across an await.
            l2_egress: Self::empty_l2_egress_slot(),
        })
    }

    /// Empty egress slot (type position avoids the generic-in-expression
    /// ambiguity that a deeply nested `Arc<Mutex<Option<Arc<...>>>>` literal
    /// triggers in this expression position).
    fn empty_l2_egress_slot() -> Arc<std::sync::Mutex<Option<Arc<crate::l2_vpn::L2Egress>>>> {
        Arc::new(std::sync::Mutex::new(None))
    }

    pub fn server_ip(&self) -> Ipv4Addr {
        self.server_ip
    }

    /// Install the real L2 egress handle (startup only). When set, the router's
    /// Vxlan route for a covered destination is handed to the L2 actor instead
    /// of the VXLAN uplink; a full/closed L2 queue is `Failed` and the caller
    /// must not fall back.
    pub fn set_l2_egress(&self, egress: Arc<crate::l2_vpn::L2Egress>) {
        *self.l2_egress.lock().unwrap_or_else(|e| e.into_inner()) = Some(egress);
    }

    /// Hand a validated Vxlan-route packet to the L2 port when covered.
    /// `None` = no L2 egress configured (use the VXLAN uplink).
    pub fn handoff_l2(&self, dst: Ipv4Addr, ipv4: &[u8]) -> Option<crate::l2_vpn::Handoff> {
        let guard = self.l2_egress.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|egress| egress.handoff(dst, ipv4))
    }

    /// The virtual subnet as a smoltcp CIDR, for components that need the
    /// client's network/gateway without duplicating the address plan.
    pub fn subnet_cidr(&self) -> IpCidr {
        let (net, mask) = self.subnet;
        // The mask is a contiguous prefix mask. `trailing_zeros` is 32 - prefix,
        // so subtract it from 32; using it directly would return /8 for /24
        // and /0 for /32.
        let prefix = 32 - mask.trailing_zeros();
        let octets = Ipv4Addr::from(net).octets();
        IpCidr::new(
            IpAddress::v4(octets[0], octets[1], octets[2], octets[3]),
            prefix as u8,
        )
    }

    /// Register a session endpoint.
    ///
    /// `recv_mru` is the largest IPv4 packet this session can receive (the MRU
    /// it advertised during LCP), capped to [`SSTP_MAX_IPV4`]. Errors on
    /// duplicate IP. `meta` records which entry type owns the endpoint and
    /// which already-authenticated account it belongs to; it is metadata
    /// only and changes no existing behavior or check.
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        self: &Arc<Self>,
        sid: u64,
        ip: Ipv4Addr,
        recv_mru: usize,
        inbound_mru: usize,
        tx: mpsc::Sender<Vec<u8>>,
        gate: SessionGate,
        meta: EntryMeta,
    ) -> Result<Registration, String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.by_ip.contains_key(&ip) {
            return Err(format!("ip {ip} already registered"));
        }
        if g.eps.contains_key(&sid) {
            return Err("session id already registered".into());
        }
        g.by_ip.insert(ip, sid);
        g.eps.insert(
            sid,
            Endpoint {
                ip,
                meta,
                tx,
                recv_mru: recv_mru.min(SSTP_MAX_IPV4),
                inbound_mru: inbound_mru.min(SSTP_MAX_IPV4),
                gate,
            },
        );
        Ok(Registration {
            router: Arc::clone(self),
            session_id: sid,
        })
    }

    fn unregister(&self, sid: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.eps.remove(&sid) {
            g.by_ip.remove(&e.ip);
        }
    }

    /// IP and registration metadata currently bound to `sid`, for
    /// introspection/testing. `None` once the session is unregistered.
    pub fn entry(&self, sid: u64) -> Option<(Ipv4Addr, EntryMeta)> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.eps.get(&sid).map(|e| (e.ip, e.meta.clone()))
    }

    fn in_subnet(&self, ip: Ipv4Addr) -> bool {
        let (net, mask) = self.subnet;
        u32::from(ip) & mask == net
    }

    fn in_cidr(ip: Ipv4Addr, cidr: (Ipv4Addr, u8)) -> bool {
        let mask = if cidr.1 == 0 {
            0
        } else {
            u32::MAX << (32 - cidr.1)
        };
        u32::from(ip) & mask == u32::from(cidr.0) & mask
    }

    /// Route one raw IPv4 datagram (the general, non-PPP representation) from
    /// `from_sid`.
    ///
    /// This is the common IPv4 validation/classification core: every check
    /// (length, checksum, fragment, TTL, source anti-spoof, session gate,
    /// MRU, next-hop MTU/TTL) and the internal/gateway/VXLAN/external
    /// decision happen here. Only a packet passing all of it can be
    /// classified as [`Route::External`]; invalid packets are
    /// [`Route::Dropped`] and are never offered to the external NAT.
    fn route_ipv4_inner(&self, from_sid: u64, ip_packet: &[u8]) -> Route {
        let ip = match Ipv4Packet::new_checked(ip_packet) {
            Ok(p) => p,
            Err(_) => return Route::Dropped,
        };
        if ip.version() != 4 || ip.header_len() < 20 {
            return Route::Dropped;
        }
        if ip.total_len() as usize != ip_packet.len() {
            return Route::Dropped;
        }
        // Inbound limit + source gate: the source session must be ready and obey
        // ITS confirmed receive MRU (the server's per-session advertised MRU),
        // capped to the SSTP frame capacity. Unknown sessions are dropped.
        let (inbound_mru, src_gate_ok) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match g.eps.get(&from_sid) {
                Some(e) => (Some(e.inbound_mru), e.gate.network_ready()),
                None => (None, false),
            }
        };
        if !src_gate_ok {
            return Route::Dropped;
        }
        match inbound_mru {
            Some(m) if ip.total_len() as usize <= m => {}
            _ => return Route::Dropped,
        }
        if ip.more_frags() || ip.frag_offset() != 0 {
            return Route::Dropped;
        }
        if !ip.verify_checksum() {
            return Route::Dropped;
        }
        let hop = ip.hop_limit();
        let src = ip.src_addr();
        let dst = ip.dst_addr();
        let next_header = ip.next_header();

        // Reject unspecified / multicast / broadcast addresses outright (RFC 1812
        // §4.3.2.3/§4.3.2.8): a VPN client must use a unicast source, and
        // multicast/broadcast destinations are never relayed or forwarded.
        if is_unspecified(src) || is_multicast(src) || is_broadcast(src) {
            return Route::Dropped;
        }
        if is_unspecified(dst) || is_multicast(dst) || is_broadcast(dst) {
            return Route::Dropped;
        }

        // Source anti-spoof: must match the registering session's IP.
        let from_ip = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&from_sid).map(|e| e.ip)
        };
        match from_ip {
            Some(ip) if ip == src => {}
            _ => return Route::Dropped,
        }

        // Local router address: handle ICMP Echo Request locally, and relay
        // explicitly allowed TCP/UDP ports to 127.0.0.1 in the server namespace.
        if dst == self.server_ip {
            use netstack_smoltcp::smoltcp::wire::IpProtocol;
            if next_header == IpProtocol::Tcp || next_header == IpProtocol::Udp {
                let port = ip
                    .payload()
                    .get(2..4)
                    .map(|b| u16::from_be_bytes([b[0], b[1]]));
                let allowed = match (next_header, port) {
                    (IpProtocol::Tcp, Some(p)) => self.gateway_tcp_ports.contains(&p),
                    (IpProtocol::Udp, Some(p)) => self.gateway_udp_ports.contains(&p),
                    _ => false,
                };
                if let Some(p) = port {
                    if allowed {
                        return Route::GatewayLocal {
                            port: p,
                            ipv4: ip_packet.to_vec(),
                        };
                    }
                }
                return Route::Dropped;
            }
            if next_header == IpProtocol::Icmp {
                let body = ip.payload();
                if let Ok(ic) = Icmpv4Packet::new_checked(body) {
                    if ic.msg_type() == Icmpv4Message::EchoRequest
                        && ic.msg_code() == 0
                        && ic.verify_checksum()
                    {
                        let reply = build_icmp_echo_reply(src, dst, body);
                        return match self.deliver(from_sid, &reply) {
                            Ok(()) => Route::Internal,
                            Err(_) => Route::Dropped,
                        };
                    }
                }
            }
            return Route::Dropped;
        }

        // Inter-client forwarding (only for registered peers).
        let target = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.by_ip.get(&dst).copied()
        };
        if let Some(t) = target {
            if !self.client_to_client {
                return Route::Dropped;
            }
            // The destination session must still be valid (registered AND ready)
            // before any forwarding decision or ICMP error about the next hop.
            // A vanished registration must NOT be treated as MRU=0 (which would
            // fabricate a bogus Fragmentation Needed).
            let (dst_recv_mru, dst_ready) = {
                let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                match g.eps.get(&t) {
                    Some(e) => (e.recv_mru, e.gate.network_ready()),
                    None => return Route::Dropped,
                }
            };
            if !dst_ready {
                return Route::Dropped;
            }
            // Forwarding hop: TTL is decremented here. A packet that would
            // expire at this hop yields an ICMP Time Exceeded to the source.
            if hop <= 1 {
                return self.send_icmp_error(
                    from_sid,
                    src,
                    Icmpv4Message::TimeExceeded,
                    0,
                    None,
                    ip_packet,
                );
            }
            // Next-hop MTU is what the destination session can receive (its
            // advertised/ confirmed receive MRU) — a known value, not a guess.
            if ip_packet.len() > dst_recv_mru {
                if ip.dont_frag() {
                    // DF set and larger than the next-hop MTU: ICMP
                    // Destination Unreachable / Fragmentation Needed (RFC 792,
                    // 1191) with the next-hop MTU.
                    return self.send_icmp_error(
                        from_sid,
                        src,
                        Icmpv4Message::DstUnreachable,
                        4, // Fragmentation Needed
                        Some(dst_recv_mru as u16),
                        ip_packet,
                    );
                }
                // No DF but we do not fragment: drop.
                return Route::Dropped;
            }
            let mut out = ip_packet.to_vec();
            {
                let mut p = Ipv4Packet::new_unchecked(&mut out);
                p.set_hop_limit(hop - 1);
                p.set_checksum(0);
                p.fill_checksum();
            }
            return match self.deliver(t, &out) {
                Ok(()) => Route::Internal,
                Err(_) => Route::Dropped,
            };
        }

        // Inside the virtual subnet but not the router and not a registered
        // peer: unassigned/reserved address. Never leak it externally.
        if self.in_subnet(dst) {
            return Route::Dropped;
        }

        // The VXLAN control link is never a VPN destination (not even via
        // NAT or an explicit allow_cidr): control-plane isolation.
        if let Some(link) = self.vxlan_link {
            if Self::in_cidr(dst, link) {
                return Route::Dropped;
            }
        }

        // Explicit VXLAN routes take precedence over NAT classification:
        // a VXLAN-routed packet that fails VXLAN-side checks is dropped
        // here and must never fall back to the NAT (AGENTS.md §15.3).
        if self.vxlan_routes.iter().any(|r| Self::in_cidr(dst, *r)) {
            if hop <= 1 {
                return self.send_icmp_error(
                    from_sid,
                    src,
                    Icmpv4Message::TimeExceeded,
                    0,
                    None,
                    ip_packet,
                );
            }
            if let Some(mtu) = self.vxlan_inner_mtu {
                if ip_packet.len() > mtu {
                    if ip.dont_frag() {
                        return self.send_icmp_error(
                            from_sid,
                            src,
                            Icmpv4Message::DstUnreachable,
                            4,
                            Some(mtu as u16),
                            ip_packet,
                        );
                    }
                    return Route::Dropped;
                }
            }
            let mut out = ip_packet.to_vec();
            {
                let mut p = Ipv4Packet::new_unchecked(&mut out);
                p.set_hop_limit(hop - 1);
                p.set_checksum(0);
                p.fill_checksum();
            }
            return Route::Vxlan { dst, ipv4: out };
        }

        // Validated external destination.
        Route::External {
            dst,
            ipv4: ip_packet.to_vec(),
        }
    }

    /// Route one PPP frame (must carry IPv4) from `from_sid`.
    ///
    /// The PPP entry splits the frame (including the optional Address/Control
    /// `0xFF 0x03` prefix that real peers send when ACFC has not been
    /// negotiated) and hands the raw IPv4 datagram to
    /// [`Self::route_ipv4_inner`]; it adds no validation of its own. Only a
    /// packet passing the common core can be classified as
    /// [`Route::External`]; invalid packets are [`Route::Dropped`] and are
    /// never offered to the external NAT.
    pub fn route(&self, from_sid: u64, frame: &[u8]) -> Route {
        // PPP protocol must be IPv4 (0x0021). split_ipv4() delegates to
        // split(), which also skips the optional Address/Control (0xFF 0x03)
        // prefix that real peers send when ACFC has not been negotiated;
        // reading the first two bytes directly dropped all such IPv4 packets
        // (found by Phase 5 sstpc+pppd integration).
        let ip_packet = match crate::ppp::split_ipv4(frame) {
            Ok(v) => v,
            Err(_) => return Route::Dropped,
        };
        self.route_ipv4_inner(from_sid, ip_packet)
    }

    /// Route one raw IPv4 datagram (the general, non-PPP representation) from
    /// `from_sid`.
    ///
    /// This is the general raw-IPv4 entry for non-PPP data-plane callers. It
    /// delegates directly to the common core
    /// [`Self::route_ipv4_inner`] (no PPP re-wrap and no re-parse), so the PPP
    /// entry ([`Self::route`]) and this entry share one IPv4
    /// validation/classification path: same checks (length, checksum,
    /// fragment, TTL, source anti-spoof, gates), same [`Route`] outcomes, and
    /// the same delivery channels. No new validation, bypass, or
    /// classification is introduced here. The production SSTP IPv4 entry in
    /// `serve::run_session` calls this entry with the already-split payload.
    pub fn route_ipv4(&self, from_sid: u64, ip_packet: &[u8]) -> Route {
        self.route_ipv4_inner(from_sid, ip_packet)
    }

    /// Session ID currently registered for `ip`, if any (VXLAN ingress
    /// reverse-flow validation).
    pub fn lookup_sid(&self, ip: Ipv4Addr) -> Option<u64> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.by_ip.get(&ip).copied()
    }

    /// Deliver an externally-originated IPv4 packet (VXLAN ingress) to the
    /// session owning `ip`, enforcing readiness/MRU via [`Self::deliver`].
    /// Returns the receiving session ID on success.
    pub fn deliver_to_ip(&self, ip: Ipv4Addr, ip_packet: &[u8]) -> Result<u64, String> {
        let sid = self.lookup_sid(ip).ok_or("no endpoint for ip")?;
        self.deliver(sid, ip_packet)?;
        Ok(sid)
    }

    /// Whether `ip` lies inside the virtual VPN subnet (any address,
    /// assigned or not; used to reject underlay spoofing of the pool).
    pub fn is_in_subnet(&self, ip: Ipv4Addr) -> bool {
        self.in_subnet(ip)
    }

    /// Deliver to a session only if it still owns `ip` at delivery time
    /// (P2a: eliminates the check-then-deliver IP-reuse race by keeping
    /// the validated sid bound to the address until enqueue).
    pub fn deliver_to_session(
        &self,
        sid: u64,
        ip: Ipv4Addr,
        ip_packet: &[u8],
    ) -> Result<(), String> {
        let bound = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&sid).map(|e| e.ip)
        };
        if bound != Some(ip) {
            return Err("session no longer owns destination ip".into());
        }
        self.deliver(sid, ip_packet)
    }

    /// Deliver an IPv4 packet to a session, enforcing that session's advertised
    /// receive MRU. The packet is wrapped in a PPP Protocol Field (0x0021).
    fn deliver(&self, sid: u64, ip_packet: &[u8]) -> Result<(), String> {
        let ep = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps
                .get(&sid)
                .map(|e| (e.tx.clone(), e.recv_mru, e.gate.clone()))
        };
        match ep {
            Some((tx, recv_mru, gate)) => {
                // Refuse delivery once the destination session is no longer ready
                // (invalidated / closing): no new packet is enqueued for it.
                if !gate.network_ready() {
                    return Err("destination session not ready".into());
                }
                // The destination must be able to receive this packet.
                if ip_packet.len() > recv_mru {
                    return Err("packet exceeds session recv mru".into());
                }
                // The delivery channel's frame form is built by the canonical
                // boundary builder (`ppp::build_frame`), byte-identical to the
                // previous inline 0x0021 construction it replaces (U2 unit 2
                // consolidates both directions of the boundary).
                let frame = crate::ppp::build_frame(crate::ppp::PROTO_IPV4, ip_packet);
                tx.try_send(frame).map_err(|_| "queue full".to_string())
            }
            None => Err("no endpoint".into()),
        }
    }

    /// Build and deliver an ICMP error to the source session, quoting the
    /// original packet. Never responds to an ICMP error (RFC 792/1812), and the
    /// error is subject to the source session's gate and receive MRU (via
    /// `deliver`). Returns [`Route::Internal`] when the error was delivered.
    fn send_icmp_error(
        &self,
        from_sid: u64,
        src: Ipv4Addr,
        msg_type: Icmpv4Message,
        code: u8,
        next_hop_mtu: Option<u16>,
        orig: &[u8],
    ) -> Route {
        // Suppress errors for ICMP errors and invalid ICMP (RFC 1812 §4.3.2.7).
        if should_suppress_icmp_error(orig) {
            return Route::Dropped;
        }
        // Finite rate limit on ICMP error generation.
        if !self.icmp_error_allowed() {
            return Route::Dropped;
        }
        let err = build_icmp_error_ipv4(self.server_ip, src, msg_type, code, next_hop_mtu, orig);
        match self.deliver(from_sid, &err) {
            Ok(()) => Route::Internal,
            Err(_) => Route::Dropped,
        }
    }

    /// Fixed-window rate limiter (at most [`ICMP_ERR_RATE`] errors per second).
    fn icmp_error_allowed(&self) -> bool {
        let now = Instant::now();
        let mut w = self.icmp_err.lock().unwrap_or_else(|e| e.into_inner());
        match w.start {
            Some(s) if now.duration_since(s) <= Duration::from_secs(1) => {
                if w.count >= ICMP_ERR_RATE {
                    return false;
                }
                w.count += 1;
                true
            }
            _ => {
                w.start = Some(now);
                w.count = 1;
                true
            }
        }
    }
}

fn build_icmp_echo_reply(src: Ipv4Addr, dst: Ipv4Addr, body: &[u8]) -> Vec<u8> {
    let total = 20 + body.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp);
        ip.set_src_addr(dst); // reply from router (dst of request)
        ip.set_dst_addr(src);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    buf[20..].copy_from_slice(body);
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.set_msg_type(Icmpv4Message::EchoReply);
        ic.set_checksum(0);
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

/// True if an ICMP error must NOT be generated in response to `orig`: either
/// `orig` is itself an ICMP error (Destination Unreachable, Source Quench,
/// Redirect, Time Exceeded, Parameter Problem) or it carries invalid/malformed
/// ICMP (bad checksum or unparseable). RFC 1812 §4.3.2.7.
fn should_suppress_icmp_error(orig: &[u8]) -> bool {
    if orig.len() < 20 {
        return false;
    }
    let ip = match Ipv4Packet::new_checked(orig) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if ip.next_header() != netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp {
        return false;
    }
    match Icmpv4Packet::new_checked(ip.payload()) {
        Ok(ic) => {
            let raw: u8 = ic.msg_type().into();
            matches!(raw, 3 | 4 | 5 | 11 | 12) || !ic.verify_checksum()
        }
        Err(_) => true, // malformed ICMP: suppress
    }
}

/// The unspecified address 0.0.0.0.
fn is_unspecified(ip: Ipv4Addr) -> bool {
    u32::from(ip) == 0
}

/// IPv4 multicast 224.0.0.0/4.
fn is_multicast(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    (o[0] & 0xf0) == 0xe0
}

/// The limited broadcast 255.255.255.255.
fn is_broadcast(ip: Ipv4Addr) -> bool {
    u32::from(ip) == u32::MAX
}

/// Build an ICMP error (Time Exceeded / Destination Unreachable) in an IPv4
/// packet from `src` (the router) to `dst` (the original source), quoting the
/// original IPv4 header + 8 bytes of its payload (RFC 792). For Fragmentation
/// Needed, `next_hop_mtu` is placed in the unused field (RFC 1191).
fn build_icmp_error_ipv4(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    msg_type: Icmpv4Message,
    code: u8,
    next_hop_mtu: Option<u16>,
    orig: &[u8],
) -> Vec<u8> {
    // Quote the original IP header + 8 bytes of payload, capped to the packet.
    let ihl = ((orig.first().copied().unwrap_or(0) & 0x0f) as usize) * 4;
    let quote_len = orig.len().min(ihl.saturating_add(8));
    let icmp_len = 8 + quote_len;
    let total = 20 + icmp_len;
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    // ICMP header: type, code, checksum(0), unused(4) = [0,0,mtu_hi,mtu_lo].
    let mtu = next_hop_mtu.unwrap_or(0);
    let t: u8 = msg_type.into();
    buf[20] = t;
    buf[21] = code;
    buf[24] = 0;
    buf[25] = 0;
    buf[26] = (mtu >> 8) as u8;
    buf[27] = (mtu & 0xff) as u8;
    buf[28..28 + quote_len].copy_from_slice(&orig[..quote_len]);
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use netstack_smoltcp::smoltcp::wire::IpAddress;
    use std::net::Ipv4Addr;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    const SERVER: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);
    const SUBNET: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 0);

    fn router(client_to_client: bool) -> Arc<Router> {
        Router::new(SERVER, SUBNET, 24, client_to_client, 1400)
    }

    #[test]
    fn subnet_cidr_prefix_matches_subnet_prefix() {
        // Regression: subnet_cidr() used mask.trailing_zeros(), which is
        // 32 - prefix, so /24 reported /8 and /32 reported /0.
        for (prefix, network) in [
            (0, Ipv4Addr::new(0, 0, 0, 0)),
            (8, Ipv4Addr::new(10, 0, 0, 0)),
            (16, Ipv4Addr::new(10, 0, 0, 0)),
            (24, Ipv4Addr::new(10, 100, 0, 0)),
            (30, Ipv4Addr::new(10, 100, 0, 0)),
            (32, Ipv4Addr::new(10, 100, 0, 0)),
        ] {
            let r = Router::new_with_gateway(
                SERVER,
                network,
                prefix,
                true,
                1400,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                None,
            );
            let octets = network.octets();
            let expected = IpCidr::new(
                IpAddress::v4(octets[0], octets[1], octets[2], octets[3]),
                prefix,
            );
            assert_eq!(r.subnet_cidr(), expected, "prefix /{prefix}");
        }
    }

    /// Test registration metadata (existing PPP entry kind).
    fn meta(owner: &str) -> EntryMeta {
        EntryMeta::new(EntryKind::Ppp, owner)
    }

    fn ipv4_udp(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, payload: &[u8]) -> Vec<u8> {
        let total = 20 + 8 + payload.len();
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Udp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let src_ip: IpAddress = src.into();
            let dst_ip: IpAddress = dst.into();
            let mut udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_unchecked(&mut buf[20..]);
            udp.set_src_port(1234);
            udp.set_dst_port(5678);
            udp.set_len((8 + payload.len()) as u16);
            udp.payload_mut().copy_from_slice(payload);
            udp.fill_checksum(&src_ip, &dst_ip);
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    fn ipv4_icmp_echo(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8) -> Vec<u8> {
        let total = 20 + 8;
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
            ic.set_msg_type(Icmpv4Message::EchoRequest);
            ic.set_checksum(0);
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    /// TCP header fields of an in-memory representation fixture (test
    /// helper): the explicit port/sequence/acknowledgement/flag values,
    /// bundled so the builders and assertions below stay within the
    /// project's clippy argument bound.
    #[derive(Clone, Copy)]
    struct TcpFields {
        sport: u16,
        dport: u16,
        seq: u32,
        ack: u32,
        syn: bool,
        ack_flag: bool,
    }

    /// ICMPv4 Echo fields of an in-memory representation fixture (test
    /// helper): identifier/sequence and the request/reply form.
    #[derive(Clone, Copy)]
    struct EchoFields {
        identifier: u16,
        sequence: u16,
        reply: bool,
    }

    /// Ordinary IPv4/TCP segment builder (test helper): explicit ports,
    /// sequence/acknowledgement numbers, SYN/ACK flags, a payload and
    /// computed IPv4/TCP checksums. No fixed byte strings; the caller
    /// verifies the result field by field before use.
    fn ipv4_tcp(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, f: &TcpFields, payload: &[u8]) -> Vec<u8> {
        let total = 20 + 20 + payload.len();
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let src_ip: IpAddress = src.into();
            let dst_ip: IpAddress = dst.into();
            let mut tcp = netstack_smoltcp::smoltcp::wire::TcpPacket::new_unchecked(&mut buf[20..]);
            tcp.set_src_port(f.sport);
            tcp.set_dst_port(f.dport);
            tcp.set_seq_number(netstack_smoltcp::smoltcp::wire::TcpSeqNumber(f.seq as i32));
            tcp.set_ack_number(netstack_smoltcp::smoltcp::wire::TcpSeqNumber(f.ack as i32));
            tcp.set_header_len(20);
            tcp.clear_flags();
            tcp.set_syn(f.syn);
            tcp.set_ack(f.ack_flag);
            tcp.set_window_len(65535);
            tcp.payload_mut().copy_from_slice(payload);
            tcp.fill_checksum(&src_ip, &dst_ip);
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    /// Ordinary ICMPv4 Echo (request or reply) builder (test helper):
    /// explicit identifier/sequence, a payload and computed ICMPv4/IPv4
    /// checksums. The reply form keeps the same identifier/sequence and
    /// payload with the addresses swapped by the caller's arguments.
    fn ipv4_echo(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, f: &EchoFields, payload: &[u8]) -> Vec<u8> {
        let total = 20 + 8 + payload.len();
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
            ic.set_msg_type(if f.reply {
                Icmpv4Message::EchoReply
            } else {
                Icmpv4Message::EchoRequest
            });
            ic.set_msg_code(0);
            ic.set_echo_ident(f.identifier);
            ic.set_echo_seq_no(f.sequence);
            ic.data_mut().copy_from_slice(payload);
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    /// The normal reply to `request` from `from` to `to`: the same
    /// identifier/sequence/payload with reversed addresses (a fixture
    /// endpoint decision, not router behavior — the router forwards the
    /// request and does not interpret ICMP).
    fn echo_reply_packet(request: &[u8], from: Ipv4Addr, to: Ipv4Addr, ttl: u8) -> Vec<u8> {
        let ip = Ipv4Packet::new_checked(request).expect("valid request IPv4");
        let ic = Icmpv4Packet::new_checked(ip.payload()).expect("valid request ICMPv4");
        ipv4_echo(
            from,
            to,
            ttl,
            &EchoFields {
                identifier: ic.echo_ident(),
                sequence: ic.echo_seq_no(),
                reply: true,
            },
            ic.data(),
        )
    }

    fn ppp(ip: &[u8]) -> Vec<u8> {
        crate::ppp::build_frame(crate::ppp::PROTO_IPV4, ip)
    }

    #[tokio::test]
    async fn route_ipv4_with_address_control_prefix() {
        // Real peers (pppd) prefix IPv4 with Address(0xFF)+Control(0x03) when
        // ACFC is not negotiated. The router must route it like a plain frame.
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let (txb, _rxb) = mpsc::channel(8);
        let _gb = router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 11),
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"hi",
        );
        let mut with_ac = vec![0xFFu8, 0x03];
        with_ac.extend_from_slice(&ppp(&pkt));
        assert!(matches!(router.route(1, &with_ac), Route::Internal));
        assert!(matches!(router.route(1, &ppp(&pkt)), Route::Internal));
    }

    #[tokio::test]
    async fn forward_between_sessions_with_ttl_and_checksum() {
        let router = router(true);
        let (txa, rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 11),
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let sid_a = 1u64;
        // Alice -> Bob UDP, TTL 64.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"hi",
        );
        assert!(matches!(router.route(sid_a, &ppp(&pkt)), Route::Internal));
        let out = rxb.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.src_addr(), Ipv4Addr::new(10, 100, 0, 10));
        assert_eq!(ip.dst_addr(), Ipv4Addr::new(10, 100, 0, 11));
        assert_eq!(ip.hop_limit(), 63, "TTL decremented");
        assert!(ip.verify_checksum(), "checksum updated");
        drop(rxa);
    }

    #[tokio::test]
    async fn router_local_icmp_echo() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let req = ipv4_icmp_echo(Ipv4Addr::new(10, 100, 0, 10), SERVER, 64);
        assert!(matches!(router.route(1u64, &ppp(&req)), Route::Internal));
        let out = rxa.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.src_addr(), SERVER);
        assert_eq!(ip.dst_addr(), Ipv4Addr::new(10, 100, 0, 10));
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::EchoReply);
    }

    #[tokio::test]
    async fn router_local_icmp_echo_bad_code_dropped() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let mut req = ipv4_icmp_echo(Ipv4Addr::new(10, 100, 0, 10), SERVER, 64);
        // Set a nonzero ICMP code and fix the checksum.
        {
            let mut ic = Icmpv4Packet::new_unchecked(&mut req[20..]);
            ic.set_msg_code(1);
            ic.set_checksum(0);
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut req);
            ip.fill_checksum();
        }
        assert!(matches!(router.route(1u64, &ppp(&req)), Route::Dropped));
        assert!(rxa.try_recv().is_err(), "no reply for code!=0");
    }

    #[tokio::test]
    async fn spoofed_source_rejected() {
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 11),
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // Alice sends with a spoofed source 10.100.0.99.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 99),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxb.try_recv().is_err());
    }

    #[tokio::test]
    async fn client_to_client_disabled_drops() {
        let router = router(false);
        let (txa, _rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 11),
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        // Internal dst with client_to_client disabled must be dropped, not
        // leaked to the external NAT.
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxb.try_recv().is_err());
    }

    #[tokio::test]
    async fn unassigned_dst_dropped() {
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // 10.100.0.200 is inside the virtual subnet but unassigned.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 200),
            64,
            b"x",
        );
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
    }

    #[tokio::test]
    async fn external_valid_destination_classified() {
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(8, 8, 8, 8),
            64,
            b"x",
        );
        match router.route(1u64, &ppp(&pkt)) {
            Route::External { dst, ipv4 } => {
                assert_eq!(dst, Ipv4Addr::new(8, 8, 8, 8));
                // The carried bytes are the raw IPv4 packet (no PPP proto).
                assert_eq!(ipv4, pkt);
            }
            other => panic!("expected External, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_external_packets_dropped_before_nat() {
        // R07a core: a packet that fails any IPv4 validation must be Dropped,
        // never External, so it can never reach the external NAT / OS socket.
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let ext = Ipv4Addr::new(8, 8, 8, 8);
        let src = Ipv4Addr::new(10, 100, 0, 10);

        // Bad IPv4 checksum (corrupt the header checksum field itself).
        let mut bad_sum = ipv4_udp(src, ext, 64, b"x");
        bad_sum[10] ^= 0xff; // IPv4 header checksum is at bytes [10..12]
        assert!(matches!(router.route(1u64, &ppp(&bad_sum)), Route::Dropped));

        // Fragment (more_frags set).
        let mut frag = ipv4_udp(src, ext, 64, b"x");
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut frag);
            ip.set_more_frags(true);
            ip.set_checksum(0);
            ip.fill_checksum();
        }
        assert!(matches!(router.route(1u64, &ppp(&frag)), Route::Dropped));

        // TTL = 1 to an EXTERNAL destination is relayed via the NAT (a new OS
        // socket); the original TTL is not a forwarding TTL, so no error.
        let ttl1 = ipv4_udp(src, ext, 1, b"x");
        assert!(matches!(
            router.route(1u64, &ppp(&ttl1)),
            Route::External { .. }
        ));

        // total_len mismatch (trailing garbage).
        let mut mismatch = ipv4_udp(src, ext, 64, b"x");
        mismatch.push(0u8);
        assert!(matches!(
            router.route(1u64, &ppp(&mismatch)),
            Route::Dropped
        ));

        // Non-IPv4 PPP protocol.
        let not_ip = {
            let mut f = 0x0021u16.to_be_bytes().to_vec();
            f.extend_from_slice(&ipv4_udp(src, ext, 64, b"x"));
            f[1] = 0x22; // 0x0022 != 0x0021
            f
        };
        assert!(matches!(router.route(1u64, &not_ip), Route::Dropped));
    }

    #[tokio::test]
    async fn registration_drop_unregisters_and_ip_reused() {
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let sid = 1u64;
        drop(_ga);
        // Old sid no longer routes (anti-spoof fails: unknown session).
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        assert!(matches!(router.route(sid, &ppp(&pkt)), Route::Dropped));
        // IP can be re-registered by a new session.
        let (txb, _rxb) = mpsc::channel(8);
        assert!(router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t")
            )
            .is_ok());
    }

    // U1 first unit (review 8124526253): two in-memory endpoints exchange one
    // normal IPv4 packet each way under finite deadlines; registration
    // (metadata / IP binding), the data AND destination of each delivered
    // frame, and normal release are observed separately. No abnormal or
    // spoofed inputs in this fixture.
    #[tokio::test]
    async fn entry_meta_normal_lifecycle_two_endpoints() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let a = Ipv4Addr::new(10, 100, 0, 10);
        let b = Ipv4Addr::new(10, 100, 0, 11);

        // Normal registration: each endpoint records its own entry metadata
        // (entry kind + already-authenticated owner account).
        let ga = router
            .register(
                1,
                a,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("alice"),
            )
            .unwrap();
        let gb = router
            .register(
                2,
                b,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("bob"),
            )
            .unwrap();
        let (ip1, m1) = router.entry(1).unwrap();
        assert_eq!(ip1, a);
        assert_eq!(m1, EntryMeta::new(EntryKind::Ppp, "alice"));
        assert_eq!(m1.kind(), &EntryKind::Ppp);
        assert_eq!(m1.owner(), "alice");
        let (ip2, m2) = router.entry(2).unwrap();
        assert_eq!(ip2, b);
        assert_eq!(m2.kind(), &EntryKind::Ppp);
        assert_eq!(m2.owner(), "bob");

        // Normal data exchange A -> B: data and destination of the delivered
        // PPP frame are observed separately, under a finite deadline.
        let pkt_ab = ipv4_udp(a, b, 64, b"u1-hello");
        assert!(matches!(router.route(1, &ppp(&pkt_ab)), Route::Internal));
        let out_b = tokio::time::timeout(Duration::from_secs(2), rxb.recv())
            .await
            .expect("deadline: no frame delivered to B")
            .expect("frame delivered to B");
        assert_eq!(&out_b[..2], &[0x00, 0x21], "PPP protocol field 0x0021");
        let ip = Ipv4Packet::new_checked(&out_b[2..]).unwrap();
        assert_eq!(ip.dst_addr(), b, "destination is B");
        assert_eq!(ip.src_addr(), a);
        assert!(ip.verify_checksum(), "checksum updated after TTL decrement");
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.payload(), b"u1-hello".as_slice(), "data intact");

        // Normal data exchange B -> A.
        let pkt_ba = ipv4_udp(b, a, 64, b"u1-reply");
        assert!(matches!(router.route(2, &ppp(&pkt_ba)), Route::Internal));
        let out_a = tokio::time::timeout(Duration::from_secs(2), rxa.recv())
            .await
            .expect("deadline: no frame delivered to A")
            .expect("frame delivered to A");
        let ip = Ipv4Packet::new_checked(&out_a[2..]).unwrap();
        assert_eq!(ip.dst_addr(), a, "destination is A");
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.payload(), b"u1-reply".as_slice(), "data intact");

        // Normal release of B (RAII guard drop): deregistration is observed
        // separately from the data path -- metadata and IP binding vanish.
        drop(gb);
        assert!(router.entry(2).is_none(), "B deregistered");
        assert_eq!(router.lookup_sid(b), None, "B's IP no longer bound");
        // B's address is no longer a registered destination for A.
        assert!(matches!(router.route(1, &ppp(&pkt_ab)), Route::Dropped));
        drop(ga);
        assert!(router.entry(1).is_none(), "A deregistered");
    }

    // U1 second unit (review 8124951157): the remaining normal terminal
    // lifecycle. A registered endpoint terminates normally (RAII release),
    // then a DIFFERENT normal registration reuses the same freed IP through
    // the unchanged register/unregister mechanism. The registration-table
    // state, the current receiver of normal data, the new registration's
    // metadata, and the normal release are observed separately, each under a
    // finite deadline. Normal cases only: no spoofed/abnormal input here.
    #[tokio::test]
    async fn entry_release_then_same_ip_reuse_normal_lifecycle() {
        let router = router(true);
        let x = Ipv4Addr::new(10, 100, 0, 10);
        let b = Ipv4Addr::new(10, 100, 0, 11);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, _rxb) = mpsc::channel(8);
        let (txc, mut rxc) = mpsc::channel(8);

        // Normal registrations (existing trusted-owner metadata).
        let ga = router
            .register(
                1,
                x,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("alice"),
            )
            .unwrap();
        let gb = router
            .register(
                2,
                b,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("bob"),
            )
            .unwrap();

        // Table state while A holds X: the IP is bound to session 1, and the
        // existing duplicate-IP protection refuses another registration on X
        // (normal-state observation of the unchanged mechanism, not an
        // adversarial probe).
        assert_eq!(router.lookup_sid(x), Some(1));
        assert!(router
            .register(
                3,
                x,
                1400,
                1400,
                txc.clone(),
                SessionGate::ready_for_test(),
                meta("carol")
            )
            .is_err());

        // The current receiver of normal data destined to X is A.
        let pkt_before = ipv4_udp(b, x, 64, b"u1-before");
        assert!(matches!(
            router.route(2, &ppp(&pkt_before)),
            Route::Internal
        ));
        let out = tokio::time::timeout(Duration::from_secs(2), rxa.recv())
            .await
            .expect("deadline: no frame delivered to A")
            .expect("frame delivered to A");
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.dst_addr(), x);
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.payload(), b"u1-before".as_slice(), "data intact to A");

        // Normal release of A: entry metadata and the IP binding vanish, and
        // A's delivery channel closes (its sender is dropped with the entry).
        drop(ga);
        assert!(router.entry(1).is_none(), "A deregistered");
        assert_eq!(router.lookup_sid(x), None, "X freed");
        assert!(
            tokio::time::timeout(Duration::from_secs(2), rxa.recv())
                .await
                .expect("deadline: A channel close")
                .is_none(),
            "A's channel closed after release"
        );

        // A different normal registration reuses the freed IP through the
        // unchanged register() mechanism; its own metadata is recorded.
        let gc = router
            .register(
                3,
                x,
                1400,
                1400,
                txc,
                SessionGate::ready_for_test(),
                meta("carol"),
            )
            .unwrap();
        let (ip3, m3) = router.entry(3).unwrap();
        assert_eq!(ip3, x, "freed IP reused by the new registration");
        assert_eq!(m3.kind(), &EntryKind::Ppp);
        assert_eq!(m3.owner(), "carol");
        assert_eq!(router.lookup_sid(x), Some(3));

        // The current receiver of the SAME destination X is now C (the new
        // owner), not the released A (whose channel is closed above).
        let pkt_after = ipv4_udp(b, x, 64, b"u1-after");
        assert!(matches!(router.route(2, &ppp(&pkt_after)), Route::Internal));
        let out = tokio::time::timeout(Duration::from_secs(2), rxc.recv())
            .await
            .expect("deadline: no frame delivered to C")
            .expect("frame delivered to C");
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.dst_addr(), x);
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.payload(), b"u1-after".as_slice(), "data intact to C");

        // Normal release of C and B closes the lifecycle; the table is empty.
        drop(gc);
        drop(gb);
        assert!(router.entry(3).is_none(), "C deregistered");
        assert!(router.entry(2).is_none(), "B deregistered");
        assert_eq!(router.lookup_sid(x), None);
        assert_eq!(router.lookup_sid(b), None);
    }

    // U2 second unit (review 8126954446): the general (raw IPv4)
    // representation and the PPP frame representation converge on the same
    // internal data contract — identical validation path, identical Route
    // outcomes, identical delivery-channel frames. Normal fixed data,
    // in-memory endpoints, finite deadlines; byte completeness and normal
    // termination only. No abnormal or spoofed inputs in these fixtures.
    #[tokio::test]
    async fn u2_general_ipv4_entry_same_contract_as_ppp_form() {
        let (router, mut rxa, mut rxb, _ga, _gb) = router_ab();
        let pkt = ipv4_udp(A, B, 64, b"u2-same-contract");

        // PPP representation (the existing, unchanged production entry).
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        let via_ppp = tokio::time::timeout(Duration::from_secs(2), rxb.recv())
            .await
            .expect("deadline: no frame delivered to B")
            .expect("frame delivered to B");

        // General (raw IPv4) representation through the new entry.
        assert!(matches!(router.route_ipv4(1u64, &pkt), Route::Internal));
        let via_raw = tokio::time::timeout(Duration::from_secs(2), rxb.recv())
            .await
            .expect("deadline: no frame delivered to B")
            .expect("frame delivered to B");

        // Same internal data contract: both representations deliver
        // byte-identical frames in the same PPP frame form.
        assert_eq!(
            via_ppp, via_raw,
            "both representations deliver byte-identical frames"
        );
        assert_eq!(
            &via_raw[..2],
            &[0x00, 0x21],
            "delivery channel is PPP frame form"
        );
        let inner = crate::ppp::split_ipv4(&via_raw).unwrap();
        let ip = Ipv4Packet::new_checked(inner).unwrap();
        assert_eq!(ip.src_addr(), A);
        assert_eq!(ip.dst_addr(), B);
        assert_eq!(ip.hop_limit(), 63, "forwarding TTL decrement");
        assert!(ip.verify_checksum(), "checksum valid after decrement");
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(
            udp.payload(),
            b"u2-same-contract".as_slice(),
            "payload intact"
        );

        // Reverse direction via the general representation (bidirectional
        // normal data exchange).
        let pkt_ba = ipv4_udp(B, A, 64, b"u2-reply");
        assert!(matches!(router.route_ipv4(2u64, &pkt_ba), Route::Internal));
        let out = tokio::time::timeout(Duration::from_secs(2), rxa.recv())
            .await
            .expect("deadline: no frame delivered to A")
            .expect("frame delivered to A");
        let ip = Ipv4Packet::new_checked(crate::ppp::split_ipv4(&out).unwrap()).unwrap();
        assert_eq!(ip.dst_addr(), A);
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload()).unwrap();
        assert_eq!(udp.payload(), b"u2-reply".as_slice(), "payload intact");

        // No duplicates: both channels are drained.
        assert!(rxa.try_recv().is_err());
        assert!(rxb.try_recv().is_err());

        // The same classification contract holds for a validated external
        // destination: route() only classifies (no socket is created), and
        // both representations carry the identical raw IPv4 bytes.
        let ext = ipv4_udp(A, Ipv4Addr::new(8, 8, 8, 8), 64, b"u2-ext");
        let (dst1, ip1) = match router.route(1u64, &ppp(&ext)) {
            Route::External { dst, ipv4 } => (dst, ipv4),
            other => panic!("expected External, got {other:?}"),
        };
        let (dst2, ip2) = match router.route_ipv4(1u64, &ext) {
            Route::External { dst, ipv4 } => (dst, ipv4),
            other => panic!("expected External, got {other:?}"),
        };
        assert_eq!(dst1, dst2);
        assert_eq!(dst1, Ipv4Addr::new(8, 8, 8, 8));
        assert_eq!(ip1, ext, "PPP form carries the raw IPv4 bytes verbatim");
        assert_eq!(ip1, ip2, "both representations carry identical bytes");
    }

    // U2 next: the PPP entry's optional ACFC-prefixed form and the raw IPv4
    // entry converge on the same core — identical Route outcome, identical
    // delivered bytes (including TTL decrement/checksum), and normal release.
    // Normal in-memory fixtures only; no abnormal/spoofed input.
    #[tokio::test]
    async fn u2_ppp_acfc_and_raw_ipv4_same_contract() {
        let (router, mut rxa, mut rxb, _ga, _gb) = router_ab();
        let pkt = ipv4_udp(A, B, 64, b"u2-acfc-raw");
        let mut with_ac = vec![0xFFu8, 0x03];
        with_ac.extend_from_slice(&ppp(&pkt));

        assert!(matches!(router.route(1u64, &with_ac), Route::Internal));
        let via_ppp = tokio::time::timeout(Duration::from_secs(2), rxb.recv())
            .await
            .expect("deadline: no frame delivered to B")
            .expect("frame delivered to B");

        assert!(matches!(router.route_ipv4(1u64, &pkt), Route::Internal));
        let via_raw = tokio::time::timeout(Duration::from_secs(2), rxb.recv())
            .await
            .expect("deadline: no frame delivered to B")
            .expect("frame delivered to B");

        assert_eq!(
            via_ppp, via_raw,
            "ACFC-prefixed PPP and raw IPv4 deliver identical bytes"
        );
        assert_eq!(
            &via_raw[..2],
            &[0x00, 0x21],
            "delivery channel is PPP frame form"
        );
        let ip = Ipv4Packet::new_checked(crate::ppp::split_ipv4(&via_raw).unwrap()).unwrap();
        assert_eq!(ip.src_addr(), A);
        assert_eq!(ip.dst_addr(), B);
        assert_eq!(ip.hop_limit(), 63, "forwarding TTL decrement");
        assert!(ip.verify_checksum(), "checksum valid after decrement");

        // Reverse direction via the raw entry only; no duplicates/leaks.
        let pkt_ba = ipv4_udp(B, A, 64, b"u2-acfc-reply");
        assert!(matches!(router.route_ipv4(2u64, &pkt_ba), Route::Internal));
        let out = tokio::time::timeout(Duration::from_secs(2), rxa.recv())
            .await
            .expect("deadline: no frame delivered to A")
            .expect("frame delivered to A");
        let ip = Ipv4Packet::new_checked(crate::ppp::split_ipv4(&out).unwrap()).unwrap();
        assert_eq!(ip.dst_addr(), A);
        assert!(ip.verify_checksum());
        assert!(rxa.try_recv().is_err(), "no leftover frame on A");
        assert!(rxb.try_recv().is_err(), "no leftover frame on B");
    }

    // U2 second unit, normal termination: after both endpoints release
    // normally (RAII), neither representation routes — both entries converge
    // on the same drop contract (unknown session), with no leftover frames.
    #[tokio::test]
    async fn u2_general_ipv4_entry_normal_termination() {
        let (router, mut rxa, mut rxb, ga, gb) = router_ab();
        // Normal exchange through BOTH representations in the same session.
        let pkt = ipv4_udp(A, B, 64, b"u2-term");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        assert!(matches!(router.route_ipv4(1u64, &pkt), Route::Internal));
        assert!(rxb.recv().await.is_some(), "first frame delivered");
        assert!(rxb.recv().await.is_some(), "second frame delivered");
        assert!(rxb.try_recv().is_err(), "no third frame");

        // Normal termination: both endpoints release; bindings vanish.
        drop(ga);
        drop(gb);
        assert!(router.entry(1).is_none(), "A deregistered");
        assert!(router.entry(2).is_none(), "B deregistered");
        assert_eq!(router.lookup_sid(A), None);
        assert_eq!(router.lookup_sid(B), None);

        // Neither representation routes after normal termination.
        assert!(matches!(router.route_ipv4(1u64, &pkt), Route::Dropped));
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxa.try_recv().is_err(), "no leftover frame on A");
        assert!(rxb.try_recv().is_err(), "no leftover frame on B");
    }

    // U2 third unit (review 8133215694): the common IPv4 data
    // representation is evidenced with ordinary valid IPv4/UDP packets
    // built through the existing packet construction/parsing APIs (not
    // fixed byte strings). The PPP <-> general IPv4 boundary round-trips
    // the same bytes; both representations deliver the same header and
    // payload to two registered in-memory endpoints in both directions
    // (only TTL and the IPv4 header checksum change), every delivery is
    // consumed and checked, and normal release closes both entries with
    // no leftover frames. No abnormal/spoofed input, no new acceptance
    // path, no verification change, no network.
    #[tokio::test]
    async fn u2_common_ipv4_representation_valid_packet_round_trip() {
        let (router, mut rxa, mut rxb, ga, gb) = router_ab();
        let payload = b"u2-common-ipv4-valid-packet-payload";
        let reply = b"u2-common-ipv4-reply";
        let pkt_ab = valid_udp_packet(A, B, 64, payload);
        let pkt_ba = valid_udp_packet(B, A, 64, reply);

        // PPP <-> general IPv4 boundary on the same constructed bytes.
        let framed = ppp(&pkt_ab);
        assert_eq!(&framed[..2], &[0x00, 0x21], "PPP IPv4 protocol field");
        assert_eq!(
            crate::ppp::split_ipv4(&framed).unwrap(),
            pkt_ab.as_slice(),
            "boundary is byte-identical"
        );

        // A -> B through the PPP form and the general IPv4 entry.
        assert!(matches!(router.route(1, &ppp(&pkt_ab)), Route::Internal));
        let via_ppp = recv_frame(&mut rxb, "PPP form A->B").await;
        assert_forwarded_udp(&via_ppp, &pkt_ab, A, B, 63, payload);

        assert!(matches!(router.route_ipv4(1, &pkt_ab), Route::Internal));
        let via_raw = recv_frame(&mut rxb, "raw IPv4 A->B").await;
        assert_eq!(via_raw, via_ppp, "both representations byte-identical");

        // B -> A through both representations.
        assert!(matches!(router.route(2, &ppp(&pkt_ba)), Route::Internal));
        let back_ppp = recv_frame(&mut rxa, "PPP form B->A").await;
        assert_forwarded_udp(&back_ppp, &pkt_ba, B, A, 63, reply);

        assert!(matches!(router.route_ipv4(2, &pkt_ba), Route::Internal));
        let back_raw = recv_frame(&mut rxa, "raw IPv4 B->A").await;
        assert_eq!(back_raw, back_ppp, "both representations byte-identical");

        // Every delivery was consumed: no leftover or duplicate frames.
        assert!(rxa.try_recv().is_err(), "no leftover frame on A");
        assert!(rxb.try_recv().is_err(), "no leftover frame on B");

        // Normal release: both registrations drop, both entries vanish,
        // neither representation routes, and no frames appear.
        drop(ga);
        drop(gb);
        assert!(router.entry(1).is_none(), "A deregistered");
        assert!(router.entry(2).is_none(), "B deregistered");
        assert!(matches!(router.route(1, &ppp(&pkt_ab)), Route::Dropped));
        assert!(matches!(router.route_ipv4(1, &pkt_ab), Route::Dropped));
        assert!(rxa.try_recv().is_err(), "no frame on A after release");
        assert!(rxb.try_recv().is_err(), "no frame on B after release");
    }

    // U2 fourth unit (review 8133539586): TCP and ICMP Echo packet
    // representations through the same common IPv4 data path as the U2
    // third unit's UDP evidence, reusing that unit's construction and
    // parsing helpers and the two registered in-memory endpoints.
    // Ordinary valid packets built through the existing smoltcp wire
    // builders and field-verified before use; both directions; both the
    // PPP and the general IPv4 representations; every delivery consumed;
    // normal release. No new acceptance path, no verification change, no
    // network, no connector: packet-level representation only.
    #[tokio::test]
    async fn u2_common_ipv4_representation_tcp_and_echo_round_trip() {
        let (router, mut rxa, mut rxb, ga, gb) = router_ab();

        // --- TCP: A -> B (SYN, then a data segment), both representations
        let tcp_syn_ab = TcpFields {
            sport: 50000,
            dport: 443,
            seq: 1000,
            ack: 0,
            syn: true,
            ack_flag: false,
        };
        let tcp_data_ab = TcpFields {
            sport: 50000,
            dport: 443,
            seq: 1001,
            ack: 2001,
            syn: false,
            ack_flag: true,
        };
        let syn_ab = valid_tcp_packet(A, B, 64, &tcp_syn_ab, b"");
        let data_ab = valid_tcp_packet(A, B, 64, &tcp_data_ab, b"u2-tcp-data");

        assert!(matches!(router.route(1, &ppp(&syn_ab)), Route::Internal));
        let syn_via_ppp = recv_frame(&mut rxb, "PPP form TCP SYN A->B").await;
        assert_forwarded_tcp(&syn_via_ppp, &syn_ab, A, B, 63, &tcp_syn_ab, b"");

        assert!(matches!(router.route_ipv4(1, &syn_ab), Route::Internal));
        let syn_via_raw = recv_frame(&mut rxb, "raw IPv4 TCP SYN A->B").await;
        assert_eq!(
            syn_via_raw, syn_via_ppp,
            "both representations byte-identical"
        );

        assert!(matches!(router.route(1, &ppp(&data_ab)), Route::Internal));
        let data_via_ppp = recv_frame(&mut rxb, "PPP form TCP data A->B").await;
        assert_forwarded_tcp(
            &data_via_ppp,
            &data_ab,
            A,
            B,
            63,
            &tcp_data_ab,
            b"u2-tcp-data",
        );

        assert!(matches!(router.route_ipv4(1, &data_ab), Route::Internal));
        let data_via_raw = recv_frame(&mut rxb, "raw IPv4 TCP data A->B").await;
        assert_eq!(
            data_via_raw, data_via_ppp,
            "both representations byte-identical"
        );

        // --- TCP: B -> A through both representations
        let tcp_syn_ba = TcpFields {
            sport: 443,
            dport: 50000,
            seq: 2001,
            ack: 1001,
            syn: false,
            ack_flag: true,
        };
        let tcp_data_ba = TcpFields {
            sport: 443,
            dport: 50000,
            seq: 2002,
            ack: 2002,
            syn: false,
            ack_flag: true,
        };
        let syn_ba = valid_tcp_packet(B, A, 64, &tcp_syn_ba, b"");
        assert!(matches!(router.route(2, &ppp(&syn_ba)), Route::Internal));
        let syn_ba_ppp = recv_frame(&mut rxa, "PPP form TCP SYN B->A").await;
        assert_forwarded_tcp(&syn_ba_ppp, &syn_ba, B, A, 63, &tcp_syn_ba, b"");

        let data_ba = valid_tcp_packet(B, A, 64, &tcp_data_ba, b"u2-tcp-reply");
        assert!(matches!(router.route(2, &ppp(&data_ba)), Route::Internal));
        let data_ba_ppp = recv_frame(&mut rxa, "PPP form TCP data B->A").await;
        assert_forwarded_tcp(
            &data_ba_ppp,
            &data_ba,
            B,
            A,
            63,
            &tcp_data_ba,
            b"u2-tcp-reply",
        );

        assert!(matches!(router.route_ipv4(2, &data_ba), Route::Internal));
        let data_ba_raw = recv_frame(&mut rxa, "raw IPv4 TCP data B->A").await;
        assert_eq!(
            data_ba_raw, data_ba_ppp,
            "both representations byte-identical"
        );

        // Every delivery was consumed: no leftover or duplicate frames.
        assert!(rxa.try_recv().is_err(), "no leftover frame on A");
        assert!(rxb.try_recv().is_err(), "no leftover frame on B");

        // --- ICMP Echo: A -> B request, the fixture endpoint at B
        // synthesizes the normal reply, and the reply comes back B -> A
        let echo_req = EchoFields {
            identifier: 0x1234,
            sequence: 7,
            reply: false,
        };
        let echo_reply = EchoFields {
            identifier: 0x1234,
            sequence: 7,
            reply: true,
        };
        let echo_payload = b"u2-echo-payload";
        let req_ab = valid_echo_packet(A, B, 64, &echo_req, echo_payload);
        assert!(matches!(router.route(1, &ppp(&req_ab)), Route::Internal));
        let req_via_ppp = recv_frame(&mut rxb, "PPP form echo request A->B").await;
        assert_forwarded_echo(&req_via_ppp, &req_ab, A, B, 63, &echo_req, echo_payload);

        assert!(matches!(router.route_ipv4(1, &req_ab), Route::Internal));
        let req_via_raw = recv_frame(&mut rxb, "raw IPv4 echo request A->B").await;
        assert_eq!(
            req_via_raw, req_via_ppp,
            "both representations byte-identical"
        );

        // The fixture endpoint at B answers with the same
        // identifier/sequence/payload and reversed addresses, and the
        // reply returns through both representations.
        let reply_ba = echo_reply_packet(&req_ab, B, A, 64);
        assert!(matches!(router.route(2, &ppp(&reply_ba)), Route::Internal));
        let reply_via_ppp = recv_frame(&mut rxa, "PPP form echo reply B->A").await;
        assert_forwarded_echo(
            &reply_via_ppp,
            &reply_ba,
            B,
            A,
            63,
            &echo_reply,
            echo_payload,
        );

        assert!(matches!(router.route_ipv4(2, &reply_ba), Route::Internal));
        let reply_via_raw = recv_frame(&mut rxa, "raw IPv4 echo reply B->A").await;
        assert_eq!(
            reply_via_raw, reply_via_ppp,
            "both representations byte-identical"
        );

        assert!(rxa.try_recv().is_err(), "no leftover frame on A after echo");
        assert!(rxb.try_recv().is_err(), "no leftover frame on B after echo");

        // Normal release: both entries drop and neither representation
        // routes, with no frames appearing afterwards.
        drop(ga);
        drop(gb);
        assert!(router.entry(1).is_none(), "A deregistered");
        assert!(router.entry(2).is_none(), "B deregistered");
        assert!(matches!(router.route(1, &ppp(&req_ab)), Route::Dropped));
        assert!(matches!(router.route_ipv4(1, &req_ab), Route::Dropped));
        assert!(matches!(router.route(1, &ppp(&syn_ab)), Route::Dropped));
        assert!(matches!(router.route_ipv4(1, &syn_ab), Route::Dropped));
        assert!(rxa.try_recv().is_err(), "no frame on A after release");
        assert!(rxb.try_recv().is_err(), "no frame on B after release");
    }

    /// Build an ordinary valid IPv4/TCP segment with explicit fields and
    /// computed checksums, and assert it parses and verifies before it is
    /// used as evidence (no fixed byte strings).
    fn valid_tcp_packet(
        src: Ipv4Addr,
        dst: Ipv4Addr,
        ttl: u8,
        f: &TcpFields,
        payload: &[u8],
    ) -> Vec<u8> {
        let pkt = ipv4_tcp(src, dst, ttl, f, payload);
        assert_valid_ipv4_tcp(&pkt, src, dst, ttl, f, payload);
        pkt
    }

    /// Verify an IPv4/TCP segment field by field: version/IHL/total
    /// length, addresses, TTL, protocol, IPv4 checksum, TCP ports,
    /// sequence/acknowledgement numbers, SYN/ACK flags, payload identity
    /// and TCP checksum.
    fn assert_valid_ipv4_tcp(
        pkt: &[u8],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        ttl: u8,
        f: &TcpFields,
        payload: &[u8],
    ) {
        let ip = Ipv4Packet::new_checked(pkt).expect("valid IPv4 header");
        assert_eq!(ip.version(), 4);
        assert_eq!(ip.header_len(), 20);
        assert_eq!(ip.total_len() as usize, pkt.len());
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), ttl);
        assert_eq!(
            ip.next_header(),
            netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp
        );
        assert!(ip.verify_checksum(), "IPv4 header checksum valid");

        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        let tcp = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload())
            .expect("valid TCP header");
        assert_eq!(tcp.src_port(), f.sport);
        assert_eq!(tcp.dst_port(), f.dport);
        assert_eq!(tcp.seq_number().0 as u32, f.seq);
        assert_eq!(tcp.ack_number().0 as u32, f.ack);
        assert_eq!(tcp.syn(), f.syn, "SYN flag");
        assert_eq!(tcp.ack(), f.ack_flag, "ACK flag");
        assert_eq!(tcp.payload(), payload, "TCP payload identity");
        assert!(tcp.verify_checksum(&src_ip, &dst_ip), "TCP checksum valid");
    }

    /// Assert a delivered PPP/IPv4 TCP segment is the original with only
    /// TTL decremented and the IPv4 header checksum recomputed: header
    /// identity (all bytes except TTL and header checksum), length,
    /// addresses, ports/sequence/acknowledgement/flags/payload identity,
    /// and valid TCP checksum after forwarding.
    fn assert_forwarded_tcp(
        frame: &[u8],
        original: &[u8],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        expected_ttl: u8,
        f: &TcpFields,
        payload: &[u8],
    ) {
        assert_eq!(&frame[..2], &[0x00, 0x21], "PPP IPv4 protocol field");
        let inner = crate::ppp::split_ipv4(frame).expect("split IPv4");
        assert_eq!(
            inner.len(),
            original.len(),
            "forwarding does not change the length"
        );

        // Header identity: everything except TTL (byte 8) and the IPv4
        // header checksum (bytes 10..12) is byte-identical.
        let mut a = original.to_vec();
        let mut b = inner.to_vec();
        for bytes in [&mut a, &mut b] {
            bytes[8] = 0;
            bytes[10..12].fill(0);
        }
        assert_eq!(a, b, "IPv4 header identical except TTL and header checksum");

        let ip = Ipv4Packet::new_checked(inner).expect("parsed forwarded IPv4");
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), expected_ttl);
        assert!(ip.verify_checksum(), "forwarded IPv4 checksum valid");

        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        let tcp = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload())
            .expect("parsed forwarded TCP");
        assert_eq!(tcp.src_port(), f.sport);
        assert_eq!(tcp.dst_port(), f.dport);
        assert_eq!(tcp.seq_number().0 as u32, f.seq);
        assert_eq!(tcp.ack_number().0 as u32, f.ack);
        assert_eq!(tcp.syn(), f.syn, "forwarded SYN flag");
        assert_eq!(tcp.ack(), f.ack_flag, "forwarded ACK flag");
        assert_eq!(
            tcp.payload(),
            payload,
            "forwarded TCP payload byte-identical"
        );
        assert!(
            tcp.verify_checksum(&src_ip, &dst_ip),
            "forwarded TCP checksum valid"
        );
    }

    /// Build an ordinary valid ICMPv4 Echo packet (request or reply) with
    /// explicit identifier/sequence and a payload, and assert it parses
    /// and verifies before it is used as evidence.
    fn valid_echo_packet(
        src: Ipv4Addr,
        dst: Ipv4Addr,
        ttl: u8,
        f: &EchoFields,
        payload: &[u8],
    ) -> Vec<u8> {
        let pkt = ipv4_echo(src, dst, ttl, f, payload);
        assert_valid_ipv4_echo(&pkt, src, dst, ttl, f, payload);
        pkt
    }

    /// Verify an IPv4/ICMPv4 Echo packet field by field: addresses, TTL,
    /// protocol, IPv4 checksum, message type/code, identifier, sequence,
    /// payload identity and ICMPv4 checksum.
    fn assert_valid_ipv4_echo(
        pkt: &[u8],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        ttl: u8,
        f: &EchoFields,
        payload: &[u8],
    ) {
        let ip = Ipv4Packet::new_checked(pkt).expect("valid IPv4 header");
        assert_eq!(ip.version(), 4);
        assert_eq!(ip.header_len(), 20);
        assert_eq!(ip.total_len() as usize, pkt.len());
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), ttl);
        assert_eq!(
            ip.next_header(),
            netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp
        );
        assert!(ip.verify_checksum(), "IPv4 header checksum valid");

        let ic = Icmpv4Packet::new_checked(ip.payload()).expect("valid ICMPv4");
        assert_eq!(
            ic.msg_type(),
            if f.reply {
                Icmpv4Message::EchoReply
            } else {
                Icmpv4Message::EchoRequest
            },
            "ICMP message type"
        );
        assert_eq!(ic.msg_code(), 0, "ICMP code");
        assert_eq!(ic.echo_ident(), f.identifier, "identifier");
        assert_eq!(ic.echo_seq_no(), f.sequence, "sequence");
        assert_eq!(ic.data(), payload, "echo payload identity");
        assert!(ic.verify_checksum(), "ICMPv4 checksum valid");
    }

    /// Assert a delivered PPP/IPv4 Echo packet is the original with only
    /// TTL decremented and the IPv4 header checksum recomputed, with the
    /// message type/identifier/sequence/payload preserved.
    fn assert_forwarded_echo(
        frame: &[u8],
        original: &[u8],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        expected_ttl: u8,
        f: &EchoFields,
        payload: &[u8],
    ) {
        assert_eq!(&frame[..2], &[0x00, 0x21], "PPP IPv4 protocol field");
        let inner = crate::ppp::split_ipv4(frame).expect("split IPv4");
        assert_eq!(
            inner.len(),
            original.len(),
            "forwarding does not change the length"
        );

        let mut a = original.to_vec();
        let mut b = inner.to_vec();
        for bytes in [&mut a, &mut b] {
            bytes[8] = 0;
            bytes[10..12].fill(0);
        }
        assert_eq!(a, b, "IPv4 header identical except TTL and header checksum");

        let ip = Ipv4Packet::new_checked(inner).expect("parsed forwarded IPv4");
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), expected_ttl);
        assert!(ip.verify_checksum(), "forwarded IPv4 checksum valid");

        let ic = Icmpv4Packet::new_checked(ip.payload()).expect("parsed forwarded ICMPv4");
        assert_eq!(
            ic.msg_type(),
            if f.reply {
                Icmpv4Message::EchoReply
            } else {
                Icmpv4Message::EchoRequest
            },
            "forwarded ICMP message type"
        );
        assert_eq!(ic.msg_code(), 0, "forwarded ICMP code");
        assert_eq!(ic.echo_ident(), f.identifier, "forwarded identifier");
        assert_eq!(ic.echo_seq_no(), f.sequence, "forwarded sequence");
        assert_eq!(ic.data(), payload, "forwarded echo payload byte-identical");
        assert!(ic.verify_checksum(), "forwarded ICMPv4 checksum valid");
    }

    /// Build an ordinary valid IPv4/UDP datagram with explicit fields and
    /// computed IPv4/UDP checksums, and assert it parses and verifies
    /// before it is used as evidence (no fixed byte strings).
    fn valid_udp_packet(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, payload: &[u8]) -> Vec<u8> {
        let pkt = ipv4_udp(src, dst, ttl, payload);
        assert_valid_ipv4_udp(&pkt, src, dst, ttl, payload);
        pkt
    }

    /// Verify an IPv4/UDP datagram field by field: version/IHL/total
    /// length, addresses, TTL, protocol, IPv4 checksum, UDP length,
    /// UDP checksum and payload identity.
    fn assert_valid_ipv4_udp(pkt: &[u8], src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, payload: &[u8]) {
        let ip = Ipv4Packet::new_checked(pkt).expect("valid IPv4 header");
        assert_eq!(ip.version(), 4);
        assert_eq!(ip.header_len(), 20);
        assert_eq!(ip.total_len() as usize, pkt.len());
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), ttl);
        assert_eq!(
            ip.next_header(),
            netstack_smoltcp::smoltcp::wire::IpProtocol::Udp
        );
        assert!(ip.verify_checksum(), "IPv4 header checksum valid");

        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload())
            .expect("valid UDP header");
        assert_eq!(udp.len() as usize, 8 + payload.len());
        assert_eq!(udp.payload(), payload);
        assert!(udp.verify_checksum(&src_ip, &dst_ip), "UDP checksum valid");
    }

    /// Consume one delivered frame with a finite deadline.
    async fn recv_frame(rx: &mut mpsc::Receiver<Vec<u8>>, what: &str) -> Vec<u8> {
        match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Some(frame)) => frame,
            Ok(None) => panic!("{what}: channel closed"),
            Err(_) => panic!("{what}: deadline"),
        }
    }

    /// Assert a delivered PPP/IPv4 frame is the original datagram with
    /// only TTL decremented and the IPv4 header checksum recomputed:
    /// header identity (all bytes except TTL and header checksum), length,
    /// addresses, payload identity, and valid checksums after forwarding.
    fn assert_forwarded_udp(
        frame: &[u8],
        original: &[u8],
        src: Ipv4Addr,
        dst: Ipv4Addr,
        expected_ttl: u8,
        payload: &[u8],
    ) {
        assert_eq!(&frame[..2], &[0x00, 0x21], "PPP IPv4 protocol field");
        let inner = crate::ppp::split_ipv4(frame).expect("split IPv4");
        assert_eq!(
            inner.len(),
            original.len(),
            "forwarding does not change the length"
        );

        // Header identity: everything except TTL (byte 8) and the IPv4
        // header checksum (bytes 10..12) is byte-identical.
        let mut a = original.to_vec();
        let mut b = inner.to_vec();
        for bytes in [&mut a, &mut b] {
            bytes[8] = 0;
            bytes[10..12].fill(0);
        }
        assert_eq!(a, b, "IPv4 header identical except TTL and header checksum");

        let ip = Ipv4Packet::new_checked(inner).expect("parsed forwarded IPv4");
        assert_eq!(ip.src_addr(), src);
        assert_eq!(ip.dst_addr(), dst);
        assert_eq!(ip.hop_limit(), expected_ttl);
        assert!(ip.verify_checksum(), "forwarded IPv4 checksum valid");
        let udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(ip.payload())
            .expect("parsed forwarded UDP");
        assert_eq!(udp.payload(), payload, "payload byte-identical");
        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        assert!(
            udp.verify_checksum(&src_ip, &dst_ip),
            "forwarded UDP checksum valid"
        );
    }

    #[tokio::test]
    async fn per_session_recv_mru_forward() {
        // Alice can receive 1400, Bob only 200. A 150-byte packet fits Bob; a
        // 250-byte packet exceeds Bob's advertised MRU: not delivered; error to Alice.
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                Ipv4Addr::new(10, 100, 0, 11),
                200,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let a = Ipv4Addr::new(10, 100, 0, 10);
        let b = Ipv4Addr::new(10, 100, 0, 11);

        // 150-byte IPv4 packet (payload 122) -> forwarded.
        let small = ipv4_udp(a, b, 64, &[0u8; 122]);
        assert_eq!(small.len(), 150);
        assert!(matches!(router.route(1u64, &ppp(&small)), Route::Internal));
        assert!(rxb.try_recv().is_ok(), "small packet delivered");

        // 250-byte IPv4 packet (payload 222), DF set, exceeds Bob's MRU (200):
        // not delivered to Bob; an ICMP Frag Needed is returned to Alice.
        let big = ipv4_udp(a, b, 64, &[0u8; 222]);
        assert_eq!(big.len(), 250);
        assert!(matches!(router.route(1u64, &ppp(&big)), Route::Internal));
        assert!(rxb.try_recv().is_err(), "oversized packet not delivered");
        let out = rxa.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::DstUnreachable);
        assert_eq!(ic.msg_code(), 4);
    }

    #[tokio::test]
    async fn local_recv_mru_inbound_boundary() {
        // local receive MRU = 1400: total 1400 accepted, 1401 dropped.
        let router = Router::new(SERVER, SUBNET, 24, true, 1400);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let ext = Ipv4Addr::new(8, 8, 8, 8);
        let src = Ipv4Addr::new(10, 100, 0, 10);

        let at = ipv4_udp(src, ext, 64, &[0u8; 1400 - 28]);
        assert_eq!(at.len(), 1400);
        assert!(matches!(
            router.route(1u64, &ppp(&at)),
            Route::External { .. }
        ));

        let over = ipv4_udp(src, ext, 64, &[0u8; 1401 - 28]);
        assert_eq!(over.len(), 1401);
        assert!(matches!(router.route(1u64, &ppp(&over)), Route::Dropped));
    }

    #[tokio::test]
    async fn sstp_max_ipv4_boundary() {
        // Config MRU 4095 is capped to SSTP_MAX_IPV4 (4089): total 4089 accepted,
        // 4090 dropped (would not fit an SSTP data frame).
        let router = Router::new(SERVER, SUBNET, 24, true, 4095);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                Ipv4Addr::new(10, 100, 0, 10),
                4089,
                4089,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let ext = Ipv4Addr::new(8, 8, 8, 8);
        let src = Ipv4Addr::new(10, 100, 0, 10);

        let at = ipv4_udp(src, ext, 64, &[0u8; SSTP_MAX_IPV4 - 28]);
        assert_eq!(at.len(), SSTP_MAX_IPV4);
        assert!(matches!(
            router.route(1u64, &ppp(&at)),
            Route::External { .. }
        ));

        let over = ipv4_udp(src, ext, 64, &[0u8; SSTP_MAX_IPV4 + 1 - 28]);
        assert_eq!(over.len(), SSTP_MAX_IPV4 + 1);
        assert!(matches!(router.route(1u64, &ppp(&over)), Route::Dropped));
    }

    /// Build an IPv4/UDP packet with an explicit DF flag.
    fn ipv4_udp_df(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, df: bool, payload: &[u8]) -> Vec<u8> {
        let total = 20 + 8 + payload.len();
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Udp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(df);
        }
        {
            let src_ip: IpAddress = src.into();
            let dst_ip: IpAddress = dst.into();
            let mut udp = netstack_smoltcp::smoltcp::wire::UdpPacket::new_unchecked(&mut buf[20..]);
            udp.set_src_port(1234);
            udp.set_dst_port(5678);
            udp.set_len((8 + payload.len()) as u16);
            udp.payload_mut().copy_from_slice(payload);
            udp.fill_checksum(&src_ip, &dst_ip);
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    /// Build an IPv4/ICMP packet with an explicit type/code.
    fn ipv4_icmp_type(
        src: Ipv4Addr,
        dst: Ipv4Addr,
        ttl: u8,
        msg_type: Icmpv4Message,
        code: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let total = 20 + 8 + payload.len();
        let mut buf = vec![0u8; total];
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total as u16);
            ip.set_next_header(netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp);
            ip.set_src_addr(src);
            ip.set_dst_addr(dst);
            ip.set_hop_limit(ttl);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
            ic.set_msg_type(msg_type);
            ic.set_msg_code(code);
            ic.set_checksum(0);
            ic.data_mut().copy_from_slice(payload);
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut buf);
            ip.fill_checksum();
        }
        buf
    }

    const A: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 10);
    const B: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 11);

    /// TTL=1 on a forwarded packet yields an ICMP Time Exceeded to the source,
    /// and the packet is NOT forwarded to the destination.
    #[tokio::test]
    async fn ttl_one_forwarded_sends_time_exceeded() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp(A, B, 1, b"hi");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        // Error delivered to the source (A).
        let out = rxa.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.src_addr(), SERVER);
        assert_eq!(ip.dst_addr(), A);
        assert_eq!(
            ip.next_header(),
            netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp
        );
        assert!(ip.verify_checksum());
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::TimeExceeded);
        assert_eq!(ic.msg_code(), 0);
        assert!(ic.verify_checksum());
        // Quote = original IP header + 8 bytes.
        assert_eq!(ic.data(), &pkt[..28]);
        // Not forwarded to B.
        assert!(rxb.try_recv().is_err());
    }

    /// TTL=2 forwards normally (TTL becomes 1) with no error.
    #[tokio::test]
    async fn ttl_two_forwarded_normally() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp(A, B, 2, b"hi");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        let out = rxb.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.dst_addr(), B);
        assert_eq!(ip.hop_limit(), 1);
        assert!(ip.verify_checksum());
        // No error to A.
        assert!(rxa.try_recv().is_err());
    }

    /// A DF packet larger than the destination's next-hop MRU yields an ICMP
    /// Destination Unreachable / Fragmentation Needed with the next-hop MTU.
    #[tokio::test]
    async fn df_over_next_hop_mtu_sends_frag_needed() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                200,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // 250-byte packet, DF set, next-hop MRU 200.
        let pkt = ipv4_udp(A, B, 64, &[0u8; 222]);
        assert_eq!(pkt.len(), 250);
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        let out = rxa.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.src_addr(), SERVER);
        assert_eq!(ip.dst_addr(), A);
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::DstUnreachable);
        assert_eq!(ic.msg_code(), 4, "Fragmentation Needed");
        assert!(ic.verify_checksum());
        // Next-hop MTU is in the ICMP header's unused field (bytes [6..8]).
        let raw_icmp = ip.payload();
        let mtu = u16::from_be_bytes([raw_icmp[6], raw_icmp[7]]);
        assert_eq!(mtu, 200);
        assert!(rxb.try_recv().is_err());
    }

    /// A DF packet exactly at the next-hop MRU is forwarded.
    #[tokio::test]
    async fn df_at_next_hop_mtu_forwarded() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                200,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // 200-byte packet (payload 172), DF set, next-hop MRU 200.
        let pkt = ipv4_udp(A, B, 64, &[0u8; 172]);
        assert_eq!(pkt.len(), 200);
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Internal));
        assert!(rxb.try_recv().is_ok(), "packet at MRU forwarded");
        assert!(rxa.try_recv().is_err(), "no error at MRU boundary");
    }

    /// A non-DF packet larger than the next-hop MRU is dropped (no error, since
    /// we do not fragment).
    #[tokio::test]
    async fn non_df_over_mtu_dropped() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                200,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let pkt = ipv4_udp_df(A, B, 64, false, &[0u8; 222]);
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxb.try_recv().is_err());
        assert!(rxa.try_recv().is_err(), "no error for non-DF drop");
    }

    /// No ICMP error is generated in response to an ICMP error (TTL=1).
    #[tokio::test]
    async fn icmp_error_in_response_to_error_suppressed() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // A sends an ICMP Time Exceeded (an error) to B with TTL=1.
        let pkt = ipv4_icmp_type(A, B, 1, Icmpv4Message::TimeExceeded, 0, b"err");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxa.try_recv().is_err(), "no error in response to an error");
        assert!(rxb.try_recv().is_err());
    }

    /// A packet from a session whose gate is no longer ready is dropped.
    #[tokio::test]
    async fn source_gate_not_ready_dropped() {
        let router = router(true);
        let (txa, _rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let ga = SessionGate::ready_for_test();
        let _ga = router
            .register(1, A, 1400, 1400, txa, ga.clone(), meta("t"))
            .unwrap();
        let _gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let mut g = ga;
        g.close();
        let pkt = ipv4_udp(A, B, 64, b"x");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxb.try_recv().is_err());
    }

    type Reg = crate::router::Registration;
    #[allow(clippy::type_complexity)]
    fn router_ab() -> (
        Arc<Router>,
        mpsc::Receiver<Vec<u8>>,
        mpsc::Receiver<Vec<u8>>,
        Reg,
        Reg,
    ) {
        let router = router(true);
        let (txa, rxa) = mpsc::channel(64);
        let (txb, rxb) = mpsc::channel(64);
        let ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        // Registrations are returned and bound by the caller (RAII): dropping
        // them unregisters the sessions.
        (router, rxa, rxb, ga, gb)
    }

    #[tokio::test]
    async fn special_source_and_dest_rejected() {
        let (router, mut rxa, mut rxb, _ga, _gb) = router_ab();
        // Multicast / broadcast / unspecified SOURCE.
        for src in [
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(255, 255, 255, 255),
            Ipv4Addr::new(0, 0, 0, 0),
        ] {
            let pkt = ipv4_udp(src, B, 64, b"x");
            assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        }
        // Multicast / broadcast DESTINATION.
        for dst in [
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(255, 255, 255, 255),
        ] {
            let pkt = ipv4_udp(A, dst, 64, b"x");
            assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        }
        assert!(rxa.try_recv().is_err());
        assert!(rxb.try_recv().is_err());
    }

    #[tokio::test]
    async fn icmp_error_rate_limited() {
        let (router, mut rxa, _rxb, _ga, _gb) = router_ab();
        let mut delivered = 0;
        let mut last = Route::Dropped;
        for _ in 0..11 {
            let pkt = ipv4_udp(A, B, 1, b"x"); // TTL 1 -> Time Exceeded
            last = router.route(1u64, &ppp(&pkt));
            while rxa.try_recv().is_ok() {
                delivered += 1;
            }
        }
        assert_eq!(delivered, 10, "at most ICMP_ERR_RATE errors per second");
        assert!(matches!(last, Route::Dropped), "11th error is rate-limited");
    }

    #[tokio::test]
    async fn dst_registration_gone_no_error() {
        let router = router(true);
        let (txa, mut rxa) = mpsc::channel(64);
        let (txb, _rxb) = mpsc::channel(64);
        let _ga = router
            .register(
                1,
                A,
                1400,
                1400,
                txa,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let gb = router
            .register(
                2,
                B,
                1400,
                1400,
                txb,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        drop(gb); // destination registration gone
                  // A -> B, TTL 1: destination no longer exists -> dropped, no error.
        let pkt = ipv4_udp(A, B, 1, b"x");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(
            rxa.try_recv().is_err(),
            "no fabricated error for a gone dst"
        );
    }

    #[tokio::test]
    async fn external_ttl_zero_and_one_relayed() {
        let (router, mut rxa, _rxb, _ga, _gb) = router_ab();
        let ext = Ipv4Addr::new(8, 8, 8, 8);
        // External NAT uses a new OS socket: the original TTL is not a forwarding
        // TTL, so TTL 0/1 external packets are relayed (no ICMP error).
        for ttl in [0u8, 1u8] {
            let pkt = ipv4_udp(A, ext, ttl, b"x");
            assert!(matches!(
                router.route(1u64, &ppp(&pkt)),
                Route::External { .. }
            ));
        }
        assert!(rxa.try_recv().is_err(), "no error for external TTL 0/1");
    }

    /// Deterministic pseudo-random fuzz of the real `Router::route` (no
    /// reimplementation). A panic fails the test with the offending input.
    #[test]
    fn fuzz_route_no_panic() {
        let router = router(true);
        let (tx, _rx) = mpsc::channel(64);
        let reg = router
            .register(
                1,
                A,
                1400,
                1400,
                tx,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let mut rng = 0x0505_0505_0505_0505u64;
        let mut next = || {
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };
        for i in 0..12_000 {
            let n = (next() as usize) % 600;
            let b: Vec<u8> = (0..n).map(|_| (next() >> 33) as u8).collect();
            let mut ppp = 0x0021u16.to_be_bytes().to_vec();
            ppp.extend_from_slice(&b);
            let r = catch_unwind(AssertUnwindSafe(|| {
                let _ = router.route(1, &ppp);
            }));
            if r.is_err() {
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                panic!("router::route panicked at iter {i}: {hex}");
            }
        }
        drop(reg);
    }

    /// Destination 0.0.0.0 (unspecified) is dropped, never relayed.
    #[tokio::test]
    async fn dst_unspecified_dropped() {
        let (router, mut rxa, mut rxb, _ga, _gb) = router_ab();
        let pkt = ipv4_udp(A, Ipv4Addr::new(0, 0, 0, 0), 64, b"x");
        assert!(matches!(router.route(1u64, &ppp(&pkt)), Route::Dropped));
        assert!(rxa.try_recv().is_err());
        assert!(rxb.try_recv().is_err());
    }

    /// Every truncation of a valid IPv4 packet must not panic.
    #[test]
    fn boundary_ipv4_truncations_no_panic() {
        let router = router(true);
        let (tx, _rx) = mpsc::channel(64);
        let _reg = router
            .register(
                1,
                A,
                1400,
                1400,
                tx,
                SessionGate::ready_for_test(),
                meta("t"),
            )
            .unwrap();
        let mut valid = [0u8; 20 + 8 + 4];
        valid[0] = 0x45;
        valid[9] = 17;
        valid[2..4].copy_from_slice(&32u16.to_be_bytes());
        valid[12..16].copy_from_slice(&[10, 100, 0, 10]);
        valid[16..20].copy_from_slice(&[8, 8, 8, 8]);
        for k in 0..=valid.len() {
            let mut ppp = 0x0021u16.to_be_bytes().to_vec();
            ppp.extend_from_slice(&valid[..k]);
            let _ = router.route(1, &ppp);
        }
    }
}
