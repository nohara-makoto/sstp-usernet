//! Phase 6A: SSTP keepalive (MS-SSTP §3.1.2.3 Hello Timer) auto-reproduction.
//!
//! These tests use SHORT timers via `setup_hello`/`setup_restart` (1s intervals)
//! so they never wait the 60s+ default. They exercise the real `serve` handshake
//! with a scripted client and verify, against the MS-SSTP Hello Timer rules:
//! - the server sends an Echo Request when the link is idle;
//! - a normal Echo Response keeps the link alive;
//! - ANY received SSTP packet (here a PPP LCP Echo carried in a Data frame)
//!   restarts the Hello timer and prevents a spurious timeout;
//! - a Data packet received while an Echo Request is outstanding still resets
//!   the timer (no false timeout when data is flowing but Echo Response is not);
//! - a client-initiated Echo Request is answered with an Echo Response;
//! - simultaneous bidirectional Echo Requests do not break the link;
//! - the handshake deadline does NOT bound an established session;
//! - an unresponsive client is disconnected after the echo timeout, and the
//!   virtual IP is reclaimed for reuse;
//! - split and coalesced TCP/TLS reads still parse SSTP frames correctly.
//!
//! A PASS here is NOT proof of the Windows disconnect root cause; correlate with
//! real Windows logs separately (see docs/PHASE6A_KEEPALIVE.md).

mod common;

use std::time::Duration;

use tokio::io::AsyncWriteExt;

use common::{handshake, ppp, send_ctrl, send_data, setup_hello, setup_restart, try_read_raw};
use sstp_usernet::ppp as p;
use sstp_usernet::sstp::{build_control, parse_frame, Frame, MessageType};

