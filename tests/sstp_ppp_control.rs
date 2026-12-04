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

use common::{
    connect, finish_handshake, handshake, ppp, read_ppp, send_ctrl, send_data, try_read_raw,
};
use sstp_usernet::ppp as p;
use sstp_usernet::sstp::{parse_frame, Frame, MessageType};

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
    // After the ack the server closes the connection.
    assert!(
        try_read_raw(&mut tls, 3).await.is_none(),
        "connection must close after Call Disconnect Ack"
    );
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
    let payload = [0xAAu8, 0xBB, 0xCC];
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 7, &payload).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = common::try_read_ppp(&mut tls, 3).await.expect("echo reply");
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::EchoReply as u8);
    assert_eq!(l.id, 7);
    assert_eq!(l.data, payload);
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
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 1, &[]).unwrap(),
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
async fn lcp_echo_during_negotiation_is_answered() {
    let (env, handle) = common::setup(false, &[]).await;
    let (mut tls, _leaf, _nonce) = connect(&env).await;
    let _lcp1 = server_config_req(&mut tls).await;
    send_data(
        &mut tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::EchoRequest as u8, 5, &[1, 2, 3]).unwrap(),
        ),
    )
    .await;
    let (proto, pl) = read_ppp(&mut tls).await;
    assert_eq!(proto, p::PROTO_LCP);
    let l = p::parse_lcp(&pl).unwrap();
    assert_eq!(l.code, p::LcpCode::EchoReply as u8);
    assert_eq!(l.id, 5);
    assert_eq!(l.data, vec![1, 2, 3]);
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
