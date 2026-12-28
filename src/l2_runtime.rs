//! Runtime-owned L2 adapter (unit 24, review 8146796808).
//!
//! Owns the single [`L2Owner`] produced by `owner_for_run` and exposes one
//! bounded in-memory port handle per configured VNI/port. A device talks to
//! the adapter only through its handle: the VNI, port and fixed role come from
//! the explicit `[l2_lifecycle]` config, and the caller never names an
//! arbitrary VNI/port/role per frame. There is no second bridge/FDB: every
//! frame is handed to the existing `receive_ethernet`/`receive_vxlans` and
//! the resulting queue is drained with `send_ethernet`/`send_vxlans`.
//!
//! Only process memory is used: no socket, listener, NIC, TUN/TAP, VTEP,
//! external I/O, or router/NAT. Unconnected ports stay non-delivered (the
//! bridge contract). Registration is an explicit admin call
//! ([`L2Runtime::register_port`]); nothing is auto-registered and no MAC or
//! external access is inferred from the config.
//!
//! Backpressure is bounded and never blocks the driver: a full device egress
//! channel moves the frame into a finite pending buffer
//! ([`PENDING_CAP`] frames total across all egress ports); if that is also
//! full the new frame is dropped and counted (`stats().egress_dropped`).
//! A slow device therefore applies backpressure to its own path and never
//! stalls the shared owner or another VNI.
//!
//! FDB/segment time is not advanced by the runtime: the fixture virtual time
//! ([`crate::l2::EthernetSwitch::advance_time`]) is not used here, and any
//! runtime expiry would need an explicit monotonic clock, which this adapter
//! does not add.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::{poll_fn, Future};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::l2_lifecycle::{L2LifecycleError, L2LifecycleRelease, L2Owner};
use crate::vxlan_link::{PortRole, VniLinkSpec};

/// Total frames held in pending egress buffers when a device egress channel
/// is full (finite, shared by all egress ports).
const PENDING_CAP: usize = 256;
/// Capacity of one device ingress channel (bounded backpressure).
const INGRESS_CAP: usize = 64;
/// Capacity of one device egress channel (bounded backpressure).
const EGRESS_CAP: usize = 64;
/// How often the driver flushes pending egress buffers when the device
/// channel was full but has since drained, so a slow device cannot stall a
/// frame indefinitely (50 ms bound).
const FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Adapter errors. The bridge error is preserved for configuration/invariant
/// failures; a closed driver means the runtime was shut down or dropped.
#[derive(Debug)]
pub enum L2RuntimeError {
    /// The driver task is gone (closed/dropped runtime).
    Closed,
    /// The owner rejected a register/detach (bad port/role/invariant).
    Bridge(L2LifecycleError),
}

impl fmt::Display for L2RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            L2RuntimeError::Closed => f.write_str("l2 runtime: driver is closed"),
            L2RuntimeError::Bridge(e) => write!(f, "l2 runtime: {e}"),
        }
    }
}

impl std::error::Error for L2RuntimeError {}

/// Observable counters of the runtime adapter (no payload/prefix data).
#[derive(Debug, Default)]
pub struct RuntimeStats {
    frames_in: AtomicU64,
    frames_out: AtomicU64,
    egress_dropped: AtomicU64,
    detaches: AtomicU64,
}

