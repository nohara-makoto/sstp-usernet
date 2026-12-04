//! Phase 1 independent PoC: user-mode NAT without TUN/TAP.
//!
//! Retires the key library risk from AGENTS.md Phase 1: prove that
//! `netstack-smoltcp` can take raw IPv4 packets (the same bytes a PPP session
//! would carry) and relay them to ordinary OS TCP/UDP sockets, and turn the
//! replies back into raw IPv4 packets — with no TUN/TAP and no kernel help.
//!
//! It also exercises the non-privileged ICMPv4 datagram socket path
//! (`socket2`), degrading gracefully where the environment forbids it.
//!
//! Development scaffolding: invoked by the `phase1-poc` subcommand and the
//! `phase1_poc` integration test.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use netstack_smoltcp::smoltcp::wire::IpAddress;

use crate::phase0::Report;

const TIMEOUT: Duration = Duration::from_secs(3);

/// Run all Phase 1 PoC checks and return the report.
pub fn run() -> Report {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let mut report = Report::default();

    let (ok, detail) = rt.block_on(udp_roundtrip());
    report.push("udp-relay", ok, detail);

    let (ok, detail) = rt.block_on(tcp_relay());
    report.push("tcp-relay", ok, detail);

    let (ok, detail) = icmp_socket();
    report.push("icmp-socket", ok, detail);

    report
}

// --- raw packet builders (smoltcp wire, checksummed) ----------------------

fn build_ipv4_udp(src: Ipv4Addr, sport: u16, dst: Ipv4Addr, dport: u16, payload: &[u8]) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, UdpPacket};
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Udp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        let mut udp = UdpPacket::new_unchecked(&mut buf[20..]);
        udp.set_src_port(sport);
        udp.set_dst_port(dport);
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

#[allow(clippy::too_many_arguments)]
fn build_ipv4_tcp(
    src: Ipv4Addr,
    sport: u16,
    dst: Ipv4Addr,
    dport: u16,
    seq: u32,
    ack: u32,
    syn: bool,
    ack_flag: bool,
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet, TcpPacket, TcpSeqNumber};
    let total = 20 + 20;
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Tcp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let src_ip: IpAddress = src.into();
        let dst_ip: IpAddress = dst.into();
        let mut tcp = TcpPacket::new_unchecked(&mut buf[20..]);
        tcp.set_src_port(sport);
        tcp.set_dst_port(dport);
        tcp.set_seq_number(TcpSeqNumber(seq as i32));
        tcp.set_ack_number(TcpSeqNumber(ack as i32));
        tcp.set_header_len(20);
        tcp.clear_flags();
        tcp.set_syn(syn);
        tcp.set_ack(ack_flag);
        tcp.set_window_len(65535);
        tcp.fill_checksum(&src_ip, &dst_ip);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

/// Parse an IPv4/TCP packet into (src_ip, sport, dst_ip, dport, seq, ack, syn, ack_flag).
#[allow(clippy::type_complexity)]
fn parse_ipv4_tcp(pkt: &[u8]) -> Option<(Ipv4Addr, u16, Ipv4Addr, u16, u32, u32, bool, bool)> {
    use netstack_smoltcp::smoltcp::wire::{Ipv4Packet, TcpPacket};
    let ip = Ipv4Packet::new_checked(pkt).ok()?;
    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
    Some((
        ip.src_addr(),
        tcp.src_port(),
        ip.dst_addr(),
        tcp.dst_port(),
        tcp.seq_number().0 as u32,
        tcp.ack_number().0 as u32,
        tcp.syn(),
        tcp.ack(),
    ))
}

fn parse_ipv4_udp(pkt: &[u8]) -> Option<(Ipv4Addr, u16, Ipv4Addr, u16, Vec<u8>)> {
    use netstack_smoltcp::smoltcp::wire::{Ipv4Packet, UdpPacket};
    let ip = Ipv4Packet::new_checked(pkt).ok()?;
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    Some((
        ip.src_addr(),
        udp.src_port(),
        ip.dst_addr(),
        udp.dst_port(),
        udp.payload().to_vec(),
    ))
}

// --- UDP relay PoC --------------------------------------------------------

