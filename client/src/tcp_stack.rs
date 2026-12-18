//! C1.3 client-side active TCP stack over the authenticated SSTP session.
//!
//! The client is the TCP *client* for application flows: a smoltcp endpoint
//! opens an active connection toward the destination and emits IPv4 packets
//! through the same WireSession/TLS stream used by the handshake. The server
//! terminates the TCP endpoint (its user-mode NAT) and relays to the real
//! destination. This module therefore owns an active smoltcp TCP stack, not the
//! server's passive netstack listener.
//!
//! Why smoltcp directly: `netstack-smoltcp` 0.2.5 exposes only a passive
//! `TcpListener` (it accepts SYNs and hands the socket to the application).
//! The client must initiate connections and its endpoint must be the TCP
//! client side; using the server's passive listener here would make both
//! endpoints act as servers and produce conflicting SYNs. The server keeps
//! using upstream `netstack-smoltcp` unchanged. This is integration code on
//! top of smoltcp, not a TCP stack reimplementation: all TCP state,
//! retransmission, windows, and congestion are smoltcp's.
//!
//! Flow/epoch ownership:
//! - One `TcpStack` per `WireSession`/data path. A flow created by an old
//!   data path cannot deliver into a new one: channels, sockets, and the
//!   runner are owned by the old data path and stopped on close.
//! - Each flow gets a unique id and the stack epoch is recorded. The stack is
//!   torn down (sockets aborted, channels closed, runner joined/aborted) when
//!   the session closes, so stale flows cannot outlive their generation.
//! - Only the authenticated, Ready data path creates flows. The caller passes
//!   an explicit target; the front applies the authorization policy first.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, RecvError, State};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::tcp_buffer::{Flow, FlowRead, FlowShared, FlowWrite, IpDevice};

const RX_BUF: usize = 64 * 1024;
const TX_BUF: usize = 64 * 1024;
const TO_APP_CAP: usize = 8;
const FROM_APP_CAP: usize = 8;
const CONNECT_TIMEOUT_MAX: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum StackError {
    Busy,
    TooManyFlows,
    OutOfPorts,
    Connect(String),
    Refused,
    Timeout,
    Closed,
}

impl std::fmt::Display for StackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StackError::Busy => f.write_str("relay busy"),
            StackError::TooManyFlows => f.write_str("too many flows"),
            StackError::OutOfPorts => f.write_str("no ephemeral port available"),
            StackError::Connect(e) => write!(f, "connect: {e}"),
            StackError::Refused => f.write_str("connection refused"),
            StackError::Timeout => f.write_str("connect timed out"),
            StackError::Closed => f.write_str("relay closed"),
        }
    }
}

impl std::error::Error for StackError {}

enum Request {
    Connect {
        target: SocketAddr,
        timeout: Duration,
        reply: oneshot::Sender<Result<Flow, StackError>>,
    },
}

struct FlowState {
    handle: SocketHandle,
    shared: Arc<FlowShared>,
    read: Option<FlowRead>,
    write: Option<FlowWrite>,
    connecting: bool,
    deadline: Instant,
    close_sent: bool,
    read_eof: bool,
    port: u16,
    reply: Option<oneshot::Sender<Result<Flow, StackError>>>,
}

fn v4_addr(ip: Ipv4Addr) -> IpAddress {
    IpAddress::v4(
        ip.octets()[0],
        ip.octets()[1],
        ip.octets()[2],
        ip.octets()[3],
    )
}

struct Runner {
    iface: Interface,
    sockets: SocketSet<'static>,
    device: IpDevice,
    flows: HashMap<u64, FlowState>,
    next_flow: u64,
    next_port: u16,
    used_ports: HashSet<u16>,
    req_rx: mpsc::Receiver<Request>,
    notify: Arc<Notify>,
    stop: Arc<AtomicBool>,
    epoch: u64,
    client_ip: IpAddress,
    max_flows: usize,
    idle_timeout: Duration,
    smoltcp_start: std::time::Instant,
}

