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

use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, Ipv4Packet};
use tokio::sync::mpsc;

/// Per-session endpoint: the session id, its assigned IP, and a channel to
/// deliver outbound PPP frames to that session's SSTP stream.
struct Endpoint {
    ip: Ipv4Addr,
    tx: mpsc::Sender<Vec<u8>>,
}

struct Inner {
    by_ip: BTreeMap<Ipv4Addr, u64>,
    eps: BTreeMap<u64, Endpoint>,
}

/// The virtual router.
pub struct Router {
    inner: Mutex<Inner>,
    server_ip: Ipv4Addr,
    client_to_client: bool,
    mru: usize,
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
    pub fn new(server_ip: Ipv4Addr, client_to_client: bool, mru: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                by_ip: BTreeMap::new(),
                eps: BTreeMap::new(),
            }),
            server_ip,
            client_to_client,
            mru,
        })
    }

    pub fn server_ip(&self) -> Ipv4Addr {
        self.server_ip
    }

    /// Register a session endpoint. Errors on duplicate IP.
    pub fn register(
        self: &Arc<Self>,
        sid: u64,
        ip: Ipv4Addr,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> Result<Registration, String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.by_ip.contains_key(&ip) {
            return Err(format!("ip {ip} already registered"));
        }
        if g.eps.contains_key(&sid) {
            return Err("session id already registered".into());
        }
        g.by_ip.insert(ip, sid);
        g.eps.insert(sid, Endpoint { ip, tx });
        Ok(Registration {
            router: Arc::clone(self),
            session_id: sid,
        })
    }

    /// Whether `dst` is the router itself or a registered internal session.
    pub fn is_internal(&self, dst: Ipv4Addr) -> bool {
        if dst == self.server_ip {
            return true;
        }
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.by_ip.contains_key(&dst)
    }

    fn unregister(&self, sid: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.eps.remove(&sid) {
            g.by_ip.remove(&e.ip);
        }
    }

    /// Route one PPP frame (must carry IPv4) from `from_sid`.
    /// Returns Ok(()) if delivered/handled, Err on validation failure (dropped).
    pub fn route(&self, from_sid: u64, frame: &[u8]) -> Result<(), String> {
        // PPP protocol must be IPv4 (0x0021).
        if frame.len() < 2 || u16::from_be_bytes([frame[0], frame[1]]) != 0x0021 {
            return Err("not IPv4".into());
        }
        let ipbuf = &frame[2..];
        let ip = Ipv4Packet::new_checked(ipbuf).map_err(|_| "bad IPv4")?;
        if ip.version() != 4 || ip.header_len() < 20 {
            return Err("bad IPv4 header".into());
        }
        if ip.total_len() as usize != ipbuf.len() {
            return Err("ipv4 total_len mismatch".into());
        }
        if ip.total_len() as usize > self.mru {
            return Err("mru exceeded".into());
        }
        if ip.more_frags() || ip.frag_offset() != 0 {
            return Err("fragment dropped".into());
        }
        if !ip.verify_checksum() {
            return Err("bad checksum".into());
        }
        let hop = ip.hop_limit();
        if hop <= 1 {
            return Err("ttl expired".into());
        }
        let src = ip.src_addr();
        let dst = ip.dst_addr();

        // Source anti-spoof: must match the registering session's IP.
        let from_ip = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&from_sid).map(|e| e.ip)
        };
        match from_ip {
            Some(ip) if ip == src => {}
            _ => return Err("source spoof".into()),
        }

        // Local router address: handle ICMP Echo Request locally.
        if dst == self.server_ip {
            if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Icmp {
                let body = ip.payload();
                if let Ok(ic) = Icmpv4Packet::new_checked(body) {
                    if ic.msg_type() == Icmpv4Message::EchoRequest && ic.verify_checksum() {
                        let reply = build_icmp_echo_reply(src, dst, body);
                        return self.deliver(from_sid, &reply);
                    }
                }
            }
            return Err("local unsupported".into());
        }

        // Inter-client forwarding.
        if !self.client_to_client {
            return Err("client_to_client disabled".into());
        }
        let target = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.by_ip.get(&dst).copied()
        };
        match target {
            Some(t) => {
                let mut out = frame[2..].to_vec();
                {
                    let mut p = Ipv4Packet::new_unchecked(&mut out);
                    p.set_hop_limit(hop - 1);
                    p.set_checksum(0);
                    p.fill_checksum();
                }
                self.deliver(t, &out)
            }
            None => Err("unassigned/reserved dst".into()),
        }
    }

    fn deliver(&self, sid: u64, ip_packet: &[u8]) -> Result<(), String> {
        let tx = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.eps.get(&sid).map(|e| e.tx.clone())
        };
        match tx {
            Some(tx) => {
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
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), true, 1400);
        let (txa, rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let _gb = router
            .register(2, Ipv4Addr::new(10, 100, 0, 11), txb)
            .unwrap();
        let sid_a = 1u64;
        // Alice -> Bob UDP, TTL 64.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"hi",
        );
        router.route(sid_a, &ppp(&pkt)).unwrap();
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
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), true, 1400);
        let (txa, mut rxa) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let req = ipv4_icmp_echo(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 1),
            64,
        );
        router.route(1u64, &ppp(&req)).unwrap();
        let out = rxa.recv().await.unwrap();
        let ip = Ipv4Packet::new_checked(&out[2..]).unwrap();
        assert_eq!(ip.src_addr(), Ipv4Addr::new(10, 100, 0, 1));
        assert_eq!(ip.dst_addr(), Ipv4Addr::new(10, 100, 0, 10));
        let ic = Icmpv4Packet::new_checked(ip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::EchoReply);
    }

    #[tokio::test]
    async fn spoofed_source_rejected() {
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), true, 1400);
        let (txa, _rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let _gb = router
            .register(2, Ipv4Addr::new(10, 100, 0, 11), txb)
            .unwrap();
        // Alice sends with a spoofed source 10.100.0.99.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 99),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        assert!(router.route(1u64, &ppp(&pkt)).is_err());
        assert!(rxb.try_recv().is_err());
    }

    #[tokio::test]
    async fn client_to_client_disabled_drops() {
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), false, 1400);
        let (txa, _rxa) = mpsc::channel(8);
        let (txb, mut rxb) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let _gb = router
            .register(2, Ipv4Addr::new(10, 100, 0, 11), txb)
            .unwrap();
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        assert!(router.route(1u64, &ppp(&pkt)).is_err());
        assert!(rxb.try_recv().is_err());
    }

    #[tokio::test]
    async fn unassigned_dst_dropped() {
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), true, 1400);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 200),
            64,
            b"x",
        );
        assert!(router.route(1u64, &ppp(&pkt)).is_err());
    }

    #[tokio::test]
    async fn registration_drop_unregisters_and_ip_reused() {
        let router = Router::new(Ipv4Addr::new(10, 100, 0, 1), true, 1400);
        let (txa, _rxa) = mpsc::channel(8);
        let _ga = router
            .register(1, Ipv4Addr::new(10, 100, 0, 10), txa)
            .unwrap();
        let sid = 1u64;
        drop(_ga);
        // Old sid no longer routes.
        let pkt = ipv4_udp(
            Ipv4Addr::new(10, 100, 0, 10),
            Ipv4Addr::new(10, 100, 0, 11),
            64,
            b"x",
        );
        assert!(router.route(sid, &ppp(&pkt)).is_err());
        // IP can be re-registered by a new session.
        let (txb, _rxb) = mpsc::channel(8);
        assert!(router
            .register(2, Ipv4Addr::new(10, 100, 0, 10), txb)
            .is_ok());
    }
}
