//! Per-session user-mode NAT (AGENTS.md §6.3, Phase 4b).
//!
//! A dedicated netstack-smoltcp instance per authenticated session. External
//! (ACL-approved) IPv4 is fed in; TCP streams / UDP datagrams are relayed to
//! ordinary OS sockets; replies are emitted as IPv4 to the session's PPP queue.
//! Internal traffic is handled by the Router and never reaches here.
//!
//! Task ownership (R07b2/R07c/R07d): a single [`JoinSet`] owns the stack
//! runner, the stack <-> channel pumps, and the TCP/UDP managers. Each manager
//! owns its own child set and, on the cooperative stop signal, aborts **and
//! joins** those children before returning. [`Usernet::shutdown`] signals the
//! stop (watch `send(true)`), awaits every manager within a bound, then aborts
//! any survivor.
//!
//! UDP (R07d): one OS UDP socket + one owner task per flow (never shared, never
//! a parallel `recv`). The UDP manager keys flows by (client src, external dst)
//! and stages new flows so the select can also reap finished flows without a
//! borrow conflict or a busy loop. A per-flow generation id prevents an old
//! flow's completion from removing a newer same-key flow.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::{IpFilters, StackBuilder};
use tokio::net::UdpSocket as OsUdp;
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::acl::Acl;
use crate::config::ResolvedConfig;

/// Abort every task in `set` and reap them, bounded by `grace`. Never waits
/// indefinitely: if the grace period elapses, the remaining tasks are aborted
/// again and the set is left for `Drop` to abort.
async fn abort_and_join<T: 'static>(set: &mut JoinSet<T>, grace: Duration) {
    set.abort_all();
    let deadline = Instant::now() + grace;
    loop {
        match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(_)) => {}  // a task finished (normally or aborted)
            Ok(None) => break, // set drained
            Err(_) => {
                // grace elapsed
                set.abort_all();
                break;
            }
        }
    }
}

/// A running per-session NAT. All tasks are owned; [`Usernet::shutdown`] reaps
/// them within a bounded time. `Drop` is a best-effort abort for the case where
/// the owner is cancelled without calling `shutdown`.
pub struct Usernet {
    inject: mpsc::Sender<Vec<u8>>,
    stop: watch::Sender<bool>,
    managers: JoinSet<()>,
    stopped: bool,
}

impl Drop for Usernet {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.managers.abort_all();
    }
}