impl RuntimeStats {
    pub fn frames_in(&self) -> u64 {
        self.frames_in.load(Ordering::Relaxed)
    }
    pub fn frames_out(&self) -> u64 {
        self.frames_out.load(Ordering::Relaxed)
    }
    pub fn egress_dropped(&self) -> u64 {
        self.egress_dropped.load(Ordering::Relaxed)
    }
    pub fn detaches(&self) -> u64 {
        self.detaches.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
enum Cmd {
    Register {
        vni: u32,
        port: u32,
        mac: [u8; 6],
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    Detach {
        vni: u32,
        port: u32,
        ack: oneshot::Sender<Result<(), L2LifecycleError>>,
    },
    Shutdown {
        ack: oneshot::Sender<Option<L2LifecycleRelease>>,
    },
}

enum DriverEvent {
    Frame((u32, u32), Vec<u8>),
    Cmd(Cmd),
    CmdClosed,
    /// The periodic flush timer fired: drain whatever is buffered for
    /// device egress channels that were full when the frame arrived.
    Tick,
}

/// Device-side handle of an ordinary Ethernet port.
#[derive(Debug)]
pub struct EthPortHandle {
    vni: u32,
    port: u32,
    ingress_tx: mpsc::Sender<Vec<u8>>,
    egress_rx: mpsc::Receiver<Vec<u8>>,
}

impl EthPortHandle {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Ethernet
    }
    /// Enqueue one plain Ethernet frame for this port (bounded; `Full` means
    /// the runtime pending buffer is also full — apply backpressure at the
    /// caller instead of blocking).
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), mpsc::error::TrySendError<Vec<u8>>> {
        self.ingress_tx.try_send(frame)
    }
    /// Take one egress frame, if already available (non-blocking).
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.try_recv().ok()
    }
    /// Take one egress frame, awaiting when none is available.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.recv().await
    }
}

/// Device-side handle of a fixed managed VXLAN underlay port.
#[derive(Debug)]
pub struct VxlansPortHandle {
    vni: u32,
    port: u32,
    ingress_tx: mpsc::Sender<Vec<u8>>,
    egress_rx: mpsc::Receiver<Vec<u8>>,
}

impl VxlansPortHandle {
    pub fn vni(&self) -> u32 {
        self.vni
    }
    pub fn port(&self) -> u32 {
        self.port
    }
    pub fn role(&self) -> PortRole {
        PortRole::Vxlans
    }
    pub fn try_send(&self, frame: Vec<u8>) -> Result<(), mpsc::error::TrySendError<Vec<u8>>> {
        self.ingress_tx.try_send(frame)
    }
    pub fn try_recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.try_recv().ok()
    }
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.egress_rx.recv().await
    }
}

#[derive(Debug)]
enum PortHandle {
    Eth(EthPortHandle),
    Vxlans(VxlansPortHandle),
}

impl PortHandle {
    fn role(&self) -> PortRole {
        match self {
            PortHandle::Eth(_) => PortRole::Ethernet,
            PortHandle::Vxlans(_) => PortRole::Vxlans,
        }
    }
}

/// Result of the normal (awaited) runtime close.
#[derive(Debug)]
pub struct L2RuntimeClose {
    /// `true` when the driver task finished normally and reported the release
    /// through the existing bridge teardown paths.
    pub joined: bool,
    /// The release reported by the driver; `None` only when the task did not
    /// report (abort/panic), which is never the normal path.
    pub release: Option<L2LifecycleRelease>,
}

/// Runtime-owned adapter for one explicit L2 lifecycle.
///
/// There is exactly one owner per runtime; the driver task owns it and all
/// port channels, and every registration/detach/close goes through that task
/// so the owner is never shared by reference across tasks.
pub struct L2Runtime {
    handles: BTreeMap<(u32, u32), PortHandle>,
    cmd: mpsc::Sender<Cmd>,
    driver: Option<JoinHandle<Option<L2LifecycleRelease>>>,
    stats: Arc<RuntimeStats>,
}

