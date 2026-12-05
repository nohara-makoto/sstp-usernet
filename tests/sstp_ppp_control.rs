//! R08c-1: SSTP/PPP control state machines and data-path safety.
//!
//! Exercises the real `serve` handshake with a scripted client (using our
//! modules — the independent fixed-bytes client is `tests/serve_handshake.rs`):
//! - SSTP Echo Request/Response, Call Disconnect/Ack, Call Abort, and rejection
//!   of unexpected/duplicate control messages;
//! - PPP LCP Configure Nak/Reject, Terminate/Ack, Echo/Reply, Identifier
//!   matching and duplicate handling, and Protocol-Reject for CCP/IPv6CP;
//! - IPv4 is not forwarded before IPCP and the data path closes on
//!   renegotiation/termination.

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use common::{
    connect, finish_handshake, handshake, ppp, read_ppp, read_raw_status, send_ctrl, send_data,
    setup_restart, try_read_raw, ReadStatus,
};
use sstp_usernet::ppp as p;
use sstp_usernet::sstp::{
    build_control, parse_frame, Attribute, Frame, MessageType, ATTR_STATUS_INFO,
    STATUS_ATTRIB_NOT_SUPPORTED_IN_MSG,
};

fn cleanup(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

async fn server_config_req(tls: &mut common::Client) -> p::Lcp {
    let (proto, pl) = read_ppp(tls).await;
    assert_eq!(proto, p::PROTO_LCP, "expected server LCP Configure-Request");
    p::parse_lcp(&pl).unwrap()
}

// ------------------------------------------------------------------ SSTP control

#[tokio::test]
async fn sstp_echo_request_is_answered() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    send_ctrl(&mut tls, MessageType::EchoRequest, &[]).await;
    let c = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("echo response");
    assert_eq!(c.msg_type, MessageType::EchoResponse);
    assert!(c.attributes.is_empty());
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_call_disconnect_is_acked_and_closes() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    send_ctrl(&mut tls, MessageType::CallDisconnect, &[]).await;
    let c = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("disconnect ack");
    assert_eq!(c.msg_type, MessageType::CallDisconnectAck);
    // After the ack the server must actually close the connection (EOF), not
    // merely go idle: distinguish a real close from a recv timeout.
    match read_raw_status(&mut tls, 5).await {
        ReadStatus::Closed => {}
        ReadStatus::Timeout => panic!("server did not close the connection (timeout)"),
        ReadStatus::Got(..) => panic!("unexpected frame after Call Disconnect Ack"),
    }
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_call_abort_closes() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    send_ctrl(&mut tls, MessageType::CallAbort, &[]).await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "connection must close after Call Abort"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_unexpected_control_triggers_abort() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A Call Connect Request is not valid in the established state.
    send_ctrl(&mut tls, MessageType::CallConnectRequest, &[]).await;
    let c = common::try_read_ctrl(&mut tls, 3).await.expect("abort");
    assert_eq!(c.msg_type, MessageType::CallAbort);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_duplicate_call_connected_triggers_abort() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A second Call Connected after establishment is a state violation.
    send_ctrl(&mut tls, MessageType::CallConnected, &[]).await;
    let c = common::try_read_ctrl(&mut tls, 3).await.expect("abort");
    assert_eq!(c.msg_type, MessageType::CallAbort);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_keepalive_sends_echo_and_detects_timeout() {
    // hello interval 1s, echo timeout 1s.
    let (env, handle) = common::setup_hello(4, 1, 1, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    let mut got_echo = false;
    let mut answered = false;
    let mut closed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        match try_read_raw(&mut tls, 2).await {
            None => {
                closed = true;
                break;
            }
            Some((raw, ctl)) => {
                if ctl {
                    if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                        if c.msg_type == MessageType::EchoRequest {
                            got_echo = true;
                            if !answered {
                                send_ctrl(&mut tls, MessageType::EchoResponse, &[]).await;
                                answered = true;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(got_echo, "server must send an Echo Request when idle");
    assert!(answered, "client answered the first Echo Request");
    assert!(closed, "server must close after an unanswered Echo Request");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

// ------------------------------------------------------------------ LCP control

#[tokio::test]
async fn lcp_echo_request_is_answered_after_open() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // Echo data = Magic-Number(4) + Data (RFC 1661 §5.8).
    let mut echo = vec![0x11u8, 0x22, 0x33, 0x44]; // peer Magic-Number
    echo.extend_from_slice(&[0xAA, 0xBB, 0xCC]); // Data
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 7, &echo).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::EchoReply as u8);
    assert_eq!(l.id, 7, "Identifier copied from request");
    assert_eq!(l.data.len(), 7, "Magic-Number(4) + Data(3)");
    assert_eq!(&l.data[4..], &[0xAA, 0xBB, 0xCC], "Data preserved");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_echo_with_bad_magic_length_is_discarded() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A 3-byte "Magic-Number" is malformed: silently discard, no reply.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 7, &[1, 2, 3]).unwrap(),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut tls, 1).await.is_none(),
        "malformed Echo must not be answered"
    );
    // Session is still alive: a valid Echo is answered.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 8, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    assert_eq!(p::parse_lcp(&pl).unwrap().code, p::LcpCode::EchoReply as u8);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_terminate_is_acked_and_closes() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::TerminateRequest as u8, 3, &[]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3)
        .await
        .expect("terminate ack");
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::TerminateAck as u8);
    assert_eq!(l.id, 3);
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "connection must close after LCP Terminate Ack"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_renegotiation_closes_data_path() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A fresh Configure-Request after open is a renegotiation attempt.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 5, &[]).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "data path must close on renegotiation (no reply, connection dropped)"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn ccp_and_ipv6cp_are_protocol_rejected_and_session_survives() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    for proto in [p::PROTO_CCP, p::PROTO_IPV6CP] {
        send_data(&mut tls, &ppp(proto, &[0x01, 0x02, 0x03])).await;
        let (rproto, pl) = common::try_read_ppp(&mut tls, 3)
            .await
            .unwrap_or_else(|| panic!("protocol reject for {proto:#06x}"));
        assert_eq!(rproto, p::PROTO_LCP);
        let l = p::parse_lcp(&pl).unwrap();
        assert_eq!(l.code, p::LcpCode::ProtocolReject as u8);
        assert_eq!(u16::from_be_bytes([l.data[0], l.data[1]]), proto);
    }
    // The session is still alive: an LCP Echo is answered.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (rproto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(rproto, p::PROTO_LCP);
    assert_eq!(p::parse_lcp(&pl).unwrap().code, p::LcpCode::EchoReply as u8);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_unsupported_option_is_rejected() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    // Unsupported option type 0x07 (e.g. PFC), length 2 (no value).
    let opts = vec![0x07u8, 0x02];
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &opts).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::ConfigureReject as u8);
    assert_eq!(l.data, opts, "the unsupported option must be echoed");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_wrong_auth_protocol_is_nakd() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    // Auth-Protocol = PAP (0xC023, algo 0x00): type 3, len 5 (2 proto + 1 algo).
    let opts = vec![0x03u8, 0x05, 0xC0, 0x23, 0x00];
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &opts).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::ConfigureNak as u8);
    let nak = p::parse_options(&l.data).unwrap();
    assert!(
        nak.iter()
            .any(|(t, v)| *t == p::LCP_OPT_AUTH_PROTOCOL && v.as_slice() == [0xC2, 0x23, 0x81]),
        "Nak must offer MS-CHAPv2"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_terminate_during_negotiation_is_acked() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::TerminateRequest as u8, 3, &[]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::TerminateAck as u8);
    assert_eq!(l.id, 3);
    assert!(try_read_raw(&mut tls, 3).await.is_none());
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_echo_before_open_is_discarded() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    // Echo before LCP Opened: silently discard (§5.8), no Echo-Reply.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 5, &[0, 0, 0, 0, 1, 2, 3]).unwrap(),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut tls, 1).await.is_none(),
        "Echo before LCP Opened must be silently discarded"
    );
    // The negotiation continues: a valid client ConfigReq is still Ack'd.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_wrong_identifier_is_ignored_then_correct_ack_opens() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Clean client ConfigReq.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    // Wrong Identifier on the Ack of our request: must be ignored (no CHAP yet).
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, 99, &lcp1.data).unwrap(),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut tls, 1).await.is_none(),
        "wrong Identifier must not open LCP"
    );
    // Correct Identifier opens LCP -> CHAP challenge arrives.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        ),
    )
    .await;
    let (proto, _pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_CHAP, "LCP opened with correct Identifier");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_duplicate_config_req_is_idempotently_acked() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    let req = ppp(
        p::PROTO_LCP,
        &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
    );
    send_data(&mut tls, &req).await;
    send_data(&mut tls, &req).await;
    for _ in 0..2 {
        let (proto, pl) = read_ppp(&mut tls).await;
        assert_eq!(proto, p::PROTO_LCP);
        let l = p::parse_lcp(&pl).unwrap();
        assert_eq!(l.code, p::LcpCode::ConfigureAck as u8);
        assert_eq!(l.id, 9);
    }
    // Now ack our request -> CHAP.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        ),
    )
    .await;
    let (proto, _pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_CHAP);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_auth_protocol_reject_fails_negotiation() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Reject our Authentication-Protocol option.
    let rej = p::build_options(&[(p::LCP_OPT_AUTH_PROTOCOL, vec![0xC2, 0x23, 0x81])]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp1.id, &rej).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "rejecting the auth protocol must fail the negotiation"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