/// Spawn a NAT for one session. `tx` delivers outbound PPP frames (0x0021+IPv4).
///
/// `local_recv_mru` is the largest IPv4 packet the server can receive (its
/// advertised receive MRU); `peer_recv_mru` is the largest IPv4 packet the
/// client can receive (the MRU it advertised). The netstack interface MTU is
/// the smaller of the two (both already capped to
/// [`crate::router::SSTP_MAX_IPV4`]) so neither direction can emit a packet the
/// peer cannot receive. The maximum UDP payload is the MTU minus the IPv4 (20)
/// and UDP (8) headers.
pub fn spawn(
    cfg: &ResolvedConfig,
    acl: Arc<Acl>,
    tx: mpsc::Sender<Vec<u8>>,
    local_recv_mru: usize,
    peer_recv_mru: usize,
) -> Result<Usernet, String> {
    let mtu = local_recv_mru
        .min(peer_recv_mru)
        .min(crate::router::SSTP_MAX_IPV4);
    // IPv4 (20) + UDP (8) headers are part of the MTU.
    let udp_payload_max = mtu.saturating_sub(28);
    let (stack, runner, udp, tcp) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .enable_icmp(false)
        .mtu(mtu)
        .set_ip_filters(IpFilters::new())
        .build()
        .map_err(|e| format!("stack build: {e}"))?;
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut managers: JoinSet<()> = JoinSet::new();

    if let Some(runner) = runner {
        let mut rx = stop_rx.clone();
        managers.spawn(async move {
            tokio::select! {
                _ = rx.changed() => {}
                r = runner => { let _ = r; }
            }
        });
    }
    let (mut stack_sink, mut stack_stream) = stack.split();
    let (inject_tx, mut inject_rx) = mpsc::channel::<Vec<u8>>(64);
    // stack output -> session PPP queue
    {
        let mut rx = stop_rx.clone();
        managers.spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    pkt = stack_stream.next() => match pkt {
                        Some(Ok(pkt)) => {
                            let mut ppp = 0x0021u16.to_be_bytes().to_vec();
                            ppp.extend_from_slice(&pkt);
                            if tx.send(ppp).await.is_err() {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
            }
        });
    }
    // inject channel -> stack
    {
        let mut rx = stop_rx.clone();
        managers.spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    pkt = inject_rx.recv() => match pkt {
                        Some(pkt) => {
                            if stack_sink.send(pkt).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        });
    }
    // TCP accept loop (owns its own child set; drains children on stop)
    if let Some(tcp) = tcp {
        let acl2 = acl.clone();
        let max_tcp = cfg.raw.limits.max_tcp_per_client;
        let connect_timeout = Duration::from_secs(cfg.raw.limits.connect_timeout_sec);
        let grace = Duration::from_secs(2);
        let rx = stop_rx.clone();
        managers.spawn(async move {
            tcp_relay(tcp, acl2, max_tcp, connect_timeout, grace, rx).await;
        });
    }
    // UDP manager (owns its own child set: writer + per-flow tasks)
    if let Some(udp) = udp {
        let acl2 = acl.clone();
        let max_udp = cfg.raw.limits.max_udp_per_client;
        let idle = Duration::from_secs(cfg.raw.limits.udp_idle_timeout_sec);
        let grace = Duration::from_secs(2);
        let rx = stop_rx.clone();
        managers.spawn(async move {
            udp_relay(udp, acl2, max_udp, idle, udp_payload_max, grace, rx).await;
        });
    }
    Ok(Usernet {
        inject: inject_tx,
        stop: stop_tx,
        managers,
        stopped: false,
    })
}

impl Usernet {
    /// Feed an external-destined IPv4 packet (ACL already checked by caller).
    /// Non-blocking: a full queue drops the packet rather than stalling.
    pub fn inject(&self, ipv4: Vec<u8>) -> Result<(), String> {
        self.inject
            .try_send(ipv4)
            .map_err(|_| "nat closed/full".to_string())
    }

    /// Stop the NAT: signal cooperative stop, await every manager (each drains
    /// its children) within `grace`, then abort+reap any survivor. Idempotent.
    pub async fn shutdown(&mut self, grace: Duration) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let _ = self.stop.send(true);
        let deadline = Instant::now() + grace;
        loop {
            match tokio::time::timeout_at(deadline, self.managers.join_next()).await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => break,
            }
        }
        self.managers.abort_all();
        let deadline = Instant::now() + grace;
        loop {
            match tokio::time::timeout_at(deadline, self.managers.join_next()).await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => break,
            }
        }
    }
}

// ------------------------------- TCP -------------------------------

async fn tcp_relay(
    tcp: netstack_smoltcp::tcp::TcpListener,
    acl: Arc<Acl>,
    max: usize,
    connect_timeout: Duration,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
) {
    use futures_util::StreamExt;
    let sem = Arc::new(Semaphore::new(max.max(1)));
    let mut tcp = tcp;
    let mut children: JoinSet<()> = JoinSet::new();
    let mut pending: Vec<(
        netstack_smoltcp::tcp::TcpStream,
        SocketAddr,
        OwnedSemaphorePermit,
    )> = Vec::new();
    loop {
        if *stop.borrow() {
            break;
        }
        for (stream, remote, permit) in pending.drain(..) {
            // Re-check stop right before spawning (R07d §5).
            if *stop.borrow() {
                break;
            }
            let acl2 = acl.clone();
            children.spawn(async move {
                let _permit = permit;
                if let Err(e) = tcp_conn(stream, remote, acl2, connect_timeout).await {
                    tracing::debug!("tcp flow ended: {e}");
                }
            });
        }
        let has_children = !children.is_empty();
        tokio::select! {
            _ = stop.changed() => break,
            item = tcp.next() => match item {
                Some((stream, _local, remote)) => {
                    let ip = match remote.ip() {
                        IpAddr::V4(v4) => v4,
                        _ => continue,
                    };
                    if !acl.is_external_allowed(ip) {
                        continue;
                    }
                    match sem.clone().try_acquire_owned() {
                        Ok(permit) => pending.push((stream, remote, permit)),
                        Err(_) => drop(stream),
                    }
                }
                None => break,
            },
            Some(_) = children.join_next(), if has_children => {}
        }
    }
    abort_and_join(&mut children, grace).await;
}

