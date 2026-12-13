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

async fn setup_vxlan(peer_port: u16) -> (common::Env, sstp_usernet::serve::ServerHandle) {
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
        "\n[network.vxlan]\nenabled = true\nbind = \"127.0.0.1:{BIND_PORT}\"\npeer = \"127.0.0.1:{peer_port}\"\nvni = {VNI}\nlink_cidr = \"172.31.255.0/30\"\nlocal_ip = \"172.31.255.1\"\nlocal_mac = \"02:00:00:00:00:01\"\ngateway_ip = \"172.31.255.2\"\ngateway_mac = \"02:00:00:00:00:02\"\nroutes = [\"10.20.0.0/16\"]\nunderlay_mtu = 1500\n"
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
    let (env, _h) = setup_vxlan(peer_port).await;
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
