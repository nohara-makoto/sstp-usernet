//! Real Linux kernel VXLAN VTEP interop test (env-gated; T41 real peer).
//!
//! Requires the CI job to have created: a bridge with a kernel VXLAN
//! device (VNI 100, local 127.0.0.1, remote 127.0.0.2:4789) and a LAN-side
//! echo address. Set SSTP_VXLAN_REAL=1 to run; otherwise prints
//! BLOCKED(optional) and passes. The product itself always runs
//! unprivileged (its config is generated here with loopback bind/peer).

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{handshake, ipv4_udp_ext_sport, ppp, send_data, try_read_ppp};
use tokio::net::{TcpListener, UdpSocket};

async fn setup_real_vxlan() -> (common::Env, sstp_usernet::serve::ServerHandle) {
    use sstp_usernet::config::ResolvedConfig;
    use sstp_usernet::init::{generate, CertMode, InitOptions};
    use sstp_usernet::serve;
    use sstp_usernet::tls::TlsStore;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-vxreal-{}-{}", std::process::id(), id));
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
    let mut cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    // Product binds the link-local IP itself (assigned to the CI bridge);
    // the kernel VXLAN device listens on 127.0.0.1:4789 (see CI job).
    cfg_text.push_str(
        "\n[network.vxlan]\nenabled = true\nbind = \"172.31.255.1:4789\"\npeer = \"127.0.0.1:4789\"\nvni = 100\nlink_cidr = \"172.31.255.0/30\"\nlocal_ip = \"172.31.255.1\"\nlocal_mac = \"02:00:00:00:00:01\"\ngateway_ip = \"172.31.255.2\"\ngateway_mac = \"02:00:00:00:00:02\"\nroutes = [\"10.20.0.0/16\"]\nunderlay_mtu = 1500\n",
    );
    std::fs::write(&info.config_path, cfg_text).unwrap();
    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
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
async fn real_kernel_vxlan_udp_and_tcp() {
    if std::env::var("SSTP_VXLAN_REAL").is_err() {
        println!("BLOCKED(optional): SSTP_VXLAN_REAL unset (no kernel VTEP rig)");
        return;
    }
    let lan_ip = Ipv4Addr::new(10, 20, 0, 5);
    // UDP echo on the LAN-side address (assigned to the CI bridge).
    let udp = UdpSocket::bind((lan_ip, 9999)).await.unwrap();
    tokio::spawn(async move {
        let mut b = [0u8; 2048];
        while let Ok((n, from)) = udp.recv_from(&mut b).await {
            let _ = udp.send_to(&b[..n], from).await;
        }
    });
    // TCP echo on the same address.
    let tl = TcpListener::bind((lan_ip, 9999)).await.unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = tl.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut b = [0u8; 8192];
                loop {
                    match tokio::io::AsyncReadExt::read(&mut s, &mut b).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tokio::io::AsyncWriteExt::write_all(&mut s, &b[..n])
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });

    let (env, _h) = setup_real_vxlan().await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;

    // UDP round trip through the kernel VTEP.
    let pkt = ipv4_udp_ext_sport(ip_a, lan_ip, 47101, 9999, 64, b"real-udp-ping");
    send_data(&mut tls, &ppp(0x0021, &pkt)).await;
    let (_p, r) = try_read_ppp(&mut tls, 8)
        .await
        .expect("UDP reply via kernel VXLAN");
    let rip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&r).unwrap();
    let u = netstack_smoltcp::smoltcp::wire::UdpPacket::new_checked(rip.payload()).unwrap();
    assert_eq!(u.payload(), b"real-udp-ping");

    // TCP: route a SYN through the tunnel using the common scripted
    // external-TCP helper against the LAN echo address.
    let isn =
        common::open_external_tcp_sport(&mut tls, ip_a, lan_ip, 9999, 47102, b"real-tcp-ping")
            .await;
    let _ = isn;
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while got.len() < b"real-tcp-ping".len() && tokio::time::Instant::now() < deadline {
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
    assert_eq!(got, b"real-tcp-ping", "TCP echo via kernel VXLAN");
    let _ = std::fs::remove_dir_all(&env.dir);
}