impl Runner {
    #[allow(clippy::too_many_arguments)]
    fn new(
        iface: Interface,
        sockets: SocketSet<'static>,
        device: IpDevice,
        req_rx: mpsc::Receiver<Request>,
        notify: Arc<Notify>,
        stop: Arc<AtomicBool>,
        epoch: u64,
        client_ip: IpAddress,
        max_flows: usize,
        idle_timeout: Duration,
    ) -> Self {
        Self {
            iface,
            sockets,
            device,
            flows: HashMap::new(),
            next_flow: 1,
            next_port: 40000,
            used_ports: HashSet::new(),
            req_rx,
            notify,
            stop,
            epoch,
            client_ip,
            max_flows,
            idle_timeout,
            smoltcp_start: std::time::Instant::now(),
        }
    }

    fn alloc_port(&mut self) -> Option<u16> {
        for _ in 0..(u16::MAX as u32 + 1) {
            let port = self.next_port;
            self.next_port = if self.next_port == u16::MAX {
                40000
            } else {
                self.next_port + 1
            };
            if self.used_ports.insert(port) {
                return Some(port);
            }
        }
        None
    }

    fn handle_request(&mut self, req: Request) -> bool {
        let Request::Connect {
            target,
            timeout,
            reply,
        } = req;
        if self.flows.len() >= self.max_flows {
            let _ = reply.send(Err(StackError::TooManyFlows));
            return true;
        }
        let Some(port) = self.alloc_port() else {
            let _ = reply.send(Err(StackError::OutOfPorts));
            return true;
        };
        let id = self.next_flow;
        self.next_flow = self.next_flow.wrapping_add(1).max(1);

        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0u8; RX_BUF]),
            tcp::SocketBuffer::new(vec![0u8; TX_BUF]),
        );
        let IpAddr::V4(_) = target.ip() else {
            let _ = reply.send(Err(StackError::Connect("not IPv4".into())));
            return true;
        };
        let ctx = self.iface.context();
        if let Err(e) = socket.connect(ctx, target, (self.client_ip, port)) {
            let _ = reply.send(Err(StackError::Connect(e.to_string())));
            return true;
        }
        let handle = self.sockets.add(socket);
        let shared = Arc::new(FlowShared::new(self.notify.clone(), FROM_APP_CAP));
        let (to_tx, to_rx) = mpsc::channel::<Vec<u8>>(TO_APP_CAP);
        *shared.to_app_tx.lock().unwrap() = Some(to_tx);
        let read = FlowRead::new(to_rx, Arc::clone(&shared));
        let write = FlowWrite::new(Arc::clone(&shared));
        let deadline = Instant::now() + timeout.min(CONNECT_TIMEOUT_MAX);
        self.flows.insert(
            id,
            FlowState {
                handle,
                shared,
                read: Some(read),
                write: Some(write),
                connecting: true,
                deadline,
                close_sent: false,
                read_eof: false,
                port,
                reply: Some(reply),
            },
        );
        true
    }

    fn remove_flow(&mut self, id: u64) {
        if let Some(fs) = self.flows.remove(&id) {
            // Signal any remaining handle: reads EOF, writes BrokenPipe.
            if let Some(tx) = fs.shared.to_app_tx.lock().unwrap().take() {
                drop(tx);
            }
            fs.shared.read_eof.store(true, Ordering::Relaxed);
            fs.shared.abort.store(true, Ordering::Relaxed);
            let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);
            socket.abort();
            let _ = self.sockets.remove(fs.handle);
            self.used_ports.remove(&fs.port);
        }
    }

    fn process_flows(&mut self) -> bool {
        let mut progress = false;
        let now = Instant::now();
        let ids: Vec<u64> = self.flows.keys().copied().collect();
        let mut remove: Vec<u64> = Vec::new();

        for id in ids {
            let Some(fs) = self.flows.get_mut(&id) else {
                continue;
            };
            let shared = Arc::clone(&fs.shared);

            if fs.connecting {
                if fs.reply.as_ref().map(|r| r.is_closed()).unwrap_or(false) {
                    // The caller gave up (timeout/cancel); reclaim the flow.
                    let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);
                    socket.abort();
                    remove.push(id);
                    continue;
                }
                let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);
                match socket.state() {
                    State::Established => {
                        fs.connecting = false;
                        let read = fs.read.take().expect("read present");
                        let write = fs.write.take().expect("write present");
                        let flow = Flow::new(read, write, Arc::clone(&fs.shared), id, self.epoch);
                        if let Some(reply) = fs.reply.take() {
                            let _ = reply.send(Ok(flow));
                        }
                        shared.set_last_activity(now);
                        progress = true;
                    }
                    State::Closed => {
                        fs.connecting = false;
                        if let Some(reply) = fs.reply.take() {
                            let _ = reply.send(Err(StackError::Refused));
                        }
                        remove.push(id);
                        continue;
                    }
                    _ => {}
                }
                if now >= fs.deadline {
                    let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);
                    socket.abort();
                    if let Some(reply) = fs.reply.take() {
                        let _ = reply.send(Err(StackError::Timeout));
                    }
                    remove.push(id);
                    continue;
                }
                // Do not touch the socket I/O or lifecycle while SYN-SENT:
                // recv_slice reports InvalidState and must not abort the
                // connection that is still being established.
                continue;
            }

            let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);

            // Peer/application close: drain queued app->stack data first, then emit
            // FIN after it so the peer observes the data before EOF.
            if shared.send_closed.load(Ordering::Relaxed) && !fs.close_sent {
                let drained = if let Some(data) = shared.from_app.pop_and_wake() {
                    match socket.send_slice(&data) {
                        Ok(n) if n > 0 => {
                            if n < data.len() {
                                let rest = data[n..].to_vec();
                                if !shared.from_app.requeue_front(rest) {
                                    shared.abort.store(true, Ordering::Relaxed);
                                }
                            }
                            shared.set_last_activity(now);
                            true
                        }
                        Ok(0) => {
                            let _ = shared.from_app.requeue_front(data);
                            false
                        }
                        Err(_) => {
                            let _ = shared.from_app.requeue_front(data);
                            false
                        }
                        Ok(_) => false,
                    }
                } else {
                    socket.send_queue() == 0
                };
                if drained && shared.from_app.is_empty() && socket.send_queue() == 0 {
                    socket.close();
                    fs.close_sent = true;
                    progress = true;
                }
            }

            // socket -> app. Do not dequeue unless the app channel has room, so
            // a slow application applies TCP backpressure instead of loss.
            if !shared.read_closed.load(Ordering::Relaxed) && !shared.abort.load(Ordering::Relaxed)
            {
                let has_room = shared
                    .to_app_tx
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|tx| tx.capacity() > 0)
                    .unwrap_or(false);
                if has_room {
                    let mut buf = [0u8; 4096];
                    match socket.recv_slice(&mut buf) {
                        Ok(n) if n > 0 => {
                            if let Some(tx) = shared.to_app_tx.lock().unwrap().as_ref() {
                                match tx.try_send(buf[..n].to_vec()) {
                                    Ok(()) => {
                                        shared.set_last_activity(now);
                                        progress = true;
                                    }
                                    Err(_) => {
                                        // Channel changed under us; retry later.
                                    }
                                }
                            }
                        }
                        Ok(0) => {}
                        Err(RecvError::Finished) => {
                            // Peer FIN: drop the sender so the reader observes
                            // EOF after any buffered bytes, then keep the flow
                            // alive for the opposite direction.
                            if let Some(tx) = shared.to_app_tx.lock().unwrap().take() {
                                drop(tx);
                            }
                            shared.read_eof.store(true, Ordering::Relaxed);
                            fs.read_eof = true;
                            progress = true;
                        }
                        Err(RecvError::InvalidState) => {
                            shared.abort.store(true, Ordering::Relaxed);
                            progress = true;
                        }
                        Ok(_) => {}
                    }
                }
            }

            // app -> socket. Bounded queue: the writer blocks when full, so a
            // slow reader cannot grow memory without limit.
            if !shared.write_closed.load(Ordering::Relaxed)
                && !shared.send_closed.load(Ordering::Relaxed)
                && !shared.abort.load(Ordering::Relaxed)
            {
                if let Some(data) = shared.from_app.pop_and_wake() {
                    match socket.send_slice(&data) {
                        Ok(n) if n > 0 => {
                            if n < data.len() {
                                // Re-queue only the unsent prefix/suffix; the
                                // socket preserved order up to n.
                                let rest = data[n..].to_vec();
                                if !shared.from_app.requeue_front(rest) {
                                    // Should not happen (one item was popped);
                                    // drop rather than violate the byte stream.
                                    shared.abort.store(true, Ordering::Relaxed);
                                }
                            }
                            shared.set_last_activity(now);
                            progress = true;
                        }
                        Ok(0) => {
                            // Can't accept now; put it back to preserve order.
                            let _ = shared.from_app.requeue_front(data);
                        }
                        Err(_) => {
                            let _ = shared.from_app.requeue_front(data);
                        }
                        Ok(_) => {}
                    }
                }
            }

            let still_open = socket.is_open();
            let both_closed = shared.read_closed.load(Ordering::Relaxed)
                && shared.write_closed.load(Ordering::Relaxed);
            let read_done = fs.read_eof || shared.read_closed.load(Ordering::Relaxed);
            let write_done = shared.send_closed.load(Ordering::Relaxed)
                || shared.write_closed.load(Ordering::Relaxed);
            if shared.abort.load(Ordering::Relaxed)
                || both_closed
                || (read_done && write_done && (!still_open || fs.read_eof))
            {
                remove.push(id);
                continue;
            }

            if !fs.connecting && now.duration_since(shared.last_activity()) >= self.idle_timeout {
                let socket = self.sockets.get_mut::<tcp::Socket>(fs.handle);
                socket.abort();
                remove.push(id);
                progress = true;
            }
        }

        for id in remove {
            self.remove_flow(id);
            progress = true;
        }
        progress
    }

    fn next_tick(&self, now: Instant) -> Duration {
        let mut tick = Duration::from_millis(100);
        for fs in self.flows.values() {
            if fs.connecting {
                let d = fs.deadline.saturating_duration_since(now);
                if d < tick {
                    tick = d;
                }
            }
        }
        tick.max(Duration::from_millis(1))
    }
}

