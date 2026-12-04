//! Per-session user-mode NAT (AGENTS.md §6.3, Phase 4b).
//!
//! A dedicated netstack-smoltcp instance per authenticated session. External
//! (ACL-approved) IPv4 is fed in; TCP streams / UDP datagrams are relayed to
//! ordinary OS sockets; replies are emitted as IPv4 to the session's PPP queue.
//! Internal traffic is handled by the Router and never reaches here.
//!
//! Task ownership (R07b): every asynchronous task started here is owned by a
//! [`JoinSet`]. The top-level set owns the stack runner, the stack <-> channel
//! pumps, and the TCP/UDP accept loops; each accept loop owns its own child set
//! (TCP connections / UDP flows + the UDP writer). [`Usernet::shutdown`] aborts
//! everything and reaps it within a bounded time, so no task or OS socket
//! outlives the session. `netstack-smoltcp` itself spawns no OS tasks: its
//! `Runner` is a plain future we await, and the TCP/UDP handles are driven by
//! the stack, so aborting our wrapper tasks is sufficient to close them.

#![forbid(unsafe_code)]

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use netstack_smoltcp::{IpFilters, StackBuilder};
use tokio::net::UdpSocket as OsUdp;
use tokio::sync::mpsc;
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
    tasks: JoinSet<()>,
}

impl Drop for Usernet {
    fn drop(&mut self) {
        // Best effort: abort everything. We cannot await here, but aborting
        // drops each task's future (closing its OS sockets) and the JoinSet
        // itself aborts on drop.
        self.tasks.abort_all();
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
    let mut tasks: JoinSet<()> = JoinSet::new();
    if let Some(runner) = runner {
        tasks.spawn(async move {
            let _ = runner.await;
        });
    }
    let (mut stack_sink, mut stack_stream) = stack.split();
    let (inject_tx, mut inject_rx) = mpsc::channel::<Vec<u8>>(64);
    // stack output -> session PPP queue
    tasks.spawn(async move {
        while let Some(pkt) = stack_stream.next().await {
            if let Ok(pkt) = pkt {
                let mut ppp = 0x0021u16.to_be_bytes().to_vec();
                ppp.extend_from_slice(&pkt);
                if tx.send(ppp).await.is_err() {
                    break;
                }
            }
        }
    });
    // inject channel -> stack
    tasks.spawn(async move {
        while let Some(pkt) = inject_rx.recv().await {
            if stack_sink.send(pkt).await.is_err() {
                break;
            }
        }
    });
    // TCP accept loop (owns its own child set)
    if let Some(tcp) = tcp {
        let acl2 = acl.clone();
        let max_tcp = cfg.raw.limits.max_tcp_per_client;
        let grace = Duration::from_secs(2);
        tasks.spawn(async move {
            tcp_relay(tcp, acl2, max_tcp, grace).await;
        });
    }
    // UDP accept loop (owns its own child set + writer)
    if let Some(udp) = udp {
        let acl2 = acl.clone();
        let max_udp = cfg.raw.limits.max_udp_per_client;
        let idle = cfg.raw.limits.udp_idle_timeout_sec;
        let grace = Duration::from_secs(2);
        tasks.spawn(async move {
            udp_relay(udp, acl2, max_udp, idle, grace).await;
        });
    }
    Ok(Usernet {
        inject: inject_tx,
        tasks,
    })
}

impl Usernet {
    /// Feed an external-destined IPv4 packet (ACL already checked by caller).
    pub async fn inject(&self, ipv4: Vec<u8>) -> Result<(), String> {
        self.inject
            .send(ipv4)
            .await
            .map_err(|_| "nat closed".to_string())
    }

    /// Stop the NAT: abort and reap every task (including nested TCP/UDP child
    /// tasks) within `grace`. Idempotent. After this returns, no NAT task or OS
    /// socket owned by this NAT remains (subject only to the grace bound).
    pub async fn shutdown(&mut self, grace: Duration) {
        abort_and_join(&mut self.tasks, grace).await;
    }
}

async fn tcp_relay(
    tcp: netstack_smoltcp::tcp::TcpListener,
    acl: Arc<Acl>,
    max: usize,
    grace: Duration,
) {
    use futures_util::StreamExt;
    let mut tcp = tcp;
    let mut children: JoinSet<()> = JoinSet::new();
    let mut count = 0usize;
    while let Some((stream, _local, remote)) = tcp.next().await {
        if count >= max {
            continue;
        }
        let ip = match remote.ip() {
            IpAddr::V4(v4) => v4,
            _ => continue,
        };
        if !acl.is_external_allowed(ip) {
            continue;
        }
        count += 1;
        let acl2 = acl.clone();
        children.spawn(async move {
            let _ = tcp_conn(stream, remote, acl2).await;
        });
    }
    // Listener closed: stop all connection children.
    abort_and_join(&mut children, grace).await;
}

async fn tcp_conn(
    mut vstream: netstack_smoltcp::tcp::TcpStream,
    local: SocketAddr,
    acl: Arc<Acl>,
) -> Result<(), String> {
    let ip = match local.ip() {
        IpAddr::V4(v4) => v4,
        _ => return Err("not v4".into()),
    };
    if !acl.is_external_allowed(ip) {
        return Err("acl".into());
    }
    let mut os = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::TcpStream::connect(local),
    )
    .await
    .map_err(|_| "timeout".to_string())?
    .map_err(|e| format!("connect: {e}"))?;
    let _ = tokio::io::copy_bidirectional(&mut vstream, &mut os).await;
    Ok(())
}

async fn udp_relay(
    udp: netstack_smoltcp::udp::UdpSocket,
    acl: Arc<Acl>,
    max: usize,
    idle: u64,
    grace: Duration,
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
    while let Some((payload, src, dst)) = r.next().await {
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
    // Socket closed: stop the writer and all flows.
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