// ------------------------------------------------------- data-path gating

#[tokio::test]
async fn ipv4_before_ipcp_is_not_forwarded_but_after_is() {
    // client_to_client defaults to true; Bob is fully established first.
    let (env, handle) = common::setup(false, &[]).await;
    let (mut bob, bob_ip) = handshake(&env, "bob", "bobPass").await;
    let (mut alice, leaf, nonce) = connect(&env).await;

    // Alice sends an IPv4 datagram to Bob BEFORE LCP/IPCP (no assigned IP yet).
    let pre = common::ipv4_udp_ext(Ipv4Addr::new(10, 100, 0, 50), bob_ip, 5678, 64, b"pre");
    send_data(&mut alice, &ppp(0x0021, &pre)).await;
    assert!(
        common::try_read_ppp(&mut bob, 1).await.is_none(),
        "IPv4 before IPCP must not be forwarded"
    );

    // Complete Alice's handshake.
    let alice_ip = finish_handshake(&mut alice, &leaf, nonce, "alice", "clientPass", None).await;

    // After open, the same datagram is delivered to Bob.
    let post = common::ipv4_udp_ext(alice_ip, bob_ip, 5678, 64, b"post");
    send_data(&mut alice, &ppp(0x0021, &post)).await;
    let (proto, pl) = common::try_read_ppp(&mut bob, 3)
        .await
        .expect("post-open datagram must be forwarded");
    assert_eq!(proto, 0x0021);
    let ip = netstack_smoltcp::smoltcp::wire::Ipv4Packet::new_checked(&pl).unwrap();
    assert_eq!(ip.src_addr(), alice_ip);
    assert_eq!(ip.dst_addr(), bob_ip);

    drop(alice);
    drop(bob);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn data_frame_with_bogus_protocol_closes() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // A well-formed data frame carrying an unknown PPP protocol field.
    send_data(&mut tls, &ppp(0x0022, &[0xde, 0xad, 0xbe, 0xef])).await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "unexpected PPP protocol after open must close the data path"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn data_path_closed_on_disconnect_releases_ip_for_reuse() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, ip_a) = handshake(&env, "alice", "clientPass").await;
    send_ctrl(&mut tls, MessageType::CallDisconnect, &[]).await;
    let _ = common::try_read_ctrl(&mut tls, 3).await;
    drop(tls);
    // The server must reclaim the reservation, so Alice can reconnect (same IP).
    let (_tls2, ip_b) = handshake(&env, "alice", "clientPass").await;
    assert_eq!(ip_a, ip_b, "released IP must be reused after disconnect");
    handle.shutdown().await;
    cleanup(&env.dir);
}