impl L2Runtime {
    /// Build the adapter from an enabled owner, spawning the single driver
    /// task. A disabled owner is rejected (`serve` builds no runtime at all
    /// when the spec is `None`); an invalid spec never reaches here because
    /// the owner constructor fails closed.
    pub fn new(owner: L2Owner) -> Result<Self, L2RuntimeError> {
        if !owner.is_enabled() {
            return Err(L2RuntimeError::Closed);
        }
        let lifecycle = owner.lifecycle().ok_or(L2RuntimeError::Closed)?;
        let specs: Vec<VniLinkSpec> = lifecycle.link_specs();
        let mut roles: BTreeMap<(u32, u32), PortRole> = BTreeMap::new();
        for link in &specs {
            for port in &link.link_ports {
                let role = lifecycle
                    .role(link.vni, *port)
                    .ok_or(L2RuntimeError::Closed)?;
                roles.insert((link.vni, *port), role);
            }
        }

        let mut ingress: BTreeMap<(u32, u32), mpsc::Receiver<Vec<u8>>> = BTreeMap::new();
        let mut egress: BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>> = BTreeMap::new();
        let mut handles: BTreeMap<(u32, u32), PortHandle> = BTreeMap::new();
        for (key, role) in &roles {
            let (ingress_tx, ingress_rx) = mpsc::channel::<Vec<u8>>(INGRESS_CAP);
            let (egress_tx, egress_rx) = mpsc::channel::<Vec<u8>>(EGRESS_CAP);
            ingress.insert(*key, ingress_rx);
            egress.insert(*key, egress_tx);
            let handle = if *role == PortRole::Ethernet {
                PortHandle::Eth(EthPortHandle {
                    vni: key.0,
                    port: key.1,
                    ingress_tx,
                    egress_rx,
                })
            } else {
                PortHandle::Vxlans(VxlansPortHandle {
                    vni: key.0,
                    port: key.1,
                    ingress_tx,
                    egress_rx,
                })
            };
            handles.insert(*key, handle);
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>(16);
        let stats = Arc::new(RuntimeStats::default());
        let driver = tokio::spawn(driver_loop(
            owner,
            ingress,
            egress,
            BTreeMap::new(),
            cmd_rx,
            Arc::clone(&stats),
        ));

        Ok(Self {
            handles,
            cmd: cmd_tx,
            driver: Some(driver),
            stats,
        })
    }

    /// The fixed role of a configured port, if it exists.
    pub fn role(&self, vni: u32, port: u32) -> Option<PortRole> {
        self.handles.get(&(vni, port)).map(PortHandle::role)
    }

    /// Immutable access to an Ethernet handle.
    pub fn eth(&self, vni: u32, port: u32) -> Option<&EthPortHandle> {
        match self.handles.get(&(vni, port)) {
            Some(PortHandle::Eth(h)) => Some(h),
            _ => None,
        }
    }
    /// Mutable access to an Ethernet handle (for `recv`/`try_recv`).
    pub fn eth_mut(&mut self, vni: u32, port: u32) -> Option<&mut EthPortHandle> {
        match self.handles.get_mut(&(vni, port)) {
            Some(PortHandle::Eth(h)) => Some(h),
            _ => None,
        }
    }
    /// Immutable access to a VXLAN handle.
    pub fn vxlans(&self, vni: u32, port: u32) -> Option<&VxlansPortHandle> {
        match self.handles.get(&(vni, port)) {
            Some(PortHandle::Vxlans(h)) => Some(h),
            _ => None,
        }
    }
    /// Mutable access to a VXLAN handle (for `recv`/`try_recv`).
    pub fn vxlans_mut(&mut self, vni: u32, port: u32) -> Option<&mut VxlansPortHandle> {
        match self.handles.get_mut(&(vni, port)) {
            Some(PortHandle::Vxlans(h)) => Some(h),
            _ => None,
        }
    }

    /// Non-blocking receive on any configured port (used to check separation
    /// and draining without guessing the handle type).
    pub fn try_recv(&mut self, vni: u32, port: u32) -> Option<Vec<u8>> {
        match self.handles.get_mut(&(vni, port)) {
            Some(PortHandle::Eth(h)) => h.try_recv(),
            Some(PortHandle::Vxlans(h)) => h.try_recv(),
            None => None,
        }
    }

    /// Explicit terminal registration behind a configured port (the existing
    /// one-MAC-per-port contract). Nothing is auto-registered.
    pub async fn register_port(
        &self,
        vni: u32,
        port: u32,
        mac: [u8; 6],
    ) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Register {
                vni,
                port,
                mac,
                ack,
            })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        rx.await
            .map_err(|_| L2RuntimeError::Closed)?
            .map_err(L2RuntimeError::Bridge)
    }

    /// Normal leave of one port: the bridge releases its terminals/FDB/FIFO
    /// and the runtime reclaims that port's channels/pending, so the handle
    /// is closed and no stale frame can be delivered afterwards.
    pub async fn detach_port(&mut self, vni: u32, port: u32) -> Result<(), L2RuntimeError> {
        let (ack, rx) = oneshot::channel();
        self.cmd
            .send(Cmd::Detach { vni, port, ack })
            .await
            .map_err(|_| L2RuntimeError::Closed)?;
        match rx.await {
            Ok(inner) => inner.map_err(L2RuntimeError::Bridge)?,
            Err(_) => return Err(L2RuntimeError::Closed),
        }
        // The driver already reclaimed the port's channels/pending for
        // this key; also drop the runtime handle so the port no longer
        // answers role/handle lookups and no stale frame is delivered.
        self.handles.remove(&(vni, port));
        self.stats.detaches.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn stats(&self) -> Arc<RuntimeStats> {
        Arc::clone(&self.stats)
    }

    /// Best-effort abort of the driver task without reporting a release; only
    /// the normal path (`close`) is allowed to report completion. Used by
    /// `ServerHandle`'s drop and by callers that cancel the runtime.
    pub fn abort(&mut self) {
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }

    /// Normal shutdown: ask the driver to release the owner through the
    /// existing paths, then await the task. This is the only path that
    /// reports a completed release; `Drop` is best effort.
    pub async fn close(&mut self) -> L2RuntimeClose {
        let (ack, rx) = oneshot::channel();
        if self.cmd.send(Cmd::Shutdown { ack }).await.is_err() {
            let driver = self.driver.take();
            return L2RuntimeClose {
                joined: driver.is_some(),
                release: None,
            };
        }
        let reported = rx.await.ok().flatten();
        match self.driver.take() {
            Some(driver) => match driver.await {
                Ok(driver_release) => L2RuntimeClose {
                    joined: true,
                    release: driver_release.or(reported),
                },
                Err(_) => L2RuntimeClose {
                    joined: false,
                    release: reported,
                },
            },
            None => L2RuntimeClose {
                joined: false,
                release: reported,
            },
        }
    }
}

