//! Phase 4a integration: two real TLS/SSTP/PPP sessions on one serve instance,
//! internal IPv4 forwarding via the router. Scripted client (not independent).
//!
//! Contract: read_ppp() returns the IPv4 packet (PPP protocol already stripped).

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::auth::{nt_password_hash, nt_password_hash_hash};
use sstp_usernet::crypto_binding::{cmk_sha256, compound_mac_sha256};
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::mppe;
use sstp_usernet::mschapv2::{challenge_hash, challenge_response};
use sstp_usernet::ppp as p;
use sstp_usernet::serve;
use sstp_usernet::sstp::{
    build_control, build_data, parse_frame, Attribute, ControlPacket, Frame, MessageType,
};
use sstp_usernet::tls::TlsStore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;

type Client = tokio_rustls::client::TlsStream<TcpStream>;

async fn read_raw(tls: &mut Client) -> (Vec<u8>, bool) {
    let mut hdr = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut hdr))
        .await
        .unwrap()
        .unwrap();
    let len = (u16::from_be_bytes([hdr[2], hdr[3]]) & 0x0FFF) as usize;
    let mut rest = vec![0u8; len - 4];
    tokio::time::timeout(Duration::from_secs(5), tls.read_exact(&mut rest))
        .await
        .unwrap()
        .unwrap();
    let mut raw = hdr.to_vec();
    raw.extend_from_slice(&rest);
    (raw, hdr[1] & 0x01 != 0)
}
async fn read_ppp(tls: &mut Client) -> (u16, Vec<u8>) {
    let (raw, ctl) = read_raw(tls).await;
    assert!(!ctl, "expected data");
    let (f, _) = parse_frame(&raw).unwrap();
    let d = match f {
        Frame::Data(d) => d,
        _ => panic!(),
    };
    let (proto, pl) = p::split(&d).unwrap();
    (proto, pl.to_vec())
}
async fn read_ctrl(tls: &mut Client) -> ControlPacket {
    let (raw, ctl) = read_raw(tls).await;
    assert!(ctl);
    let (f, _) = parse_frame(&raw).unwrap();
    match f {
        Frame::Control(c) => c,
        _ => panic!(),
    }
}
async fn send_data(tls: &mut Client, ppp: &[u8]) {
    let pkt = build_data(ppp).unwrap();
    tls.write_all(&pkt).await.unwrap();
    tls.flush().await.unwrap();
}
fn ppp(proto: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = proto.to_be_bytes().to_vec();
    f.extend_from_slice(payload);
    f
}

struct Env {
    addr: std::net::SocketAddr,
    ca: std::path::PathBuf,
    cert: std::path::PathBuf,
    dir: std::path::PathBuf,
}

async fn setup(client_to_client: bool) -> Env {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-rint-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    let users_path = info.users_path.clone();
    let mut body = std::fs::read_to_string(&users_path).unwrap();
    let bob = sstp_usernet::auth::nt_password_hash("bobPass");
    body.push_str(&format!(
        "\n[users.bob]\nnt_hash = \"{}\"\nenabled = true\n",
        sstp_usernet::auth::format_nt_hash(&bob)
    ));
    std::fs::write(&users_path, body).unwrap();

    let cfg = sstp_usernet::config::ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg2 = cfg.clone();
    tokio::spawn(async move {
        let _ = serve::run_on(listener, store, cfg2).await;
    });
    Env {
        addr,
        ca: info.test_ca_path.unwrap(),
        cert: info.cert_path,
        dir,
    }
}

