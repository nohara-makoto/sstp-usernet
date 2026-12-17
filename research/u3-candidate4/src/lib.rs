#![forbid(unsafe_code)]

//! Research prototype for U3 candidate 4:
//! netstack-smoltcp's public passive TCP accept (`TcpListener` as a stream of
//! inbound `(TcpStream, local, remote)`) over a simulated raw-IP link, with a
//! smoltcp-based active peer (no TUN, no privileges, no real WSTP).
//!
//! This is NOT a WSTP integration and NOT a product implementation. It proves
//! the public API, flow keys, echo path, peer-close recovery, Drop-only and
//! `AsyncWriteExt::shutdown` lifecycle behaviour, and reconnection/TIME_WAIT
//! observations in isolation.
//!
//! API note observed while building this: netstack-smoltcp 0.2.5's accepted
//! `TcpStream::local_addr()`/`remote_addr()` report the peer first in this
//! harness (`local` = peer, `remote` = server), while the `TcpListener` stream
//! tuple follows the stream's accessors. The prototype keys on the ordered
//! tuple as returned and passes the stream to the echo handler; product
//! integration must verify orientation before using the pair as a 5-tuple key.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::tcp::TcpStream;
use netstack_smoltcp::StackBuilder;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{
    Device, DeviceCapabilities, Medium, RxToken as SmoltcpRxToken, TxToken as SmoltcpTxToken,
};
use smoltcp::socket::tcp;
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

pub const SERVER_IP: IpAddress = IpAddress::v4(10, 0, 0, 1);
pub const PEER_IP: IpAddress = IpAddress::v4(10, 0, 0, 2);
pub const SERVER_PORT: u16 = 8080;

/// One frame observed on the simulated raw-IP link (peer⇄netstack).
#[derive(Debug, Clone)]
pub struct FrameEvt {
    pub t: std::time::Instant,
    /// true = peer→netstack (Tx), false = netstack→peer (Rx).
    pub from_peer: bool,
    pub tcp_flags: u8,
    pub len: usize,
}

fn tcp_flags(frame: &[u8]) -> Option<u8> {
    if frame.len() < 40 || frame.get(9) != Some(&6) {
        return None;
    }
    let ihl = usize::from(frame[0] & 0x0f) * 4;
    let off = ihl.checked_add(20)?;
    let flags = *frame.get(off + 13)? & 0x3f;
    Some(flags)
}

fn record_frame(log: &Arc<Mutex<Vec<FrameEvt>>>, from_peer: bool, frame: &[u8]) {
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(FrameEvt {
            t: std::time::Instant::now(),
            from_peer,
            tcp_flags: tcp_flags(frame).unwrap_or(0),
            len: frame.len(),
        });
}

/// Raw-IP link between the netstack (server) and the smoltcp active peer.
///
/// `peer_rx` carries netstack egress frames to the peer; `netstack_tx` carries
/// peer transmit frames to the netstack ingress. The device never blocks:
/// `receive` returns `None` when no frame is queued, and `TxToken` posts the
/// frame synchronously to an unbounded channel.
pub struct Bridge {
    peer_rx: Arc<Mutex<VecDeque<Vec<u8>>>>,
    netstack_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
}

impl Device for Bridge {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken;

    fn receive(&mut self, _ts: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = self
            .peer_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()?;
        Some((
            RxToken {
                frame,
                frames: self.frames.clone(),
            },
            TxToken {
                netstack_tx: self.netstack_tx.clone(),
                frames: self.frames.clone(),
            },
        ))
    }

    fn transmit(&mut self, _ts: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken {
            netstack_tx: self.netstack_tx.clone(),
            frames: self.frames.clone(),
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = 1500;
        caps
    }
}

pub struct RxToken {
    frame: Vec<u8>,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
}

impl SmoltcpRxToken for RxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        record_frame(&self.frames, false, &self.frame);
        f(&self.frame)
    }
}

pub struct TxToken {
    netstack_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
}

impl SmoltcpTxToken for TxToken {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        record_frame(&self.frames, true, &buf);
        let _ = self.netstack_tx.send(buf);
        result
    }
}