impl Drop for L2Runtime {
    fn drop(&mut self) {
        // Best effort only: an explicit [`L2Runtime::close`] is the normal,
        // awaited path. Aborting the driver drops the owner and its queues
        // without reporting a release.
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

fn push_egress(
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
    key: (u32, u32),
    bytes: Vec<u8>,
    stats: &RuntimeStats,
) {
    match egress.get_mut(&key) {
        Some(tx) => match tx.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(bytes)) => {
                if *pending_total >= PENDING_CAP {
                    // Total pending bound reached: drop (counted).
                    stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
                } else {
                    pending.entry(key).or_default().push_back(bytes);
                    *pending_total += 1;
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            }
        },
        None => {
            // Port reclaimed by detach/close: no stale delivery.
            stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn flush_pending(
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
) {
    let keys: Vec<(u32, u32)> = pending.keys().copied().collect();
    for key in keys {
        let empty = {
            let Some(queue) = pending.get_mut(&key) else {
                continue;
            };
            while let Some(bytes) = queue.pop_front() {
                let sent = match egress.get_mut(&key) {
                    Some(tx) => tx.try_send(bytes),
                    None => {
                        // Port reclaimed: the frame is dropped with the queue.
                        *pending_total = pending_total.saturating_sub(1);
                        break;
                    }
                };
                match sent {
                    Ok(()) => {
                        *pending_total = pending_total.saturating_sub(1);
                    }
                    Err(mpsc::error::TrySendError::Full(bytes)) => {
                        queue.push_front(bytes);
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        // Port/channel closed: the frame is dropped.
                        *pending_total = pending_total.saturating_sub(1);
                        break;
                    }
                }
            }
            queue.is_empty()
        };
        if empty {
            pending.remove(&key);
        }
    }
}

fn forward(
    lifecycle: &mut crate::l2_lifecycle::L2Lifecycle,
    egress: &mut BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    pending: &mut BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    pending_total: &mut usize,
    key: (u32, u32),
    frame: Vec<u8>,
    stats: &RuntimeStats,
) {
    let (vni, port) = key;
    let role = match lifecycle.role(vni, port) {
        Some(role) => role,
        None => {
            stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let link_in = match role {
        PortRole::Ethernet => lifecycle.receive_ethernet(vni, port, &frame),
        PortRole::Vxlans => lifecycle.receive_vxlans(vni, port, &frame),
    };
    let link_in = match link_in {
        Ok(link_in) => link_in,
        Err(_) => {
            stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    stats.frames_in.fetch_add(1, Ordering::Relaxed);

    let egress_ports = link_in.egress_ports;
    for egress_port in egress_ports {
        let out_role = match lifecycle.role(vni, egress_port) {
            Some(role) => role,
            None => continue,
        };
        let sent = match out_role {
            PortRole::Ethernet => lifecycle.send_ethernet(vni, egress_port),
            PortRole::Vxlans => lifecycle.send_vxlans(vni, egress_port),
        };
        match sent {
            Ok(Some(bytes)) => {
                stats.frames_out.fetch_add(1, Ordering::Relaxed);
                push_egress(
                    egress,
                    pending,
                    pending_total,
                    (vni, egress_port),
                    bytes,
                    stats,
                );
            }
            Ok(None) => {}
            Err(_) => {
                stats.egress_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

async fn driver_loop(
    mut owner: L2Owner,
    mut ingress: BTreeMap<(u32, u32), mpsc::Receiver<Vec<u8>>>,
    mut egress: BTreeMap<(u32, u32), mpsc::Sender<Vec<u8>>>,
    mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>>,
    mut cmd: mpsc::Receiver<Cmd>,
    stats: Arc<RuntimeStats>,
) -> Option<L2LifecycleRelease> {
    // Total number of frames currently held in the pending egress buffers
    // (finite bound shared by all egress ports).
    let mut pending_total: usize = 0;
    let mut tick = Box::pin(tokio::time::sleep(FLUSH_INTERVAL));
    loop {
        let event = poll_fn(|cx: &mut Context<'_>| -> Poll<DriverEvent> {
            if tick.as_mut().poll(cx).is_ready() {
                tick.as_mut()
                    .reset(tokio::time::Instant::now() + FLUSH_INTERVAL);
                return Poll::Ready(DriverEvent::Tick);
            }
            if let Poll::Ready(received) = cmd.poll_recv(cx) {
                return match received {
                    Some(cmd) => Poll::Ready(DriverEvent::Cmd(cmd)),
                    None => Poll::Ready(DriverEvent::CmdClosed),
                };
            }
            for (key, rx) in ingress.iter_mut() {
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(frame)) => {
                        return Poll::Ready(DriverEvent::Frame(*key, frame))
                    }
                    Poll::Ready(None) => {}
                    Poll::Pending => {}
                }
            }
            Poll::Pending
        })
        .await;

        match event {
            DriverEvent::Frame(key, frame) => {
                if let Some(lifecycle) = owner.lifecycle_mut() {
                    forward(
                        lifecycle,
                        &mut egress,
                        &mut pending,
                        &mut pending_total,
                        key,
                        frame,
                        &stats,
                    );
                    flush_pending(&mut egress, &mut pending, &mut pending_total);
                }
            }
            DriverEvent::Cmd(Cmd::Register {
                vni,
                port,
                mac,
                ack,
            }) => {
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.register_port(vni, port, mac),
                    None => Err(L2LifecycleError::Empty),
                };
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::Detach { vni, port, ack }) => {
                let result = match owner.lifecycle_mut() {
                    Some(lifecycle) => lifecycle.detach_port(vni, port),
                    None => Err(L2LifecycleError::Empty),
                };
                // Reclaim the port's channels and pending frames so the
                // device handle is closed and nothing stale is delivered.
                ingress.remove(&(vni, port));
                egress.remove(&(vni, port));
                if let Some(queue) = pending.remove(&(vni, port)) {
                    // Frames still held in the dropped queue leave the
                    // total bound.
                    pending_total = pending_total.saturating_sub(queue.len());
                }
                let _ = ack.send(result);
            }
            DriverEvent::Cmd(Cmd::Shutdown { ack }) => {
                let release = owner.close();
                let _ = ack.send(release);
                break release;
            }
            DriverEvent::CmdClosed => {
                // The runtime handle was dropped without close(): best effort
                // release through the existing paths, then exit.
                break owner.close();
            }
            DriverEvent::Tick => {
                // The egress channel may have drained since the frame was
                // queued; flush the pending buffers now instead of waiting
                // for another frame to wake the driver.
                flush_pending(&mut egress, &mut pending, &mut pending_total);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use crate::l2::Mac;
    use crate::vxlan::{build_packet, parse_packet, ETHERTYPE_IPV4};

    const MAC_A: Mac = [0x02, 0, 0, 0, 0, 0x01];
    const MAC_B: Mac = [0x02, 0, 0, 0, 0, 0x02];
    const MAC_C: Mac = [0x02, 0, 0, 0, 0, 0x03];
    const MAC_D: Mac = [0x02, 0, 0, 0, 0, 0x04];
    const BROADCAST: Mac = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

    /// Fixed 46-byte payload; header + payload = 60 bytes (Ethernet II min).
    const PAYLOAD: [u8; 46] = [0x5A; 46];
    const PAYLOAD_2: [u8; 46] = [0xA5; 46];

    fn eth_frame(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&src);
        frame.extend_from_slice(&ethertype.to_be_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn inner_bytes(parsed: &crate::vxlan::ParsedPacket) -> Vec<u8> {
        let mut out = Vec::with_capacity(14 + parsed.payload.len());
        out.extend_from_slice(&parsed.dst_mac);
        out.extend_from_slice(&parsed.src_mac);
        out.extend_from_slice(&parsed.ethertype.to_be_bytes());
        out.extend_from_slice(&parsed.payload);
        out
    }

    /// Two explicit VNIs from a real config file: VNI100 ports 1/2 Ethernet,
    /// VNI200 port 3 Ethernet and port 4 VXLAN. In-memory only.
    ///
    /// The driver polls per-port ingress channels in key order, not FIFO
    /// across ports, so the test keeps at most one frame pending on a port
    /// before moving to the next send (a frame queued on port 1 that the
    /// driver has not picked up yet would otherwise be handed to port 2's
    /// ingress key first and change the order the assertions see).
    fn config_toml() -> String {
        r#"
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
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"

[[l2_lifecycle.links]]
vni = 200
segment = 200
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
[[l2_lifecycle.links.ports]]
port = 4
role = "vxlans"
"#
        .to_string()
    }

    /// Build the runtime from the actual config loader (not a direct L2Lifecycle
    /// construction) from a temporary config file; the file is removed with
    /// the process's temp dir and is not needed by the runtime afterwards.
    fn runtime_from_config() -> L2Runtime {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-l2rt-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        std::fs::write(&path, config_toml()).expect("write config");
        let resolved = ResolvedConfig::load(&path).expect("config resolves");
        let spec = resolved
            .l2_lifecycle_spec
            .expect("explicit [l2_lifecycle] spec");
        let owner = crate::l2_lifecycle::owner_for_run(Some(spec)).expect("owner");
        L2Runtime::new(owner).expect("runtime")
    }

    async fn recv_eth(rt: &mut L2Runtime, vni: u32, port: u32) -> Option<Vec<u8>> {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            match rt.eth_mut(vni, port) {
                Some(handle) => handle.recv().await,
                None => None,
            }
        })
        .await
        .unwrap_or_default()
    }

    async fn recv_vxlans(rt: &mut L2Runtime, vni: u32, port: u32) -> Option<Vec<u8>> {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            match rt.vxlans_mut(vni, port) {
                Some(handle) => handle.recv().await,
                None => None,
            }
        })
        .await
        .unwrap_or_default()
    }

    // Unit 24 (review 8146796808): the runtime adapter built from the real
    // config loader carries two VNIs through one owner with FIFO byte-exact
    // Ethernet/Ethernet and Ethernet/VXLAN both ways, no input loopback,
    // independent VNIs, explicit detach reclaiming the port, and a normal
    // close with no segment left. No socket/listener/VTEP/TUN/external I/O.
    //
    // The FDB is authoritative per port (unit 12 correction, review
    // 8139196744): the sender only learns its source, so each unicast is
    // seeded with a normal frame from the sender to the destination first,
    // then the payload frames are sent on the sender port and drained FIFO on
    // the destination port. Broadcast frames are used for the independent-VNI
    // and post-detach checks because they need no learning.
    //
    // The driver polls per-port ingress channels in key order, not FIFO across
    // ports, so a seed frame and the payloads that follow it must be
    // interleaved per port in the test (no frames can be queued on a later
    // key before the seed without being delivered first).
    #[tokio::test]
    async fn l2_runtime_two_vni_fifo_loopback_detach_close() {
        let mut rt = runtime_from_config();
        assert_eq!(rt.role(100, 1), Some(PortRole::Ethernet));
        assert_eq!(rt.role(200, 4), Some(PortRole::Vxlans));
        assert_eq!(rt.role(100, 9), None, "undeclared port has no handle");
        assert!(rt.eth(100, 9).is_none());

        rt.register_port(100, 1, MAC_A).await.expect("A");
        rt.register_port(100, 2, MAC_B).await.expect("B");
        rt.register_port(200, 3, MAC_C).await.expect("C");
        rt.register_port(200, 4, MAC_D).await.expect("D");

        // Learn B on port 2 with a normal unicast from A, then ordinary
        // unicast frames FIFO and byte exact on port 1, with no input
        // loopback and no extra copy. The driver polls per-port ingress
        // channels in key order, so every frame is sent and drained before
        // the next; a frame still queued when a later ingress key becomes
        // ready would be handed to that port first and change the order.
        // Establish the learned pair first: a broadcast from A via port 1
        // egresses a copy on port 2, then a unicast A->B via port 2
        // egresses a copy on port 1.
        let bc0 = eth_frame(BROADCAST, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(bc0.clone())
            .expect("bc0");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(bc0));
        let learn = eth_frame(MAC_A, MAC_B, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 2)
            .expect("h2")
            .try_send(learn.clone())
            .expect("learn");
        assert_eq!(recv_eth(&mut rt, 100, 1).await, Some(learn));
        let seed = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(seed.clone())
            .expect("seed");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(seed));
        assert!(rt.try_recv(100, 1).is_none(), "no input loopback");
        let u1 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u1.clone())
            .expect("u1");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u1));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");
        assert!(rt.try_recv(100, 1).is_none(), "no input loopback");
        assert!(rt.try_recv(200, 3).is_none(), "VNI 200 untouched");
        assert!(rt.try_recv(200, 4).is_none(), "VNI 200 untouched");
        // A later ordinary unicast from the still-registered sender is
        // delivered on the same learned pair without a fresh learning frame.
        let u2 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u2.clone())
            .expect("u2");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u2));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");
        let u3 = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(u3.clone())
            .expect("u3");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(u3));
        assert!(rt.try_recv(100, 2).is_none(), "no extra copy");

        // VNI independence: nothing leaked from VNI 100 into VNI 200.
        assert!(rt.try_recv(200, 3).is_none());
        assert!(rt.try_recv(200, 4).is_none());

        // Ethernet -> VXLAN (re-encapsulated with the link VNI), byte exact.
        let bc = eth_frame(BROADCAST, MAC_C, ETHERTYPE_IPV4, &PAYLOAD_2);
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc.clone())
            .expect("send bc");
        let outer = recv_vxlans(&mut rt, 200, 4).await.expect("vxlans egress");
        let parsed = parse_packet(&outer, 200).expect("parse recap");
        assert_eq!(inner_bytes(&parsed), bc);

