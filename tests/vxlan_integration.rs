//! Phase 10b VXLAN integration (AGENTS.md §15.3): a scripted SSTP client
//! sends UDP to an explicit VXLAN route; a mock VTEP on loopback receives
//! the encapsulated frame and replies; the reply is delivered back to the
//! VPN client with its original addressing. Also asserts a non-route
//! private destination is not leaked to the VXLAN peer (no NAT fallback
//! into the VXLAN path, and no VXLAN frame for non-route destinations).

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{handshake, ipv4_udp_ext_sport, ppp, send_data, try_read_ppp};
use sstp_usernet::vxlan::{build_packet, parse_packet, ETHERTYPE_IPV4};
use tokio::net::UdpSocket;

const VNI: u32 = 100;
const BIND_PORT: u16 = 47901;
const LOCAL_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 1];
const GATEWAY_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 2];

async fn setup_vxlan(
    peer_port: u16,
    bind_port: u16,
    extra_toml: &str,
) -> (common::Env, sstp_usernet::serve::ServerHandle) {
    use sstp_usernet::config::ResolvedConfig;
    use sstp_usernet::init::{generate, CertMode, InitOptions};
    use sstp_usernet::serve;
    use sstp_usernet::tls::TlsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-vxlan-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec!["10.20.0.0/16".into()],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    // Append the VXLAN uplink section (bind/peer on loopback test ports).
    let mut cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    cfg_text.push_str(&format!(
        "\n[network.vxlan]\nenabled = true\nbind = \"127.0.0.1:{bind_port}\"\npeer = \"127.0.0.1:{peer_port}\"\nvni = {VNI}\nlink_cidr = \"172.31.255.0/30\"\nlocal_ip = \"172.31.255.1\"\nlocal_mac = \"02:00:00:00:00:01\"\ngateway_ip = \"172.31.255.2\"\ngateway_mac = \"02:00:00:00:00:02\"\nroutes = [\"10.20.0.0/16\"]\nunderlay_mtu = 1500\n{extra_toml}"
    ));
    std::fs::write(&info.config_path, cfg_text).unwrap();
    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    assert!(cfg.vxlan.is_some(), "vxlan config must resolve");
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await.unwrap();
    (
        common::Env {
            addr,
            ca: info.test_ca_path.unwrap(),
            cert: info.cert_path,
            dir,
        },
        handle,
    )
}

