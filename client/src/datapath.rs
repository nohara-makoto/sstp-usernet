//! C1.3 data path: TLS pumps, smoltcp active TCP stack, and flow/session
//! ownership over the authenticated WireSession.
//!
//! The handshake in `wire.rs` leaves the TLS stream at `Ready`. This module
//! takes ownership of the TLS stream, splits it into read/write halves, and
//! runs:
//! - a reader that maps SSTP/PPP IPv4 data into the smoltcp input and handles
//!   Echo/control frames with fail-closed behavior on unexpected control or
//!   post-ready renegotiation;
//! - a writer that maps smoltcp IPv4 output back to PPP/SSTP data and handles
//!   close/echo commands;
//! - a reaper that tears down the stack when the reader ends.
//!
//! A flow created before this data path exists is impossible: the stack is
//! created only after IPCP Ack and is owned by this `DataPath`. Closing the
//! data path aborts the stack runner and every flow; a new session gets a new
//! stack/epoch.

#![forbid(unsafe_code)]

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use smoltcp::wire::{IpAddress, IpCidr};
use tokio::io::{split, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, Mutex, Notify};
use tokio::task::JoinHandle;
use tokio_rustls::client::TlsStream;

use sstp_usernet::sstp::{build_control, Frame, MessageType};

use crate::session::Session;
use crate::tcp_buffer::Flow;
use crate::tcp_stack::{StackError, TcpStack};
use crate::wire::{read_sstp_frame, write_ppp, write_raw};

type Tls = TlsStream<tokio::net::TcpStream>;

pub struct DataConfig {
    pub subnet: IpCidr,
    pub gateway: Ipv4Addr,
    pub mtu: u16,
    pub max_flows: usize,
    pub idle_timeout: Duration,
}

enum Outgoing {
    Ppp(u16, Vec<u8>),
    SstpControl(Vec<u8>),
    Stop,
}

pub struct DataPath {
    session: Session,
    stack: Arc<TcpStack>,
    closed: Arc<AtomicBool>,
    out_cmd_tx: mpsc::Sender<Outgoing>,
    read_task: Mutex<Option<JoinHandle<()>>>,
    write_task: Mutex<Option<JoinHandle<()>>>,
    reaper: Mutex<Option<JoinHandle<()>>>,
    close_lock: tokio::sync::Mutex<()>,
}

