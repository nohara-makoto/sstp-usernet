//! External-server VXLAN E2E (T43): env-gated like oci_client. When
//! SSTP_VXLAN_EXT_ADDR is unset prints BLOCKED(optional) and passes.
//! Drives MS-CHAPv2 (common harness) then UDP/TCP/ICMP through the
//! product's VXLAN uplink to an echo IP on the peer VTEP's LAN segment.

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{handshake, ipv4_udp_ext_sport, ppp, send_data, try_read_ppp};

#[tokio::test]
async fn vxlan_external_env() {
    let Ok(addr_raw) = std::env::var("SSTP_VXLAN_EXT_ADDR") else {
        println!("BLOCKED(optional): SSTP_VXLAN_EXT_ADDR unset");
        return;
    };
    let addr: std::net::SocketAddr = addr_raw.parse().expect("SSTP_VXLAN_EXT_ADDR host:port");
    let env = common::Env {
        addr,
        ca: std::env::var("SSTP_VXLAN_EXT_CA")
            .expect("SSTP_VXLAN_EXT_CA required")
            .into(),
        cert: std::env::var("SSTP_VXLAN_EXT_CERT")
            .expect("SSTP_VXLAN_EXT_CERT required")
            .into(),
        dir: std::path::PathBuf::new(),
    };
    let lan_ip: Ipv4Addr = std::env::var("SSTP_VXLAN_EXT_IP")
        .expect("SSTP_VXLAN_EXT_IP required")
        .parse()
        .expect("ext ip");
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;
    println!("VXLAN_EXTERNAL assigned={ip_a}");

    // UDP echo through VXLAN.
    let pkt = ipv4_udp_ext_sport(ip_a, lan_ip, 47201, 9999, 64, b"vxlan-oci-udp");
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    let (_p, r) = try_read_ppp(&mut tls, 8)
        .await
        .expect("UDP reply via container VXLAN");
    let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
    assert_eq!(rip.src_addr(), lan_ip);
    let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(rip.payload()).unwrap();
    assert_eq!(u.payload(), b"vxlan-oci-udp");

    // ICMP Echo via VXLAN (kernel/echo endpoint answers for lan_ip).
    {
        use netstack_smoltcp::smoltcp::wire::{
            Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet,
        };
        let payload = b"vxlan-oci-icmp";
        let mut pkt = vec![0u8; 20 + 8 + payload.len()];
        let total_len = pkt.len() as u16;
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut pkt);
            ip.set_version(4);
            ip.set_header_len(20);
            ip.set_total_len(total_len);
            ip.set_next_header(IpProtocol::Icmp);
            ip.set_src_addr(ip_a);
            ip.set_dst_addr(lan_ip);
            ip.set_hop_limit(64);
            ip.clear_flags();
            ip.set_dont_frag(true);
        }
        {
            let mut ic = Icmpv4Packet::new_unchecked(&mut pkt[20..]);
            ic.set_msg_type(Icmpv4Message::EchoRequest);
            ic.set_msg_code(0);
            ic.set_checksum(0);
            ic.set_echo_ident(0x5151);
            ic.set_echo_seq_no(9);
            ic.data_mut().copy_from_slice(payload);
            ic.fill_checksum();
        }
        {
            let mut ip = Ipv4Packet::new_unchecked(&mut pkt);
            ip.fill_checksum();
        }
        send_data(&mut tls, &ppp(0x0021, &pkt)).await;
        let (_p, r) = try_read_ppp(&mut tls, 8)
            .await
            .expect("ICMP reply via container VXLAN");
        let rip = Ipv4Packet::new_checked(&r).unwrap();
        let ic = Icmpv4Packet::new_checked(rip.payload()).unwrap();
        assert_eq!(ic.msg_type(), Icmpv4Message::EchoReply);
        assert_eq!(ic.echo_ident(), 0x5151);
        assert_eq!(ic.data(), payload);
    }

    // TCP echo through VXLAN.
    let isn =
        common::open_external_tcp_sport(&mut tls, ip_a, lan_ip, 9999, 47203, b"vxlan-oci-tcp")
            .await;
    let _ = isn;
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while got.len() < b"vxlan-oci-tcp".len() && tokio::time::Instant::now() < deadline {
        let Some((_p, r)) = try_read_ppp(&mut tls, 3).await else {
            break;
        };
        let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
        if ip.next_header() == netstack_smoltcp::smoltcp::wire::IpProtocol::Tcp {
            if let Ok(h) = netstack_smoltcp::smoltcp::wire::TcpPacket::new_checked(ip.payload()) {
                got.extend_from_slice(h.payload());
            }
        }
    }
    assert_eq!(got, b"vxlan-oci-tcp", "TCP echo via container VXLAN");
    println!("VXLAN_EXTERNAL PASS");
}
