//! Review 8289251789 C: real UDP/VXLAN underlay for the managed L2 runtime.
//!
//! Two independent `L2Runtime`s, each with one VXLAN port and two Ethernet
//! ports, are connected by ordinary UDP sockets on loopback with ephemeral
//! ports. This exercises real bidirectional encapsulation/decapsulation,
//! 3-port switching (VXLAN + two Ethernet), fixed-peer/source validation,
//! stats, and a normal stop/join/release. No TUN/NIC/raw socket and no
//! external reachability; the "peer" is an in-process runtime on the same
//! host. It is a socket-level integration fixture, not a production VTEP
//! deployment.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sstp_usernet::config::{ResolvedConfig, ResolvedL2Vxlan};
use sstp_usernet::l2_lifecycle::owner_for_run;
use sstp_usernet::l2_runtime::L2Runtime;
use sstp_usernet::l2_vxlan::{bind_l2_vxlan, run_l2_vxlan};
use sstp_usernet::vxlan_link::PortRole;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::time::timeout;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const LIFECYCLE_TOML: &str = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
external_access = true

[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "vxlans"
attach = true
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"
macs = ["{a}"]
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
macs = ["{b}"]
"#;

fn write_tmp(name: &str, body: &str) -> std::path::PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-l2vxlan-{name}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");
    std::fs::write(&path, body).expect("write config");
    path
}

fn build_runtime(toml: &str) -> L2Runtime {
    let path = write_tmp("lifecycle", toml);
    let resolved = ResolvedConfig::load(&path).expect("config resolves");
    let spec = resolved
        .l2_lifecycle_spec()
        .expect("explicit [l2_lifecycle] spec");
    let owner = owner_for_run(Some(spec.clone())).expect("owner");
    L2Runtime::new(owner).expect("runtime")
}

fn lifecycle_toml(a: &str, b: &str) -> String {
    LIFECYCLE_TOML.replace("{a}", a).replace("{b}", b)
}

fn reserve_ephemeral() -> SocketAddr {
    let sock = std::net::UdpSocket::bind("127.0.0.1:0").expect("reserve");
    let addr = sock.local_addr().expect("local addr");
    drop(sock);
    addr
}

fn eth_frame(src: [u8; 6], dst: [u8; 6], payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(14 + payload.len());
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&[0x08, 0x00]);
    f.extend_from_slice(payload);
    f
}

fn mac(bytes: u8) -> [u8; 6] {
    [0x02, 0x00, 0x00, 0x00, 0x00, bytes]
}