async fn tcp_conn(
    mut vstream: netstack_smoltcp::tcp::TcpStream,
    local: SocketAddr,
    acl: Arc<Acl>,
    connect_timeout: Duration,
) -> Result<(), String> {
    let ip = match local.ip() {
        IpAddr::V4(v4) => v4,
        _ => return Err("not v4".into()),
    };
    if !acl.is_external_allowed(ip) {
        return Err("acl".into());
    }
    let mut os = tokio::time::timeout(connect_timeout, tokio::net::TcpStream::connect(local))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
    tokio::io::copy_bidirectional(&mut vstream, &mut os)
        .await
        .map_err(|e| format!("relay: {e}"))?;
    Ok(())
}

// ------------------------------- UDP -------------------------------

/// A UDP flow key: (client source, external destination).
type FlowKey = (SocketAddr, SocketAddr);

struct FlowEntry {
    tx: mpsc::Sender<Vec<u8>>,
    generation: u64,
}

/// Result a child task returns when it ends, so the manager can retire it.
struct FlowEnd {
    key: Option<FlowKey>,
    generation: u64,
}

/// Remove `end`'s flow from the table only if its generation still matches
/// (so an old flow's completion cannot evict a newer same-key flow).
fn retire(end: FlowEnd, flows: &mut HashMap<FlowKey, FlowEntry>) {
    if let Some(key) = end.key {
        if let Some(e) = flows.get(&key) {
            if e.generation == end.generation {
                flows.remove(&key);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn udp_relay(
    udp: netstack_smoltcp::udp::UdpSocket,
    acl: Arc<Acl>,
    max: usize,
    idle: Duration,
    payload_max: usize,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let (mut r, w) = udp.split();
    let (wtx, mut wrx) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(64);
    let mut children: JoinSet<FlowEnd> = JoinSet::new();
    // UDP writer (owns the stack write half). Returns a key-less FlowEnd.
    children.spawn(async move {
        let mut w = w;
        while let Some((pl, dst, src)) = wrx.recv().await {
            if w.send((pl, dst, src)).await.is_err() {
                break;
            }
        }
        FlowEnd {
            key: None,
            generation: 0,
        }
    });

    let mut flows: HashMap<FlowKey, FlowEntry> = HashMap::new();
    let mut next_gen: u64 = 0;
    // New flows are staged and spawned at the loop top (borrow-conflict free).
    let mut pending: Vec<(FlowKey, u64, OsUdp, mpsc::Receiver<Vec<u8>>)> = Vec::new();

    loop {
        if *stop.borrow() {
            break;
        }
        for (key, gen, sock, rx) in pending.drain(..) {
            if *stop.borrow() {
                break;
            }
            let wtx2 = wtx.clone();
            let stop2 = stop.clone();
            children.spawn(async move {
                udp_flow_task(key, gen, sock, rx, wtx2, idle, payload_max, stop2).await
            });
        }
        // Reap finished flows (non-blocking).
        while let Some(res) = children.try_join_next() {
            if let Ok(end) = res {
                retire(end, &mut flows);
            }
        }
        let has_children = !children.is_empty();
        tokio::select! {
            _ = stop.changed() => break,
            item = r.next() => match item {
                Some((payload, src, dst)) => {
                    let ip = match dst.ip() {
                        IpAddr::V4(v4) => v4,
                        _ => continue,
                    };
                    if !acl.is_external_allowed(ip) {
                        continue;
                    }
                    let key = (src, dst);
                    if let Some(e) = flows.get(&key) {
                        // Existing flow: enqueue. A full per-flow queue drops
                        // only this datagram (try_send), never the flow itself,
                        // so an existing flow is not destroyed by queue pressure.
                        let _ = e.tx.try_send(payload);
                    } else {
                        if flows.len() >= max {
                            continue; // at capacity: reject the new flow
                        }
                        // Re-confirm stop right before creating the OS socket,
                        // after the last .await point (R08b §5).
                        if *stop.borrow() {
                            continue;
                        }
                        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
                        let sock = match OsUdp::bind("0.0.0.0:0").await {
                            Ok(s) => s,
                            Err(_) => continue,
                        };
                        // Re-check stop after bind, before connect, so a stop
                        // that arrived during bind does not leak a socket.
                        if *stop.borrow() {
                            continue;
                        }
                        if sock.connect(dst).await.is_err() {
                            continue;
                        }
                        let gen = next_gen;
                        next_gen = next_gen.wrapping_add(1);
                        // Enqueue the first datagram into the new flow.
                        let _ = tx.try_send(payload);
                        flows.insert(key, FlowEntry { tx, generation: gen });
                        pending.push((key, gen, sock, rx));
                    }
                }
                None => break,
            },
            Some(res) = children.join_next(), if has_children => {
                if let Ok(end) = res {
                    retire(end, &mut flows);
                }
            }
        }
    }
    abort_and_join(&mut children, grace).await;
}

/// One OS UDP socket, one owner task. Serialises send/recv (no parallel recv).
#[allow(clippy::too_many_arguments)]
async fn udp_flow_task(
    key: FlowKey,
    generation: u64,
    sock: OsUdp,
    mut wrx: mpsc::Receiver<Vec<u8>>,
    wtx: mpsc::Sender<(Vec<u8>, SocketAddr, SocketAddr)>,
    idle: Duration,
    payload_max: usize,
    mut stop: watch::Receiver<bool>,
) -> FlowEnd {
    let (src, dst) = key;
    // One byte larger than the max valid UDP payload so truncation is
    // detectable. `payload_max` already excludes the IPv4 (20) and UDP (8)
    // headers, which are part of the interface MTU.
    let mut buf = vec![0u8; payload_max + 1];
    let mut last = Instant::now();
    loop {
        let idle_dur = idle.saturating_sub(last.elapsed());
        tokio::select! {
            _ = stop.changed() => break,
            d = wrx.recv() => match d {
                Some(payload) => {
                    if sock.send(&payload).await.is_err() {
                        break;
                    }
                    last = Instant::now();
                }
                None => break,
            },
            r = sock.recv(&mut buf) => match r {
                // Deliver only datagrams that fit (not truncated). A larger
                // reply is dropped, never forwarded as a truncated datagram.
                Ok(n) if n <= payload_max => {
                    if wtx.try_send((buf[..n].to_vec(), dst, src)).is_err() {
                        break;
                    }
                    last = Instant::now();
                }
                Ok(_) => { /* truncated: drop, but count as activity */ last = Instant::now(); }
                Err(_) => break,
            },
            _ = tokio::time::sleep(idle_dur) => break,
        }
    }
    FlowEnd {
        key: Some(key),
        generation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acl_blocks_loopback() {
        let dir = std::env::temp_dir().join(format!("sstp-unet-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
[egress]
allow_public = false
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        let acl = Arc::new(Acl::new(&cfg).unwrap());
        assert!(!acl.is_external_allowed(std::net::Ipv4Addr::new(127, 0, 0, 1)));
    }
}