impl DataPath {
    pub fn new(
        tls: Tls,
        session: Session,
        assigned_ip: Ipv4Addr,
        cfg: DataConfig,
        epoch: u64,
    ) -> io::Result<Arc<DataPath>> {
        let (read_half, write_half): (ReadHalf<Tls>, WriteHalf<Tls>) = split(tls);

        let (stack_in_tx, stack_in_rx) = mpsc::channel::<Vec<u8>>(64);
        let (stack_out_tx, stack_out_rx) = mpsc::channel::<Vec<u8>>(64);
        let (out_cmd_tx, out_cmd_rx) = mpsc::channel::<Outgoing>(64);
        let notify = Arc::new(Notify::new());
        let reader_done = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));

        let stack = Arc::new(TcpStack::spawn(
            IpAddress::v4(
                assigned_ip.octets()[0],
                assigned_ip.octets()[1],
                assigned_ip.octets()[2],
                assigned_ip.octets()[3],
            ),
            cfg.subnet,
            cfg.gateway,
            cfg.mtu,
            cfg.max_flows,
            cfg.idle_timeout,
            epoch,
            Arc::clone(&notify),
            stack_in_rx,
            stack_out_tx,
        )?);

        let reader = tokio::spawn(reader_loop(
            read_half,
            stack_in_tx,
            out_cmd_tx.clone(),
            Arc::clone(&notify),
            Arc::clone(&reader_done),
            session.clone(),
            Arc::clone(&closed),
        ));
        let writer = tokio::spawn(writer_loop(
            write_half,
            stack_out_rx,
            out_cmd_rx,
            Arc::clone(&notify),
            Arc::clone(&closed),
        ));

        let reaper = tokio::spawn({
            let reader_done = Arc::clone(&reader_done);
            let out_cmd = out_cmd_tx.clone();
            let stack = Arc::clone(&stack);
            let closed = Arc::clone(&closed);
            async move {
                reader_done.notified().await;
                closed.store(true, Ordering::Relaxed);
                let _ = out_cmd.send(Outgoing::Stop).await;
                let _ = stack.shutdown(Duration::from_secs(2)).await;
            }
        });

        Ok(Arc::new(DataPath {
            session,
            stack,
            closed,
            out_cmd_tx,
            read_task: Mutex::new(Some(reader)),
            write_task: Mutex::new(Some(writer)),
            reaper: Mutex::new(Some(reaper)),
            close_lock: tokio::sync::Mutex::new(()),
        }))
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed) || self.stack.closed()
    }

    /// Open an active TCP flow. The front must authorize `target` first; the
    /// data path does not infer destinations. Returns only after the TCP
    /// handshake completes or an error/timeout.
    pub async fn connect(&self, target: SocketAddr, timeout: Duration) -> Result<Flow, StackError> {
        if self.closed.load(Ordering::Relaxed) || !self.session.allow_ip() {
            return Err(StackError::Closed);
        }
        self.stack.connect(target, timeout).await
    }

    /// Send Call Disconnect, stop the pumps, and shut the stack down. The
    /// first call performs the teardown; later calls return the stack state.
    /// Returns false only if the stack runner could not be stopped/reaped.
    pub async fn close(&self) -> bool {
        let _guard = self.close_lock.lock().await;
        let read = { self.read_task.lock().await.take() };
        let write = { self.write_task.lock().await.take() };
        let reaper = { self.reaper.lock().await.take() };
        if read.is_none() && write.is_none() && reaper.is_none() {
            return self.stack.closed();
        }
        self.closed.store(true, Ordering::Relaxed);
        let disconnect = build_control_message_disconnect();
        let _ = self
            .out_cmd_tx
            .send(Outgoing::SstpControl(disconnect))
            .await;
        let _ = self.out_cmd_tx.send(Outgoing::Stop).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let mut clean = true;
        for mut h in [read, write, reaper].into_iter().flatten() {
            if tokio::time::timeout_at(deadline, &mut h).await.is_err() {
                h.abort();
                clean = false;
            }
        }
        let stack_ok = self.stack.shutdown(Duration::from_secs(2)).await;
        let _ = clean;
        stack_ok
    }

    /// Synchronous forced teardown for Drop paths (no async cleanup).
    pub fn abort_sync(&self) {
        self.closed.store(true, Ordering::Relaxed);
        for slot in [&self.read_task, &self.write_task, &self.reaper] {
            if let Ok(mut guard) = slot.try_lock() {
                if let Some(h) = guard.take() {
                    h.abort();
                }
            }
        }
        self.stack.abort_sync();
    }
}

impl Drop for DataPath {
    fn drop(&mut self) {
        self.abort_sync();
        self.session.close_complete();
    }
}

fn build_control_message_disconnect() -> Vec<u8> {
    build_control(MessageType::CallDisconnect, &[]).unwrap_or_default()
}