/// Full request/response round trip:
/// raw IPv4/UDP in -> OS UDP echo socket -> reply -> raw IPv4/UDP out.
async fn udp_roundtrip() -> (bool, String) {
    use futures_util::{SinkExt, StreamExt};
    use netstack_smoltcp::StackBuilder;

    // OS UDP echo server (the "external" test peer).
    let os_sock = match tokio::net::UdpSocket::bind("127.0.0.1:0").await {
        Ok(s) => s,
        Err(e) => return (false, format!("bind echo server: {e}")),
    };
    let target = match os_sock.local_addr() {
        Ok(a) => a,
        Err(e) => return (false, format!("local_addr: {e}")),
    };
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = os_sock.recv_from(&mut buf).await {
            let _ = os_sock.send_to(&buf[..n], from).await;
        }
    });

    let (stack, runner, udp_socket, _tcp) = match StackBuilder::default()
        .enable_udp(true)
        .enable_tcp(false)
        .enable_icmp(false)
        .mtu(1400)
        .build()
    {
        Ok(t) => t,
        Err(e) => return (false, format!("stack build: {e}")),
    };
    if let Some(runner) = runner {
        tokio::spawn(runner);
    }
    let udp_socket = match udp_socket {
        Some(u) => u,
        None => return (false, "udp handle missing".into()),
    };
    let (mut stack_sink, mut stack_stream) = stack.split();
    let (mut udp_read, mut udp_write) = udp_socket.split();

    let client = SocketAddr::new(Ipv4Addr::new(10, 100, 0, 10).into(), 5000);
    let target_ip = match target.ip() {
        std::net::IpAddr::V4(v4) => v4,
        _ => return (false, "target not IPv4".into()),
    };
    let request = build_ipv4_udp(
        Ipv4Addr::new(10, 100, 0, 10),
        5000,
        target_ip,
        target.port(),
        b"ping-udp",
    );

    // Feed the request into the stack (as a PPP session would).
    if let Err(e) = tokio::time::timeout(TIMEOUT, stack_sink.send(request)).await {
        return (false, format!("feed request: {e}"));
    }

    // The stack surfaces the datagram with (payload, src=client, dst=target).
    let msg = match tokio::time::timeout(TIMEOUT, udp_read.next()).await {
        Ok(Some(m)) => m,
        Ok(None) => return (false, "udp stream ended".into()),
        Err(_) => return (false, "timeout waiting for datagram".into()),
    };
    let (payload, src, dst) = msg;
    if src != client {
        return (false, format!("src mismatch: {src} != {client}"));
    }
    if dst != target {
        return (false, format!("dst mismatch: {dst} != {target}"));
    }

    // Relay to a per-flow OS UDP socket and read the echo reply.
    let flow = match tokio::net::UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => return (false, format!("bind flow: {e}")),
    };
    if let Err(e) = flow.connect(target).await {
        return (false, format!("connect flow: {e}"));
    }
    if let Err(e) = flow.send(&payload).await {
        return (false, format!("send flow: {e}"));
    }
    let mut rbuf = [0u8; 2048];
    let n = match tokio::time::timeout(TIMEOUT, flow.recv(&mut rbuf)).await {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return (false, format!("flow recv: {e}")),
        Err(_) => return (false, "timeout on flow recv".into()),
    };
    let reply = &rbuf[..n];

    // Reply back into the stack: src=target, dst=client.
    if let Err(e) =
        tokio::time::timeout(TIMEOUT, udp_write.send((reply.to_vec(), target, client))).await
    {
        return (false, format!("send reply into stack: {e}"));
    }

    // The reply leaves the stack as a raw IPv4/UDP packet.
    let out = match tokio::time::timeout(TIMEOUT, stack_stream.next()).await {
        Ok(Some(Ok(p))) => p,
        Ok(Some(Err(e))) => return (false, format!("stack stream: {e}")),
        Ok(None) => return (false, "stack stream ended".into()),
        Err(_) => return (false, "timeout waiting for reply packet".into()),
    };

    match parse_ipv4_udp(&out) {
        Some((s_ip, s_port, d_ip, d_port, data)) => {
            if s_ip != target_ip
                || s_port != target.port()
                || d_ip != Ipv4Addr::new(10, 100, 0, 10)
                || d_port != 5000
            {
                return (false, "reply header mismatch".into());
            }
            if data != reply {
                return (false, "reply payload mismatch".into());
            }
            (true, "raw UDP in -> OS echo -> raw UDP out verified".into())
        }
        None => (false, "reply is not a valid IPv4/UDP packet".into()),
    }
}

// --- TCP relay PoC --------------------------------------------------------

