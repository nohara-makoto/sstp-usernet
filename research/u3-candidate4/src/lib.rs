#![forbid(unsafe_code)]

//! Research prototype for U3 candidate 4:
//! netstack-smoltcp's public passive TCP accept (`TcpListener` as a stream of
//! inbound `(TcpStream, local, remote)`) over a simulated raw-IP link, with a
//! smoltcp-based active peer (no TUN, no privileges, no real WSTP).
//!
//! This is NOT a WSTP integration and NOT a product implementation. It proves
//! the public API, flow keys, echo path, peer-close recovery, and the observed
//! server-side cancellation limitation of netstack-smoltcp 0.2.5 in isolation.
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

/// Raw-IP link between the netstack (server) and the smoltcp active peer.
///
/// `peer_rx` carries netstack egress frames to the peer; `netstack_tx` carries
/// peer transmit frames to the netstack ingress. The device never blocks:
/// `receive` returns `None` when no frame is queued, and `TxToken` posts the
/// frame synchronously to an unbounded channel.
pub struct Bridge {
    peer_rx: Arc<Mutex<VecDeque<Vec<u8>>>>,
    netstack_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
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
            RxToken { frame },
            TxToken {
                netstack_tx: self.netstack_tx.clone(),
            },
        ))
    }

    fn transmit(&mut self, _ts: Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken {
            netstack_tx: self.netstack_tx.clone(),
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
}

impl SmoltcpRxToken for RxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.frame)
    }
}

pub struct TxToken {
    netstack_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

impl SmoltcpTxToken for TxToken {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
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
}

pub struct Harness {
    pub server: Server,
    pub flows: tokio::sync::mpsc::UnboundedReceiver<(SocketAddr, SocketAddr)>,
    pub conns: tokio::sync::mpsc::UnboundedReceiver<TcpStream>,
    pub peer: PeerChannels,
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
            },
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
) -> Vec<u8> {
    let mut device = Bridge {
        peer_rx: from_netstack,
        netstack_tx: to_netstack.clone(),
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
) -> (Vec<u8>, bool) {
    let mut device = Bridge {
        peer_rx: from_netstack,
        netstack_tx: to_netstack.clone(),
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