async fn handshake(env: &Env, username: &str, password: &str) -> (Client, Ipv4Addr) {
    let ca = std::fs::read(&env.ca).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca)).unwrap();
    let ccfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = TcpStream::connect(env.addr).await.unwrap();
    let mut tls = TlsConnector::from(Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let leaf =
        <rustls::pki_types::CertificateDer as rustls::pki_types::pem::PemObject>::pem_file_iter(
            &env.cert,
        )
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .as_ref()
        .to_vec();

    let head = b"SSTP_DUPLEX_POST /sra_{BA195980-CD49-458b-9E23-C84EE0ADCD75}/ HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n";
    tls.write_all(head).await.unwrap();
    tls.flush().await.unwrap();
    let mut hbuf = Vec::new();
    while !hbuf.windows(4).any(|w| w == b"\r\n\r\n") {
        let mut t = [0u8; 1024];
        let r = tls.read(&mut t).await.unwrap();
        hbuf.extend_from_slice(&t[..r]);
    }
    let req = build_control(
        MessageType::CallConnectRequest,
        &[Attribute {
            id: sstp_usernet::sstp::ATTR_ENCAPSULATED_PROTOCOL_ID,
            value: sstp_usernet::sstp::ENCAPSULATED_PROTOCOL_PPP
                .to_be_bytes()
                .to_vec(),
        }],
    )
    .unwrap();
    tls.write_all(&req).await.unwrap();
    tls.flush().await.unwrap();
    let ack = read_ctrl(&mut tls).await;
    let nonce: [u8; 32] = ack.attributes[0].value[4..36].try_into().unwrap();

    let (_p1, lcp1d) = read_ppp(&mut tls).await;
    let lcp1 = p::parse_lcp(&lcp1d).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p2, _ld) = read_ppp(&mut tls).await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        ),
    )
    .await;

    let (cp, cpay) = read_ppp(&mut tls).await;
    assert_eq!(cp, p::PROTO_CHAP);
    let (sid, sch) = match p::parse_chap(&cpay).unwrap() {
        p::Chap::ChallengeResponse(c) => (c.id, c.value[0..16].try_into().unwrap()),
        _ => panic!(),
    };
    let peer = sstp_usernet::auth::random_bytes::<16>();
    let nt = nt_password_hash(password);
    let ch = challenge_hash(&peer, &sch, username);
    let ntr = challenge_response(&ch, &nt);
    let mut val = Vec::new();
    val.extend_from_slice(&peer);
    val.extend_from_slice(&[0u8; 8]);
    val.extend_from_slice(&ntr);
    val.push(0);
    let mut resp = vec![p::CHAP_RESPONSE, sid, 0, 0, val.len() as u8];
    resp.extend_from_slice(&val);
    resp.extend_from_slice(username.as_bytes());
    let n = resp.len() as u16;
    resp[2..4].copy_from_slice(&n.to_be_bytes());
    send_data(&mut tls, &ppp(p::PROTO_CHAP, &resp)).await;
    let (sp, spay) = read_ppp(&mut tls).await;
    assert_eq!(sp, p::PROTO_CHAP);
    assert!(
        matches!(p::parse_chap(&spay).unwrap(), p::Chap::Message(m) if m.code == p::CHAP_SUCCESS)
    );

    let pwh = nt_password_hash_hash(&nt);
    let master = mppe::master_key(&pwh, &ntr);
    let hlak = mppe::client_hlak(&master).unwrap();
    let cert_hash = sstp_usernet::tls::sha256(&leaf);
    let mut cb = Vec::new();
    cb.extend_from_slice(&2u32.to_be_bytes());
    cb.extend_from_slice(&nonce);
    cb.extend_from_slice(&cert_hash);
    cb.extend_from_slice(&[0u8; 32]);
    let mut cc = build_control(
        MessageType::CallConnected,
        &[Attribute {
            id: sstp_usernet::sstp::ATTR_CRYPTO_BINDING,
            value: cb,
        }],
    )
    .unwrap();
    let cmk = cmk_sha256(&hlak);
    let mac = compound_mac_sha256(&cmk, &cc);
    cc[80..112].copy_from_slice(&mac);
    tls.write_all(&cc).await.unwrap();
    tls.flush().await.unwrap();

    let (ip1, ip1d) = read_ppp(&mut tls).await;
    assert_eq!(ip1, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&ip1d).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_ack(ipcp1.id, &ipcp1.options).unwrap(),
        ),
    )
    .await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(7, &[(p::IPCP_OPT_IP_ADDRESS, vec![0, 0, 0, 0])]).unwrap(),
        ),
    )
    .await;
    let (pn, pnd) = read_ppp(&mut tls).await;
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
        &mut tls,
        &ppp(
            p::PROTO_IPCP,
            &p::build_ipcp_request(8, &[(p::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())])
                .unwrap(),
        ),
    )
    .await;
    let (pa, pad) = read_ppp(&mut tls).await;
    assert_eq!(pa, p::PROTO_IPCP);
    assert_eq!(p::parse_ipcp_configure(&pad).unwrap().code, p::IPCP_ACK);
    (tls, assigned)
}