// ---------------------------------------------- R08c-1a: state-machine hardening

#[tokio::test]
async fn lcp_magic_collision_is_nakd_with_new_magic() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Extract the server's Magic-Number from its Configure-Request.
    let sopts = p::parse_options(&lcp1.data).unwrap();
    let server_magic = sopts
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .and_then(|(_, v)| {
            v.len()
                .eq(&4)
                .then(|| u32::from_be_bytes(v[..4].try_into().unwrap()))
        })
        .expect("server advertises a Magic-Number");
    // Echo the server's Magic-Number back in our Configure-Request: collision.
    let mut opts = Vec::new();
    opts.extend_from_slice(&[p::LCP_OPT_MAGIC_NUMBER, 6]);
    opts.extend_from_slice(&server_magic.to_be_bytes());
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &opts).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::ConfigureNak as u8, "collision -> Nak");
    let nak = p::parse_options(&l.data).unwrap();
    let new_magic = nak
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .and_then(|(_, v)| {
            v.len()
                .eq(&4)
                .then(|| u32::from_be_bytes(v[..4].try_into().unwrap()))
        })
        .expect("Nak carries a Magic-Number");
    assert_ne!(
        new_magic, server_magic,
        "Nak must suggest a different Magic-Number"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_reject_optional_mru_is_removed_and_resent() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Reject the (optional) MRU option, echoing the exact bytes received.
    let mru_opt = p::parse_options(&lcp1.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .cloned()
        .unwrap();
    let rej = p::build_options(&[mru_opt]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp1.id, &rej).unwrap(),
        ),
    )
    .await;
    // Server resends its Configure-Request with a new Identifier, no MRU.
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::ConfigureRequest as u8);
    assert_ne!(l.id, lcp1.id, "Identifier updated on content change");
    let opts = p::parse_options(&l.data).unwrap();
    assert!(
        !opts.iter().any(|(t, _)| *t == p::LCP_OPT_MRU),
        "rejected MRU must be removed"
    );
    assert!(
        opts.iter().any(|(t, _)| *t == p::LCP_OPT_AUTH_PROTOCOL),
        "Auth-Protocol retained"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_restart_timer_retransmits_then_expires() {
    // restart 1s, max_configure 2, handshake deadline 6s.
    let (env, handle) = setup_restart(4, 1, 2, 6, false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    // Read the initial Configure-Request, then stay silent.
    let (_proto, _pl) = read_ppp(&mut tls).await;
    let mut config_reqs = 0;
    let mut closed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        match read_raw_status(&mut tls, 2).await {
            ReadStatus::Closed => {
                closed = true;
                break;
            }
            ReadStatus::Timeout => continue,
            ReadStatus::Got(raw, ctl) => {
                if !ctl {
                    if let Ok((Frame::Data(d), _)) = parse_frame(&raw) {
                        if let Ok((proto, pl)) = p::split(&d) {
                            if proto == p::PROTO_LCP {
                                if let Ok(l) = p::parse_lcp(pl) {
                                    if l.code == p::LcpCode::ConfigureRequest as u8 {
                                        config_reqs += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        config_reqs >= 2,
        "server must retransmit its Configure-Request on the Restart timer (saw {config_reqs})"
    );
    assert!(
        closed,
        "server must actually close the connection after Max-Configure (not just go idle)"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn sstp_invalid_attribute_triggers_abort_with_status_info() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    // Echo Request carrying an attribute is invalid (must have none).
    send_ctrl(
        &mut tls,
        MessageType::EchoRequest,
        &[Attribute {
            id: ATTR_STATUS_INFO,
            value: vec![0, 0, 0, 0, 0, 0, 0, 0],
        }],
    )
    .await;
    let c = common::try_read_ctrl(&mut tls, 3).await.expect("abort");
    assert_eq!(c.msg_type, MessageType::CallAbort);
    // The Abort must carry a Status Info attribute with a spec status value.
    let si = c
        .attributes
        .iter()
        .find(|a| a.id == ATTR_STATUS_INFO)
        .expect("Status Info attribute");
    let (_id, status, _rest) = sstp_usernet::sstp::parse_status_info(&si.value).unwrap();
    assert_eq!(status, STATUS_ATTRIB_NOT_SUPPORTED_IN_MSG);
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn queue_full_does_not_block_shutdown() {
    // Establish a session, then flood Echo Requests without reading replies so
    // the writer/queue backs up; a full queue must not block shutdown.
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;
    for _ in 0..500 {
        // Ignore write errors: the server may close under backpressure.
        let _ = tls
            .write_all(&build_control(MessageType::EchoRequest, &[]).unwrap())
            .await;
    }
    let _ = tls.flush().await;
    // Shut the server down; it must complete within the deadline despite the
    // backlog (a full writer queue must not block shutdown).
    assert!(
        tokio::time::timeout(Duration::from_secs(8), handle.shutdown())
            .await
            .is_ok(),
        "shutdown did not complete within the deadline under queue backpressure"
    );
    // The client connection must be closed (recv yields None/EOF).
    let _ = try_read_raw(&mut tls, 3).await;
    drop(tls);
    cleanup(&env.dir);
}

// ---------------------------------------------- R08c-1b: negotiation state/result

#[tokio::test]
async fn lcp_bad_request_after_ack_invalidates() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    // Good ConfigReq -> Ack (client opened).
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    // A new inappropriate ConfigReq -> Reject; the peer's opened state is invalidated.
    let bad = vec![0x07u8, 0x02];
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 10, &bad).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureReject as u8
    );
    // A subsequent good ConfigReq is Ack'd again (state was invalidated, not stuck).
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 11, &[]).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_old_ack_after_nak_ignored() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await; // id = 1
                                                  // Client ConfigReq so the client direction opens.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    // Nak our ConfigReq (offer a different MRU) -> server resends with a new id.
    let nak = p::build_options(&[(p::LCP_OPT_MRU, (1400u16).to_be_bytes().to_vec())]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    assert_eq!(lcp2.code, p::LcpCode::ConfigureRequest as u8);
    assert_ne!(lcp2.id, lcp1.id, "Identifier bumped on renegotiation");
    // Old Ack (id = 1) must NOT open LCP.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp1.id, &lcp1.data).unwrap(),
        ),
    )
    .await;
    assert!(
        common::try_read_ppp(&mut tls, 1).await.is_none(),
        "old Identifier Ack must not open LCP"
    );
    // Ack the new ConfigReq -> both directions open -> CHAP.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp2.id, &lcp2.data).unwrap(),
        ),
    )
    .await;
    let (proto, _pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_CHAP, "correct Identifier opens LCP");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_reject_does_not_resurrect() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await; // id = 1, MRU+Auth+Magic
                                                  // Reject MRU (echo the exact bytes).
    let mru_opt = p::parse_options(&lcp1.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .cloned()
        .unwrap();
    let rej_mru = p::build_options(&[mru_opt]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp1.id, &rej_mru).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    assert_eq!(lcp2.code, p::LcpCode::ConfigureRequest as u8);
    let o2 = p::parse_options(&lcp2.data).unwrap();
    assert!(!o2.iter().any(|(t, _)| *t == p::LCP_OPT_MRU), "MRU removed");
    assert!(
        o2.iter().any(|(t, _)| *t == p::LCP_OPT_AUTH_PROTOCOL),
        "Auth kept"
    );
    // Reject Magic too (echo the exact bytes from lcp2).
    let magic_opt = o2
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .cloned()
        .unwrap();
    let rej_magic = p::build_options(&[magic_opt]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp2.id, &rej_magic).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp3 = p::parse_lcp(&pl).unwrap();
    assert_eq!(lcp3.code, p::LcpCode::ConfigureRequest as u8);
    let o3 = p::parse_options(&lcp3.data).unwrap();
    assert!(
        !o3.iter().any(|(t, _)| *t == p::LCP_OPT_MRU),
        "MRU still removed"
    );
    assert!(
        !o3.iter().any(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER),
        "Magic removed"
    );
    assert!(
        o3.iter().any(|(t, _)| *t == p::LCP_OPT_AUTH_PROTOCOL),
        "Auth kept"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn negotiated_mru_reflected_to_router() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut bob, bob_ip) = handshake(&env, "bob", "bobPass").await;
    let (mut alice, alice_ip) =
        common::handshake_with_mru(&env, "alice", "clientPass", Some(200)).await;
    // 250-byte IPv4 to Alice exceeds her advertised MRU (200) -> dropped.
    let big = common::ipv4_udp_ext(bob_ip, alice_ip, 5678, 64, &[0u8; 250 - 28]);
    send_data(&mut bob, &ppp(0x0021, &big)).await;
    assert!(
        common::try_read_ppp(&mut alice, 1).await.is_none(),
        "oversized dropped"
    );
    // 150-byte fits -> delivered.
    let small = common::ipv4_udp_ext(bob_ip, alice_ip, 5678, 64, &[0u8; 150 - 28]);
    send_data(&mut bob, &ppp(0x0021, &small)).await;
    assert!(
        common::try_read_ppp(&mut alice, 3).await.is_some(),
        "small delivered"
    );
    drop(alice);
    drop(bob);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_magic_nak_then_echo() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await; // id = 1, magic M1
    let sopts = p::parse_options(&lcp1.data).unwrap();
    let m1 = sopts
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .and_then(|(_, v)| {
            v.len()
                .eq(&4)
                .then(|| u32::from_be_bytes(v[..4].try_into().unwrap()))
        })
        .unwrap();
    // Nak the server's Magic-Number with a different value.
    let nak = p::build_options(&[(
        p::LCP_OPT_MAGIC_NUMBER,
        0xDEADBEEFu32.to_be_bytes().to_vec(),
    )])
    .unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    assert_eq!(lcp2.code, p::LcpCode::ConfigureRequest as u8);
    assert_ne!(lcp2.id, lcp1.id);
    let m2 = p::parse_options(&lcp2.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .and_then(|(_, v)| {
            v.len()
                .eq(&4)
                .then(|| u32::from_be_bytes(v[..4].try_into().unwrap()))
        })
        .unwrap();
    assert_ne!(m2, m1, "new Magic-Number differs from the old");
    assert_ne!(m2, 0xDEADBEEF, "server does not adopt the peer's Nak value");
    // Complete the handshake (client ConfigReq + Ack lcp2 + CHAP/CB/IPCP).
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp2.id, &lcp2.data).unwrap(),
        ),
    )
    .await;
    let _ip = common::complete_after_lcp(&mut tls, &leaf, nonce, "alice", "clientPass").await;
    // Echo after open works and uses the new Magic-Number.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::EchoReply as u8);
    assert_eq!(
        &l.data[0..4],
        &m2.to_be_bytes(),
        "Echo uses the new Magic-Number"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn ipcp_nak_server_ip_fails() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    common::lcp_handshake(&mut tls, None).await;
    common::auth_and_call_connected(&mut tls, &leaf, nonce, "alice", "clientPass").await;
    // Server IPCP ConfigReq (id = 3).
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_IPCP);
    let ipcp1 = p::parse_ipcp_configure(&pl).unwrap();
    assert_eq!(ipcp1.id, 3);
    // Client Naks the server IP with a different address: must fail (client
    // cannot change the configured server IP).
    let nak =
        p::build_ipcp_nak(ipcp1.id, &[(p::IPCP_OPT_IP_ADDRESS, vec![10, 100, 0, 99])]).unwrap();
    send_data(&mut tls, &ppp(p::PROTO_IPCP, &nak)).await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "a Nak changing the server IP must close the connection"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_renegotiation_blocks_ipv4() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut bob, bob_ip) = handshake(&env, "bob", "bobPass").await;
    let (mut alice, alice_ip) = handshake(&env, "alice", "clientPass").await;
    // Alice initiates an LCP renegotiation after open.
    send_data(
        &mut alice,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 5, &[]).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut alice, 3).await.is_none(),
        "Alice's data path must close on renegotiation"
    );
    // Bob's IPv4 to Alice must not be delivered (Alice unregistered).
    let pkt = common::ipv4_udp_ext(bob_ip, alice_ip, 5678, 64, b"after");
    send_data(&mut bob, &ppp(0x0021, &pkt)).await;
    assert!(
        common::try_read_ppp(&mut alice, 1).await.is_none(),
        "no IPv4 forwarding after LCP renegotiation"
    );
    drop(alice);
    drop(bob);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_renegotiation_during_chap_fails() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    common::lcp_handshake(&mut tls, None).await;
    // Server sends CHAP challenge; client sends an LCP ConfigReq instead.
    let (proto, _pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_CHAP);
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 5, &[]).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "LCP renegotiation during CHAP must close the connection"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_renegotiation_during_ipcp_fails() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    common::lcp_handshake(&mut tls, None).await;
    common::auth_and_call_connected(&mut tls, &leaf, nonce, "alice", "clientPass").await;
    // Server IPCP ConfigReq; client sends an LCP ConfigReq instead.
    let (proto, _pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_IPCP);
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 5, &[]).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "LCP renegotiation during IPCP must close the connection"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

