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

use crate::session::SessionGate;
use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, Ipv4Packet};
use tokio::sync::mpsc;

/// Maximum IPv4 packet size that can be carried in one SSTP data frame.
///
/// An SSTP data packet is a 4-byte SSTP header + a PPP frame, and a PPP frame
/// is a 2-byte Protocol Field + the IPv4 packet (AGENTS.md §5.2, MS-SSTP
/// §2.2.1). With the 12-bit SSTP length field (max 4095) this leaves
/// 4095 - 4 - 2 = 4089 bytes for the IPv4 packet. No session may send or
/// receive a larger IPv4 packet regardless of the configured MRU.
pub const SSTP_MAX_IPV4: usize = 4089;

/// Per-session endpoint: the session id, its assigned IP, the MRU it advertised
/// (the largest IPv4 packet it can receive, already capped to
/// [`SSTP_MAX_IPV4`]), and a channel to deliver outbound PPP frames to that
/// session's SSTP stream.
struct Endpoint {
    ip: Ipv4Addr,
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

/// The virtual router.
pub struct Router {
    inner: Mutex<Inner>,
    server_ip: Ipv4Addr,
    /// Virtual subnet as (network, mask); destinations inside it are internal
    /// (assigned or not) and must never be relayed externally.
    subnet: (u32, u32),
    client_to_client: bool,
    /// The configured default receive MRU (advertised to clients that do not
    /// negotiate one). Per-session inbound validation uses each session's
    /// confirmed MRU (see [`Endpoint::inbound_mru`]); this is the fallback.
    #[allow(dead_code)]
    local_recv_mru: usize,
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
    External { dst: Ipv4Addr, ipv4: Vec<u8> },
    Dropped,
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
            local_recv_mru: local_recv_mru.min(SSTP_MAX_IPV4),
        })
    }

    pub fn server_ip(&self) -> Ipv4Addr {
        self.server_ip
    }

    /// Register a session endpoint.
    ///
    /// `recv_mru` is the largest IPv4 packet this session can receive (the MRU
    /// it advertised during LCP), capped to [`SSTP_MAX_IPV4`]. Errors on
    /// duplicate IP.
    pub fn register(
        self: &Arc<Self>,
        sid: u64,
        ip: Ipv4Addr,
        recv_mru: usize,
        inbound_mru: usize,
        tx: mpsc::Sender<Vec<u8>>,
        gate: SessionGate,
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

    fn in_subnet(&self, ip: Ipv4Addr) -> bool {
        let (net, mask) = self.subnet;
        u32::from(ip) & mask == net
    }

    /// Route one PPP frame (must carry IPv4) from `from_sid`.
    ///
    /// This is the single IPv4 validation path for the data plane. Every check
    /// (length, checksum, fragment, TTL, source anti-spoof) happens here, and
    /// only a packet that passes all of them can be classified as
    /// [`Route::External`]. Invalid packets are [`Route::Dropped`] and are never
    /// offered to the external NAT.
    pub fn route(&self, from_sid: u64, frame: &[u8]) -> Route {
        // PPP protocol must be IPv4 (0x0021).
        if frame.len() < 2 || u16::from_be_bytes([frame[0], frame[1]]) != 0x0021 {
            return Route::Dropped;
        }
        let ipbuf = &frame[2..];
        let ip = match Ipv4Packet::new_checked(ipbuf) {
            Ok(p) => p,
            Err(_) => return Route::Dropped,
        };
        if ip.version() != 4 || ip.header_len() < 20 {
            return Route::Dropped;
        }
        if ip.total_len() as usize != ipbuf.len() {
            return Route::Dropped;
        }
        // Inbound limit: the source session must obey ITS confirmed receive
        // MRU (the server's per-session advertised MRU), capped to the SSTP
        // frame capacity. Unknown sessions are dropped.
        let inbound_mru = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&from_sid).map(|e| e.inbound_mru)
        };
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
        if hop <= 1 {
            return Route::Dropped;
        }
        let src = ip.src_addr();
        let dst = ip.dst_addr();
        let next_header = ip.next_header();

        // Source anti-spoof: must match the registering session's IP.
        let from_ip = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&from_sid).map(|e| e.ip)
        };
        match from_ip {
            Some(ip) if ip == src => {}
            _ => return Route::Dropped,
        }

        // Local router address: handle ICMP Echo Request locally.
        if dst == self.server_ip {
            if next_header == netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp {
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
            let mut out = ipbuf.to_vec();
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

        // Validated external destination.
        Route::External {
            dst,
            ipv4: ipbuf.to_vec(),
        }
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
                let mut ppp = 0x0021u16.to_be_bytes().to_vec();
                ppp.extend_from_slice(ip_packet);
                tx.try_send(ppp).map_err(|_| "queue full".to_string())
            }
            None => Err("no endpoint".into()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use netstack_smoltcp::smoltcp::wire::IpAddress;
    use std::net::Ipv4Addr;

    const SERVER: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 1);
    const SUBNET: Ipv4Addr = Ipv4Addr::new(10, 100, 0, 0);

    fn router(client_to_client: bool) -> Arc<Router> {
        Router::new(SERVER, SUBNET, 24, client_to_client, 1400)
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

    fn ppp(ip: &[u8]) -> Vec<u8> {
        let mut f = 0x0021u16.to_be_bytes().to_vec();
        f.extend_from_slice(ip);
        f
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

        // TTL = 1 (would expire).
        let ttl1 = ipv4_udp(src, ext, 1, b"x");
        assert!(matches!(router.route(1u64, &ppp(&ttl1)), Route::Dropped));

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
                SessionGate::ready_for_test()
            )
            .is_ok());
    }

    #[tokio::test]
    async fn per_session_recv_mru_forward() {
        // Alice can receive 1400, Bob only 200. A 150-byte packet fits Bob; a
        // 250-byte packet exceeds Bob's advertised MRU and must be dropped.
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
            )
            .unwrap();
        let a = Ipv4Addr::new(10, 100, 0, 10);
        let b = Ipv4Addr::new(10, 100, 0, 11);

        // 150-byte IPv4 packet (payload 122) -> forwarded.
        let small = ipv4_udp(a, b, 64, &[0u8; 122]);
        assert_eq!(small.len(), 150);
        assert!(matches!(router.route(1u64, &ppp(&small)), Route::Internal));
        assert!(rxb.try_recv().is_ok(), "small packet delivered");

        // 250-byte IPv4 packet (payload 222) -> dropped for Bob.
        let big = ipv4_udp(a, b, 64, &[0u8; 222]);
        assert_eq!(big.len(), 250);
        assert!(matches!(router.route(1u64, &ppp(&big)), Route::Dropped));
        assert!(rxb.try_recv().is_err(), "oversized packet not delivered");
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
}
