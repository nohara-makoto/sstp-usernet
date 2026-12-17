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
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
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
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpProtocol, Ipv4Packet, TcpPacket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
    /// True when the frame was parsed as IPv4/TCP with valid header lengths.
    pub parse_ok: bool,
    pub data_offset: u8,
    pub payload_len: usize,
    pub parse_error: Option<u8>,
}

/// Parse an IPv4/TCP frame without silently coercing failures to zero.
///
/// Uses smoltcp's checked wire parsers so IPv4 version/IHL/total length,
/// protocol, TCP header length and frame bounds are validated by the existing
/// API. TCP options are included in the header length; payload length is
/// derived from the IP total length and TCP data offset, not from a 40-byte
/// assumption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameParseError {
    TooShort,
    NotIpv4,
    BadIhl,
    BadTotalLength,
    NotTcp,
    TcpTooShort,
    BadDataOffset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpInfo {
    pub flags: u8,
    pub data_offset: u8,
    pub payload_len: usize,
}

fn flag_bits(tcp: &TcpPacket<&[u8]>) -> u8 {
    let mut f = 0u8;
    if tcp.fin() {
        f |= 0x01;
    }
    if tcp.syn() {
        f |= 0x02;
    }
    if tcp.rst() {
        f |= 0x04;
    }
    if tcp.psh() {
        f |= 0x08;
    }
    if tcp.ack() {
        f |= 0x10;
    }
    if tcp.urg() {
        f |= 0x20;
    }
    if tcp.ece() {
        f |= 0x40;
    }
    if tcp.cwr() {
        f |= 0x80;
    }
    f
}

pub fn parse_tcp_frame(frame: &[u8]) -> Result<TcpInfo, FrameParseError> {
    let first = *frame.first().ok_or(FrameParseError::TooShort)?;
    if first >> 4 != 4 {
        return Err(FrameParseError::NotIpv4);
    }
    let ihl = usize::from(first & 0x0f) * 4;
    if ihl < 20 {
        return Err(FrameParseError::BadIhl);
    }
    if frame.len() < ihl {
        return Err(FrameParseError::TooShort);
    }
    let total = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
    if total < ihl || total > frame.len() {
        return Err(FrameParseError::BadTotalLength);
    }
    if frame[9] != u8::from(IpProtocol::Tcp) {
        return Err(FrameParseError::NotTcp);
    }
    let tcp_bytes = &frame[ihl..total];
    if tcp_bytes.len() < 20 {
        return Err(FrameParseError::TcpTooShort);
    }
    let data_offset = usize::from(tcp_bytes[12] >> 4) * 4;
    if data_offset < 20 || data_offset > tcp_bytes.len() {
        return Err(FrameParseError::BadDataOffset);
    }
    let ip = Ipv4Packet::new_checked(frame).map_err(|_| FrameParseError::TooShort)?;
    let tcp = TcpPacket::new_checked(tcp_bytes).map_err(|_| FrameParseError::TcpTooShort)?;
    debug_assert_eq!(usize::from(ip.header_len()), ihl);
    debug_assert_eq!(usize::from(tcp.header_len()), data_offset);
    Ok(TcpInfo {
        flags: flag_bits(&tcp),
        data_offset: u8::try_from(data_offset).map_err(|_| FrameParseError::BadDataOffset)?,
        payload_len: tcp_bytes.len() - data_offset,
    })
}