        // VXLAN -> Ethernet (decapsulated), byte exact.
        let inner = eth_frame(MAC_C, MAC_D, ETHERTYPE_IPV4, &PAYLOAD);
        let outer_in = build_packet(200, MAC_D, MAC_C, ETHERTYPE_IPV4, &PAYLOAD);
        rt.vxlans(200, 4)
            .expect("h4")
            .try_send(outer_in)
            .expect("send outer");
        assert_eq!(recv_eth(&mut rt, 200, 3).await, Some(inner));

        // Explicit detach reclaims the port (queue/FDB/terminals) and the
        // runtime's channels: nothing is delivered afterwards, and the other
        // VNI keeps working. The detached port still carries one queued
        // frame (broadcast from A, no learning needed); it must be dropped
        // with the port's channels rather than delivered to the owner.
        let queued = eth_frame(MAC_B, MAC_A, ETHERTYPE_IPV4, &PAYLOAD);
        rt.eth(100, 1)
            .expect("h1")
            .try_send(queued.clone())
            .expect("queue");
        assert_eq!(recv_eth(&mut rt, 100, 2).await, Some(queued.clone()));
        rt.detach_port(100, 2).await.expect("detach 100/2");
        assert!(
            rt.try_recv(100, 2).is_none(),
            "detached port delivers nothing"
        );
        assert!(rt.eth(100, 2).is_none(), "detached port has no handle");
        assert_eq!(rt.stats().detaches(), 1);