fn cleanup(dir: &std::path::Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Send a PPP LCP Echo Request (Magic-Number(4) + Data) inside an SSTP Data frame.
/// The server answers with an LCP Echo Reply once LCP is Opened. This is a normal
/// PPP data packet used to prove the keepalive timer is restarted by data.
async fn send_lcp_echo(tls: &mut common::Client, id: u8) {
    let mut data = vec![0x11u8, 0x22, 0x33, 0x44]; // peer Magic-Number
    data.extend_from_slice(&[0xAA, 0xBB, 0xCC]); // Data
    let lcp = p::build_lcp(p::LcpCode::EchoRequest as u8, id, &data).unwrap();
    send_data(tls, &ppp(p::PROTO_LCP, &lcp)).await;
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn idle_sends_echo_request_and_answered_keeps_alive() {
    // hello 1s, echo timeout 1s. Answer every Echo Request for ~4s.
    let (env, handle) = setup_hello(4, 1, 1, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    let mut echoes = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
            if ctl {
                if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                    if c.msg_type == MessageType::EchoRequest {
                        echoes += 1;
                        send_ctrl(&mut tls, MessageType::EchoResponse, &[]).await;
                    }
                }
            }
        }
    }
    assert!(
        echoes >= 2,
        "server must keep sending Echo Requests while answered (got {echoes})"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn unanswered_echo_closes_after_timeout() {
    // hello 1s, echo timeout 1s: server sends Echo, we never answer -> close.
    let (env, handle) = setup_hello(4, 1, 1, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    let mut got_echo = false;
    let mut closed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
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
                        }
                    }
                }
            }
        }
    }
    assert!(got_echo, "server must send an Echo Request when idle");
    assert!(closed, "server must close after an unanswered Echo Request");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn normal_ppp_data_resets_hello_timer() {
    // hello 1s, echo timeout 1s. Send LCP Echo (data) every 700ms (< 1s) so the
    // server never sees 1s of true idle and never times out. Each request must be
    // answered with an LCP Echo Reply. If data did NOT reset the timer, the server
    // would time out ~2s in and we would get fewer than 5 replies.
    let (env, handle) = setup_hello(4, 1, 1, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    let mut replies = 0;
    for i in 0..5u8 {
        send_lcp_echo(&mut tls, 20 + i).await;
        // Read until the matching LCP Echo Reply (skip any server Echo Request,
        // answering it so the session is not closed by the server's own keepalive).
        let read_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if tokio::time::Instant::now() >= read_deadline {
                break;
            }
            if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
                if ctl {
                    if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                        if c.msg_type == MessageType::EchoRequest {
                            send_ctrl(&mut tls, MessageType::EchoResponse, &[]).await;
                        }
                    }
                } else if let Ok((Frame::Data(d), _)) = parse_frame(&raw) {
                    if let Ok((proto, pl)) = p::split(&d) {
                        if proto == p::PROTO_LCP {
                            if let Ok(l) = p::parse_lcp(&pl) {
                                if l.code == p::LcpCode::EchoReply as u8 && l.id == 20 + i {
                                    replies += 1;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        replies, 5,
        "all 5 data packets must be answered (data keeps the link alive)"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn data_while_awaiting_echo_prevents_timeout() {
    // hello 1s, echo timeout 3s (long). After the server's first Echo Request we
    // send a DATA packet (NOT an Echo Response). The server must (a) answer the
    // data and (b) reset the outstanding-echo state, so it later sends a NEW Echo
    // Request instead of closing. Seeing a 2nd Echo Request proves the data reset
    // the timer; a buggy impl would close 3s after the 1st echo with no 2nd echo.
    let (env, handle) = setup_hello(4, 1, 3, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    // Wait for the first server Echo Request.
    let mut first_echo = false;
    let d = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < d {
        if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
            if ctl {
                if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                    if c.msg_type == MessageType::EchoRequest {
                        first_echo = true;
                        break;
                    }
                }
            }
        }
    }
    assert!(first_echo, "server must send an Echo Request when idle");

    // Send DATA (LCP Echo) instead of an Echo Response.
    send_lcp_echo(&mut tls, 50).await;

    let mut echo_requests = 0; // count server Echo Requests AFTER the data
    let mut data_replies = 0;
    let d = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d {
        if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
            if ctl {
                if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                    if c.msg_type == MessageType::EchoRequest {
                        echo_requests += 1;
                        send_ctrl(&mut tls, MessageType::EchoResponse, &[]).await;
                    }
                }
            } else if let Ok((Frame::Data(d), _)) = parse_frame(&raw) {
                if let Ok((proto, pl)) = p::split(&d) {
                    if proto == p::PROTO_LCP {
                        if let Ok(l) = p::parse_lcp(&pl) {
                            if l.code == p::LcpCode::EchoReply as u8 && l.id == 50 {
                                data_replies += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        data_replies, 1,
        "server must answer the data packet sent while awaiting echo"
    );
    assert!(
        echo_requests >= 1,
        "a 2nd Echo Request proves data reset the outstanding-echo timer (no false timeout)"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn client_echo_request_is_answered() {
    // Default hello (60s) so only the client drives echo here.
    let (env, handle) = setup_hello(4, 60, 60, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    send_ctrl(&mut tls, MessageType::EchoRequest, &[]).await;
    let resp = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("echo response");
    assert_eq!(resp.msg_type, MessageType::EchoResponse);
    assert_eq!(resp.attributes.len(), 0, "Echo Response has no attributes");
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn simultaneous_bidirectional_echo_stays_alive() {
    // hello 1s, echo timeout 3s. The client sends its own Echo Request; the server
    // both answers it and (after 1s idle) sends its own Echo Request. Both sides
    // keep answering; the link must stay up for ~3s.
    let (env, handle) = setup_hello(4, 1, 3, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    send_ctrl(&mut tls, MessageType::EchoRequest, &[]).await;
    let mut got_response = false;
    let mut got_server_echo = false;
    let d = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < d {
        if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
            if ctl {
                if let Ok((Frame::Control(c), _)) = parse_frame(&raw) {
                    match c.msg_type {
                        MessageType::EchoResponse => got_response = true,
                        MessageType::EchoRequest => {
                            got_server_echo = true;
                            send_ctrl(&mut tls, MessageType::EchoResponse, &[]).await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    assert!(got_response, "server must answer the client's Echo Request");
    assert!(
        got_server_echo,
        "server must also send its own Echo Request when idle"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn established_session_not_bounded_by_handshake_deadline() {
    // handshake_timeout 2s. The handshake completes quickly; the established
    // session must then survive well beyond 2s. We keep it alive with client LCP
    // Echo (data) for ~5s. If the handshake deadline still bounded run_session,
    // the session would die at ~2s and we would get far fewer than 5 replies.
    let (env, handle) = setup_restart(4, 3, 10, 2, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    let mut replies = 0;
    for i in 0..5u8 {
        send_lcp_echo(&mut tls, 60 + i).await;
        let read_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if tokio::time::Instant::now() >= read_deadline {
                break;
            }
            if let Some((raw, ctl)) = try_read_raw(&mut tls, 2).await {
                if !ctl {
                    if let Ok((Frame::Data(d), _)) = parse_frame(&raw) {
                        if let Ok((proto, pl)) = p::split(&d) {
                            if proto == p::PROTO_LCP {
                                if let Ok(l) = p::parse_lcp(&pl) {
                                    if l.code == p::LcpCode::EchoReply as u8 && l.id == 60 + i {
                                        replies += 1;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(
        replies, 5,
        "established session must outlive the handshake deadline"
    );
    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn reclaim_and_reconnect_after_keepalive_timeout() {
    // hello 1s, echo 1s. Connect, never answer, wait for the server to close, then
    // reconnect the SAME user: the virtual IP must be reclaimed and reused.
    let (env, handle) = setup_hello(4, 1, 1, false, &[]).await;
    let (mut tls1, ip1) = handshake(&env, "alice", "clientPass").await;

    let mut closed = false;
    let d = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < d {
        if try_read_raw(&mut tls1, 2).await.is_none() {
            closed = true;
            break;
        }
    }
    assert!(
        closed,
        "unresponsive client must be disconnected by keepalive"
    );
    drop(tls1);

    // Server still alive and the same user can reconnect, reusing the IP.
    let (mut tls2, ip2) = handshake(&env, "alice", "clientPass").await;
    assert_eq!(
        ip1, ip2,
        "virtual IP must be reclaimed and reused after disconnect"
    );
    // The fresh session is usable.
    send_ctrl(&mut tls2, MessageType::EchoRequest, &[]).await;
    let resp = common::try_read_ctrl(&mut tls2, 3)
        .await
        .expect("echo response on reconnect");
    assert_eq!(resp.msg_type, MessageType::EchoResponse);
    drop(tls2);
    handle.shutdown().await;
    cleanup(&env.dir);
}

#[tokio::test]
async fn split_and_coalesced_sstp_frames_are_parsed() {
    // Default hello (60s). Verify the server's frame reader handles a frame split
    // across two TLS writes and two frames coalesced into one write.
    let (env, handle) = setup_hello(4, 60, 60, false, &[]).await;
    let (mut tls, _ip) = handshake(&env, "alice", "clientPass").await;

    // Split a single Echo Request across two writes.
    let frame = build_control(MessageType::EchoRequest, &[]).unwrap();
    assert_eq!(frame.len(), 8);
    tls.write_all(&frame[0..3]).await.unwrap();
    tls.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    tls.write_all(&frame[3..]).await.unwrap();
    tls.flush().await.unwrap();
    let r1 = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("response to split frame");
    assert_eq!(r1.msg_type, MessageType::EchoResponse);

    // Two Echo Requests coalesced into a single write.
    let two = [frame.clone(), frame].concat();
    tls.write_all(&two).await.unwrap();
    tls.flush().await.unwrap();
    let r2 = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("first coalesced response");
    assert_eq!(r2.msg_type, MessageType::EchoResponse);
    let r3 = common::try_read_ctrl(&mut tls, 3)
        .await
        .expect("second coalesced response");
    assert_eq!(r3.msg_type, MessageType::EchoResponse);

    drop(tls);
    handle.shutdown().await;
    cleanup(&env.dir);
}