#[tokio::test]
async fn l2_vxlan_udp_real_bidirectional_three_port() {
    // rt1: port 2 = A, port 3 = B; rt2: port 2 = C, port 3 = D.
    let mut rt1 = build_runtime(&lifecycle_toml("02:00:00:00:00:02", "02:00:00:00:00:03"));
    let mut rt2 = build_runtime(&lifecycle_toml("02:00:00:00:00:04", "02:00:00:00:00:05"));
    assert_eq!(rt1.role(100, 1), Some(PortRole::Vxlans));
    assert_eq!(rt1.role(100, 2), Some(PortRole::Ethernet));
    assert_eq!(rt1.role(100, 3), Some(PortRole::Ethernet));

    let ep1 = reserve_ephemeral();
    let ep2 = reserve_ephemeral();
    assert_ne!(ep1, ep2);
    let cfg1 = ResolvedL2Vxlan {
        bind: ep1,
        peer: ep2,
        vni: 100,
        port: 1,
        underlay_mtu: 1500,
    };
    let cfg2 = ResolvedL2Vxlan {
        bind: ep2,
        peer: ep1,
        vni: 100,
        port: 1,
        underlay_mtu: 1500,
    };

    // Take the underlay leases before the connectors; the Ethernet handles
    // stay with the runtime for the local/underlay assertions.
    let h1 = rt1.take_port(100, 1).expect("rt1 vxlan lease");
    let (ing1, eg1) = h1.split_vxlans().expect("vxlan split");
    let h2 = rt2.take_port(100, 1).expect("rt2 vxlan lease");
    let (ing2, eg2) = h2.split_vxlans().expect("vxlan split");

    let sock1 = bind_l2_vxlan(&cfg1).await.expect("rt1 bind");
    let sock2 = bind_l2_vxlan(&cfg2).await.expect("rt2 bind");
    let (stop1_tx, _stop1_rx) = watch::channel(false);
    let (stop2_tx, _stop2_rx) = watch::channel(false);
    let task_stop1 = stop1_tx.clone();
    let task_stop2 = stop2_tx.clone();
    let task1 = tokio::spawn(async move { run_l2_vxlan(sock1, ing1, eg1, cfg1, task_stop1).await });
    let task2 = tokio::spawn(async move { run_l2_vxlan(sock2, ing2, eg2, cfg2, task_stop2).await });

    // Let both UDP readers attach before the first frame.
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Local 3-port switch: A -> B stays on rt1 and does not cross the
    // underlay. This is the non-VXLAN path of the same 3-port fixture.
    let local = eth_frame(mac(2), mac(3), b"local-a2b");
    {
        let a = rt1.eth_mut(100, 2).expect("rt1 eth2");
        a.try_send(local.clone()).expect("send local");
    }
    {
        let b = rt1.eth_mut(100, 3).expect("rt1 eth3");
        let got = timeout(Duration::from_secs(2), b.recv())
            .await
            .expect("local timeout")
            .expect("local B");
        assert_eq!(got, local, "local A->B must be byte-exact");
    }
    assert!(
        timeout(Duration::from_millis(300), {
            let c = rt2.eth_mut(100, 2).expect("rt2 eth2");
            c.recv()
        })
        .await
        .is_err(),
        "local frame leaked to rt2 C"
    );

    // Real underlay A -> D. rt1 does not know D, so it floods to the Vxlan
    // port; rt2 receives, learns A, and delivers to D. The frame may also be
    // flooded to rt1 B / rt2 C, which the fixture intentionally ignores.
    let under = eth_frame(mac(2), mac(5), b"underlay-a2d");
    {
        let a = rt1.eth_mut(100, 2).expect("rt1 eth2");
        a.try_send(under.clone()).expect("send underlay");
    }
    {
        let d = rt2.eth_mut(100, 3).expect("rt2 eth3");
        let got = timeout(Duration::from_secs(3), d.recv())
            .await
            .expect("underlay timeout")
            .expect("rt2 D");
        assert_eq!(got, under, "UDP A->D must be byte-exact");
    }

    // Reverse underlay D -> A.
    let back = eth_frame(mac(5), mac(2), b"underlay-d2a");
    {
        let d = rt2.eth_mut(100, 3).expect("rt2 eth3");
        d.try_send(back.clone()).expect("send back");
    }
    {
        let a = rt1.eth_mut(100, 2).expect("rt1 eth2");
        let got = timeout(Duration::from_secs(3), a.recv())
            .await
            .expect("reverse timeout")
            .expect("rt1 A");
        assert_eq!(got, back, "UDP D->A must be byte-exact");
    }

    // Normal stop/join/release on both underlays, then runtime close.
    stop1_tx.send(true).ok();
    stop2_tx.send(true).ok();
    let stats1 = task1
        .await
        .expect("connector1 task")
        .expect("connector1 result");
    let stats2 = task2
        .await
        .expect("connector2 task")
        .expect("connector2 result");
    assert!(stats1.rx_frames() > 0 && stats1.tx_frames() > 0);
    assert!(stats2.rx_frames() > 0 && stats2.tx_frames() > 0);
    assert_eq!(stats1.source_mismatch(), 0);
    assert_eq!(stats2.source_mismatch(), 0);
    assert_eq!(stats1.malformed(), 0);
    assert_eq!(stats2.malformed(), 0);
    assert_eq!(stats1.ingress_full(), 0);
    assert_eq!(stats2.ingress_full(), 0);
    assert!(!stats1.release_closed());
    assert!(!stats2.release_closed());

    let close1 = rt1.close().await;
    assert!(close1.joined, "rt1 driver joined");
    let rel1 = close1.release.expect("rt1 release");
    assert_eq!(rel1.links_removed, 1);
    assert_eq!(rel1.segments_remaining, 0);

    let close2 = rt2.close().await;
    assert!(close2.joined, "rt2 driver joined");
    let rel2 = close2.release.expect("rt2 release");
    assert_eq!(rel2.links_removed, 1);
    assert_eq!(rel2.segments_remaining, 0);
}

#[tokio::test]
async fn l2_vxlan_immediate_stop_releases_runtime_and_rebinds() {
    // A stop already set before the connector starts must still release the
    // runtime port and drain egress; it must not wait for a changed() that
    // never arrives. The same UDP address must then be re-bindable.
    let mut rt = build_runtime(&lifecycle_toml("02:00:00:00:00:02", "02:00:00:00:00:03"));
    let ep = reserve_ephemeral();
    let peer = reserve_ephemeral();
    let cfg = ResolvedL2Vxlan {
        bind: ep,
        peer,
        vni: 100,
        port: 1,
        underlay_mtu: 1500,
    };

    let h = rt.take_port(100, 1).expect("vxlan lease");
    let (ing, eg) = h.split_vxlans().expect("vxlan split");
    let sock = bind_l2_vxlan(&cfg).await.expect("bind");
    let (stop_tx, _stop_rx) = watch::channel(true);
    let task = tokio::spawn(async move { run_l2_vxlan(sock, ing, eg, cfg, stop_tx).await });

    let stats = timeout(Duration::from_secs(2), task)
        .await
        .expect("immediate stop timeout")
        .expect("immediate stop result")
        .expect("connector ok");
    assert_eq!(stats.rx_frames(), 0, "no frame should be read");
    assert_eq!(stats.tx_frames(), 0, "no frame should be sent");
    assert!(!stats.release_closed(), "normal immediate-stop release");

    let close = rt.close().await;
    assert!(close.joined, "rt driver joined after immediate stop");
    assert!(close.release.is_some(), "rt release after immediate stop");

    // The old socket is closed with the connector task; re-bind the same
    // address/port with a fresh ordinary UDP socket.
    let rebind = UdpSocket::bind(ep).await.expect("re-bind same UDP address");
    drop(rebind);
}