/// raw IPv4 TCP SYN in -> accept -> OS TcpStream::connect -> server greeting
/// relayed back as raw IPv4 TCP out.
async fn tcp_relay() -> (bool, String) {
    use futures_util::{SinkExt, StreamExt};
    use netstack_smoltcp::StackBuilder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // OS TCP server that greets on accept (the "external" test peer).
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => return (false, format!("bind tcp server: {e}")),
    };
    let target = match listener.local_addr() {
        Ok(a) => a,
        Err(e) => return (false, format!("tcp local_addr: {e}")),
    };
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let _ = s.write_all(b"HELLO-FROM-OS").await;
            let _ = s.flush().await;
            let mut sink = [0u8; 256];
            let _ = tokio::time::timeout(Duration::from_secs(2), s.read(&mut sink)).await;
        }
    });

    let (stack, runner, _udp, tcp_listener) = match StackBuilder::default()
        .enable_udp(false)
        .enable_tcp(true)
        .enable_icmp(false)
        .mtu(1400)
        .build()
    {
        Ok(t) => t,
        Err(e) => return (false, format!("stack build: {e}")),
    };
    if let Some(runner) = runner {
        tokio::spawn(runner);
    }
    let mut tcp_listener = match tcp_listener {
        Some(t) => t,
        None => return (false, "tcp handle missing".into()),
    };
    let (mut stack_sink, mut stack_stream) = stack.split();

    let target_ip = match target.ip() {
        std::net::IpAddr::V4(v4) => v4,
        _ => return (false, "target not IPv4".into()),
    };
    let syn = build_ipv4_tcp(
        Ipv4Addr::new(10, 100, 0, 10),
        40000,
        target_ip,
        target.port(),
        1000,
        0,
        true,
        false,
    );
    if let Err(e) = tokio::time::timeout(TIMEOUT, stack_sink.send(syn)).await {
        return (false, format!("feed syn: {e}"));
    }

    // Accept the connection the stack terminates on our behalf.
    let (mut vstream, _a, _b) = match tokio::time::timeout(TIMEOUT, tcp_listener.next()).await {
        Ok(Some(t)) => t,
        Ok(None) => return (false, "tcp listener ended".into()),
        Err(_) => return (false, "timeout waiting for accept".into()),
    };

    let local = *vstream.local_addr();
    let remote = *vstream.remote_addr();
    let client = SocketAddr::new(Ipv4Addr::new(10, 100, 0, 10).into(), 40000);
    // netstack reports local=VPN client, remote=external target.
    if local != client {
        return (
            false,
            format!("local(client) mismatch: {local} != {client}"),
        );
    }
    if remote != target {
        return (
            false,
            format!("remote(target) mismatch: {remote} != {target}"),
        );
    }

    // Complete the TCP handshake: read SYN-ACK, send the client's ACK.
    let synack = match tokio::time::timeout(TIMEOUT, stack_stream.next()).await {
        Ok(Some(Ok(p))) => p,
        _ => return (false, "no SYN-ACK from stack".into()),
    };
    let (_, _, _, _, server_isn, _, syn, ack) = match parse_ipv4_tcp(&synack) {
        Some(t) => t,
        None => return (false, "SYN-ACK is not valid IPv4/TCP".into()),
    };
    if !syn || !ack {
        return (false, "expected SYN-ACK".into());
    }
    let ack = build_ipv4_tcp(
        Ipv4Addr::new(10, 100, 0, 10),
        40000,
        target_ip,
        target.port(),
        1001,
        server_isn.wrapping_add(1),
        false,
        true,
    );
    if let Err(e) = tokio::time::timeout(TIMEOUT, stack_sink.send(ack)).await {
        return (false, format!("feed ack: {e}"));
    }

    // Open the OS side and read the greeting.
    let mut os = match tokio::time::timeout(TIMEOUT, tokio::net::TcpStream::connect(target)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return (false, format!("os connect: {e}")),
        Err(_) => return (false, "timeout on os connect".into()),
    };
    let mut greeting = [0u8; 64];
    let n = match tokio::time::timeout(TIMEOUT, os.read(&mut greeting)).await {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return (false, format!("os read: {e}")),
        Err(_) => return (false, "timeout on os read".into()),
    };
    let greeting = &greeting[..n];

    // Relay OS -> virtual client by writing into the netstack TcpStream.
    if let Err(e) = tokio::time::timeout(TIMEOUT, vstream.write_all(greeting)).await {
        return (false, format!("write to vstream: {e}"));
    }
    let _ = tokio::time::timeout(TIMEOUT, vstream.flush()).await;

    // The greeting leaves the stack as raw IPv4 TCP; skip any ACK-only packets.
    let mut attempts = 0;
    while attempts < 16 {
        attempts += 1;
        let out = match tokio::time::timeout(TIMEOUT, stack_stream.next()).await {
            Ok(Some(Ok(p))) => p,
            _ => break,
        };
        if contains_subslice(&out, greeting) {
            return (
                true,
                "raw TCP SYN/SYN-ACK/ACK -> accept -> OS connect -> greeting out verified".into(),
            );
        }
    }
    (false, "greeting not found in emitted TCP packets".into())
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

// --- ICMPv4 datagram socket ----------------------------------------------

fn icmp_socket() -> (bool, String) {
    use socket2::{Domain, Protocol, Socket, Type};
    match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)) {
        Ok(s) => {
            let _ = s.set_nonblocking(true);
            (true, "non-privileged ICMPv4 datagram socket created".into())
        }
        Err(e) => (
            true,
            format!("ICMPv4 datagram socket unavailable (env): {e}"),
        ),
    }
}
