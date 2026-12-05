//! R08c-2a §3: the server's per-session confirmed receive MRU (Nak'd) is
//! applied by the Router for inbound validation.

mod common;

use std::net::Ipv4Addr;

use common::{connect, ppp, read_ppp, send_data};
use sstp_usernet::ppp as p;
use sstp_usernet::sstp::MessageType;
use tokio::io::AsyncWriteExt;

fn cleanup(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Build an IPv4 ICMP Echo Request of the given TOTAL length (20 + 8 + payload).
fn icmp_echo(src: Ipv4Addr, dst: Ipv4Addr, total: usize) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(64);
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

#[tokio::test]
async fn server_side_nak_mru_is_applied_to_inbound() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    // Read the server's LCP Configure-Request (MRU = configured, e.g. 1400).
    let (_p1, lcp1d) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1d).unwrap();
    // Nak the server's MRU down to 200.
    let nak = p::build_options(&[(p::LCP_OPT_MRU, 200u16.to_be_bytes().to_vec())]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    let (_p2, lcp2d) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&lcp2d).unwrap();
    assert_eq!(lcp2.code, p::LcpCode::ConfigureRequest as u8);
    // Complete LCP (client ConfigReq + Ack lcp2) then CHAP/CB/IPCP.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p3, _l3) = read_ppp(&mut tls).await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp2.id, &lcp2.data).unwrap(),
        ),
    )
    .await;
    let me = finish_after_lcp(&mut tls, &leaf, nonce).await;

    let server_ip = Ipv4Addr::new(10, 100, 0, 1);

    // 250-byte ICMP echo to the router exceeds the confirmed inbound MRU (200):
    // dropped, no reply.
    let big = icmp_echo(me, server_ip, 250);
    send_data(&mut tls, &ppp(0x0021, &big)).await;
    assert!(
        common::try_read_ppp(&mut tls, 1).await.is_none(),
        "250-byte inbound must be dropped by the per-session MRU (200)"
    );

    // 150-byte ICMP echo fits: the router replies.
    let small = icmp_echo(me, server_ip, 150);
    send_data(&mut tls, &ppp(0x0021, &small)).await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3)
        .await
        .expect("150-byte inbound must be delivered");
    assert_eq!(proto, 0x0021);
    let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&pl).unwrap();
    assert_eq!(ip.src_addr(), server_ip);

    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

/// Finish CHAP/CB/IPCP assuming LCP is already open (server MRU was Nak'd).
async fn finish_after_lcp(tls: &mut common::Client, leaf: &[u8], nonce: [u8; 32]) -> Ipv4Addr {
    // CHAP
    let (cp, cpay) = read_ppp(tls).await;
    assert_eq!(cp, p::PROTO_CHAP);
    let (sid, sch) = match p::parse_chap(&cpay).unwrap() {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => panic!(),
    };
    let peer = sstp_usernet::auth::random_bytes::<16>();
    let nt = sstp_usernet::auth::nt_password_hash("clientPass");
    let ch = sstp_usernet::mschapv2::challenge_hash(&peer, &sch, "alice");
    let ntr = sstp_usernet::mschapv2::challenge_response(&ch, &nt);
    let mut val = Vec::new();
    val.extend_from_slice(&peer);
    val.extend_from_slice(&[0u8; 8]);
    val.extend_from_slice(&ntr);
    val.push(0);
    let mut resp = vec![p::CHAP_RESPONSE, sid, 0, 0, val.len() as u8];
    resp.extend_from_slice(&val);
    resp.extend_from_slice(b"alice");
    let n = resp.len() as u16;
    resp[2..4].copy_from_slice(&n.to_be_bytes());
    send_data(tls, &ppp(p::PROTO_CHAP, &resp)).await;
    let (sp, spay) = read_ppp(tls).await;
    assert_eq!(sp, p::PROTO_CHAP);
    assert!(
        matches!(p::parse_chap(&spay).unwrap(), p::Chap::Message(m) if m.code == p::CHAP_SUCCESS)
    );

    let pwh = sstp_usernet::auth::nt_password_hash_hash(&nt);
    let master = sstp_usernet::mppe::master_key(&pwh, &ntr);
    let hlak = sstp_usernet::mppe::client_hlak(&master).unwrap();
    let cert_hash = sstp_usernet::tls::sha256(leaf);
    let mut cb = Vec::new();
    cb.extend_from_slice(&2u32.to_be_bytes());
    cb.extend_from_slice(&nonce);
    cb.extend_from_slice(&cert_hash);
    cb.extend_from_slice(&[0u8; 32]);
    let mut cc = sstp_usernet::sstp::build_control(
        MessageType::CallConnected,
        &[sstp_usernet::sstp::Attribute {
            id: sstp_usernet::sstp::ATTR_CRYPTO_BINDING,
            value: cb,
        }],
    )
    .unwrap();
    let cmk = sstp_usernet::crypto_binding::cmk_sha256(&hlak);
    let mac = sstp_usernet::crypto_binding::compound_mac_sha256(&cmk, &cc);
    cc[80..112].copy_from_slice(&mac);
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();

    // IPCP
    let (ip1, ip1d) = read_ppp(tls).await;
    assert_eq!(ip1, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&ip1d).unwrap();
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_ack(ipcp1.id, &ipcp1.options).unwrap(),
        ),
    )
    .await;
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(7, &[(p::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap(),
        ),
    )
    .await;
    let (pn, pnd) = read_ppp(tls).await;
    assert_eq!(pn, p::PROTO_IPCP);
    let nak = p::parse_ipcp_configure(&pnd).unwrap();
    assert_eq!(nak.code, p::IPCP_NAK);
    let a4: [u8; 4] = nak
        .options
        .iter()
        .find(|(t, _)| *t == p::IPCP_OPT_IP_ADDRESS)
        .unwrap()
        .1[..4]
        .try_into()
        .unwrap();
    let assigned = Ipv4Addr::from(a4);
    send_data(
        tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(8, &[(p::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())])
                .unwrap(),
        ),
    )
    .await;
    let (pa, pad) = read_ppp(tls).await;
    assert_eq!(pa, p::PROTO_IPCP);
    assert_eq!(p::parse_ipcp_configure(&pad).unwrap().code, p::IPCP_ACK);
    assigned
}