// ---------------------------------------------- R08c-2 §0: PPP option/result fixes

#[tokio::test]
async fn lcp_nak_invalid_mru_not_adopted() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    let mru1 = p::parse_options(&lcp1.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .map(|(_, v)| u16::from_be_bytes(v[..2].try_into().unwrap()))
        .unwrap();
    // Nak with an invalid (zero) MRU: must not be adopted.
    let nak = p::build_options(&[(p::LCP_OPT_MRU, 0u16.to_be_bytes().to_vec())]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    let mru2 = p::parse_options(&lcp2.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .map(|(_, v)| u16::from_be_bytes(v[..2].try_into().unwrap()))
        .unwrap();
    assert_eq!(mru2, mru1, "invalid (zero) MRU must not be adopted");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_nak_non_mschapv2_auth_fails() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Nak offering PAP (non-MS-CHAPv2): must fail.
    let nak = p::build_options(&[(p::LCP_OPT_AUTH_PROTOCOL, vec![0xC0, 0x23, 0x00])]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "a Nak offering a non-MS-CHAPv2 auth protocol must close the connection"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_reject_value_mismatch_fails() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Reject the MRU option but with a wrong value (not the one we sent).
    let rej = p::build_options(&[(p::LCP_OPT_MRU, vec![0x00, 0x01])]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp1.id, &rej).unwrap(),
        ),
    )
    .await;
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "a Reject whose value differs from the sent option must close the connection"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_nak_mru_reflected_in_confirmed_local_mru() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Nak the server's MRU to a small value; the server must adopt it.
    let nak = p::build_options(&[(p::LCP_OPT_MRU, 200u16.to_be_bytes().to_vec())]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureNak as u8, lcp1.id, &nak).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    assert_ne!(lcp2.id, lcp1.id);
    let mru2 = p::parse_options(&lcp2.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .map(|(_, v)| u16::from_be_bytes(v[..2].try_into().unwrap()))
        .unwrap();
    assert_eq!(
        mru2, 200,
        "server adopts the Nak'd MRU (confirmed local MRU)"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn lcp_magic_reject_then_echo_uses_zero() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, leaf, nonce) = connect(&env).await;
    let lcp1 = server_config_req(&mut tls).await;
    // Reject the Magic-Number option (echo exact bytes).
    let magic_opt = p::parse_options(&lcp1.data)
        .unwrap()
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .cloned()
        .unwrap();
    let rej = p::build_options(&[magic_opt]).unwrap();
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureReject as u8, lcp1.id, &rej).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    let lcp2 = p::parse_lcp(&pl).unwrap();
    assert_eq!(lcp2.code, p::LcpCode::ConfigureRequest as u8);
    assert!(
        !p::parse_options(&lcp2.data)
            .unwrap()
            .iter()
            .any(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER),
        "Magic removed"
    );
    // Complete handshake and verify Echo uses Magic-Number 0.
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 9, &[]).unwrap(),
        ),
    )
    .await;
    let (_p, pl) = read_ppp(&mut tls).await;
    assert_eq!(
        p::parse_lcp(&pl).unwrap().code,
        p::LcpCode::ConfigureAck as u8
    );
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureAck as u8, lcp2.id, &lcp2.data).unwrap(),
        ),
    )
    .await;
    let _ip = common::complete_after_lcp(&mut tls, &leaf, nonce, "alice", "clientPass").await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[0, 0, 0, 0]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::EchoReply as u8);
    assert_eq!(
        &l.data[0..4],
        &[0, 0, 0, 0],
        "unnegotiated Magic-Number is 0"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}
