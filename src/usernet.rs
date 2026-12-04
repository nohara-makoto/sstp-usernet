//! Per-session user-mode NAT (AGENTS.md §6.3, Phase 4b).
//!
//! A dedicated netstack-smoltcp instance per authenticated session. External
//! (ACL-approved) IPv4 is fed in; TCP streams / UDP datagrams are relayed to
//! ordinary OS sockets; replies are emitted as IPv4 to the session's PPP queue.
//! Internal traffic is handled by the Router and never reaches here.
//!
//! Task ownership (R07b2): a single [`JoinSet`] owns the stack runner, the
//! stack <-> channel pumps, and the TCP/UDP accept loops. Each accept loop owns
//! its own child set (TCP connections / UDP flows + the UDP writer) and, on the
//! cooperative stop signal, aborts **and joins** those children before it
//! returns. [`Usernet::shutdown`] signals the stop (watch `send(true)`), awaits
//! every manager (which drains its children) within a bound, then aborts any
//! survivor. The stop request is distinct from stop completion, and a task that
//! does not finish within the bound is not treated as reclaimed.
//! `netstack-smoltcp` spawns no OS tasks: its `Runner` is a plain future we
//! await, and the TCP/UDP handles are driven by the stack.

#![forbid(unsafe_code)]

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
async fn abort_and_join(set: &mut JoinSet<()>, grace: Duration) {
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
        // Best effort: signal stop and abort everything. Aborting drops each
        // task's future (closing its OS sockets); the JoinSet aborts on drop.
        let _ = self.stop.send(true);
        self.managers.abort_all();
    }
}

/// Spawn a NAT for one session. `tx` delivers outbound PPP frames (0x0021+IPv4).
pub fn spawn(
    cfg: &ResolvedConfig,
    acl: Arc<Acl>,
    tx: mpsc::Sender<Vec<u8>>,
) -> Result<Usernet, String> {
    let (stack, runner, udp, tcp) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .enable_icmp(false)
        .mtu(cfg.raw.network.mru.min(1400))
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
    // UDP accept loop (owns its own child set + writer; drains on stop)
    if let Some(udp) = udp {
        let acl2 = acl.clone();
        let max_udp = cfg.raw.limits.max_udp_per_client;
        let idle = cfg.raw.limits.udp_idle_timeout_sec;
        let grace = Duration::from_secs(2);
        let rx = stop_rx.clone();
        managers.spawn(async move {
            udp_relay(udp, acl2, max_udp, idle, grace, rx).await;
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
    /// Non-blocking: a full queue drops the packet rather than stalling the
    /// session (so termination is never blocked by NAT backpressure).
    pub fn inject(&self, ipv4: Vec<u8>) -> Result<(), String> {
        self.inject
            .try_send(ipv4)
            .map_err(|_| "nat closed/full".to_string())
    }

    /// Stop the NAT: signal cooperative stop, await every manager (each drains
    /// its children) within `grace`, then abort+reap any survivor. Idempotent.
    /// A task that does not finish within the bound is aborted, not reported as
    /// reclaimed.
    pub async fn shutdown(&mut self, grace: Duration) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let _ = self.stop.send(true);
        // Cooperative phase: managers exit and drain their children.
        let deadline = Instant::now() + grace;
        loop {
            match tokio::time::timeout_at(deadline, self.managers.join_next()).await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => break,
            }
        }
        // Force phase: abort and reap any survivor.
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

async fn tcp_relay(
    tcp: netstack_smoltcp::tcp::TcpListener,
    acl: Arc<Acl>,
    max: usize,
    connect_timeout: Duration,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
) {
    use futures_util::StreamExt;
    // Per-session concurrent-flow limit. Permits are acquired non-blocking and
    // owned by each relay task for its whole lifetime (connect + relay), so a
    // finished/failed/aborted flow releases its permit automatically (RAII).
    let sem = Arc::new(Semaphore::new(max.max(1)));
    let mut tcp = tcp;
    let mut children: JoinSet<()> = JoinSet::new();
    // Newly accepted flows are staged here and spawned at the top of the loop,
    // so the select below can also reap finished children without a borrow
    // conflict (and without a busy loop on an empty set).
    let mut pending: Vec<(
        netstack_smoltcp::tcp::TcpStream,
        SocketAddr,
        OwnedSemaphorePermit,
    )> = Vec::new();
    loop {
        for (stream, remote, permit) in pending.drain(..) {
            let acl2 = acl.clone();
            children.spawn(async move {
                let _permit = permit; // held until the flow ends -> auto release
                if let Err(e) = tcp_conn(stream, remote, acl2, connect_timeout).await {
                    // Do not swallow: distinguish and log, but never end the
                    // whole VPN session because one flow failed.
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
                        // At capacity: safely terminate the virtual stream and
                        // do NOT spawn a task that waits for a permit.
                        Err(_) => drop(stream),
                    }
                }
                None => break,
            },
            Some(_) = children.join_next(), if has_children => {}
        }
    }
    // Cooperative stop: abort AND join all connection children (permits drop).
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
    // Propagate relay errors (normal EOF is Ok); the caller logs, not the session.
    tokio::io::copy_bidirectional(&mut vstream, &mut os)
        .await
        .map_err(|e| format!("relay: {e}"))?;
    Ok(())
}

async fn udp_relay(
    udp: netstack_smoltcp::udp::UdpSocket,
    acl: Arc<Acl>,
    max: usize,
    idle: u64,
    grace: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let (mut r, w) = udp.split();
    let (wtx, mut wrx) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(64);
    let mut children: JoinSet<()> = JoinSet::new();
    // UDP writer (owns the stack write half)
    children.spawn(async move {
        let mut w = w;
        while let Some((pl, dst, src)) = wrx.recv().await {
            if w.send((pl, dst, src)).await.is_err() {
                break;
            }
        }
    });
    let mut flows = 0usize;
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            item = r.next() => match item {
                Some((payload, src, dst)) => {
                    let ip = match dst.ip() {
                        IpAddr::V4(v4) => v4,
                        _ => continue,
                    };
                    if !acl.is_external_allowed(ip) || flows >= max {
                        continue;
                    }
                    flows += 1;
                    let wtx = wtx.clone();
                    let acl2 = acl.clone();
                    children.spawn(async move {
                        let _ = udp_flow(payload, src, dst, &acl2, wtx, idle).await;
                    });
                }
                None => break,
            },
        }
    }
    // Cooperative stop: abort AND join the writer and all flows.
    abort_and_join(&mut children, grace).await;
}

async fn udp_flow(
    payload: Vec<u8>,
    src: SocketAddr,
    dst: SocketAddr,
    _acl: &Acl,
    wtx: mpsc::Sender<(Vec<u8>, SocketAddr, SocketAddr)>,
    idle: u64,
) -> Result<(), String> {
    let sock = OsUdp::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("bind: {e}"))?;
    sock.connect(dst)
        .await
        .map_err(|e| format!("connect: {e}"))?;
    sock.send(&payload)
        .await
        .map_err(|e| format!("send: {e}"))?;
    let mut buf = vec![0u8; 2048];
    let n = tokio::time::timeout(Duration::from_secs(idle), sock.recv(&mut buf))
        .await
        .map_err(|_| "timeout".to_string())?
        .map_err(|e| format!("recv: {e}"))?;
    wtx.send((buf[..n].to_vec(), dst, src))
        .await
        .map_err(|_| "nat closed".to_string())?;
    Ok(())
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