pub struct Server {
    runner: tokio::task::JoinHandle<std::io::Result<()>>,
    accept: tokio::task::JoinHandle<()>,
    egress: tokio::task::JoinHandle<()>,
    ingress: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Aborting the tasks drops the stack/listener/split halves; the runtime
        // then reclaims the runner sockets/channels. Accepted streams are owned
        // by the caller and must be dropped/closed explicitly by the embedder.
        self.runner.abort();
        self.accept.abort();
        self.egress.abort();
        self.ingress.abort();
    }
}

#[derive(Clone)]
pub struct PeerChannels {
    pub from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    pub to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    pub frames: Arc<Mutex<Vec<FrameEvt>>>,
}

pub struct Harness {
    pub server: Server,
    pub flows: tokio::sync::mpsc::UnboundedReceiver<(SocketAddr, SocketAddr)>,
    pub conns: tokio::sync::mpsc::UnboundedReceiver<TcpStream>,
    pub peer: PeerChannels,
    pub frames: Arc<Mutex<Vec<FrameEvt>>>,
}

impl Harness {
    pub async fn start() -> std::io::Result<Self> {
        let (stack, runner, _udp, listener) = StackBuilder::default()
            .enable_tcp(true)
            .enable_udp(false)
            .enable_icmp(false)
            .mtu(1500)
            .build()?;
        let runner = runner.ok_or_else(|| std::io::Error::other("missing netstack runner"))?;
        let runner_task = tokio::spawn(runner);

        let (sink, mut stream) = stack.split();

        let (ingress_tx, mut ingress_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let peer_queue: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
        let frames: Arc<Mutex<Vec<FrameEvt>>> = Arc::new(Mutex::new(Vec::new()));
        let egress_queue = peer_queue.clone();

        let egress = tokio::spawn(async move {
            while let Some(frame) = stream.next().await {
                match frame {
                    Ok(frame) => {
                        egress_queue
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push_back(frame);
                    }
                    Err(_) => break,
                }
            }
        });

        let ingress = tokio::spawn(async move {
            let mut sink = sink;
            while let Some(frame) = ingress_rx.recv().await {
                if sink.send(frame).await.is_err() {
                    break;
                }
            }
        });

        let (flows_tx, flows) = tokio::sync::mpsc::unbounded_channel();
        let (conns_tx, conns) = tokio::sync::mpsc::unbounded_channel();
        let accept = tokio::spawn(async move {
            let mut listener = listener.expect("tcp listener");
            while let Some((stream, local, remote)) = listener.next().await {
                let _ = flows_tx.send((local, remote));
                let _ = conns_tx.send(stream);
            }
        });

        Ok(Self {
            server: Server {
                runner: runner_task,
                accept,
                egress,
                ingress,
            },
            flows,
            conns,
            peer: PeerChannels {
                from_netstack: peer_queue,
                to_netstack: ingress_tx,
                frames: frames.clone(),
            },
            frames,
        })
    }
}

fn connect_peer(
    iface: &mut Interface,
    sockets: &mut SocketSet<'static>,
    local_port: u16,
) -> SocketHandle {
    let socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; 8192]),
        tcp::SocketBuffer::new(vec![0u8; 8192]),
    );
    let handle = sockets.add(socket);
    sockets
        .get_mut::<tcp::Socket>(handle)
        .connect(iface.context(), (SERVER_IP, SERVER_PORT), local_port)
        .expect("peer connect");
    handle
}