fn ipv4_icmp(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, ttl: u8) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
    let payload = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz"; // 62 bytes
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Icmp);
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
        ic.set_echo_ident(id);
        ic.set_echo_seq_no(seq);
    }
    buf[28..].copy_from_slice(&payload);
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

fn ipv4_icmp_reply(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16, ttl: u8) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
    let payload = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz";
    let total = 20 + 8 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Icmp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(ttl);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.set_msg_type(Icmpv4Message::EchoReply);
        ic.set_checksum(0);
        ic.set_echo_ident(id);
        ic.set_echo_seq_no(seq);
    }
    buf[28..].copy_from_slice(&payload);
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

fn ipv4_udp(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, payload: &[u8]) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{IpAddress, IpProtocol, Ipv4Packet, UdpPacket};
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
        ip.set_hop_limit(ttl);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let s: IpAddress = src.into();
        let d: IpAddress = dst.into();
        let mut udp = UdpPacket::new_unchecked(&mut buf[20..]);
        udp.set_src_port(1234);
        udp.set_dst_port(5678);
        udp.set_len((8 + payload.len()) as u16);
        udp.payload_mut().copy_from_slice(payload);
        udp.fill_checksum(&s, &d);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

fn ipv4_tcp(src: Ipv4Addr, dst: Ipv4Addr, ttl: u8, payload: &[u8]) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{
        IpAddress, IpProtocol, Ipv4Packet, TcpPacket, TcpSeqNumber,
    };
    let total = 20 + 20 + payload.len();
    let mut buf = vec![0u8; total];
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.set_version(4);
        ip.set_header_len(20);
        ip.set_total_len(total as u16);
        ip.set_next_header(IpProtocol::Tcp);
        ip.set_src_addr(src);
        ip.set_dst_addr(dst);
        ip.set_hop_limit(ttl);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let s: IpAddress = src.into();
        let d: IpAddress = dst.into();
        let mut tcp = TcpPacket::new_unchecked(&mut buf[20..]);
        tcp.set_src_port(1234);
        tcp.set_dst_port(5678);
        tcp.set_seq_number(TcpSeqNumber(1));
        tcp.set_ack_number(TcpSeqNumber(0));
        tcp.set_header_len(20);
        tcp.clear_flags();
        tcp.set_psh(true);
        tcp.set_ack(true);
        tcp.set_window_len(1024);
        tcp.payload_mut().copy_from_slice(payload);
        tcp.fill_checksum(&s, &d);
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