async fn reader_loop(
    mut read: ReadHalf<Tls>,
    stack_in: mpsc::Sender<Vec<u8>>,
    out_cmd: mpsc::Sender<Outgoing>,
    notify: Arc<Notify>,
    reader_done: Arc<Notify>,
    session: Session,
    closed: Arc<AtomicBool>,
) {
    loop {
        if closed.load(Ordering::Relaxed) {
            break;
        }
        let frame = match read_sstp_frame(&mut read).await {
            Ok(f) => f,
            Err(_) => {
                break;
            }
        };
        match frame {
            Frame::Data(data) => {
                let (proto, payload) = match sstp_usernet::ppp::split(&data) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                match proto {
                    sstp_usernet::ppp::PROTO_IPV4 => {
                        // Input boundary: no new IPv4 after the session gate
                        // is closed. The stack is also stopped by the reaper.
                        if !session.allow_ip() {
                            break;
                        }
                        if stack_in.send(payload.to_vec()).await.is_err() {
                            break;
                        }
                        notify.notify_one();
                    }
                    sstp_usernet::ppp::PROTO_LCP => {
                        let lcp = match sstp_usernet::ppp::parse_lcp(payload) {
                            Ok(l) => l,
                            Err(_) => break,
                        };
                        if lcp.code == sstp_usernet::ppp::LcpCode::EchoRequest as u8 {
                            // Echo Reply with the same data; the server uses
                            // this for keepalive/liveness.
                            let reply = match sstp_usernet::ppp::build_lcp(
                                sstp_usernet::ppp::LcpCode::EchoReply as u8,
                                lcp.id,
                                payload,
                            ) {
                                Ok(r) => r,
                                Err(_) => break,
                            };
                            if out_cmd
                                .send(Outgoing::Ppp(sstp_usernet::ppp::PROTO_LCP, reply))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        } else {
                            // Post-ready LCP renegotiation is not supported by
                            // this PoC. Fail closed instead of accepting a new
                            // link configuration without re-auth/CB/IPCP.
                            break;
                        }
                    }
                    // Post-ready IPCP/CHAP/CCP/IPv6CP or other PPP data: not
                    // supported; never lower authentication or encryption.
                    _ => break,
                }
            }
            Frame::Control(c) => match c.msg_type {
                MessageType::EchoRequest => {
                    let out = match build_control(MessageType::EchoResponse, &[]) {
                        Ok(o) => o,
                        Err(_) => break,
                    };
                    if out_cmd.send(Outgoing::SstpControl(out)).await.is_err() {
                        break;
                    }
                }
                MessageType::CallDisconnect => {
                    // Ack the disconnect, then stop. The peer may close the
                    // TLS stream immediately after; the writer drains the ack.
                    let ack = match build_control(MessageType::CallDisconnectAck, &[]) {
                        Ok(o) => o,
                        Err(_) => break,
                    };
                    if out_cmd.send(Outgoing::SstpControl(ack)).await.is_err() {
                        break;
                    }
                    break;
                }
                MessageType::CallAbort => {
                    break;
                }
                // Unexpected control after Ready (Call Connected/Ack/Nak, etc.):
                // fail closed rather than guessing a state transition.
                _ => {
                    break;
                }
            },
        }
    }
    closed.store(true, Ordering::Relaxed);
    reader_done.notify_one();
}

async fn writer_loop(
    mut write: WriteHalf<Tls>,
    mut stack_out: mpsc::Receiver<Vec<u8>>,
    mut out_cmd: mpsc::Receiver<Outgoing>,
    notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
) {
    loop {
        tokio::select! {
            maybe = stack_out.recv() => match maybe {
                Some(ipv4) => {
                    if write_ppp(&mut write, sstp_usernet::ppp::PROTO_IPV4, &ipv4)
                        .await
                        .is_err()
                    {
                        closed.store(true, Ordering::Relaxed);
                        break;
                    }
                    // Wake the stack runner if the transmit channel was full.
                    notify.notify_one();
                }
                None => { break; },
            },
            cmd = out_cmd.recv() => match cmd {
                Some(Outgoing::Ppp(proto, payload)) => {
                    if write_ppp(&mut write, proto, &payload).await.is_err() {
                        closed.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Some(Outgoing::SstpControl(raw)) => {
                    if write_raw(&mut write, &raw).await.is_err() {
                        closed.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Some(Outgoing::Stop) | None => { break; },
            },
        }
    }
    closed.store(true, Ordering::Relaxed);
}