/// Connect, exchange one message, then close cleanly. Returns received bytes.
pub fn run_peer_echo(
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    local_port: u16,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
) -> Vec<u8> {
    let mut device = Bridge {
        peer_rx: from_netstack,
        netstack_tx: to_netstack.clone(),
        frames: frames.clone(),
    };
    let iface_addr = PEER_IP;
    let mut iface = Interface::new(
        Config::new(HardwareAddress::Ip),
        &mut device,
        Instant::now(),
    );
    iface.update_ip_addrs(|addrs| {
        addrs.push(IpCidr::new(iface_addr, 24)).expect("peer ip");
    });
    let mut sockets = SocketSet::new(vec![]);
    let handle = connect_peer(&mut iface, &mut sockets, local_port);

    let message = b"hello\n";
    let mut got = Vec::new();
    let mut sent = false;
    let mut close_sent = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if !sent && socket.can_send() {
            socket.send_slice(message).expect("peer send");
            sent = true;
        }
        if socket.may_recv() {
            let _ = socket.recv(|buf| {
                got.extend_from_slice(buf);
                (buf.len(), ())
            });
        }
        if got == message && sent && !close_sent {
            socket.close();
            close_sent = true;
        }
        if matches!(socket.state(), tcp::State::Closed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    got
}

/// Connect and hold open, reading until the connection is closed after it was
/// established. Returns the received bytes and whether the close was observed
/// after establishment (false = still established at the deadline / not torn
/// down). Used to characterize cancellation behaviour.
pub fn run_peer_hold(
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    local_port: u16,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
) -> (Vec<u8>, bool) {
    let mut device = Bridge {
        peer_rx: from_netstack,
        netstack_tx: to_netstack.clone(),
        frames: frames.clone(),
    };
    let iface_addr = PEER_IP;
    let mut iface = Interface::new(
        Config::new(HardwareAddress::Ip),
        &mut device,
        Instant::now(),
    );
    iface.update_ip_addrs(|addrs| {
        addrs.push(IpCidr::new(iface_addr, 24)).expect("peer ip");
    });
    let mut sockets = SocketSet::new(vec![]);
    let handle = connect_peer(&mut iface, &mut sockets, local_port);

    let mut got = Vec::new();
    let mut established_at: Option<std::time::Instant> = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if socket.is_active() && established_at.is_none() {
            established_at = Some(std::time::Instant::now());
        }
        if socket.may_recv() {
            let _ = socket.recv(|buf| {
                got.extend_from_slice(buf);
                (buf.len(), ())
            });
        }
        if let Some(t) = established_at {
            if matches!(socket.state(), tcp::State::Closed)
                && t.elapsed() >= Duration::from_millis(300)
            {
                return (got, true);
            }
            if t.elapsed() >= Duration::from_secs(3) && socket.is_active() {
                return (got, false);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    (got, false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerScript {
    Echo,
    EchoThenReconnect,
    ReconnectOnly,
    ReadUntilClose,
    ReadDataUntilClose,
}

#[derive(Debug, Default)]
pub struct PeerReport {
    pub states: Vec<(u64, String)>,
    pub data: Vec<u8>,
    pub eof: bool,
    pub elapsed_ms: u64,
    pub reconnect_same: Option<bool>,
    pub reconnect_new: Option<bool>,
}

impl PeerReport {
    pub fn saw(&self, state: &str) -> bool {
        self.states.iter().any(|(_, s)| s == state)
    }
}

fn note_state(
    states: &mut Vec<(u64, String)>,
    started: &std::time::Instant,
    last: &mut Option<tcp::State>,
    current: tcp::State,
) {
    if *last != Some(current) {
        states.push((started.elapsed().as_millis() as u64, current.to_string()));
        *last = Some(current);
    }
}

fn attempt_reconnect(
    iface: &mut Interface,
    sockets: &mut SocketSet<'static>,
    device: &mut Bridge,
    local_port: u16,
) -> bool {
    let socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; 8192]),
        tcp::SocketBuffer::new(vec![0u8; 8192]),
    );
    let handle = sockets.add(socket);
    let connected = {
        let sock = sockets.get_mut::<tcp::Socket>(handle);
        sock.connect(iface.context(), (SERVER_IP, SERVER_PORT), local_port)
            .is_ok()
    };
    if !connected {
        return false;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        iface.poll(Instant::now(), device, sockets);
        let active = {
            let sock = sockets.get_mut::<tcp::Socket>(handle);
            let active = sock.is_active();
            if active {
                sock.close();
            }
            active
        };
        if active {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Peer-side lifecycle driver with state-transition logging. Finite 8s deadline;
/// read scripts treat FIN/CloseWait with an empty buffer as EOF and then close
/// passively, recording the resulting states (no TIME_WAIT for the passive side).
/// `EchoThenReconnect` additionally tries a same-local-port and a new-port
/// reconnect from the same peer stack after reaching TIME-WAIT/CLOSED.
pub fn run_peer_script(
    script: PeerScript,
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    local_port: u16,
    frames: Arc<Mutex<Vec<FrameEvt>>>,
) -> PeerReport {
    let mut device = Bridge {
        peer_rx: from_netstack,
        netstack_tx: to_netstack.clone(),
        frames: frames.clone(),
    };
    let iface_addr = PEER_IP;
    let mut iface = Interface::new(
        Config::new(HardwareAddress::Ip),
        &mut device,
        Instant::now(),
    );
    iface.update_ip_addrs(|addrs| {
        addrs.push(IpCidr::new(iface_addr, 24)).expect("peer ip");
    });
    let mut sockets = SocketSet::new(vec![]);
    let handle = connect_peer(&mut iface, &mut sockets, local_port);

    let started = std::time::Instant::now();
    let mut states: Vec<(u64, String)> = Vec::new();
    let mut last: Option<tcp::State> = None;
    let mut got = Vec::new();
    let mut sent = false;
    let mut close_sent = false;
    let mut eof = false;
    let mut eof_at: Option<std::time::Instant> = None;
    let deadline = started + Duration::from_secs(8);

    loop {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        note_state(&mut states, &started, &mut last, socket.state());

        match script {
            PeerScript::Echo | PeerScript::EchoThenReconnect => {
                if !sent && socket.can_send() {
                    socket.send_slice(b"hello\n").expect("peer send");
                    sent = true;
                }
                if socket.may_recv() {
                    let _ = socket.recv(|buf| {
                        got.extend_from_slice(buf);
                        (buf.len(), ())
                    });
                }
                if sent && got == b"hello\n" && !close_sent {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(socket.state(), tcp::State::TimeWait | tcp::State::Closed)
                {
                    break;
                }
            }
            PeerScript::ReconnectOnly => {
                if !sent && socket.can_send() {
                    socket.send_slice(b"hello\n").expect("peer send");
                    sent = true;
                }
                if !close_sent && socket.is_active() {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(socket.state(), tcp::State::TimeWait | tcp::State::Closed)
                {
                    break;
                }
            }
            PeerScript::ReadUntilClose | PeerScript::ReadDataUntilClose => {
                if matches!(socket.state(), tcp::State::CloseWait | tcp::State::Closed) {
                    let mut empty = false;
                    let _ = socket.recv(|buf| {
                        if buf.is_empty() {
                            empty = true;
                        }
                        got.extend_from_slice(buf);
                        (buf.len(), ())
                    });
                    if empty {
                        eof = true;
                        if eof_at.is_none() {
                            eof_at = Some(std::time::Instant::now());
                        }
                        if !close_sent {
                            socket.close();
                            close_sent = true;
                        }
                    }
                } else if socket.may_recv() {
                    let _ = socket.recv(|buf| {
                        got.extend_from_slice(buf);
                        (buf.len(), ())
                    });
                }
                if eof
                    && (socket.state() == tcp::State::Closed
                        || eof_at
                            .map(|t| t.elapsed() >= Duration::from_secs(2))
                            .unwrap_or(false))
                {
                    break;
                }
            }
        }

        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let (reconnect_same, reconnect_new) = if matches!(
        &script,
        PeerScript::EchoThenReconnect | PeerScript::ReconnectOnly
    ) {
        (
            Some(attempt_reconnect(
                &mut iface,
                &mut sockets,
                &mut device,
                local_port,
            )),
            Some(attempt_reconnect(
                &mut iface,
                &mut sockets,
                &mut device,
                local_port.wrapping_add(1000),
            )),
        )
    } else {
        (None, None)
    };

    PeerReport {
        states,
        data: got,
        eof,
        elapsed_ms: started.elapsed().as_millis() as u64,
        reconnect_same,
        reconnect_new,
    }
}
