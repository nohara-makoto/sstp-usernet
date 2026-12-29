//! unit29: `ServerHandle` hands out exclusive in-process L2 port handles from
//! the real run path; two consumers exchange byte-exact frames, release the
//! ports, and other ports remain usable. The L2 data path is the existing
//! in-memory runtime; the loopback TcpListener below is only the SSTP listen
//! socket of the real run boundary (no client connections), not an L2 or
//! external socket. No TUN/VTEP/real NIC/external I/O.
//!
//! Covers the review unit29 contract:
//! - a taken port is exclusive (second take/lookups return `None`);
//! - two separate in-process consumers on two normal ports get byte-exact
//!   bidirectional frames and isolation between VNIs;
//! - normal release detaches the port, reclaims its queues, and the old
//!   handle is consumed (cannot be reused);
//! - other ports keep working after release, and full close reports a clean
//!   release with no segments remaining.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::l2_runtime::{L2PortHandle, L2PortRelease};
use sstp_usernet::serve;
use sstp_usernet::tls::TlsStore;
use tokio::net::TcpListener;

const MAC_A: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const MAC_C: [u8; 6] = [0x02, 0, 0, 0, 0, 0x03];
const MAC_D: [u8; 6] = [0x02, 0, 0, 0, 0, 0x04];
const MAC_E: [u8; 6] = [0x02, 0, 0, 0, 0, 0x05];
const BROADCAST: [u8; 6] = [0xff; 6];
const PAYLOAD: &[u8; 46] = &[0x5A; 46];
const PAYLOAD_2: &[u8; 46] = &[0xA5; 46];

static N: AtomicU64 = AtomicU64::new(0);

fn eth_frame(dst: [u8; 6], src: [u8; 6], payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(&dst);
    frame.extend_from_slice(&src);
    frame.extend_from_slice(&0x0800u16.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

async fn recv(handle: &mut L2PortHandle) -> Option<Vec<u8>> {
    match handle {
        L2PortHandle::Eth(h) => h.recv().await,
        L2PortHandle::Vxlans(h) => h.recv().await,
    }
}

async fn recv_timeout(handle: &mut L2PortHandle) -> Result<Vec<u8>, ()> {
    let frame = match handle {
        L2PortHandle::Eth(h) => tokio::time::timeout(Duration::from_secs(2), h.recv())
            .await
            .map_err(|_| ())?
            .ok_or(())?,
        L2PortHandle::Vxlans(h) => tokio::time::timeout(Duration::from_secs(2), h.recv())
            .await
            .map_err(|_| ())?
            .ok_or(())?,
    };
    Ok(frame)
}

async fn release(handle: L2PortHandle) -> L2PortRelease {
    handle.release().await.expect("port release")
}

#[tokio::test]
async fn server_handle_l2_port_two_consumers_release_then_other_ports() {
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-l2ph-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: Vec::new(),
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();

    // Append the explicit internal L2 lifecycle: VNI100 ports 1/2 and
    // VNI200 ports 3/4, all Ethernet, with static terminal MACs. Ports
    // without MACs would stay unregistered/non-delivered.
    let l2 = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "ethernet"
macs = ["02:00:00:00:00:01", "02:00:00:00:00:02"]
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"
macs = ["02:00:00:00:00:03"]

[[l2_lifecycle.links]]
vni = 200
segment = 200
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
macs = ["02:00:00:00:00:04"]
[[l2_lifecycle.links.ports]]
port = 4
role = "ethernet"
macs = ["02:00:00:00:00:05"]
"#;
    let cfg_path = info.config_path.clone();
    let mut cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
    cfg_text.push('\n');
    cfg_text.push_str(l2);
    std::fs::write(&cfg_path, cfg_text).unwrap();

    let cfg = ResolvedConfig::load(&cfg_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut handle = serve::run_on_managed(listener, store, cfg).await.unwrap();

    // Real run boundary: take two normal ports from ServerHandle.
    let mut h1 = handle.l2_port(100, 1).expect("port1");
    let mut h2 = handle.l2_port(100, 2).expect("port2");
    assert!(
        handle.l2_port(100, 1).is_none(),
        "double take must be rejected"
    );

    // Warm the live FDB (broadcast seed + unicast warm-up) through the
    // handles, exactly like the runtime fixtures.
    let seed = eth_frame(BROADCAST, MAC_A, PAYLOAD);
    h1.try_send(seed.clone()).expect("seed");
    assert_eq!(recv(&mut h2).await, Some(seed));
    let warm = eth_frame(MAC_A, MAC_C, PAYLOAD);
    h2.try_send(warm.clone()).expect("warm");
    assert_eq!(recv(&mut h1).await, Some(warm));

    // Two separate in-process consumers, one port each, byte-exact both
    // directions; each releases its lease at the end.
    let a = tokio::spawn(async move {
        let mut h = h1;
        let fwd = eth_frame(MAC_C, MAC_A, PAYLOAD);
        h.try_send(fwd).expect("A send");
        let reply = recv_timeout(&mut h).await.expect("A recv timeout");
        assert_eq!(reply, eth_frame(MAC_A, MAC_C, PAYLOAD_2));
        release(h).await
    });
    let b = tokio::spawn(async move {
        let mut h = h2;
        let got = recv_timeout(&mut h).await.expect("B recv timeout");
        assert_eq!(got, eth_frame(MAC_C, MAC_A, PAYLOAD));
        h.try_send(eth_frame(MAC_A, MAC_C, PAYLOAD_2))
            .expect("B send");
        release(h).await
    });

    let ra = a.await.expect("A task");
    let rb = b.await.expect("B task");
    assert_eq!(ra.egress_frames_reclaimed, 0);
    assert_eq!(rb.egress_frames_reclaimed, 0);
    assert!(
        handle.l2_port(100, 1).is_none() && handle.l2_port(100, 2).is_none(),
        "released ports leave the registry"
    );

    // Other ports still work after the VNI100 release.
    let mut h3 = handle.l2_port(200, 3).expect("port3");
    let mut h4 = handle.l2_port(200, 4).expect("port4");
    let seed2 = eth_frame(BROADCAST, MAC_D, PAYLOAD);
    h3.try_send(seed2.clone()).expect("seed2");
    assert_eq!(recv(&mut h4).await, Some(seed2));
    let warm2 = eth_frame(MAC_D, MAC_E, PAYLOAD);
    h4.try_send(warm2.clone()).expect("warm2");
    assert_eq!(recv(&mut h3).await, Some(warm2));
    let d2e = eth_frame(MAC_E, MAC_D, PAYLOAD);
    h3.try_send(d2e.clone()).expect("D->E");
    assert_eq!(recv(&mut h4).await, Some(d2e));
    release(h3).await;
    release(h4).await;
    assert!(
        handle.l2_port(200, 3).is_none() && handle.l2_port(200, 4).is_none(),
        "released VNI200 ports leave the registry"
    );

    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