fn record_frame(log: &Arc<Mutex<Vec<FrameEvt>>>, from_peer: bool, frame: &[u8]) {
    let parsed = parse_tcp_frame(frame);
    let (tcp_flags, data_offset, payload_len, parse_ok, parse_error) = match &parsed {
        Ok(info) => (info.flags, info.data_offset, info.payload_len, true, None),
        Err(err) => (0, 0, 0, false, Some(*err as u8)),
    };
    log.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(FrameEvt {
            t: std::time::Instant::now(),
            from_peer,
            tcp_flags,
            len: frame.len(),
            parse_ok,
            data_offset,
            payload_len,
            parse_error,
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

#[derive(Debug, Clone)]
pub struct AcceptEvt {
    pub t: std::time::Instant,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub seq: u64,
}

#[derive(Clone)]
pub struct PeerChannels {
    pub from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    pub to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    pub frames: Arc<Mutex<Vec<FrameEvt>>>,
    pub accepts: Arc<Mutex<Vec<AcceptEvt>>>,
}

/// Test-only allocator for isolated server/peer ports. The prototype's
/// netstack listener accepts the destination port carried by the SYN, so each
/// harness can use a different server port without touching product binding
/// logic. Parallel tests must not share fixed ports.
static NEXT_TEST_PORT: AtomicU32 = AtomicU32::new(20000);

pub fn alloc_test_port() -> u16 {
    let n = NEXT_TEST_PORT.fetch_add(1, Ordering::Relaxed);
    20000 + (n % 40000) as u16
}

pub struct Harness {
    pub server: Server,
    pub server_port: u16,
    pub accepted: Arc<AtomicUsize>,
    pub flows: tokio::sync::mpsc::UnboundedReceiver<(SocketAddr, SocketAddr)>,
    pub conns: tokio::sync::mpsc::UnboundedReceiver<TcpStream>,
    pub peer: PeerChannels,
    pub frames: Arc<Mutex<Vec<FrameEvt>>>,
    pub accepts: Arc<Mutex<Vec<AcceptEvt>>>,
}

async fn echo_stream(mut stream: TcpStream) {
    let mut buf = vec![0u8; 4096];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    // 0.2.5's accepted-stream Drop does not reliably close the connection
    // (observed Drop-only gap). Explicitly shut down the server write side and
    // linger so the FIN/ACK can complete before the harness drops the stream.
    let _ = stream.shutdown().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// Echo variant that drops the accepted stream as soon as the peer EOF is
/// observed, without awaiting `poll_shutdown`. Used to separate the harness's
/// shutdown/await lifecycle from the runner's DROP/CLOSE handling in the
/// same-4-tuple release probe.
async fn echo_stream_drop_after_eof(mut stream: TcpStream) {
    let mut buf = vec![0u8; 4096];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    drop(stream);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EchoMode {
    Shutdown,
    DropAfterEof,
}

impl Harness {
    pub async fn start() -> std::io::Result<Self> {
        Self::start_with_echo(false).await
    }

    pub async fn start_with_echo(echo: bool) -> std::io::Result<Self> {
        Self::start_with_echo_mode(echo, EchoMode::Shutdown).await
    }

    pub async fn start_with_echo_mode(echo: bool, mode: EchoMode) -> std::io::Result<Self> {
        let server_port = alloc_test_port();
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
        let accepts: Arc<Mutex<Vec<AcceptEvt>>> = Arc::new(Mutex::new(Vec::new()));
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
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_accept = accepted.clone();
        let accepts_accept = accepts.clone();
        let accept = tokio::spawn(async move {
            let mut listener = listener.expect("tcp listener");
            while let Some((stream, local, remote)) = listener.next().await {
                accepted_accept.fetch_add(1, Ordering::Relaxed);
                let seq = {
                    let mut g = accepts_accept.lock().unwrap_or_else(|e| e.into_inner());
                    let seq = g.len() as u64;
                    g.push(AcceptEvt {
                        t: std::time::Instant::now(),
                        local,
                        remote,
                        seq,
                    });
                    seq
                };
                let _ = seq;
                let _ = flows_tx.send((local, remote));
                if echo {
                    match mode {
                        EchoMode::Shutdown => {
                            tokio::spawn(async move {
                                echo_stream(stream).await;
                            });
                        }
                        EchoMode::DropAfterEof => {
                            tokio::spawn(async move {
                                echo_stream_drop_after_eof(stream).await;
                            });
                        }
                    }
                } else {
                    let _ = conns_tx.send(stream);
                }
            }
        });

        Ok(Self {
            server: Server {
                runner: runner_task,
                accept,
                egress,
                ingress,
            },
            server_port,
            accepted: accepted.clone(),
            flows,
            conns,
            peer: PeerChannels {
                from_netstack: peer_queue,
                to_netstack: ingress_tx,
                frames: frames.clone(),
                accepts: accepts.clone(),
            },
            frames,
            accepts,
        })
    }

    /// Drop the observation log and its capacity so resource measurements can
    /// separate log growth from socket/connection recovery.
    pub fn clear_frames(&self) {
        let mut guard = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard);
    }

    pub fn accepted_count(&self) -> usize {
        self.accepted.load(Ordering::Relaxed)
    }

    pub fn frames_len(&self) -> usize {
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn accepts_len(&self) -> usize {
        self.accepts.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn accepts(&self) -> Vec<AcceptEvt> {
        self.accepts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Parameters shared by peer-side drivers. `start`/`deadline` use the test's
/// monotonic clock so peer states and frame timestamps can be compared.
#[derive(Clone)]
pub struct PeerParams {
    pub local_port: u16,
    pub server_port: u16,
    pub start: std::time::Instant,
    pub deadline: Duration,
    pub new_local_port: u16,
    pub accepts: Arc<Mutex<Vec<AcceptEvt>>>,
    /// How long to keep polling after an active close so the FIN/ACK can
    /// traverse the link before this driver returns/drops the socket.
    pub close_linger: Duration,
}

fn connect_peer(
    iface: &mut Interface,
    sockets: &mut SocketSet<'static>,
    local_port: u16,
    server_port: u16,
) -> SocketHandle {
    let socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; 8192]),
        tcp::SocketBuffer::new(vec![0u8; 8192]),
    );
    let handle = sockets.add(socket);
    sockets
        .get_mut::<tcp::Socket>(handle)
        .connect(iface.context(), (SERVER_IP, server_port), local_port)
        .expect("peer connect");
    handle
}

/// Receive until the next data chunk or FIN. smoltcp returns
/// `RecvError::Finished` when the peer half-closed; callers that read until
/// EOF must treat that as EOF instead of relying on an empty-buffer callback
/// (the closure is not invoked with an empty slice in that case).
fn recv_peer(socket: &mut tcp::Socket, got: &mut Vec<u8>) -> bool {
    match socket.recv(|buf| {
        got.extend_from_slice(buf);
        (buf.len(), ())
    }) {
        Ok(()) => false,
        Err(tcp::RecvError::Finished) => true,
        Err(_) => false,
    }
}

/// Connect, exchange one message, then close cleanly. Returns received bytes.
pub fn run_peer_echo(
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    params: PeerParams,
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
    let handle = connect_peer(
        &mut iface,
        &mut sockets,
        params.local_port,
        params.server_port,
    );

    let message = b"hello\n";
    let mut got = Vec::new();
    let mut sent = false;
    let mut close_at: Option<std::time::Instant> = None;
    let deadline = params.start + params.deadline;
    while std::time::Instant::now() < deadline {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if !sent && socket.can_send() {
            socket.send_slice(message).expect("peer send");
            sent = true;
        }
        let _ = recv_peer(socket, &mut got);
        if got == message && sent && close_at.is_none() {
            // Keep polling after close so the FIN/ACK can traverse the link
            // before this blocking driver returns/drops the socket.
            socket.close();
            close_at = Some(std::time::Instant::now());
        }
        if let Some(t) = close_at {
            if matches!(socket.state(), tcp::State::Closed) || t.elapsed() >= params.close_linger {
                break;
            }
        } else if matches!(socket.state(), tcp::State::Closed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    got
}

/// Send one message and close immediately (no echo wait). Used by resource
/// staging tests whose server side drops/times out/cancels instead of echoing.
pub fn run_peer_send_close(
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    params: PeerParams,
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
    let handle = connect_peer(
        &mut iface,
        &mut sockets,
        params.local_port,
        params.server_port,
    );
    let message = b"hello\n";
    let mut got = Vec::new();
    let mut sent = false;
    let mut close_at: Option<std::time::Instant> = None;
    let deadline = params.start + params.deadline;
    while std::time::Instant::now() < deadline {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if !sent && socket.can_send() {
            socket.send_slice(message).expect("peer send");
            sent = true;
        }
        let _ = recv_peer(socket, &mut got);
        if sent && close_at.is_none() {
            socket.close();
            close_at = Some(std::time::Instant::now());
        }
        if let Some(t) = close_at {
            if matches!(socket.state(), tcp::State::Closed) || t.elapsed() >= params.close_linger {
                break;
            }
        } else if matches!(socket.state(), tcp::State::Closed) {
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
    params: PeerParams,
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
    let handle = connect_peer(
        &mut iface,
        &mut sockets,
        params.local_port,
        params.server_port,
    );

    let mut got = Vec::new();
    let mut established_at: Option<std::time::Instant> = None;
    let deadline = params.start + params.deadline;
    while std::time::Instant::now() < deadline {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if socket.state() == tcp::State::Established && established_at.is_none() {
            established_at = Some(std::time::Instant::now());
        }
        let _ = recv_peer(socket, &mut got);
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
    ReadUntilClose,
    ReadDataUntilClose,
    ReconnectMatrix,
    SameTupleProbe,
    FailedSynWaitProbe,
}

#[derive(Debug, Default)]
pub struct PeerReport {
    pub states: Vec<(u64, String)>,
    pub data: Vec<u8>,
    pub eof: bool,
    pub elapsed_ms: u64,
    pub first_local_port: u16,
    pub first_data: Vec<u8>,
    pub attempts: Vec<ReconnectAttempt>,
    pub timewait_ms: Option<u64>,
    pub closed_ms: Option<u64>,
    pub eof_at_ms: Option<u64>,
    pub same_tuple_probe_success: bool,
}

impl PeerReport {
    pub fn saw(&self, state: &str) -> bool {
        self.states.iter().any(|(_, s)| s == state)
    }
}

#[derive(Debug, Clone)]
pub struct ReconnectAttempt {
    pub mode: String,
    pub local_port: u16,
    pub established: bool,
    pub accepted: bool,
    pub accept_seq: Option<u64>,
    pub data_ok: bool,
    pub expected_len: usize,
    pub echoed_len: usize,
    pub expected_data: Vec<u8>,
    pub echoed_data: Vec<u8>,
    pub close_half: bool,
    pub fully_closed: bool,
    pub final_state: String,
    pub states: Vec<(u64, String)>,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

impl ReconnectAttempt {
    pub fn verified(&self) -> bool {
        self.established && self.accepted && self.data_ok && self.close_half
    }
}

fn skipped_attempt(mode: &str, local_port: u16, reason: String) -> ReconnectAttempt {
    ReconnectAttempt {
        mode: mode.to_string(),
        local_port,
        established: false,
        accepted: false,
        accept_seq: None,
        data_ok: false,
        expected_len: 0,
        echoed_len: 0,
        expected_data: Vec::new(),
        echoed_data: Vec::new(),
        close_half: false,
        fully_closed: false,
        final_state: String::new(),
        states: Vec::new(),
        elapsed_ms: 0,
        error: Some(reason),
    }
}

fn note_state(
    states: &mut Vec<(u64, String)>,
    started: std::time::Instant,
    last: &mut Option<tcp::State>,
    current: tcp::State,
) {
    if *last != Some(current) {
        states.push((started.elapsed().as_millis() as u64, current.to_string()));
        *last = Some(current);
    }
}

/// Full-connectivity reconnect attempt. Success requires ESTABLISHED (not
/// merely is_active, which is true in SYN-SENT), a new server accept entry for
/// this 4-tuple, exact unique-data echo, and a FIN handshake (TIME-WAIT or
/// CLOSED). It never treats is_active() as establishment.
struct AttemptCtx<'a> {
    iface: &'a mut Interface,
    sockets: &'a mut SocketSet<'static>,
    device: &'a mut Bridge,
    accepts: &'a Arc<Mutex<Vec<AcceptEvt>>>,
}

fn attempt_reconnect_verified(
    ctx: &mut AttemptCtx<'_>,
    mode: &str,
    local_port: u16,
    server_port: u16,
    expected: &[u8],
    deadline: Duration,
) -> ReconnectAttempt {
    let iface = &mut *ctx.iface;
    let sockets = &mut *ctx.sockets;
    let device = &mut *ctx.device;
    let accepts = ctx.accepts;
    let attempt_start = std::time::Instant::now();
    let mut states: Vec<(u64, String)> = Vec::new();
    let mut last: Option<tcp::State> = None;
    let socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0u8; 8192]),
        tcp::SocketBuffer::new(vec![0u8; 8192]),
    );
    let handle = sockets.add(socket);
    let connect_result = {
        let sock = sockets.get_mut::<tcp::Socket>(handle);
        sock.connect(iface.context(), (SERVER_IP, server_port), local_port)
    };
    let accept_before = accepts.lock().unwrap_or_else(|e| e.into_inner()).len();
    let mut established = false;
    let mut accepted = false;
    let mut accept_seq = None;
    let mut data_ok = false;
    let mut echoed_len = 0;
    let mut close_half = false;
    let mut fully_closed = false;
    let mut final_state: Option<String> = None;
    let _ = &final_state;
    let mut error = connect_result.err().map(|e| e.to_string());
    let mut echoed_data: Vec<u8> = Vec::new();
    let attempt_deadline = attempt_start + deadline;

    loop {
        iface.poll(Instant::now(), device, sockets);
        let state = sockets.get_mut::<tcp::Socket>(handle).state();
        note_state(&mut states, attempt_start, &mut last, state);

        if !established && state == tcp::State::Established {
            established = true;
            let found = {
                let g = accepts.lock().unwrap_or_else(|e| e.into_inner());
                g.iter()
                    .skip(accept_before)
                    .find(|e| {
                        let peer =
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), local_port);
                        let server =
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), server_port);
                        (e.local, e.remote) == (peer, server)
                            || (e.local, e.remote) == (server, peer)
                    })
                    .cloned()
            };
            if let Some(e) = found {
                accepted = true;
                accept_seq = Some(e.seq);
            }
            let send_ok = {
                let sock = sockets.get_mut::<tcp::Socket>(handle);
                sock.send_slice(expected).is_ok()
            };
            if !send_ok {
                error.get_or_insert_with(|| "send failed".to_string());
            }
            let mut got = Vec::new();
            let read_deadline = attempt_start + deadline;
            while got.len() < expected.len() && std::time::Instant::now() < read_deadline {
                iface.poll(Instant::now(), device, sockets);
                let st = sockets.get_mut::<tcp::Socket>(handle).state();
                if matches!(st, tcp::State::Closed | tcp::State::TimeWait) {
                    break;
                }
                {
                    let sock = sockets.get_mut::<tcp::Socket>(handle);
                    if sock.may_recv() && recv_peer(sock, &mut got) {
                        break;
                    }
                }
                if got.len() > expected.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            echoed_len = got.len();
            echoed_data = got.clone();
            data_ok = got == expected;
            if !data_ok {
                error.get_or_insert_with(|| {
                    format!(
                        "data mismatch: expected {} bytes, got {}",
                        expected.len(),
                        got.len()
                    )
                });
            }
            {
                let sock = sockets.get_mut::<tcp::Socket>(handle);
                if matches!(
                    sock.state(),
                    tcp::State::Established | tcp::State::CloseWait
                ) {
                    sock.close();
                }
            }
            let close_deadline = attempt_start + Duration::from_millis(3000);
            loop {
                iface.poll(Instant::now(), device, sockets);
                let st = sockets.get_mut::<tcp::Socket>(handle).state();
                note_state(&mut states, attempt_start, &mut last, st);
                if matches!(st, tcp::State::TimeWait | tcp::State::Closed) {
                    close_half = true;
                }
                if st == tcp::State::Closed {
                    fully_closed = true;
                    final_state = Some(st.to_string());
                    break;
                }
                if std::time::Instant::now() >= close_deadline {
                    final_state = Some(st.to_string());
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if !close_half {
                final_state = Some(sockets.get_mut::<tcp::Socket>(handle).state().to_string());
            }
            break;
        }

        if !established && matches!(state, tcp::State::Closed | tcp::State::TimeWait) {
            final_state = Some(state.to_string());
            error.get_or_insert_with(|| format!("did not reach ESTABLISHED; state={state}"));
            break;
        }
        if std::time::Instant::now() >= attempt_deadline {
            final_state = Some(sockets.get_mut::<tcp::Socket>(handle).state().to_string());
            error.get_or_insert_with(|| format!("attempt deadline; state={final_state:?}"));
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let attempt = ReconnectAttempt {
        mode: mode.to_string(),
        local_port,
        established,
        accepted,
        accept_seq,
        data_ok,
        expected_len: expected.len(),
        echoed_len,
        expected_data: expected.to_vec(),
        echoed_data,
        close_half,
        fully_closed,
        final_state: final_state
            .unwrap_or_else(|| sockets.get_mut::<tcp::Socket>(handle).state().to_string()),
        states,
        elapsed_ms: attempt_start.elapsed().as_millis() as u64,
        error,
    };
    // The attempt socket is local to this measurement; remove it so a failed
    // SYN-SENT/same-port attempt cannot block a later same-4-tuple attempt.
    sockets.remove(handle);
    attempt
}

/// Peer-side lifecycle driver. ReconnectMatrix performs a first connection,
/// then verified reconnect attempts: same 4-tuple while TIME-WAIT, new source
/// port while TIME-WAIT, waits for the old socket to reach CLOSED (10s
/// TIME-WAIT in smoltcp 0.14), then same 4-tuple after CLOSED and a new port.
/// Each attempt requires ESTABLISHED + new accept + exact unique echo + FIN
/// handshake; failures record states/error. The old Some(true)/is_active
/// behaviour is not used as proof.
pub fn run_peer_script(
    script: PeerScript,
    from_netstack: Arc<Mutex<VecDeque<Vec<u8>>>>,
    to_netstack: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    params: PeerParams,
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
    let handle = connect_peer(
        &mut iface,
        &mut sockets,
        params.local_port,
        params.server_port,
    );

    let start = params.start;
    let deadline = start + params.deadline;
    let mut states: Vec<(u64, String)> = Vec::new();
    let mut last: Option<tcp::State> = None;
    let mut got = Vec::new();
    let mut sent = false;
    let mut close_sent = false;
    let mut eof = false;
    let mut eof_at: Option<std::time::Instant> = None;
    let mut timewait_ms: Option<u64> = None;
    let mut closed_ms: Option<u64> = None;
    let mut first_data: Vec<u8> = Vec::new();
    let mut attempts: Vec<ReconnectAttempt> = Vec::new();
    let mut phase: u8 = 0;
    let nonce = {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        move || N.fetch_add(1, Ordering::Relaxed)
    };
    let after_close_wait = Duration::from_secs(12);
    let mut same_tuple_probe_success = false;

    loop {
        iface.poll(Instant::now(), &mut device, &mut sockets);
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        let state = socket.state();
        note_state(&mut states, start, &mut last, state);
        if timewait_ms.is_none() && matches!(state, tcp::State::TimeWait) {
            timewait_ms = Some(start.elapsed().as_millis() as u64);
        }
        if closed_ms.is_none() && matches!(state, tcp::State::Closed) {
            closed_ms = Some(start.elapsed().as_millis() as u64);
        }

        match script {
            PeerScript::Echo => {
                if !sent && socket.can_send() {
                    socket
                        .send_slice(
                            b"hello
",
                        )
                        .expect("peer send");
                    sent = true;
                }
                let _ = recv_peer(socket, &mut got);
                if sent
                    && got
                        == b"hello
" && !close_sent
                {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(state, tcp::State::TimeWait | tcp::State::Closed) {
                    break;
                }
            }
            PeerScript::ReadUntilClose | PeerScript::ReadDataUntilClose => {
                if matches!(state, tcp::State::CloseWait | tcp::State::Closed) {
                    if recv_peer(socket, &mut got) {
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
                    let _ = recv_peer(socket, &mut got);
                }
                if eof
                    && (state == tcp::State::Closed
                        || eof_at
                            .map(|t| t.duration_since(start) >= Duration::from_secs(2))
                            .unwrap_or(false))
                {
                    break;
                }
            }
            PeerScript::ReconnectMatrix => {
                if !sent && socket.can_send() {
                    let first = format!("first-{}\n", nonce());
                    socket.send_slice(first.as_bytes()).expect("peer send");
                    first_data = first.into_bytes();
                    sent = true;
                }
                let _ = recv_peer(socket, &mut got);
                if sent && got == first_data && !close_sent {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(state, tcp::State::TimeWait) && phase == 0 {
                    phase = 1;
                }
                if phase == 1 {
                    let has_same = attempts.iter().any(|a| a.mode == "same_timewait");
                    let has_new = attempts.iter().any(|a| a.mode == "new_port_timewait");
                    if !has_same {
                        let data = format!("same-tw-{}\n", nonce());
                        let mut ctx = AttemptCtx {
                            iface: &mut iface,
                            sockets: &mut sockets,
                            device: &mut device,
                            accepts: &params.accepts,
                        };
                        attempts.push(attempt_reconnect_verified(
                            &mut ctx,
                            "same_timewait",
                            params.local_port,
                            params.server_port,
                            data.as_bytes(),
                            Duration::from_secs(3),
                        ));
                    }
                    if !has_new {
                        let data = format!("new-tw-{}\n", nonce());
                        let mut ctx = AttemptCtx {
                            iface: &mut iface,
                            sockets: &mut sockets,
                            device: &mut device,
                            accepts: &params.accepts,
                        };
                        attempts.push(attempt_reconnect_verified(
                            &mut ctx,
                            "new_port_timewait",
                            params.new_local_port,
                            params.server_port,
                            data.as_bytes(),
                            Duration::from_secs(3),
                        ));
                    }
                    if has_same && has_new {
                        phase = 2;
                    }
                }
                if phase == 2 {
                    let old_state = sockets.get_mut::<tcp::Socket>(handle).state();
                    if old_state == tcp::State::Closed {
                        // The old socket is fully closed; remove it from the
                        // local socket set so the same 4-tuple can be reused
                        // for the after-close attempt (TCP 4-tuple release).
                        // Wait past smoltcp's 10s CLOSE_DELAY plus scheduling
                        // margin: the old socket becoming Closed does not prove
                        // the peer/stack has released the 4-tuple at that
                        // instant. This is a harness timing fix, not a product
                        // requirement change.
                        sockets.remove(handle);
                        std::thread::sleep(Duration::from_secs(3));
                        if !attempts.iter().any(|a| a.mode == "same_after_closed") {
                            let data = format!("same-closed-{}\n", nonce());
                            let mut ctx = AttemptCtx {
                                iface: &mut iface,
                                sockets: &mut sockets,
                                device: &mut device,
                                accepts: &params.accepts,
                            };
                            attempts.push(attempt_reconnect_verified(
                                &mut ctx,
                                "same_after_closed",
                                params.local_port,
                                params.server_port,
                                data.as_bytes(),
                                Duration::from_secs(3),
                            ));
                        }
                        if !attempts.iter().any(|a| a.mode == "new_after_closed") {
                            let data = format!("new-closed-{}\n", nonce());
                            let mut ctx = AttemptCtx {
                                iface: &mut iface,
                                sockets: &mut sockets,
                                device: &mut device,
                                accepts: &params.accepts,
                            };
                            attempts.push(attempt_reconnect_verified(
                                &mut ctx,
                                "new_after_closed",
                                alloc_test_port(),
                                params.server_port,
                                data.as_bytes(),
                                Duration::from_secs(3),
                            ));
                        }
                        phase = 4;
                    } else if start.elapsed() >= after_close_wait {
                        let reason = format!(
                            "old socket still {} after {:?}; after-close attempts not observed",
                            old_state, after_close_wait
                        );
                        attempts.push(skipped_attempt(
                            "same_after_closed",
                            params.local_port,
                            reason.clone(),
                        ));
                        attempts.push(skipped_attempt(
                            "new_after_closed",
                            alloc_test_port(),
                            reason,
                        ));
                        phase = 4;
                    }
                }
                if phase == 4 || std::time::Instant::now() >= deadline {
                    break;
                }
            }
            PeerScript::SameTupleProbe => {
                if !sent && socket.can_send() {
                    let first = format!("first-{}\n", nonce());
                    socket.send_slice(first.as_bytes()).expect("peer send");
                    first_data = first.into_bytes();
                    sent = true;
                }
                let _ = recv_peer(socket, &mut got);
                if sent && got == first_data && !close_sent {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(state, tcp::State::TimeWait) && phase == 0 {
                    phase = 1;
                }
                if phase == 1 {
                    let old_state = sockets.get_mut::<tcp::Socket>(handle).state();
                    if old_state == tcp::State::Closed {
                        // Remove the old client socket, wait past smoltcp's
                        // 10s CLOSE_DELAY plus margin, then probe the same
                        // 4-tuple repeatedly. The new-port control proves the
                        // listener/stack is still accepting.
                        sockets.remove(handle);
                        std::thread::sleep(Duration::from_secs(3));
                        let mut tries = 0u32;
                        while tries < 30 && std::time::Instant::now() < deadline {
                            let data = format!("probe-same-{}\n", nonce());
                            let mut ctx = AttemptCtx {
                                iface: &mut iface,
                                sockets: &mut sockets,
                                device: &mut device,
                                accepts: &params.accepts,
                            };
                            let a = attempt_reconnect_verified(
                                &mut ctx,
                                "probe_same",
                                params.local_port,
                                params.server_port,
                                data.as_bytes(),
                                Duration::from_secs(2),
                            );
                            let ok = a.verified();
                            attempts.push(a);
                            if ok {
                                same_tuple_probe_success = true;
                                break;
                            }
                            tries += 1;
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        if !same_tuple_probe_success {
                            // Control after the same-port probe: prove the
                            // listener/stack still accepts on a new source
                            // port if the 4-tuple remained blocked.
                            let data = format!("probe-new-{}\n", nonce());
                            let mut ctx = AttemptCtx {
                                iface: &mut iface,
                                sockets: &mut sockets,
                                device: &mut device,
                                accepts: &params.accepts,
                            };
                            attempts.push(attempt_reconnect_verified(
                                &mut ctx,
                                "probe_new_port",
                                alloc_test_port(),
                                params.server_port,
                                data.as_bytes(),
                                Duration::from_secs(3),
                            ));
                        }
                        phase = 4;
                    } else if start.elapsed() >= after_close_wait {
                        let reason = format!(
                            "old socket still {} after {:?}; same-tuple probe not observed",
                            old_state, after_close_wait
                        );
                        attempts.push(skipped_attempt(
                            "probe_same",
                            params.local_port,
                            reason.clone(),
                        ));
                        attempts.push(skipped_attempt("probe_new_port", alloc_test_port(), reason));
                        phase = 4;
                    }
                }
                if phase == 4 || std::time::Instant::now() >= deadline {
                    break;
                }
            }
            PeerScript::FailedSynWaitProbe => {
                if !sent && socket.can_send() {
                    let first = format!("first-{}\n", nonce());
                    socket.send_slice(first.as_bytes()).expect("peer send");
                    first_data = first.into_bytes();
                    sent = true;
                }
                let _ = recv_peer(socket, &mut got);
                if sent && got == first_data && !close_sent {
                    socket.close();
                    close_sent = true;
                }
                if close_sent && matches!(state, tcp::State::TimeWait) && phase == 0 {
                    phase = 1;
                }
                if phase == 1 {
                    // Deliberately fail a same-4-tuple attempt while the old
                    // connection is in TIME-WAIT. This is the contamination
                    // probe: does the failed attempt leave server-side
                    // 4-tuple/SocketSet state that blocks a later reuse?
                    let data = format!("fsw-tw-{}\n", nonce());
                    let mut ctx = AttemptCtx {
                        iface: &mut iface,
                        sockets: &mut sockets,
                        device: &mut device,
                        accepts: &params.accepts,
                    };
                    attempts.push(attempt_reconnect_verified(
                        &mut ctx,
                        "failed_syn_wait",
                        params.local_port,
                        params.server_port,
                        data.as_bytes(),
                        Duration::from_secs(2),
                    ));
                    // Wait for the original client socket to reach CLOSED.
                    let mut waited = Duration::ZERO;
                    let old_state = loop {
                        let st = sockets.get_mut::<tcp::Socket>(handle).state();
                        if st == tcp::State::Closed {
                            break st;
                        }
                        if waited >= Duration::from_secs(15) {
                            break st;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        iface.poll(Instant::now(), &mut device, &mut sockets);
                        waited += Duration::from_millis(100);
                    };
                    if old_state == tcp::State::Closed {
                        sockets.remove(handle);
                        // Wait ~12s: past the 10s smoltcp TIME-WAIT/CLOSE_DELAY
                        // plus scheduling margin. A failed same-4-tuple SYN
                        // during TIME-WAIT leaves a server-side 4-tuple
                        // leftover; ~12s is sufficient, while the matrix's
                        // 3s wait after CLOSED is not.
                        std::thread::sleep(Duration::from_secs(12));
                        let data = format!("fsw-same-{}\n", nonce());
                        let mut ctx = AttemptCtx {
                            iface: &mut iface,
                            sockets: &mut sockets,
                            device: &mut device,
                            accepts: &params.accepts,
                        };
                        attempts.push(attempt_reconnect_verified(
                            &mut ctx,
                            "same_after_wait",
                            params.local_port,
                            params.server_port,
                            data.as_bytes(),
                            Duration::from_secs(3),
                        ));
                        let data = format!("fsw-new-{}\n", nonce());
                        let mut ctx = AttemptCtx {
                            iface: &mut iface,
                            sockets: &mut sockets,
                            device: &mut device,
                            accepts: &params.accepts,
                        };
                        attempts.push(attempt_reconnect_verified(
                            &mut ctx,
                            "new_after_wait",
                            alloc_test_port(),
                            params.server_port,
                            data.as_bytes(),
                            Duration::from_secs(3),
                        ));
                    } else {
                        attempts.push(skipped_attempt(
                            "same_after_wait",
                            params.local_port,
                            format!("old socket still {old_state} after wait"),
                        ));
                    }
                    phase = 4;
                }
                if phase == 4 || std::time::Instant::now() >= deadline {
                    break;
                }
            }
        }

        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    PeerReport {
        states,
        data: got,
        eof,
        elapsed_ms: start.elapsed().as_millis() as u64,
        first_local_port: params.local_port,
        first_data,
        attempts,
        timewait_ms,
        closed_ms,
        eof_at_ms: eof_at.map(|t| t.duration_since(start).as_millis() as u64),
        same_tuple_probe_success,
    }
}

#[cfg(test)]
mod parse_tests {
    use super::{parse_tcp_frame, FrameParseError};

    fn ipv4_tcp(
        sport: u16,
        dport: u16,
        flags: u8,
        tcp_opts: &[u8],
        payload: &[u8],
        ip_opts: &[u8],
    ) -> Vec<u8> {
        let tcp_hdr = 20 + tcp_opts.len();
        let total = 20 + ip_opts.len() + tcp_hdr + payload.len();
        let mut v: Vec<u8> = Vec::new();
        let ihl_words = u8::try_from(20 + ip_opts.len()).expect("IPv4 IHL fits u8") / 4;
        v.push(0x40 | ihl_words); // version 4, IHL
        v.push(0); // TOS
        v.extend_from_slice(&(total as u16).to_be_bytes());
        v.extend_from_slice(&0u16.to_be_bytes()); // ID
        v.extend_from_slice(&0u16.to_be_bytes()); // flags/fragment offset
        v.push(64); // TTL
        v.push(6); // TCP
        v.extend_from_slice(&0u16.to_be_bytes()); // checksum (not verified by new_checked)
        v.extend_from_slice(&[10, 0, 0, 1]);
        v.extend_from_slice(&[10, 0, 0, 2]);
        v.extend_from_slice(ip_opts);
        v.extend_from_slice(&sport.to_be_bytes());
        v.extend_from_slice(&dport.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes()); // seq
        v.extend_from_slice(&0u32.to_be_bytes()); // ack
        v.push((u8::try_from(tcp_hdr).expect("TCP header fits u8") / 4) << 4);
        v.push(flags);
        v.extend_from_slice(&65535u16.to_be_bytes()); // window
        v.extend_from_slice(&0u16.to_be_bytes()); // checksum
        v.extend_from_slice(&0u16.to_be_bytes()); // urgent
        v.extend_from_slice(tcp_opts);
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn parses_syn_ack_and_payload() {
        let frame = ipv4_tcp(12345, 80, 0x12, &[], b"hello", &[]);
        let info = parse_tcp_frame(&frame).expect("valid frame");
        assert_eq!(info.flags, 0x12);
        assert_eq!(info.data_offset, 20);
        assert_eq!(info.payload_len, 5);
    }

    #[test]
    fn parses_all_tcp_flags() {
        let frame = ipv4_tcp(1, 2, 0xFF, &[], b"x", &[]);
        let info = parse_tcp_frame(&frame).expect("valid frame");
        assert_eq!(info.flags, 0xFF);
    }

    #[test]
    fn parses_ipv4_options() {
        let frame = ipv4_tcp(1, 2, 0x10, &[], b"abc", &[1, 1, 1, 1]);
        let info = parse_tcp_frame(&frame).expect("valid frame with IP options");
        assert_eq!(info.data_offset, 20);
        assert_eq!(info.payload_len, 3);
    }

    #[test]
    fn parses_tcp_options() {
        let frame = ipv4_tcp(1, 2, 0x01, &[1, 1, 1, 1], b"xy", &[]);
        let info = parse_tcp_frame(&frame).expect("valid frame with TCP options");
        assert_eq!(info.data_offset, 24);
        assert_eq!(info.payload_len, 2);
    }

    #[test]
    fn rejects_truncated_and_wrong_protocol() {
        let frame = ipv4_tcp(1, 2, 0x10, &[], b"abc", &[]);
        assert_eq!(parse_tcp_frame(&[]), Err(FrameParseError::TooShort));
        assert_eq!(
            parse_tcp_frame(&frame[..20]),
            Err(FrameParseError::BadTotalLength)
        );
        let mut non_tcp = frame.clone();
        non_tcp[9] = 17; // UDP
        assert_eq!(parse_tcp_frame(&non_tcp), Err(FrameParseError::NotTcp));
        let mut tcp_short = frame.clone();
        tcp_short.truncate(30);
        tcp_short[2..4].copy_from_slice(&30u16.to_be_bytes());
        assert_eq!(
            parse_tcp_frame(&tcp_short),
            Err(FrameParseError::TcpTooShort)
        );
    }

    #[test]
    fn rejects_bad_ihl_and_total_length() {
        let frame = ipv4_tcp(1, 2, 0x10, &[], b"abc", &[]);
        let mut bad_ihl = frame.clone();
        bad_ihl[0] = 0x44; // version 4, IHL 4
        assert_eq!(parse_tcp_frame(&bad_ihl), Err(FrameParseError::BadIhl));
        let mut bad_total = frame;
        bad_total[2..4].copy_from_slice(&4000u16.to_be_bytes());
        assert_eq!(
            parse_tcp_frame(&bad_total),
            Err(FrameParseError::BadTotalLength)
        );
    }

    #[test]
    fn rejects_bad_tcp_data_offset() {
        let frame = ipv4_tcp(1, 2, 0x10, &[], b"abc", &[]);
        let mut bad = frame;
        let tcp_start = 20;
        bad[tcp_start + 12] = 0xF0; // data offset 15 words > buffer
        assert_eq!(parse_tcp_frame(&bad), Err(FrameParseError::BadDataOffset));
    }
}
