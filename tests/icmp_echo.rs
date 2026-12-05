//! R08d: external ICMP Echo relay and safe degradation (T13–T17).
//!
//! The real external Echo Reply path requires a non-privileged Ping Socket,
//! which is BLOCKED in this environment. These tests verify the safe
//! degradation (auto/disabled/enabled) and that no pseudo-success is produced;
//! the real-reply assertions (T13/T17) remain BLOCKED and are recorded as such.

mod common;

use std::net::Ipv4Addr;
use std::sync::Arc;

use common::{handshake, ppp, Client};
use sstp_usernet::config::ResolvedConfig;
use sstp_usernet::init::{generate, CertMode, InitOptions};
use sstp_usernet::serve::{self, ServerHandle};
use sstp_usernet::tls::TlsStore;
use tokio::net::TcpListener;

fn cleanup(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Start a server with the given icmp_echo mode and external_access.
/// For `enabled` mode in an environment without a Ping Socket, returns Err.
async fn setup(mode: &str, external_access: bool) -> Result<(common::Env, ServerHandle), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("sstp-icmp-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let info = generate(&InitOptions {
        output_dir: dir.join("config"),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: CertMode::Test,
        client_to_client: true,
        external_access,
        allow_cidrs: vec![],
        icmp_echo: mode.into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    // Force the icmp_echo mode in the generated config.
    let cfg_text = std::fs::read_to_string(&info.config_path).unwrap();
    let patched: String = cfg_text
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("icmp_echo =") {
                format!("icmp_echo = \"{mode}\"")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&info.config_path, patched).unwrap();
    let cfg = ResolvedConfig::load(&info.config_path).unwrap();
    let store = Arc::new(TlsStore::load(&cfg.cert_file, &cfg.key_file, Some("localhost")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = serve::run_on_managed(listener, store, cfg).await?;
    Ok((
        common::Env {
            addr,
            ca: info.test_ca_path.unwrap(),
            cert: info.cert_path,
            dir,
        },
        handle,
    ))
}

/// Build an IPv4 ICMP Echo Request (type 8) of the given total length.
fn icmp_echo_request(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    ident: u16,
    seq: u16,
    payload: &[u8],
) -> Vec<u8> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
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
        ip.set_hop_limit(64);
        ip.clear_flags();
        ip.set_dont_frag(true);
    }
    {
        let mut ic = Icmpv4Packet::new_unchecked(&mut buf[20..]);
        ic.set_msg_type(Icmpv4Message::EchoRequest);
        ic.set_msg_code(0);
        ic.set_checksum(0);
        ic.set_echo_ident(ident);
        ic.set_echo_seq_no(seq);
        ic.data_mut().copy_from_slice(payload);
        ic.fill_checksum();
    }
    {
        let mut ip = Ipv4Packet::new_unchecked(&mut buf);
        ip.fill_checksum();
    }
    buf
}

async fn lcp_echo_alive(tls: &mut Client) {
    common::send_data(
        tls,
        &ppp(
            sstp_usernet::ppp::PROTO_LCP,
            &sstp_usernet::ppp::build_lcp(
                sstp_usernet::ppp::LcpCode::EchoRequest as u8,
                1,
                &[0, 0, 0, 0],
            )
            .unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(tls, 3).await.expect("lcp echo reply");
    assert_eq!(proto, sstp_usernet::ppp::PROTO_LCP);
    assert_eq!(
        sstp_usernet::ppp::parse_lcp(&pl).unwrap().code,
        sstp_usernet::ppp::LcpCode::EchoReply as u8
    );
}

#[tokio::test]
async fn auto_mode_external_icmp_no_pseudo_reply_session_alive() {
    let (env, handle) = match setup("auto", true).await {
        Ok(v) => v,
        Err(e) => panic!("auto mode should start even without Ping Socket: {e}"),
    };
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    // Probe: in a Ping-Socket-capable environment a real reply may arrive; only
    // assert "no pseudo-success" when the relay is actually disabled.
    let ping_ok = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::ICMPV4),
    )
    .is_ok();
    let req = icmp_echo_request(ip, Ipv4Addr::new(8, 8, 8, 8), 0x1111, 0x2222, b"ping");
    common::send_data(&mut tls, &ppp(0x0021, &req)).await;
    if !ping_ok {
        assert!(
            common::try_read_ppp(&mut tls, 2).await.is_none(),
            "no pseudo-success Echo Reply must be produced"
        );
    } else {
        let _ = common::try_read_ppp(&mut tls, 2).await;
    }
    // The session is still alive (LCP Echo answered).
    lcp_echo_alive(&mut tls).await;
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn disabled_mode_no_icmp_and_session_alive() {
    let (env, handle) = setup("disabled", true).await.expect("disabled starts");
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    let req = icmp_echo_request(ip, Ipv4Addr::new(8, 8, 8, 8), 1, 2, b"x");
    common::send_data(&mut tls, &ppp(0x0021, &req)).await;
    assert!(common::try_read_ppp(&mut tls, 2).await.is_none());
    lcp_echo_alive(&mut tls).await;
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn enabled_mode_errors_without_ping_socket() {
    // Probe first: if the environment actually allows Ping Sockets, this test is N/A.
    let probe = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::ICMPV4),
    );
    if probe.is_ok() {
        // Ping Socket available: enabled mode should start; nothing to assert here.
        return;
    }
    let r = setup("enabled", true).await;
    assert!(
        r.is_err(),
        "enabled mode must fail startup when the Ping Socket is unavailable"
    );
}

#[tokio::test]
async fn external_access_false_starts_without_ping() {
    // external_access=false must not open a Ping Socket regardless of mode.
    let (env, handle) = setup("auto", false).await.expect("starts");
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    lcp_echo_alive(&mut tls).await;
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn bad_checksum_external_icmp_no_reply() {
    let (env, handle) = setup("auto", true).await.expect("starts");
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    let mut req = icmp_echo_request(ip, Ipv4Addr::new(8, 8, 8, 8), 3, 4, b"bad");
    // Corrupt the ICMP checksum.
    let n = req.len();
    req[20 + 2] ^= 0xFF;
    req[20 + 3] ^= 0xFF;
    let _ = n;
    common::send_data(&mut tls, &ppp(0x0021, &req)).await;
    assert!(common::try_read_ppp(&mut tls, 2).await.is_none());
    lcp_echo_alive(&mut tls).await;
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn auto_mode_internal_router_ping_works() {
    // Internal IP ping (client -> virtual router) must work regardless of the
    // external Ping Socket availability; NOT evidence from LCP Echo.
    let (env, handle) = setup("auto", true).await.expect("starts");
    let (mut tls, ip) = handshake(&env, "alice", "clientPass").await;
    let server_ip = Ipv4Addr::new(10, 100, 0, 1);
    let req = icmp_echo_request(ip, server_ip, 0x2222, 0x3333, b"internal");
    common::send_data(&mut tls, &ppp(0x0021, &req)).await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3)
        .await
        .expect("internal router echo reply");
    assert_eq!(proto, 0x0021);
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, Ipv4Packet};
    let ipv4 = Ipv4Packet::new_checked(&pl).unwrap();
    assert_eq!(ipv4.src_addr(), server_ip);
    assert_eq!(ipv4.dst_addr(), ip);
    let ic = Icmpv4Packet::new_checked(ipv4.payload()).unwrap();
    assert_eq!(ic.msg_type(), Icmpv4Message::EchoReply);
    assert_eq!(ic.echo_ident(), 0x2222);
    assert_eq!(ic.echo_seq_no(), 0x3333);
    assert_eq!(ic.data(), b"internal");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}