impl Runner {
    async fn run(mut self) {
        while !self.stop.load(Ordering::Relaxed) {
            // Drain pending connection requests.
            while let Ok(req) = self.req_rx.try_recv() {
                self.handle_request(req);
            }

            let ts = smoltcp::time::Instant::from_millis(
                self.smoltcp_start.elapsed().as_millis() as i64
            );
            self.iface.poll(ts, &mut self.device, &mut self.sockets);
            let progress = self.process_flows();

            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if progress {
                self.notify.notify_one();
                continue;
            }

            let now = Instant::now();
            let tick = self.next_tick(now);
            tokio::select! {
                _ = self.notify.notified() => {}
                _ = tokio::time::sleep(tick) => {}
            }
        }
        // Final cleanup: retire every flow (dropping its app-channel sender so
        // read ends see EOF) and abort its socket. No socket survives shutdown.
        let ids: Vec<u64> = self.flows.keys().copied().collect();
        for id in ids {
            self.remove_flow(id);
        }
        self.flows.clear();
    }
}

pub struct TcpStack {
    epoch: u64,
    req_tx: mpsc::Sender<Request>,
    notify: Arc<Notify>,
    stop: Arc<AtomicBool>,
    closed: AtomicBool,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl TcpStack {
    /// Build and start the stack. `rx` receives IPv4 packets from the TLS data
    /// path; `tx` carries IPv4 packets back to the TLS writer. `notify` wakes
    /// the runner when those channels change or flows change state.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        client_ip: IpAddress,
        subnet: IpCidr,
        gateway: Ipv4Addr,
        mtu: u16,
        max_flows: usize,
        idle_timeout: Duration,
        epoch: u64,
        notify: Arc<Notify>,
        rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> io::Result<Self> {
        if !subnet.contains_addr(&client_ip) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "client address is outside the configured VPN subnet",
            ));
        }
        if !subnet.contains_addr(&v4_addr(gateway)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gateway is outside the configured VPN subnet",
            ));
        }
        if !(576..=1500).contains(&mtu) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "MTU must be 576..=1500",
            ));
        }
        if max_flows == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "max_flows is zero",
            ));
        }

        let mut device = IpDevice::new(rx, tx, mtu as usize);
        let mut config = Config::new(HardwareAddress::Ip);
        let mut seed = [0u8; 8];
        if getrandom::fill(&mut seed).is_err() {
            return Err(io::Error::other("OS RNG failure"));
        }
        config.random_seed = u64::from_be_bytes(seed);

        let iface = Interface::new(config, &mut device, smoltcp::time::Instant::from_millis(0));
        let cidr = IpCidr::new(client_ip, subnet.prefix_len());
        let mut iface = iface;
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(cidr);
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(gateway)
            .map_err(|e| io::Error::other(e.to_string()))?;

        let sockets: SocketSet<'static> = SocketSet::new(vec![]);

        let (req_tx, req_rx) = mpsc::channel::<Request>(256);
        let stop = Arc::new(AtomicBool::new(false));
        let runner = Runner::new(
            iface,
            sockets,
            device,
            req_rx,
            Arc::clone(&notify),
            Arc::clone(&stop),
            epoch,
            client_ip,
            max_flows,
            idle_timeout,
        );
        let join = tokio::spawn(runner.run());

        Ok(Self {
            epoch,
            req_tx,
            notify,
            stop,
            closed: AtomicBool::new(false),
            join: Mutex::new(Some(join)),
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Open an active TCP flow to `target`. The flow is returned only after
    /// the handshake completes (or an error/timeout occurs). The caller is
    /// responsible for authorizing the target before calling this.
    pub async fn connect(&self, target: SocketAddr, timeout: Duration) -> Result<Flow, StackError> {
        let (reply, rx) = oneshot::channel();
        self.req_tx
            .try_send(Request::Connect {
                target,
                timeout,
                reply,
            })
            .map_err(|_| StackError::Busy)?;
        self.notify.notify_one();
        match tokio::time::timeout(timeout.min(CONNECT_TIMEOUT_MAX), rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(StackError::Closed),
            Err(_) => Err(StackError::Timeout),
        }
    }

    /// Force-stop the runner without awaiting (used by Drop).
    pub fn abort_sync(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify.notify_one();
        if let Ok(mut guard) = self.join.lock() {
            if let Some(h) = guard.take() {
                h.abort();
            }
        }
    }

    /// Stop the stack: signal the runner, wait briefly for a clean exit, then
    /// abort/reap it. Idempotent; the first accurate result is retained.
    pub async fn shutdown(&self, grace: Duration) -> bool {
        self.stop.store(true, Ordering::Relaxed);
        self.notify.notify_one();
        let handle = {
            let mut guard = self.join.lock().unwrap();
            guard.take()
        };
        let Some(mut handle) = handle else {
            self.closed.store(true, Ordering::Relaxed);
            return true;
        };
        match tokio::time::timeout(grace, &mut handle).await {
            Ok(Ok(())) => {
                self.closed.store(true, Ordering::Relaxed);
                true
            }
            Ok(Err(_)) => {
                // The runner panicked or was aborted; not a clean reclamation.
                self.closed.store(true, Ordering::Relaxed);
                false
            }
            Err(_) => {
                handle.abort();
                let _ = tokio::time::timeout(Duration::from_secs(1), &mut handle).await;
                self.closed.store(true, Ordering::Relaxed);
                false
            }
        }
    }
}