#[tokio::test]
async fn two_sessions_internal_ipv4() {
    let env = setup(true).await;
    let (mut alice, ip_a) = handshake(&env, "alice", "clientPass").await;
    let (mut bob, ip_b) = handshake(&env, "bob", "bobPass").await;
    assert_ne!(ip_a, ip_b, "distinct IPs");
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    let payload = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz";

    // Alice -> router ICMP echo (non-zero id/seq, 56-byte payload).
    send_data(
        &mut alice,
        &ppp(0x0021, &ipv4_icmp(ip_a, server_ip, 0x1234, 0x5678, 64)),
    )
    .await;
    let (_, ra) = read_ppp(&mut alice).await;
    let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&ra).unwrap();
    assert_eq!(ip.src_addr(), server_ip);
    assert_eq!(ip.dst_addr(), ip_a);
    assert!(ip.verify_checksum());
    let ic = netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ip.payload()).unwrap();
    assert_eq!(
        ic.msg_type(),
        netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoReply
    );
    assert_eq!(ic.echo_ident(), 0x1234);
    assert_eq!(ic.echo_seq_no(), 0x5678);
    assert!(ic.verify_checksum());
    assert_eq!(&ip.payload()[8..], &payload[..], "payload preserved");

    // Alice -> Bob ICMP echo; TTL decremented; Bob receives; Bob -> Alice reply.
    send_data(&mut alice, &ppp(0x0021, &ipv4_icmp(ip_a, ip_b, 1, 2, 64))).await;
    let (_, rb) = read_ppp(&mut bob).await;
    let ipb = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&rb).unwrap();
    assert_eq!(ipb.src_addr(), ip_a);
    assert_eq!(ipb.dst_addr(), ip_b);
    assert_eq!(ipb.hop_limit(), 63, "TTL decremented");
    assert!(ipb.verify_checksum());
    // Bob replies.
    send_data(
        &mut bob,
        &ppp(0x0021, &ipv4_icmp_reply(ip_b, ip_a, 1, 2, 64)),
    )
    .await;
    let (_, ra2) = read_ppp(&mut alice).await;
    let ipr = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&ra2).unwrap();
    assert_eq!(ipr.src_addr(), ip_b);
    assert_eq!(ipr.dst_addr(), ip_a);
    assert_eq!(ipr.hop_limit(), 63);
    assert!(ipr.verify_checksum());
    let icr = netstack_smoltcp::smoltcp::wire::Icmpv4Packet::new_checked(ipr.payload()).unwrap();
    assert_eq!(
        icr.msg_type(),
        netstack_smoltcp::smoltcp::wire::Icmpv4Message::EchoReply
    );
    assert_eq!(icr.echo_ident(), 1);
    assert_eq!(icr.echo_seq_no(), 2);
    assert_eq!(&ipr.payload()[8..], &payload[..]);

    // Internal UDP forward Alice -> Bob.
    send_data(
        &mut alice,
        &ppp(0x0021, &ipv4_udp(ip_a, ip_b, 64, b"udp-internal")),
    )
    .await;
    let (_, rbu) = read_ppp(&mut bob).await;
    let ipu = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&rbu).unwrap();
    assert_eq!(ipu.src_addr(), ip_a);
    assert_eq!(ipu.dst_addr(), ip_b);
    assert_eq!(ipu.hop_limit(), 63);
    assert!(ipu.verify_checksum());
    assert_eq!(&ipu.payload()[8..], b"udp-internal");

    // Internal TCP packet forward Alice -> Bob.
    send_data(
        &mut alice,
        &ppp(0x0021, &ipv4_tcp(ip_a, ip_b, 64, b"tcp-internal")),
    )
    .await;
    let (_, rbt) = read_ppp(&mut bob).await;
    let ipt = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&rbt).unwrap();
    assert_eq!(ipt.src_addr(), ip_a);
    assert_eq!(ipt.dst_addr(), ip_b);
    assert_eq!(ipt.hop_limit(), 63);
    assert!(ipt.verify_checksum());
    assert_eq!(&ipt.payload()[20..], b"tcp-internal");

    // Spoofed source from Alice -> dropped.
    send_data(&mut alice, &ppp(0x0021, &ipv4_icmp(ip_b, ip_b, 3, 4, 64))).await;
    let mut tmp = [0u8; 8];
    let r = tokio::time::timeout(Duration::from_millis(300), bob.read(&mut tmp)).await;
    assert!(r.is_err(), "spoofed packet must be dropped");

    let _ = std::fs::remove_dir_all(&env.dir);
}