#[tokio::test]
async fn vpn_to_vxlan_and_back() {
    // Mock VTEP peer on loopback.
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer.local_addr().unwrap().port();
    let (env, _h) = setup_vxlan(peer_port, BIND_PORT, "").await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // VPN client -> VXLAN route 10.20.0.5:9999 UDP.
    let pkt = ipv4_udp_ext_sport(
        ip_a,
        Ipv4Addr::new(10, 20, 0, 5),
        47021,
        9999,
        64,
        b"ping-vxlan",
    );
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;

    let mut buf = [0u8; 2048];
    let (n, from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("peer must receive vxlan frame")
        .unwrap();
    assert_eq!(from.ip().to_string(), "127.0.0.1");
    let frame = &buf[..n];
    // Independent header check: I-flag set, VNI=100 in bytes 5..8.
    assert_eq!(frame[0], 0x08);
    assert_eq!(&frame[4..8], &[0, 0, 100, 0]);
    let parsed = parse_packet(frame, VNI).unwrap();
    assert_eq!(parsed.src_mac, LOCAL_MAC);
    assert_eq!(parsed.dst_mac, GATEWAY_MAC);
    assert_eq!(parsed.ethertype, ETHERTYPE_IPV4);
    let inner = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&parsed.payload).unwrap();
    assert_eq!(
        inner.src_addr(),
        ip_a,
        "outer VPN source IP is preserved (no NAT)"
    );
    assert_eq!(inner.dst_addr(), Ipv4Addr::new(10, 20, 0, 5));

    // Peer replies: encapsulate UDP 10.20.0.5:9999 -> ip_a:47021 "pong-vxlan".
    let reply_inner = ipv4_udp_ext_sport(
        Ipv4Addr::new(10, 20, 0, 5),
        ip_a,
        9999,
        47021,
        64,
        b"pong-vxlan",
    );
    let reply_frame = build_packet(VNI, GATEWAY_MAC, LOCAL_MAC, ETHERTYPE_IPV4, &reply_inner);
    peer.send_to(&reply_frame, format!("127.0.0.1:{BIND_PORT}"))
        .await
        .unwrap();

    let (_proto, r) = try_read_ppp(&mut tls, 5)
        .await
        .expect("vpn client must receive vxlan reply");
    let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
    assert_eq!(rip.src_addr(), Ipv4Addr::new(10, 20, 0, 5));
    assert_eq!(rip.dst_addr(), ip_a);
    let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(rip.payload()).unwrap();
    assert_eq!(u.payload(), b"pong-vxlan");

    // Non-route private destination: no VXLAN frame may be produced for it.
    let pkt2 = ipv4_udp_ext_sport(ip_a, Ipv4Addr::new(10, 99, 0, 5), 47022, 9999, 64, b"nope");
    send_data(&mut tls, &ppp(0x0021, &pkt2)).await;
    let extra = tokio::time::timeout(Duration::from_millis(700), peer.recv_from(&mut buf)).await;
    assert!(extra.is_err(), "non-route destination leaked to VXLAN peer");

    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Send one encapsulated inner packet from the mock peer to the product.
/// Returns nothing; the client side asserts delivery/no-delivery.
async fn peer_send_inner(
    peer: &UdpSocket,
    bind_port: u16,
    vni: u32,
    src_mac: [u8; 6],
    inner: &[u8],
) {
    let frame = build_packet(vni, src_mac, LOCAL_MAC, ETHERTYPE_IPV4, inner);
    peer.send_to(&frame, format!("127.0.0.1:{bind_port}"))
        .await
        .unwrap();
}

async fn expect_client_udp(tls: &mut common::Client, want_payload: Option<&[u8]>) {
    match try_read_ppp(tls, 1).await {
        Some((_p, r)) => {
            let expect = want_payload.expect("client received unexpected packet");
            let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
            let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(rip.payload()).unwrap();
            assert_eq!(u.payload(), expect);
        }
        None => assert!(want_payload.is_none(), "expected packet, got timeout"),
    }
}

#[tokio::test]
async fn ingress_default_deny_and_explicit_allow() {
    let lan = Ipv4Addr::new(10, 20, 0, 5);
    // --- default: no ingress rules -> new inbound UDP is dropped.
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer.local_addr().unwrap().port();
    let (env, _h) = setup_vxlan(peer_port, 47911, "").await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;
    // Establish nothing outbound; peer-initiated packet must be dropped.
    let inner = ipv4_udp_ext_sport(lan, ip_a, 5555, 47123, 64, b"unsolicited");
    peer_send_inner(&peer, 47911, VNI, GATEWAY_MAC, &inner).await;
    expect_client_udp(&mut tls, None).await;
    let _ = std::fs::remove_dir_all(&env.dir);
    drop(_h);

    // --- explicit rule: source in route, dest port must match local_port.
    let peer2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer2_port = peer2.local_addr().unwrap().port();
    let rule = "[[network.vxlan.ingress_allow]]\nsource_cidr = \"10.20.0.0/16\"\ndestination_cidr = \"10.100.0.0/24\"\nprotocol = \"udp\"\ndestination_ports = [47123]\n";
    let (env2, _h2) = setup_vxlan(peer2_port, 47921, rule).await;
    let (mut tls2, ip2) = handshake(&env2, "alice", "clientPass").await;
    // Peer sport 5555 (not in rule ports), VPN dest port 47123 (in rule): OK.
    let inner = ipv4_udp_ext_sport(lan, ip2, 5555, 47123, 64, b"allowed");
    peer_send_inner(&peer2, 47921, VNI, GATEWAY_MAC, &inner).await;
    expect_client_udp(&mut tls2, Some(b"allowed")).await;
    // Same source port, wrong destination port (47124 not in rule): dropped.
    let inner = ipv4_udp_ext_sport(lan, ip2, 5555, 47124, 64, b"denied-port");
    peer_send_inner(&peer2, 47921, VNI, GATEWAY_MAC, &inner).await;
    expect_client_udp(&mut tls2, None).await;
    let _ = std::fs::remove_dir_all(&env2.dir);
}

#[tokio::test]
async fn malformed_inbound_frames_dropped() {
    let lan = Ipv4Addr::new(10, 20, 0, 5);
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer.local_addr().unwrap().port();
    let (env, _h) = setup_vxlan(peer_port, 47931, "").await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // Establish a return flow first (client -> peer UDP).
    let pkt = ipv4_udp_ext_sport(ip_a, lan, 47201, 9999, 64, b"flow-open");
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    let mut buf = [0u8; 2048];
    let (n, _from) = tokio::time::timeout(Duration::from_secs(5), peer.recv_from(&mut buf))
        .await
        .expect("peer receives flow-open frame")
        .unwrap();
    assert!(n > 22);

    let good_inner = ipv4_udp_ext_sport(lan, ip_a, 9999, 47201, 64, b"good");
    // Wrong VNI.
    peer_send_inner(&peer, 47931, 101, GATEWAY_MAC, &good_inner).await;
    expect_client_udp(&mut tls, None).await;
    // Wrong source MAC.
    peer_send_inner(&peer, 47931, VNI, [0x02, 0, 0, 0, 0, 9], &good_inner).await;
    expect_client_udp(&mut tls, None).await;
    // Fragment (MF bit set in inner IPv4 header flags/fragment field).
    let mut frag = good_inner.clone();
    frag[6] |= 0x20;
    // Fix checksum so only the fragment check can drop it.
    {
        use netstack_smoltcp::smoltcp::wire::Ipv4Packet;
        let mut p = Ipv4Packet::new_unchecked(&mut frag);
        p.set_checksum(0);
        p.fill_checksum();
    }
    peer_send_inner(&peer, 47931, VNI, GATEWAY_MAC, &frag).await;
    expect_client_udp(&mut tls, None).await;
    // TTL=1.
    let ttl1 = ipv4_udp_ext_sport(lan, ip_a, 9999, 47201, 1, b"ttl1");
    peer_send_inner(&peer, 47931, VNI, GATEWAY_MAC, &ttl1).await;
    expect_client_udp(&mut tls, None).await;
    // Bad inner checksum.
    let mut badcsum = good_inner.clone();
    badcsum[10] ^= 0xFF;
    peer_send_inner(&peer, 47931, VNI, GATEWAY_MAC, &badcsum).await;
    expect_client_udp(&mut tls, None).await;
    // Oversize inner packet (> inner_mtu 1450).
    let big = ipv4_udp_ext_sport(lan, ip_a, 9999, 47201, 64, &vec![b'x'; 1500]);
    peer_send_inner(&peer, 47931, VNI, GATEWAY_MAC, &big).await;
    expect_client_udp(&mut tls, None).await;
    // Control: the good frame still flows afterwards.
    peer_send_inner(&peer, 47931, VNI, GATEWAY_MAC, &good_inner).await;
    expect_client_udp(&mut tls, Some(b"good")).await;

    let _ = std::fs::remove_dir_all(&env.dir);
}

#[tokio::test]
async fn outbound_flow_cap_enforced() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let lan = Ipv4Addr::new(10, 20, 0, 5);
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer.local_addr().unwrap().port();
    let counter = Arc::new(AtomicUsize::new(0));
    {
        let counter = counter.clone();
        tokio::spawn(async move {
            let mut b = [0u8; 2048];
            while peer.recv_from(&mut b).await.is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    let (env, _h) = setup_vxlan(peer_port, 47941, "").await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;
    // 200 distinct outbound UDP flows (distinct source ports); cap is 128.
    for i in 0..200u32 {
        let sport = 48000 + (i as u16);
        let pkt = ipv4_udp_ext_sport(ip_a, lan, sport, 9999, 64, b"cap-probe");
        send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let got = counter.load(Ordering::SeqCst);
    assert!(got >= 100, "most flows under the cap must pass, got {got}");
    assert!(got <= 128, "per-session flow cap 128 must hold, got {got}");
    let _ = std::fs::remove_dir_all(&env.dir);
}

/// Long test (ignored by default): real-traffic flow expiry under cap
/// pressure. Fill the per-session cap (128 UDP flows), verify the
/// 129th distinct flow is dropped, wait past the UDP flow TTL (60s),
/// then verify the same tuple is delivered again (expired flows no
/// longer count). Run explicitly:
///   cargo test --test vxlan_integration flow_expiry_frees_cap -- --ignored --nocapture
#[tokio::test]
#[ignore = "long: waits past the 60s UDP flow TTL"]
async fn flow_expiry_frees_cap_after_ttl() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let lan = Ipv4Addr::new(10, 20, 0, 5);
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer.local_addr().unwrap().port();
    let counter = Arc::new(AtomicUsize::new(0));
    let peer = Arc::new(peer);
    {
        let counter = counter.clone();
        let peer = peer.clone();
        tokio::spawn(async move {
            let mut b = [0u8; 2048];
            while peer.recv_from(&mut b).await.is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    let (env, _h) = setup_vxlan(peer_port, 47993, "").await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;
    // Fill per-session cap with 128 distinct UDP flows.
    for i in 0..128u32 {
        let pkt = ipv4_udp_ext_sport(ip_a, lan, 49000 + (i as u16), 9999, 64, b"fill");
        send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let at_cap = counter.load(Ordering::SeqCst);
    assert!(at_cap >= 120, "filled flows must reach peer, got {at_cap}");
    // 129th distinct flow must be dropped at cap.
    let pkt = ipv4_udp_ext_sport(ip_a, lan, 49999, 9999, 64, b"over-cap");
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let over = counter.load(Ordering::SeqCst);
    assert_eq!(
        over, at_cap,
        "129th flow must be dropped at per-session cap"
    );
    // Wait past the 60s UDP flow TTL: expired entries no longer count.
    tokio::time::sleep(Duration::from_secs(62)).await;
    let pkt = ipv4_udp_ext_sport(ip_a, lan, 49999, 9999, 64, b"after-expiry");
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let after = counter.load(Ordering::SeqCst);
    assert_eq!(
        after,
        at_cap + 1,
        "same tuple must be delivered again after expiry"
    );
    let _ = std::fs::remove_dir_all(&env.dir);
}