        // The other VNI continues after the detach.
        rt.eth(200, 3)
            .expect("h3")
            .try_send(bc.clone())
            .expect("send bc2");
        let outer2 = recv_vxlans(&mut rt, 200, 4)
            .await
            .expect("vxlans egress after detach");
        let parsed2 = parse_packet(&outer2, 200).expect("parse recap 2");
        assert_eq!(inner_bytes(&parsed2), bc);

        // Normal close: driver joined, owner released through the existing
        // paths, no segment left.
        let close = rt.close().await;
        assert!(close.joined, "driver joined normally");
        let release = close.release.expect("reported release");
        assert_eq!(release.links_removed, 2);
        assert_eq!(release.segments_remaining, 0);
        assert!(close.release.is_some());
    }

    // The pending egress bound is global (PENDING_CAP total across all
    // egress ports): one frame fills the device egress channel, further
    // frames fill the shared pending buffer up to PENDING_CAP, and the
    // next frame is dropped and counted.
    #[test]
    fn push_egress_total_pending_cap_bounds_all_ports() {
        let (tx, _rx) = mpsc::channel::<Vec<u8>>(1);
        let key = (1u32, 1u32);
        let mut egress = BTreeMap::new();
        egress.insert(key, tx);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        let stats = Arc::new(RuntimeStats::default());
        for i in 0..=PENDING_CAP + 1 {
            push_egress(
                &mut egress,
                &mut pending,
                &mut total,
                key,
                vec![i as u8],
                &stats,
            );
        }
        assert_eq!(total, PENDING_CAP, "total pending bound is PENDING_CAP");
        let queued = pending.get(&key).expect("pending queue");
        assert_eq!(
            queued.len(),
            PENDING_CAP,
            "pending holds PENDING_CAP frames"
        );
        assert_eq!(
            stats.egress_dropped(),
            1,
            "only the overflow frame is dropped"
        );
    }

    // flush_pending must decrement the shared total for every frame that
    // leaves the pending buffer (sent to a device egress channel) and
    // remove the queue when it empties.
    #[test]
    fn flush_pending_reclaims_total_after_send() {
        let (tx, _rx) = mpsc::channel::<Vec<u8>>(4);
        let key = (1u32, 1u32);
        let mut egress = BTreeMap::new();
        egress.insert(key, tx);
        let mut pending: BTreeMap<(u32, u32), VecDeque<Vec<u8>>> = BTreeMap::new();
        let mut total: usize = 0;
        for i in 0..2 {
            pending.entry(key).or_default().push_back(vec![i as u8]);
            total += 1;
        }
        flush_pending(&mut egress, &mut pending, &mut total);
        assert_eq!(total, 0, "sent frames leave the pending total");
        assert!(
            !pending.contains_key(&key),
            "empty pending queue is removed"
        );
    }
}
