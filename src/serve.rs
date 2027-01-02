//! Server accept loop and per-connection SSTP/PPP state machine
//! (AGENTS.md §5, Phase 3 integration).
//!
//! Ordering (MS-SSTP §4.1): TCP → TLS → HTTP request → **HTTP 200** → SSTP
//! Call Connect Request → Call Connect Ack → PPP LCP/MS-CHAPv2 → Call Connected
//! (Crypto Binding) → IPCP → data path (gated by [`crate::session::SessionGate`]).
//!
//! Limits (AGENTS.md §8.1): a semaphore bounds concurrent connections, an
//! absolute handshake deadline bounds each connection, and accept errors back
//! off to avoid a busy loop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::session::SessionGate;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;

use crate::config::ResolvedConfig;
use crate::sstp::{
    build_control, parse_frame, parse_http_head, validate_message, Attribute, ControlPacket, Frame,
    MessageType, ParseError, ATTR_CRYPTO_BINDING, ATTR_CRYPTO_BINDING_REQ, MAX_PACKET_LEN,
};
use crate::tls::{spawn_reloader, TlsGeneration, TlsStore};
use crate::users::UsersFile;

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 32;
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// HTTP 200 response for the SSTP duplex stream (MS-SSTP §4.1).
const HTTP_200: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 18446744073709551615\r\n\r\n";

/// Connection state (HTTP and SSTP establishment are separate).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    ReadingHttp,
    HttpEstablished,
    WaitingCallConnect,
    CallConnectAcked,
    Ppp,
    Open,
    Closed,
}

/// Per-stage cooperative teardown bound for a session's NAT and PPP writer, and
/// the bound on the NAT's post-abort join (`Usernet::shutdown` uses this same
/// value for both its cooperative drain and its abort-confirm join).
const SESSION_TEARDOWN_GRACE: Duration = Duration::from_secs(2);
/// Bounded join after aborting the PPP writer (no unbounded post-abort wait).
const WRITER_ABORT_JOIN_GRACE: Duration = Duration::from_secs(2);
/// Finite deadline for a single PPP writer write+flush.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Worst-case bounded teardown of a single session, derived from the per-stage
/// bounds so the parent deadline can be aligned to it (not merely extended):
/// NAT cooperative + NAT abort-join + writer cooperative + writer abort-join.
const SESSION_TEARDOWN_MAX: Duration = Duration::from_secs(
    SESSION_TEARDOWN_GRACE.as_secs() * 2  // NAT: cooperative + abort-confirm join
        + SESSION_TEARDOWN_GRACE.as_secs() // writer: cooperative
        + WRITER_ABORT_JOIN_GRACE.as_secs(), // writer: abort-confirm join
);
/// Cooperative drain for the supervisor. Derived to **exceed**
/// [`SESSION_TEARDOWN_MAX`] so a child session can always finish its own bounded
/// teardown before the parent stops waiting (parent/child deadline alignment).
const SHUTDOWN_GRACE: Duration = Duration::from_secs(SESSION_TEARDOWN_MAX.as_secs() + 1);
/// Bounded join to confirm reaping of the connection tasks the supervisor had to
/// abort after [`SHUTDOWN_GRACE`] elapsed.
const SUPERVISOR_ABORT_GRACE: Duration = Duration::from_secs(2);
/// Hard deadline for the supervisor to finish. Derived to exceed
/// `SHUTDOWN_GRACE + SUPERVISOR_ABORT_GRACE` so the abort-confirm step is not cut
/// short by the enclosing [`ServerHandle::shutdown`] timeout.
const SUPERVISOR_HARD: Duration =
    Duration::from_secs(SHUTDOWN_GRACE.as_secs() + SUPERVISOR_ABORT_GRACE.as_secs() + 1);
/// Bounded join after the supervisor is aborted past [`SUPERVISOR_HARD`] (and for
/// the reloader abort), so no unbounded wait remains after the hard deadline.
const SUPERVISOR_ABORT_JOIN_GRACE: Duration = Duration::from_secs(2);
/// Bounded graceful shutdown for one real L2 VXLAN underlay: stop the UDP
/// loops, drain/release the port, and join the connector task. A miss is
/// aborted and reported, never left detached.
const L2_VXLAN_SHUTDOWN: Duration = Duration::from_secs(5);
/// Bounded grace after aborting an L2 VXLAN connector that missed its stop
/// signal, so a startup failure cannot leave a socket/lease detached.
const L2_VXLAN_ABORT_GRACE: Duration = Duration::from_secs(2);

/// Test-only counters (compiled only with `--features fault-injection`) so a
/// test can observe that the supervisor actually entered the post-deadline abort
/// path and joined the aborted connection tasks, not merely that the listener
/// disappeared. Process-global; fault-injection tests run single-threaded.
#[cfg(feature = "fault-injection")]
pub mod fault_counters {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Times the supervisor entered the post-`SHUTDOWN_GRACE` abort path.
    pub static SUPERVISOR_ABORT_PATH: AtomicUsize = AtomicUsize::new(0);
    /// Connection tasks joined (reaped) after that abort.
    pub static SUPERVISOR_REAPED_AFTER_ABORT: AtomicUsize = AtomicUsize::new(0);

    /// Reset both counters (call at test start).
    pub fn reset() {
        SUPERVISOR_ABORT_PATH.store(0, Ordering::SeqCst);
        SUPERVISOR_REAPED_AFTER_ABORT.store(0, Ordering::SeqCst);
    }
    /// Number of times the abort path was entered.
    pub fn abort_path() -> usize {
        SUPERVISOR_ABORT_PATH.load(Ordering::SeqCst)
    }
    /// Number of tasks confirmed reaped after the abort.
    pub fn reaped_after_abort() -> usize {
        SUPERVISOR_REAPED_AFTER_ABORT.load(Ordering::SeqCst)
    }
}

/// A JoinHandle that aborts its task on drop. Used for the PPP writer so that
/// cancelling or panicking the session task can never leave the writer behind.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Per-session close signal registered by the supervisor.
struct SessionMeta {
    closing: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// Single supervisor that owns every connection task (in one [`JoinSet`]) and
/// the per-session close signals. Because accepting, registering and reaping all
/// happen in this one task, there is no register/deregister race and no
/// finished-handle buildup (finished tasks are reaped with `try_join_next`).
///
/// On stop it first stops accepting, then signals every session to close, then
/// drains the set within [`SHUTDOWN_GRACE`], aborting any survivor. The stop
/// request (watch `send(true)`) is distinct from stop completion (the supervisor
/// future returning).
#[allow(clippy::too_many_arguments)]
async fn supervisor(
    mut set: JoinSet<u64>,
    mut metas: HashMap<u64, SessionMeta>,
    mut task_to_session: HashMap<tokio::task::Id, u64>,
    mut next_id: u64,
    sem: Arc<Semaphore>,
    mut stop: watch::Receiver<bool>,
    listener: TcpListener,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
    reg: Arc<crate::session::SessionRegistry>,
    users: Arc<UsersFile>,
    router: Arc<crate::router::Router>,
    unauth: Arc<Semaphore>,
    limiter: Arc<crate::auth_limit::AuthLimiter>,
    hash_sem: Arc<Semaphore>,
    sasl_client: Option<Arc<crate::saslauthd::SaslauthdClient>>,
    vxlan: Option<Arc<crate::vxlan::VxlanUplink>>,
) {
    tracing::info!(listen = %cfg.listen, max_clients = cfg.raw.server.max_clients, "sstp-usernet listening");
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            // Continuously reap finished connections (normal, panic, or abort),
            // so completed tasks never accumulate while idle. The `if` guard
            // avoids a busy loop when the set is empty.
            res = set.join_next_with_id(), if !set.is_empty() => match res {
                Some(Ok((task_id, session_id))) => {
                    metas.remove(&session_id);
                    task_to_session.remove(&task_id);
                }
                Some(Err(join_err)) => {
                    // Panic or cancellation: recover the session meta via the
                    // task-id mapping so it is not leaked.
                    let task_id = join_err.id();
                    if let Some(sid) = task_to_session.remove(&task_id) {
                        metas.remove(&sid);
                    }
                }
                None => {}
            },
            accepted = listener.accept() => match accepted {
                Ok((tcp, _peer)) => {
                    // Non-blocking permit: never blocks shutdown at capacity.
                    let permit = match sem.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => continue, // at max_clients: reject this connection
                    };
                    // Non-blocking unauthenticated slot: reject if too many
                    // pre-auth connections are outstanding.
                    let unauth_permit = match unauth.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(_) => continue,
                    };
                    let id = next_id;
                    next_id = next_id.wrapping_add(1);
                    let closing = Arc::new(AtomicBool::new(false));
                    let notify = Arc::new(Notify::new());
                    metas.insert(id, SessionMeta { closing: closing.clone(), notify: notify.clone() });
                    let store = store.clone();
                    let cfg = cfg.clone();
                    let reg = reg.clone();
                    let users = users.clone();
                    let router = router.clone();
                    let limiter = limiter.clone();
                    let hash_sem = hash_sem.clone();
                    let sasl_client = sasl_client.clone();
                    let vxlan = vxlan.clone();
                    let abort = set.spawn(async move {
                        handle_connection(
                            tcp, store, cfg, permit, unauth_permit, reg, users, router,
                            closing, notify, limiter, hash_sem, sasl_client, vxlan,
                        )
                        .await;
                        id
                    });
                    task_to_session.insert(abort.id(), id);
                }
                Err(e) => {
                    tracing::warn!("accept error: {e}");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            },
        }
    }
    // Stopped accepting: now it is safe to fix the shutdown target set.
    for m in metas.values() {
        m.closing.store(true, Ordering::SeqCst);
        m.notify.notify_one();
    }
    // Cooperative drain within SHUTDOWN_GRACE (aligned to exceed the worst-case
    // per-session teardown so a child can finish its own bounded shutdown).
    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    let mut drained = true;
    loop {
        match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(Ok(id))) => {
                metas.remove(&id);
            }
            Ok(Some(Err(join_err))) => {
                // Panic/cancellation: recover the session meta via the task map
                // so it is not leaked.
                let task_id = join_err.id();
                if let Some(sid) = task_to_session.remove(&task_id) {
                    metas.remove(&sid);
                }
            }
            Ok(None) => break,
            Err(_) => {
                drained = false;
                break;
            }
        }
    }
    if !drained {
        // Grace elapsed: force-abort the survivors, then confirm their reaping
        // within a bounded deadline. An unconfirmed reaping is reported
        // explicitly and never treated as a clean shutdown.
        set.abort_all();
        #[cfg(feature = "fault-injection")]
        fault_counters::SUPERVISOR_ABORT_PATH.fetch_add(1, Ordering::SeqCst);
        let abort_deadline = tokio::time::Instant::now() + SUPERVISOR_ABORT_GRACE;
        let mut reaped = true;
        loop {
            match tokio::time::timeout_at(abort_deadline, set.join_next()).await {
                Ok(Some(_)) => {
                    #[cfg(feature = "fault-injection")]
                    fault_counters::SUPERVISOR_REAPED_AFTER_ABORT.fetch_add(1, Ordering::SeqCst);
                }
                Ok(None) => break,
                Err(_) => {
                    reaped = false;
                    break;
                }
            }
        }
        if !reaped {
            tracing::error!(
                "supervisor: aborted connection tasks did not confirm reaping within {:?}",
                SUPERVISOR_ABORT_GRACE
            );
        }
        // The remaining tasks are aborted; drop their bookkeeping.
        metas.clear();
        task_to_session.clear();
    }
}

/// Handle to a running server. Dropping it aborts the supervisor and reloader
/// (best effort, no detach); call [`ServerHandle::shutdown`] for a graceful,
/// awaited teardown, or [`ServerHandle::wait`] to await the supervisor only.
pub struct ServerHandle {
    supervisor: Option<JoinHandle<()>>,
    stop: watch::Sender<bool>,
    reloader: Option<JoinHandle<()>>,
    vxlan_task: Option<JoinHandle<()>>,
    wstp_task: Option<JoinHandle<()>>,
    /// Runtime-managed L2 adapter (unit 24), if an explicit internal spec was
    /// supplied. `None` = default/no config: no owner, task or socket.
    /// Released on shutdown (awaited, release reported) / drop (best effort).
    l2: Option<crate::l2_runtime::L2Runtime>,
    /// Real L2 Ethernet port→Router wiring (review 8305215872 B–D): the one
    /// bounded driver for an explicit `[l2_vpn]` route. `None` = disabled.
    /// Released before the L2 runtime close (shutdown) / dropped (drop: abort
    /// + port lease release) so no driver or detached port survives.
    l2_actor: Option<crate::l2_vpn::L2PortActor>,
    /// Real UDP/VXLAN underlay connectors, one per explicit `[l2_vxlan.ports]`
    /// entry (review 8298218292 C). Each stops before the L2 runtime close so
    /// its port lease is released (detach + queue reclamation) and the runtime
    /// close cannot race it.
    l2_vxlan_tasks: Vec<
        tokio::task::JoinHandle<
            Result<Arc<crate::l2_vxlan::L2VxlanStats>, crate::l2_vxlan::L2VxlanError>,
        >,
    >,
    l2_vxlan_stops: Vec<watch::Sender<bool>>,
    store: Arc<TlsStore>,
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        // Release the explicit L2 adapter first (best effort on drop: the
        // normal path is ServerHandle::shutdown, which awaits the driver and
        // reports the release), then best-effort abort tasks. Never leave a
        // runtime or detached task behind.
        // Best effort: never leave the L2 underlay task detached if the handle
        // is dropped without an explicit shutdown. The normal path is
        // shutdown(), which stops it and awaits the release before closing
        // the runtime.
        for stop in &self.l2_vxlan_stops {
            let _ = stop.send(true);
        }
        self.l2_vxlan_stops.clear();
        for h in self.l2_vxlan_tasks.drain(..) {
            h.abort();
        }
        if let Some(mut l2) = self.l2.take() {
            l2.abort();
        }
        // Real L2 Ethernet wiring (review 8305215872 B–D): dropping the actor
        // aborts its driver and releases the port lease (best effort; the
        // normal path awaits the ordered shutdown in shutdown()).
        drop(self.l2_actor.take());
        // Best effort: never leave tasks detached if the handle is dropped
        // without an explicit shutdown.
        self.store.shutdown();
        let _ = self.stop.send(true);
        if let Some(h) = self.supervisor.take() {
            h.abort();
        }
        if let Some(h) = self.reloader.take() {
            h.abort();
        }
        if let Some(h) = self.vxlan_task.take() {
            h.abort();
        }
        if let Some(h) = self.wstp_task.take() {
            h.abort();
        }
    }
}

impl ServerHandle {
    /// Stop the server gracefully: stop the reloader, signal the supervisor to
    /// stop accepting and close all sessions, then await the supervisor within
    /// [`SUPERVISOR_HARD`] (aborting it if it overruns).
    pub async fn shutdown(mut self) {
        // Stop every real L2 underlay first: each connector drains/releases
        // its port lease and joins, so the runtime close below cannot race a
        // detach or leave a queued L2 frame. Bounded joins; a miss is aborted
        // and reported, never left detached.
        for stop in &self.l2_vxlan_stops {
            let _ = stop.send(true);
        }
        // `idx` is the connector index in this server, not the logical port
        // configured for that connector; log it as `index` so the two cannot
        // be confused in shutdown/cleanup output.
        for (idx, h) in self.l2_vxlan_tasks.drain(..).enumerate() {
            let mut h = AbortOnDrop(h);
            match tokio::time::timeout(L2_VXLAN_SHUTDOWN, &mut h.0).await {
                Ok(Ok(Ok(stats))) => tracing::info!(
                    index = idx,
                    rx_frames = stats.rx_frames(),
                    tx_frames = stats.tx_frames(),
                    source_mismatch = stats.source_mismatch(),
                    malformed = stats.malformed(),
                    ingress_full = stats.ingress_full(),
                    drained_egress = stats.drained_egress(),
                    "server: L2 VXLAN underlay released on shutdown"
                ),
                Ok(Ok(Err(e))) => {
                    tracing::warn!(index = idx, "server: L2 VXLAN underlay failed: {e}")
                }
                Ok(Err(_)) => tracing::warn!(
                    index = idx,
                    "server: L2 VXLAN underlay did not confirm reaping after stop"
                ),
                Err(_) => {
                    h.0.abort();
                    if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, &mut h.0)
                        .await
                        .is_err()
                    {
                        tracing::error!(
                            index = idx,
                            "server: L2 VXLAN underlay did not confirm reaping after abort"
                        );
                    }
                }
            }
        }
        // Release the real L2 Ethernet port wiring (review
        // 8305215872 B–D) before the L2 runtime close: the driver exits and
        // the port lease is released, then the runtime cannot race it.
        if let Some(a) = self.l2_actor.take() {
            match tokio::time::timeout(L2_VXLAN_SHUTDOWN, a.shutdown()).await {
                Ok(()) => tracing::info!("server: L2 Ethernet port released on shutdown"),
                Err(_) => tracing::warn!("server: L2 Ethernet port shutdown timed out; aborting"),
            }
        }
        // Release the explicit L2 runtime before the supervisor/sessions
        // stop: the driver exits, the owner is released through the existing
        // detach/remove paths, and the release is reported. No owner, queued
        // L2 state, or driver task survives the run.
        if let Some(mut l2) = self.l2.take() {
            let close = l2.close().await;
            match (&close.joined, &close.release) {
                (true, Some(rel)) => tracing::debug!(
                    links_removed = rel.links_removed,
                    segments_remaining = rel.segments_remaining,
                    queued_frames_released = rel.queued_frames_released,
                    "server: L2 runtime released on shutdown"
                ),
                _ => tracing::warn!("server: L2 runtime closed without a reported release"),
            }
        }
        self.store.shutdown();
        let _ = self.stop.send(true);
        if let Some(h) = self.supervisor.take() {
            // Abort-on-drop: if this future is cancelled mid-await, the
            // supervisor is aborted rather than detached.
            let mut h = AbortOnDrop(h);
            if tokio::time::timeout(SUPERVISOR_HARD, &mut h.0)
                .await
                .is_err()
            {
                h.0.abort();
                // Bounded post-abort join: no unbounded wait after the hard
                // deadline. An unconfirmed reaping is reported, not ignored.
                if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, &mut h.0)
                    .await
                    .is_err()
                {
                    tracing::error!(
                        "server: supervisor did not confirm reaping within {:?} after abort",
                        SUPERVISOR_ABORT_JOIN_GRACE
                    );
                }
            }
        }
        if let Some(h) = self.reloader.take() {
            let mut h = AbortOnDrop(h);
            h.0.abort();
            // Bounded post-abort join (never unbounded).
            if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, &mut h.0)
                .await
                .is_err()
            {
                tracing::debug!(
                    "server: reloader did not confirm reaping within {:?} after abort",
                    SUPERVISOR_ABORT_JOIN_GRACE
                );
            }
        }
        if let Some(h) = self.vxlan_task.take() {
            let mut h = AbortOnDrop(h);
            h.0.abort();
            if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, &mut h.0)
                .await
                .is_err()
            {
                tracing::error!(
                    "server: vxlan task did not confirm reaping within {:?} after abort",
                    SUPERVISOR_ABORT_JOIN_GRACE
                );
            }
        }
        if let Some(h) = self.wstp_task.take() {
            let mut h = AbortOnDrop(h);
            h.0.abort();
            if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, &mut h.0)
                .await
                .is_err()
            {
                tracing::error!(
                    "server: wstp task did not confirm reaping within {:?} after abort",
                    SUPERVISOR_ABORT_JOIN_GRACE
                );
            }
        }
    }

    /// Await the supervisor (runs until the server is signalled to stop).
    pub async fn wait(mut self) {
        if let Some(h) = self.supervisor.take() {
            // Abort-on-drop: a cancelled `wait` aborts the supervisor.
            let mut h = AbortOnDrop(h);
            let _ = (&mut h.0).await;
        }
    }

    /// Hand out an exclusive in-process handle for one configured L2 port.
    ///
    /// Only available while the experimental internal `[l2_lifecycle]` is
    /// enabled and the port is still in the runtime registry. The caller
    /// owns the port lease until
    /// [`crate::l2_runtime::L2PortHandle::release`] (detach + queue
    /// reclamation); dropping the handle without a release sends a
    /// best-effort detach. This is a trusted in-process boundary: it does
    /// not expose registration/auth/ACL/VNI selection, creates no socket,
    /// and performs no external I/O. `None` means disabled/unknown/already
    /// taken.
    pub fn l2_port(&mut self, vni: u32, port: u32) -> Option<crate::l2_runtime::L2PortHandle> {
        self.l2.as_mut().and_then(|l2| l2.take_port(vni, port))
    }
}

/// Build the WSTP users-mode runtime config from resolved config
/// (None when [wstp] is absent/disabled). Key pair is verified;
/// users file is loaded through the WSTP loader (which accepts the
/// unified schema including SSTP credential fields).
#[cfg(feature = "wstp")]
fn build_wstp_base_policy(
    egress_allow: &[String],
    egress_deny: &[String],
    egress_allow_public: bool,
    wstp_allow: &[(std::net::Ipv4Addr, u8)],
) -> Result<wstp_experimental::relay::EgressPolicy, String> {
    let parse = |list: &[String], what: &str| -> Result<Vec<_>, String> {
        list.iter()
            .map(|c| crate::config::parse_cidr(c))
            .collect::<Result<Vec<_>, String>>()
            .map_err(|e| format!("{what}: {e}"))
    };
    let common = wstp_experimental::relay::EgressPolicy {
        allow: wstp_experimental::relay::AllowList::from_input(parse(
            egress_allow,
            "egress.allow_cidrs",
        )?),
        deny_cidrs: parse(egress_deny, "egress.deny_cidrs")?,
        allow_public: egress_allow_public,
    };
    // The WSTP schema has no deny/public override; it contributes explicit
    // allow CIDRs. Empty allow means "no explicit restriction", not deny-all.
    let wstp = wstp_experimental::relay::EgressPolicy {
        allow: wstp_experimental::relay::AllowList::from_input(wstp_allow.to_vec()),
        deny_cidrs: Vec::new(),
        allow_public: egress_allow_public,
    };
    // R1: base = common explicit allow ∩ WSTP explicit allow (empty = no
    // restriction), deny union/precedence, allow_public ANDed. Never union
    // the allow lists: that would widen the configured scope.
    Ok(wstp_experimental::relay::EgressPolicy::intersect_layers(
        &common, &wstp,
    ))
}

#[cfg(test)]
#[cfg(feature = "wstp")]
mod wstp_policy_tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
        Ipv4Addr::new(a, b, c, d)
    }

    #[test]
    fn intersects_common_and_wstp_explicit_allows_with_deny_precedence() {
        let common_allow = vec!["10.0.0.0/8".to_string()];
        let wstp_allow = [(v4(10, 1, 0, 0), 16)];
        let p = build_wstp_base_policy(&common_allow, &[], false, &wstp_allow).unwrap();
        assert!(p.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(!p.is_allowed("10.2.2.3".parse().unwrap()));
        assert!(
            !p.is_allowed("8.8.8.8".parse().unwrap()),
            "allow_public=false"
        );
    }

    #[test]
    fn empty_allow_layer_means_no_explicit_restriction() {
        let common = vec!["10.0.0.0/8".to_string()];
        let p1 = build_wstp_base_policy(&common, &[], false, &[]).unwrap();
        assert!(p1.is_allowed("10.9.9.9".parse().unwrap()));

        let p2 = build_wstp_base_policy(&[], &[], false, &[(v4(10, 1, 0, 0), 16)]).unwrap();
        assert!(p2.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(!p2.is_allowed("10.9.9.9".parse().unwrap()));

        let p3 = build_wstp_base_policy(&[], &[], false, &[]).unwrap();
        assert!(!p3.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(!p3.is_allowed("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn deny_wins_after_intersection() {
        let common = vec!["10.0.0.0/8".to_string()];
        let deny = vec!["10.1.0.0/16".to_string()];
        let p = build_wstp_base_policy(&common, &deny, false, &[(v4(10, 0, 0, 0), 8)]).unwrap();
        assert!(!p.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(p.is_allowed("10.2.2.3".parse().unwrap()));
    }

    #[test]
    fn allow_public_false_denies_unlisted_global() {
        let allow = vec!["8.8.8.8/32".to_string()];
        let p = build_wstp_base_policy(&allow, &[], false, &[]).unwrap();
        assert!(p.is_allowed("8.8.8.8".parse().unwrap()));
        let p2 = build_wstp_base_policy(&[], &[], false, &[]).unwrap();
        assert!(!p2.is_allowed("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn common_allow_public_with_wstp_restriction_keeps_global() {
        let p = build_wstp_base_policy(
            &["10.0.0.0/8".to_string()],
            &[],
            true,
            &[(v4(10, 1, 0, 0), 16)],
        )
        .unwrap();
        assert!(p.is_allowed("8.8.8.8".parse().unwrap()));
        assert!(p.is_allowed("10.1.2.3".parse().unwrap()));
        assert!(!p.is_allowed("10.2.2.3".parse().unwrap()));
    }
}

#[cfg(feature = "wstp")]
fn build_wstp_config(
    cfg: &ResolvedConfig,
) -> Result<Option<wstp_experimental::server::UsersServeConfig>, String> {
    let Some(w) = &cfg.wstp else {
        return Ok(None);
    };
    let pkcs8 = std::fs::read(format!("{}.pkcs8.der", w.key_prefix.display()))
        .map_err(|e| format!("wstp server key read: {e}"))?;
    let spki = std::fs::read(format!("{}.spki.der", w.key_prefix.display()))
        .map_err(|e| format!("wstp server spki read: {e}"))?;
    let identity = wstp_experimental::keys::identity_from_der(pkcs8, spki);
    wstp_experimental::keys::verify_pair(&identity)
        .map_err(|e| format!("wstp server key pair: {e}"))?;
    let snap = wstp_experimental::users::load_users_file(&w.users_file)
        .map_err(|e| format!("wstp users load: {e}"))?;
    let store = Arc::new(wstp_experimental::users::UserStore::from_snapshot(snap));
    // WSTP base policy is the intersection of the common explicit allow
    // and the WSTP-specific allow (R1); empty allow means no explicit
    // restriction. Per-user allow_cidrs restrict the base (intersection),
    // empty = no restriction; they never widen the base. The virtual gateway
    // is the same server_ip/port lists as the SSTP side.
    let base_policy = build_wstp_base_policy(
        &cfg.raw.egress.allow_cidrs,
        &cfg.raw.egress.deny_cidrs,
        cfg.raw.egress.allow_public,
        &w.allow_cidrs,
    )?;
    let gateway = wstp_experimental::relay::GatewayConfig::new(
        cfg.server_ip,
        cfg.gateway_tcp_ports.clone(),
        cfg.gateway_udp_ports.clone(),
    );
    Ok(Some(wstp_experimental::server::UsersServeConfig {
        identity,
        store,
        users_path: Some(w.users_file.clone()),
        reload_sec: w.reload_sec,
        base_policy,
        gateway,
        internal_resolver: None,
        max_sessions: w.max_sessions,
        queue_capacity: wstp_experimental::adapter::DEFAULT_QUEUE_CAPACITY,
        max_message: wstp_experimental::adapter::DEFAULT_MAX_MESSAGE,
        transports: match w.transport.as_str() {
            "ws" | "websocket" => vec![engineioxide::TransportType::Websocket],
            "polling" => vec![engineioxide::TransportType::Polling],
            _ => vec![
                engineioxide::TransportType::Polling,
                engineioxide::TransportType::Websocket,
            ],
        },
        req_path: w.path.clone(),
        outer_tls: w.outer_tls.clone(),
        engine_max_buffer: 128,
    }))
}

/// Run the server until a shutdown signal (SIGINT/SIGTERM).
pub async fn run(cfg: ResolvedConfig) -> Result<(), String> {
    if !cfg.server_enabled {
        // WSTP-only server: no SSTP listener, TLS store, or PPP config
        // is touched (spec §18.1: WSTP単独構成).
        #[cfg(feature = "wstp")]
        {
            let listen = cfg
                .wstp
                .as_ref()
                .map(|w| w.listen)
                .ok_or("wstp section required when [server] enabled=false")?;
            let wcfg = build_wstp_config(&cfg)?
                .ok_or("wstp section required when [server] enabled=false")?;
            tokio::select! {
                r = wstp_experimental::server::serve_users(listen, wcfg) => {
                    return r.map_err(|e| format!("wstp serve: {e}"));
                }
                _ = shutdown_signal() => {
                    tracing::info!("shutdown signal received (wstp-only)");
                    return Ok(());
                }
            }
        }
        #[cfg(not(feature = "wstp"))]
        {
            let _ = &cfg;
            return Err("server.enabled=false requires the wstp feature".into());
        }
    }
    let store = Arc::new(TlsStore::load(
        &cfg.cert_file,
        &cfg.key_file,
        cfg.raw.tls.server_name.as_deref(),
    )?);
    let listener = TcpListener::bind(cfg.listen)
        .await
        .map_err(|e| format!("bind {}: {e}", cfg.listen))?;
    let handle = run_on_managed(listener, store, cfg).await?;
    shutdown_signal().await;
    tracing::info!("shutdown signal received");
    handle.shutdown().await;
    Ok(())
}

/// Accept loop over a pre-bound listener (used by tests; no signal handling).
/// Runs until the server is signalled to stop.
pub async fn run_on(
    listener: TcpListener,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
) -> Result<(), String> {
    let handle = run_on_managed(listener, store, cfg).await?;
    handle.wait().await;
    Ok(())
}

/// Stop every L2 VXLAN connector started so far and await its task (bounded),
/// draining both bookkeeping vectors so the call is idempotent. A task that
/// misses its stop signal is aborted and reaped so no socket/lease survives.
async fn stop_l2_vxlan_tasks(
    tasks: &mut Vec<
        tokio::task::JoinHandle<
            Result<Arc<crate::l2_vxlan::L2VxlanStats>, crate::l2_vxlan::L2VxlanError>,
        >,
    >,
    stops: &mut Vec<tokio::sync::watch::Sender<bool>>,
) {
    for stop in stops.drain(..) {
        let _ = stop.send(true);
    }
    for h in tasks.drain(..) {
        let mut h = h;
        match tokio::time::timeout(L2_VXLAN_SHUTDOWN, &mut h).await {
            Ok(Ok(_)) => {}  // task finished (Ok or Err; socket dropped)
            Ok(Err(_)) => {} // join error (panic/cancel); socket dropped
            Err(_) => {
                // Do not leave a bound socket/lease behind: abort and reap
                // within a short grace (startup failure, server not serving).
                h.abort();
                let _ = tokio::time::timeout(L2_VXLAN_ABORT_GRACE, &mut h).await;
            }
        }
    }
}

/// Bounded teardown after a startup failure once L2 connectors may be
/// running: close the runtime (so connector port releases complete), stop and
/// join every L2 VXLAN connector with a bounded grace, abort and reap the L3
/// VxlanUplink task if it exists (so its underlay socket does not survive),
/// and stop the TLS reload monitor. Returns the original startup error. Never
/// leaves a bound socket, port lease or detached task behind (reviews
/// 8299732821 B, 8303019492 B).
async fn fail_after_l2_start(
    err: String,
    l2: &mut Option<crate::l2_runtime::L2Runtime>,
    tasks: &mut Vec<
        tokio::task::JoinHandle<
            Result<Arc<crate::l2_vxlan::L2VxlanStats>, crate::l2_vxlan::L2VxlanError>,
        >,
    >,
    stops: &mut Vec<tokio::sync::watch::Sender<bool>>,
    vxlan_task: &mut Option<JoinHandle<()>>,
    store: &TlsStore,
) -> String {
    if let Some(l2) = l2.as_mut() {
        match tokio::time::timeout(L2_VXLAN_SHUTDOWN, l2.close()).await {
            Ok(close) if close.joined && close.release.is_some() => {}
            Ok(_) => tracing::warn!("startup cleanup: L2 runtime closed without a full release"),
            Err(_) => tracing::warn!("startup cleanup: L2 runtime close timed out"),
        }
    }
    stop_l2_vxlan_tasks(tasks, stops).await;
    // Abort and reap the L3 VxlanUplink task so its underlay socket does not
    // survive a later startup failure (review 8303019492 B). The L3 uplink's
    // own behaviour is unchanged; this only tears it down on the startup
    // error path.
    if let Some(h) = vxlan_task.take() {
        h.abort();
        if tokio::time::timeout(SUPERVISOR_ABORT_JOIN_GRACE, h)
            .await
            .is_err()
        {
            tracing::warn!("startup cleanup: L3 VXLAN uplink did not confirm reaping after abort");
        }
    }
    store.shutdown();
    err
}

pub const SUPER_CRAZY_BANNER: &str = r#" .~~~~.
 i====i_   [WARNING: HOLD MY OWN BEER MODE]
 |cccc|_)  Bypassing mandatory Argon2id — way beyond CHAP RC4 —
 |cccc|    to save SSTP PAP passwords in PLAINTEXT to disk?!
 `-==-'    (That's for pre-SASL debug only! Author NEVER used this in prod.)
 Good luck, you crazy fool!"#;

pub const SUPER_CRAZY_FLAG: &str = "--i-am-a-crazy-fool-holding-my-own-beer-without-security";

/// Like [`run_on`], but returns a [`ServerHandle`] immediately so a test can
/// shut the server down and await full teardown.
pub async fn run_on_managed(
    listener: TcpListener,
    store: Arc<TlsStore>,
    mut cfg: ResolvedConfig,
) -> Result<ServerHandle, String> {
    // Defense in depth for the plaintext debug mode: the actual listener
    // handed to us must be loopback, whatever the config file claimed
    // (config load enforces the same rule for file-based configs).
    if cfg.auth_mode == crate::config::AuthMode::PapDebugPlaintext {
        // Super Crazy mode also requires the explicit operator
        // acknowledgement flag; there is no implicit transition into
        // plaintext mode from config or auth failure (AGENDA §10.2.6).
        if !cfg.super_crazy {
            return Err(format!(
                "pap_debug_plaintext (Super Crazy mode) requires the {SUPER_CRAZY_FLAG} startup option"
            ));
        }
        let addr = listener
            .local_addr()
            .map_err(|e| format!("listener local addr: {e}"))?;
        if !addr.ip().is_loopback() {
            return Err("pap_debug_plaintext requires a loopback listener".into());
        }
        eprintln!("{SUPER_CRAZY_BANNER}");
    }
    let sem = Arc::new(Semaphore::new(cfg.raw.server.max_clients.max(1)));
    let unauth = Arc::new(Semaphore::new(cfg.raw.server.max_unauthenticated.max(1)));
    let limiter = crate::auth_limit::AuthLimiter::new(
        cfg.raw.auth.max_attempts,
        Duration::from_secs(cfg.raw.auth.lockout_sec.max(1)),
        cfg.raw.auth.global_max_attempts,
        cfg.raw.auth.max_tracked_users,
    );
    let users = Arc::new(UsersFile::load(&cfg.users_file)?);
    users.validate(&cfg)?;
    // Validate the full IP plan before any L2 runtime, connector task or UDP
    // socket is created, so an IPAM error fails closed with no bound port or
    // detached task (review 8303019492 B).
    let alloc = Arc::new(crate::session::IpAllocator::new(&cfg, &users)?);
    // Explicit L2 lifecycle (unit 16/24): default None/disabled, no tasks or
    // sockets spawned. An explicit internal spec builds exactly one runtime
    // adapter (single owner + per-port handles + one driver task); an invalid
    // spec fails closed before any task is started.
    let l2_owner = crate::l2_lifecycle::owner_for_run(cfg.l2_lifecycle_spec.clone())?;
    let mut l2 = if l2_owner.is_enabled() {
        match crate::l2_runtime::L2Runtime::new(l2_owner) {
            Ok(runtime) => Some(runtime),
            Err(e) => {
                store.shutdown();
                return Err(format!("l2 runtime: {e}"));
            }
        }
    } else {
        None
    };
    // Real UDP/VXLAN underlay ports (review C): each explicit
    // `[l2_vxlan.ports]` entry gets one socket/task and one exclusive port
    // lease. All leases/sockets are prepared before any task starts, so a
    // startup failure cannot leave a partially connected server. The runtime
    // close below stops every connector before releasing the L2 owner.
    let l2_vxlan_cfgs = cfg.l2_vxlan.clone();
    let mut l2_vxlan_tasks: Vec<
        tokio::task::JoinHandle<
            Result<Arc<crate::l2_vxlan::L2VxlanStats>, crate::l2_vxlan::L2VxlanError>,
        >,
    > = Vec::new();
    let mut l2_vxlan_stops: Vec<watch::Sender<bool>> = Vec::new();
    if let Some(cfgs) = l2_vxlan_cfgs.as_ref() {
        let Some(l2) = l2.as_mut() else {
            store.shutdown();
            return Err("l2_vxlan enabled requires an explicit [l2_lifecycle] runtime".into());
        };
        let mut prepared: Vec<(
            crate::config::ResolvedL2Vxlan,
            tokio::net::UdpSocket,
            crate::l2_runtime::VxlansIngress,
            crate::l2_runtime::VxlansEgress,
        )> = Vec::with_capacity(cfgs.len());
        let mut failure: Option<String> = None;
        for l2cfg in cfgs {
            let Some(handle) = l2.take_port(l2cfg.vni, l2cfg.port) else {
                failure = Some(format!(
                    "l2_vxlan vni {} port {} is not registered",
                    l2cfg.vni, l2cfg.port
                ));
                break;
            };
            let Some((ingress, egress)) = handle.split_vxlans() else {
                failure = Some(format!(
                    "l2_vxlan vni {} port {} is not a VXLAN port",
                    l2cfg.vni, l2cfg.port
                ));
                break;
            };
            match crate::l2_vxlan::bind_l2_vxlan(l2cfg).await {
                Ok(sock) => prepared.push((l2cfg.clone(), sock, ingress, egress)),
                Err(e) => {
                    failure = Some(format!("l2_vxlan bind: {e}"));
                    break;
                }
            }
        }
        if let Some(e) = failure {
            // Dropping the halves/sockets detaches best effort and closes
            // the bound sockets; the runtime is shut down below so no
            // lease or socket survives the error.
            drop(prepared);
            store.shutdown();
            return Err(e);
        }
        for (l2cfg, sock, ingress, egress) in prepared {
            let (stop_tx, _stop_rx) = watch::channel(false);
            let task_stop = stop_tx.clone();
            let l2cfg_owned = l2cfg;
            let (log_vni, log_port) = (l2cfg_owned.vni, l2cfg_owned.port);
            let task = tokio::spawn(async move {
                let result =
                    crate::l2_vxlan::run_l2_vxlan(sock, ingress, egress, l2cfg_owned, task_stop)
                        .await;
                match &result {
                    Ok(stats) => tracing::info!(
                        vni = log_vni,
                        port = log_port,
                        rx_frames = stats.rx_frames(),
                        tx_frames = stats.tx_frames(),
                        source_mismatch = stats.source_mismatch(),
                        malformed = stats.malformed(),
                        ingress_full = stats.ingress_full(),
                        "server: L2 VXLAN underlay stopped"
                    ),
                    Err(e) => {
                        tracing::warn!("server: L2 VXLAN underlay stopped with error: {e}")
                    }
                }
                result
            });
            l2_vxlan_tasks.push(task);
            l2_vxlan_stops.push(stop_tx);
        }
    }
    // Server-wide Argon2id parallelism budget and optional saslauthd client
    // (AGENTS.md §15.1.2/§15.2). Permits are held until the KDF/IPC work
    // actually finishes, even if the calling session goes away.
    let hash_sem = Arc::new(Semaphore::new(cfg.max_parallel_hashes.max(1)));
    let sasl_client = cfg
        .saslauthd
        .clone()
        .map(|s| Arc::new(crate::saslauthd::SaslauthdClient::new(s)));
    let reg = crate::session::SessionRegistry::new(Arc::clone(&alloc));
    let router = crate::router::Router::new_with_gateway(
        cfg.server_ip,
        cfg.subnet,
        cfg.subnet_prefix,
        cfg.raw.network.client_to_client,
        cfg.raw.network.mru.min(4089),
        cfg.gateway_tcp_ports.clone(),
        cfg.gateway_udp_ports.clone(),
        cfg.vxlan
            .as_ref()
            .map(|v| v.routes.clone())
            .unwrap_or_default(),
        cfg.vxlan
            .as_ref()
            .map(|v| crate::vxlan::inner_mtu(v.underlay_mtu)),
        cfg.vxlan.as_ref().map(|v| v.link_cidr),
    );
    // Real L2 port→Router wiring (review 8305215872 B–D): one explicit
    // Ethernet port gets one bounded actor; covered Vxlan destinations are
    // handed to it instead of the VXLAN uplink. Disabled = no task/route.
    // Startup failure fails closed (no partial port/task).
    let mut l2_actor: Option<crate::l2_vpn::L2PortActor> = None;
    if let Some(l2vpn) = cfg.l2_vpn.as_ref() {
        let Some(l2) = l2.as_mut() else {
            return Err("l2_vpn enabled requires an explicit [l2_lifecycle] runtime".into());
        };
        let handle = l2.take_port(l2vpn.vni, l2vpn.port).ok_or_else(|| {
            format!(
                "l2_vpn: vni {} port {} is not taken (not configured?)",
                l2vpn.vni, l2vpn.port
            )
        })?;
        let eth = match handle {
            crate::l2_runtime::L2PortHandle::Eth(h) => h,
            _ => return Err("l2_vpn: port is not an ethernet port".into()),
        };
        let (egress, actor) =
            crate::l2_vpn::L2PortActor::spawn(eth, l2vpn.adapter.clone(), router.clone());
        router.set_l2_egress(egress);
        l2_actor = Some(actor);
    }
    // L3 VxlanUplink task handle, declared before the first fallible step so
    // the startup cleanup path can always abort and reap it (review
    // 8303019492 B).
    let mut vxlan_task: Option<JoinHandle<()>> = None;
    // Resolve external ICMP Echo availability BEFORE starting the TLS reload
    // monitor, so an `enabled`-mode startup failure leaves no monitor task or
    // probe socket behind (AGENTS.md §6.4, R08d-1). A failure here must also
    // stop the L2 underlay connectors already prepared (review 8299732821 B).
    let icmp_on = match resolve_icmp_echo(&cfg) {
        Ok(v) => v,
        Err(e) => {
            return Err(fail_after_l2_start(
                e,
                &mut l2,
                &mut l2_vxlan_tasks,
                &mut l2_vxlan_stops,
                &mut vxlan_task,
                &store,
            )
            .await);
        }
    };
    cfg.icmp_echo_enabled = icmp_on;
    let reloader = spawn_reloader(
        store.clone(),
        cfg.cert_file.clone(),
        cfg.key_file.clone(),
        cfg.raw.tls.server_name.clone(),
        Duration::from_secs(cfg.raw.tls.reload_interval_sec),
    );
    // Optional VXLAN uplink: spawned only after ICMP resolution and the
    // reloader are up, so an enabled-mode ICMP failure leaves no VXLAN
    // task/socket behind. On failure the reloader is stopped via the
    // store shutdown flag before returning.
    let vxlan = match &cfg.vxlan {
        Some(vcfg) => {
            let vx_acl = match crate::acl::Acl::new(&cfg) {
                Ok(a) => Arc::new(a),
                Err(e) => {
                    return Err(fail_after_l2_start(
                        e,
                        &mut l2,
                        &mut l2_vxlan_tasks,
                        &mut l2_vxlan_stops,
                        &mut vxlan_task,
                        &store,
                    )
                    .await);
                }
            };
            match crate::vxlan::VxlanUplink::spawn(vcfg.clone(), vx_acl, router.clone()) {
                Ok((up, task)) => {
                    vxlan_task = Some(task);
                    Some(up)
                }
                Err(e) => {
                    return Err(fail_after_l2_start(
                        e,
                        &mut l2,
                        &mut l2_vxlan_tasks,
                        &mut l2_vxlan_stops,
                        &mut vxlan_task,
                        &store,
                    )
                    .await);
                }
            }
        }
        None => None,
    };
    // Optional WSTP Maintenance Sidecar: independent task; its failure
    // is logged and does not stop SSTP (isolation), but startup
    // configuration errors (key pair / users file) fail closed here.
    #[cfg(feature = "wstp")]
    let wstp_task = {
        match build_wstp_config(&cfg) {
            Ok(Some(wcfg)) => {
                let listen = cfg
                    .wstp
                    .as_ref()
                    .map(|w| w.listen)
                    .expect("wstp config present");
                Some(tokio::spawn(async move {
                    if let Err(e) = wstp_experimental::server::serve_users(listen, wcfg).await {
                        tracing::error!("wstp sidecar ended: {e}");
                    }
                }))
            }
            Ok(None) => None,
            Err(e) => {
                return Err(fail_after_l2_start(
                    e,
                    &mut l2,
                    &mut l2_vxlan_tasks,
                    &mut l2_vxlan_stops,
                    &mut vxlan_task,
                    &store,
                )
                .await);
            }
        }
    };
    #[cfg(not(feature = "wstp"))]
    let wstp_task: Option<JoinHandle<()>> = None;
    let (stop_tx, stop_rx) = watch::channel(false);
    let supervisor = tokio::spawn(supervisor(
        JoinSet::new(),
        HashMap::new(),
        HashMap::new(),
        1,
        sem,
        stop_rx,
        listener,
        store.clone(),
        cfg,
        reg,
        users,
        router,
        unauth,
        limiter,
        hash_sem,
        sasl_client,
        vxlan,
    ));
    Ok(ServerHandle {
        supervisor: Some(supervisor),
        stop: stop_tx,
        reloader: Some(reloader),
        vxlan_task,
        wstp_task,
        l2,
        l2_actor: l2_actor.take(),
        l2_vxlan_tasks,
        l2_vxlan_stops,
        store,
    })
}

/// Resolve whether the external ICMP Echo relay may run (AGENTS.md §6.4).
/// `auto` probes the non-privileged Ping Socket and degrades gracefully;
/// `enabled` fails startup if unavailable; `disabled` never probes.
fn resolve_icmp_echo(cfg: &ResolvedConfig) -> Result<bool, String> {
    if !cfg.raw.network.external_access {
        return Ok(false);
    }
    match cfg.raw.network.nat.icmp_echo.as_str() {
        "disabled" => Ok(false),
        "enabled" => probe_icmp()
            .map(|()| true)
            .map_err(|e| format!("icmp_echo=enabled but Ping Socket unavailable: {e}")),
        _ => match probe_icmp() {
            Ok(()) => {
                tracing::info!("external ICMP Echo enabled (Ping Socket available)");
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("external ICMP Echo disabled (Ping Socket unavailable): {e}");
                Ok(false)
            }
        },
    }
}

/// Probe the non-privileged ICMPv4 datagram socket (no sysctl change, no raw socket).
fn probe_icmp() -> Result<(), String> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))
        .map_err(|e| e.to_string())?;
    drop(s);
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return,
        };
        let mut int = match signal(SignalKind::interrupt()) {
            Ok(s) => s,
            Err(_) => return,
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        // Windows has no SIGTERM/SIGINT unix signals; Ctrl+C is the
        // console shutdown path (the root server itself remains
        // Linux-native for v0.1, but the library must still build).
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    tcp: TcpStream,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
    _permit: OwnedSemaphorePermit,
    unauth_permit: OwnedSemaphorePermit,
    reg: Arc<crate::session::SessionRegistry>,
    users: Arc<UsersFile>,
    router: Arc<crate::router::Router>,
    closing: Arc<AtomicBool>,
    notify: Arc<Notify>,
    limiter: Arc<crate::auth_limit::AuthLimiter>,
    hash_sem: Arc<Semaphore>,
    sasl_client: Option<Arc<crate::saslauthd::SaslauthdClient>>,
    vxlan: Option<Arc<crate::vxlan::VxlanUplink>>,
) {
    let peer = tcp.peer_addr().ok();
    tracing::info!(peer = ?peer, "connection accepted");
    let deadline = Instant::now() + Duration::from_secs(cfg.raw.limits.handshake_timeout_sec);
    // Absolute HANDSHAKE deadline: only TLS + HTTP + SSTP + PPP/CHAP/CB/IPCP are
    // bounded by `deadline` (so a pile-up of per-write timeouts can never exceed
    // it). The established session (run_session) is NOT bounded by it.
    let established = match timeout_at(
        deadline,
        connection(
            tcp,
            store,
            &cfg,
            deadline,
            unauth_permit,
            reg,
            &users,
            router,
            closing,
            notify,
            limiter,
            hash_sem,
            sasl_client,
            vxlan,
        ),
    )
    .await
    {
        Ok(Ok(session)) => session,
        Ok(Err(e)) => {
            tracing::info!(peer = ?peer, "connection ended before established: {e}");
            return;
        }
        Err(()) => {
            tracing::info!(peer = ?peer, "handshake deadline exceeded");
            return;
        }
    };
    // Established session: no handshake deadline applies here.
    if let Err(e) = established.run().await {
        tracing::debug!("session ended: {e}");
    }
}

/// An established (authenticated + Crypto Binding + IPCP) session, ready to run.
struct EstablishedSession {
    tls: tokio_rustls::server::TlsStream<TcpStream>,
    buf: Vec<u8>,
    router: Arc<crate::router::Router>,
    reservation: crate::session::Reservation,
    gate: crate::session::SessionGate,
    mru: MruSet,
    cfg: ResolvedConfig,
    notify: Arc<Notify>,
    vxlan: Option<Arc<crate::vxlan::VxlanUplink>>,
    pap_state: Option<PapReuseState>,
}

impl EstablishedSession {
    async fn run(self) -> Result<(), String> {
        run_session(
            self.tls,
            self.buf,
            self.router,
            self.reservation,
            self.gate,
            self.mru,
            &self.cfg,
            self.notify,
            self.vxlan,
            self.pap_state,
        )
        .await
    }
}

#[allow(unused_assignments)]
#[allow(clippy::too_many_arguments)]
async fn connection(
    tcp: TcpStream,
    store: Arc<TlsStore>,
    cfg: &ResolvedConfig,
    deadline: Instant,
    unauth_permit: OwnedSemaphorePermit,
    reg: Arc<crate::session::SessionRegistry>,
    users: &UsersFile,
    router: Arc<crate::router::Router>,
    closing: Arc<AtomicBool>,
    notify: Arc<Notify>,
    limiter: Arc<crate::auth_limit::AuthLimiter>,
    hash_sem: Arc<Semaphore>,
    sasl_client: Option<Arc<crate::saslauthd::SaslauthdClient>>,
    vxlan: Option<Arc<crate::vxlan::VxlanUplink>>,
) -> Result<EstablishedSession, String> {
    let mut state = State::ReadingHttp;

    // TLS: per-connection immutable generation; reject new if expired.
    let gen = store.current();
    if !gen.is_valid_at(std::time::SystemTime::now()) {
        return Err("current certificate not valid; reject".into());
    }
    let acceptor = TlsAcceptor::from(gen.config.clone());
    let mut tls = timeout_at(deadline, acceptor.accept(tcp))
        .await
        .map_err(|_| "TLS timeout".to_string())?
        .map_err(|e| format!("TLS: {e}"))?;

    let mut buf: Vec<u8> = Vec::new();

    // ---- HTTP request → HTTP 200 (separate state) ----
    let consumed = loop {
        match parse_http_head(&buf, MAX_HEADERS, MAX_HEAD) {
            Ok((_h, n)) => break n,
            Err(ParseError::Incomplete) => {
                read_more(&mut tls, &mut buf, deadline).await?;
            }
            Err(e) => {
                let _ = tls
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                    .await;
                return Err(format!("bad HTTP: {e:?}"));
            }
        }
    };
    state = State::HttpEstablished;
    write_all_timeout(&mut tls, HTTP_200).await?;
    buf.drain(..consumed); // keep leftover SSTP bytes

    // ---- SSTP Call Connect Request → Ack ----
    state = State::WaitingCallConnect;
    let (req, _raw) = read_control(&mut tls, &mut buf, deadline).await?;
    if req.msg_type != MessageType::CallConnectRequest {
        send_abort(&mut tls).await;
        return Err("expected Call Connect Request".into());
    }
    if let Err(_e) = validate_message(&req) {
        // Reply with a Call Connect Nak carrying a Status Info attribute
        // (MS-SSTP §2.2.8/§2.2.10): the Encapsulated Protocol ID is not
        // acceptable / missing.
        let nak = build_control(
            MessageType::CallConnectNak,
            &[crate::sstp::status_info_attribute(
                crate::sstp::ATTR_ENCAPSULATED_PROTOCOL_ID,
                crate::sstp::STATUS_VALUE_NOT_SUPPORTED,
            )],
        )?;
        let _ = write_all_timeout(&mut tls, &nak).await;
        return Err("invalid Call Connect Request".into());
    }
    state = State::CallConnectAcked;

    let nonce = crate::auth::random_nonce();
    let mut cb_req = Vec::new();
    cb_req.extend_from_slice(&2u32.to_be_bytes()); // SHA256
    cb_req.extend_from_slice(&nonce);
    let ack = build_control(
        MessageType::CallConnectAck,
        &[Attribute {
            id: ATTR_CRYPTO_BINDING_REQ,
            value: cb_req,
        }],
    )?;
    write_all_timeout(&mut tls, &ack).await?;

    // ---- PPP LCP / MS-CHAPv2 / Crypto Binding / IPCP (R03-05) ----
    state = State::Ppp;
    let (gate, reservation, mru, pap_state) = ppp_negotiate(
        &mut tls,
        &mut buf,
        deadline,
        users,
        cfg,
        &gen,
        &nonce,
        &reg,
        closing,
        &limiter,
        &hash_sem,
        sasl_client.as_ref(),
    )
    .await?;
    // Authenticated + Crypto Binding + IPCP complete: release the
    // unauthenticated slot (RAII) so established sessions do not count against it.
    drop(unauth_permit);
    state = State::Open;
    let _ = state;
    Ok(EstablishedSession {
        tls,
        buf,
        router,
        reservation,
        gate,
        mru,
        cfg: cfg.clone(),
        notify,
        vxlan,
        pap_state,
    })
}

/// Outcome of the shared IPv4 exit processing for one received packet.
enum RouteExit {
    /// The packet took the ICMP dedicated path: the existing loop must
    /// continue (ICMP never falls through to the TCP/UDP NAT).
    Continue,
    /// Exit processing complete; continue the loop normally.
    Proceed,
}

/// Shared IPv4 exit processing for one authenticated session's packet.
///
/// This is the current `run_session` match on `Route`, moved verbatim: the
/// entry gate (`!gate.network_ready() -> break`) stays in `run_session`, and
/// each arm keeps its own readiness/external-ACL condition and the non-NAT
/// ICMP handling. It adds no acceptance point, socket, policy, or default
/// change; the existing authenticated context owners (sid, IP, gate, ACL,
/// NAT, VXLAN) are passed by reference. The argument count is the existing
/// session context; bundling it into a new struct would add an abstraction
/// layer the review did not ask for.
#[allow(clippy::too_many_arguments)]
async fn dispatch_route_exit(
    route: crate::router::Route,
    router: &crate::router::Router,
    sid: u64,
    ip: std::net::Ipv4Addr,
    gate: &crate::session::SessionGate,
    acl: &crate::acl::Acl,
    nat: &Option<crate::usernet::Usernet>,
    vxlan: &Option<Arc<crate::vxlan::VxlanUplink>>,
    icmp_timeout: Duration,
) -> RouteExit {
    match route {
        crate::router::Route::Internal | crate::router::Route::Dropped => RouteExit::Proceed,
        crate::router::Route::GatewayLocal { ipv4, .. } => {
            if gate.network_ready() {
                if let Some(nat) = &nat {
                    if let Err(e) = nat.inject(ipv4) {
                        tracing::debug!("nat inject: {e}");
                    }
                }
            }
            RouteExit::Proceed
        }
        crate::router::Route::Vxlan { dst, ipv4 } => {
            // VXLAN-routed: ACL + readiness gate, never a NAT fallback
            // (AGENTS.md §15.3). With the real L2 port wired, a covered
            // destination is handed to the L2 actor; a full/closed L2 queue
            // is dropped (no VXLAN/NAT fallback). Uncovered destinations use
            // the VXLAN uplink as before.
            if gate.network_ready() && acl.is_external_allowed(dst) {
                match router.handoff_l2(dst, &ipv4) {
                    Some(crate::l2_vpn::Handoff::HandedOff) => {}
                    Some(crate::l2_vpn::Handoff::Failed) => {
                        tracing::debug!("l2 vpn egress full/closed; drop without fallback");
                    }
                    Some(crate::l2_vpn::Handoff::NotCovered) | None => {
                        if let Some(up) = &vxlan {
                            if let Err(e) = up.send_from_vpn(sid, &ipv4).await {
                                tracing::debug!("vxlan send: {e}");
                            }
                        }
                    }
                }
            }
            RouteExit::Proceed
        }
        crate::router::Route::External { dst, ipv4 } => {
            if gate.network_ready() {
                if let Some(nat) = &nat {
                    if acl.is_external_allowed(dst) {
                        // ICMP takes a dedicated path: an Echo Request goes
                        // to the Ping Socket relay; any other or invalid
                        // ICMP is dropped and MUST NOT fall through to the
                        // TCP/UDP NAT.
                        if is_icmpv4_packet(&ipv4) {
                            if nat.icmp_enabled() {
                                if let Some((ident, seq, payload)) = parse_icmp_echo_request(&ipv4)
                                {
                                    let req = crate::usernet::IcmpEchoRequest {
                                        session_id: sid,
                                        client_ip: ip,
                                        dst,
                                        ident,
                                        seq,
                                        payload,
                                        deadline: tokio::time::Instant::now() + icmp_timeout,
                                    };
                                    if let Err(e) = nat.inject_icmp_echo(req) {
                                        tracing::debug!("icmp echo: {e}");
                                    }
                                }
                            }
                            return RouteExit::Continue;
                        }
                        if let Err(e) = nat.inject(ipv4) {
                            tracing::debug!("nat inject: {e}");
                        }
                    }
                }
            }
            RouteExit::Proceed
        }
    }
}

/// Established session: register with the router and forward IPv4 frames.
///
/// Teardown order (R07b): on any exit path the session (1) marks the gate
/// closing, (2) unregisters from the router (stops delivery + drops the
/// router's PPP sender), (3) shuts the NAT down (aborts + reaps the stack
/// runner, TCP/UDP children and their OS sockets, bounded), (4) stops and
/// reaps the PPP writer (bounded), then (5) drops the reservation (releases
/// the virtual IP and session id). No step waits indefinitely.
#[allow(clippy::too_many_arguments)]
async fn run_session(
    tls: tokio_rustls::server::TlsStream<TcpStream>,
    buf: Vec<u8>,
    router: Arc<crate::router::Router>,
    reservation: crate::session::Reservation,
    mut gate: crate::session::SessionGate,
    mru: MruSet,
    cfg: &ResolvedConfig,
    notify: Arc<Notify>,
    vxlan: Option<Arc<crate::vxlan::VxlanUplink>>,
    pap_state: Option<PapReuseState>,
) -> Result<(), String> {
    if !gate.network_ready() {
        return Err("network not ready".into());
    }
    // Test-only fault injection (never compiled without the feature): simulate a
    // session that does not observe the server shutdown within the grace period
    // (stuck past SHUTDOWN_GRACE), so the supervisor must abort it and confirm
    // reaping. The sleep is abortable, so the abort path reaps it promptly.
    #[cfg(feature = "fault-injection")]
    if let Ok(u) = std::env::var("SSTP_FAULT_SLOW_SESSION") {
        if u == reservation.username() {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }
    // Test-only fault injection (never compiled without the feature): panic for
    // a chosen user to exercise supervisor JoinError recovery.
    #[cfg(feature = "fault-injection")]
    {
        if let Ok(u) = std::env::var("SSTP_FAULT_PANIC_USER") {
            if u == reservation.username() {
                panic!("fault-injection: panic for user {u}");
            }
        }
    }
    let sid = reservation.session_id();
    // RAII purge: VXLAN return flows die with this session scope even on
    // panic/abort unwind (in addition to the explicit teardown purge).
    let _vxlan_guard = crate::vxlan::VxlanPurgeGuard::new(vxlan.clone(), sid);
    let ip = reservation.ip();
    let user = reservation.username().to_string();
    // Diagnostics only (no secrets/payloads): session lifetime, received-frame
    // counter and last-receive time make an idle/keepalive disconnect diagnosable
    // without logging each data packet.
    let started = Instant::now();
    let mut rx_count: u64 = 0;
    let mut last_rx = Instant::now();
    tracing::info!(session_id = sid, user = %user, ip = %ip, "sstp session established");
    // PPP frames produced by the router (internal) and the NAT (external
    // responses) are funnelled through run_session so they can be interleaved
    // with SSTP control frames on the single writer.
    let (ppp_tx, mut ppp_rx) = mpsc::channel::<Vec<u8>>(64);
    let acl = Arc::new(crate::acl::Acl::new(cfg)?);
    // External relay is only available when `external_access` is enabled. When
    // disabled, no NAT (and therefore no external OS socket) is ever created.
    // Test-only fault injection (never enabled without the feature): pick
    // per-user fault switches so only this session is affected.
    #[cfg(feature = "fault-injection")]
    let fault = {
        let user = reservation.username();
        let eq = |k: &str| std::env::var(k).ok().as_deref() == Some(user);
        crate::usernet::FaultFlags {
            kill_runner: eq("SSTP_FAULT_KILL_RUNNER"),
            panic_base: eq("SSTP_FAULT_PANIC_BASE"),
            panic_writer: eq("SSTP_FAULT_PANIC_UDP_WRITER"),
            panic_flow: eq("SSTP_FAULT_PANIC_UDP_FLOW"),
            slow_writer: eq("SSTP_FAULT_SLOW_WRITER"),
            fail_child_reclaim: eq("SSTP_FAULT_FAIL_CHILD_RECLAIM"),
            slow_manager: eq("SSTP_FAULT_SLOW_MANAGER"),
            stall_writer: eq("SSTP_FAULT_STALL_WRITER"),
        }
    };
    #[cfg(not(feature = "fault-injection"))]
    let fault = crate::usernet::FaultFlags::none();
    let icmp_timeout = Duration::from_secs(cfg.raw.limits.icmp_echo_timeout_sec.max(1));
    let icmp = crate::usernet::IcmpConfig {
        enabled: cfg.icmp_echo_enabled && cfg.raw.network.external_access,
        max_pending: cfg.raw.limits.max_icmp_pending_per_client,
        rate: cfg.raw.limits.icmp_echo_rate_per_client,
        timeout: Duration::from_secs(cfg.raw.limits.icmp_echo_timeout_sec.max(1)),
        max_reply: mru.peer_recv_mru.min(crate::router::SSTP_MAX_IPV4),
    };
    let mut nat = if cfg.raw.network.external_access {
        Some(crate::usernet::spawn(
            cfg,
            acl.clone(),
            ppp_tx.clone(),
            mru.local_recv_mru,
            mru.peer_recv_mru,
            fault,
            icmp,
            gate.clone(),
        )?)
    } else {
        None
    };
    // A base NAT task ending unexpectedly is a fatal session error. Clone the
    // receiver so the select below can await it without borrowing `nat`.
    let mut nat_fatal = nat.as_ref().map(|n| n.fatal_receiver());
    // The router enforces this session's advertised receive MRU (peer_recv_mru)
    // on every packet delivered to it. Entry metadata names the PPP entry and
    // the already-authenticated account that reserved this IP; the router
    // records it but no forwarding/ownership check consults it.
    let reg = router.register(
        sid,
        ip,
        mru.peer_recv_mru,
        mru.local_recv_mru,
        ppp_tx,
        gate.clone(),
        crate::router::EntryMeta::new(crate::router::EntryKind::Ppp, user.clone()),
    )?;
    // run_session -> writer: normal data and termination control frames use
    // SEPARATE queues, so a full normal-data queue can never block a termination
    // frame (CallDisconnectAck / CallAbort / LCP TerminateAck).
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (term_tx, term_rx) = mpsc::channel::<Vec<u8>>(8);
    let (mut rh, wh) = tokio::io::split(tls);
    // Test-only: a stalled write must still end in finite time (short deadline).
    let stall_writer = fault.stall_writer;
    let write_timeout = if stall_writer {
        Duration::from_millis(500)
    } else {
        WRITE_TIMEOUT
    };
    let writer_gate = gate.clone();
    let mut writer = AbortOnDrop(tokio::spawn(async move {
        writer_loop(
            wh,
            out_rx,
            term_rx,
            writer_gate,
            write_timeout,
            stall_writer,
        )
        .await
    }));
    let mut buf = buf;
    let mut writer_finished = false;
    // SSTP keepalive (MS-SSTP Hello Timer). A 0 interval disables it.
    let hello_interval = Duration::from_secs(cfg.raw.limits.sstp_hello_interval_sec);
    let echo_timeout = Duration::from_secs(cfg.raw.limits.sstp_echo_timeout_sec.max(1));
    let mut next_hello = tokio::time::Instant::now() + hello_interval;
    let mut awaiting_echo = false;
    // Send one frame to the writer with backpressure. A full writer queue is
    // normal transient congestion (slow consumer / WAN blockage) and must
    // NOT tear the session down: wait for space, but stay responsive to the
    // writer genuinely ending (write timeout), a fatal NAT base task, and
    // server shutdown, so awaiting here can never stall teardown. Bounded
    // capacity is preserved: while we wait, `ppp_tx` (also bounded) fills
    // and the router/NAT drop-on-full becomes the bounded-loss point.
    macro_rules! send_to_writer {
        ($frame:expr) => {{
            tokio::select! {
                sent = out_tx.send($frame) => {
                    if sent.is_err() {
                        break Err("writer ended".into());
                    }
                }
                _ = &mut writer.0 => {
                    writer_finished = true;
                    tracing::info!(session_id = sid, "ppp writer ended, closing session");
                    break Err("writer ended".into());
                }
                _ = async {
                    match nat_fatal.as_mut() {
                        Some(rx) => { let _ = rx.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    tracing::info!(session_id = sid, "nat base task ended unexpectedly, closing session");
                    break Err("nat fatal".into());
                }
                _ = notify.notified() => break Ok(()),
            }
        }};
    }
    let res = loop {
        // Server-requested shutdown: stop promptly without waiting for input.
        if !gate.network_ready() {
            break Ok(());
        }
        let notified = notify.notified();
        tokio::pin!(notified);
        tokio::select! {
            _ = &mut notified => break Ok(()),
            // Writer ended (error/timeout/EOF): unblock the reader and tear
            // down. Remember it so teardown does not re-poll a ready handle.
            _ = &mut writer.0 => {
                writer_finished = true;
                tracing::info!(session_id = sid, "ppp writer ended, closing session");
                break Err("writer ended".into());
            }
            // A base NAT task (stack runner, bridge, TCP/UDP manager, UDP
            // writer) ended unexpectedly: treat as a fatal session error.
            _ = async {
                match nat_fatal.as_mut() {
                    Some(rx) => { let _ = rx.changed().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                tracing::info!(session_id = sid, "nat base task ended unexpectedly, closing session");
                break Err("nat fatal".into());
            }
            // Keepalive: send an Echo Request when idle, or close on timeout.
            // Sending uses backpressure raced against writer-end/fatal/
            // shutdown (send_to_writer!): a merely full queue waits, while a
            // genuinely stuck writer still ends the session via its finite
            // write deadline.
            _ = tokio::time::sleep_until(next_hello), if hello_interval > Duration::ZERO => {
                if awaiting_echo {
                    tracing::warn!(
                        session_id = sid,
                        last_rx_age_ms = last_rx.elapsed().as_millis() as u64,
                        "sstp keepalive: echo timeout, closing"
                    );
                    break Err("sstp echo timeout".into());
                }
                let req = crate::sstp::build_control(MessageType::EchoRequest, &[])?;
                send_to_writer!(req);
                tracing::info!(session_id = sid, "sstp keepalive: sending echo request");
                awaiting_echo = true;
                next_hello = tokio::time::Instant::now() + echo_timeout;
            }
            // Outbound PPP frame from the router or NAT: wrap and forward.
            ppp_frame = ppp_rx.recv() => {
                match ppp_frame {
                    Some(p) => {
                        // Response-delivery boundary: once the session is no
                        // longer ready, stop forwarding new outbound data.
                        if !gate.network_ready() {
                            break Ok(());
                        }
                        let frame = crate::sstp::build_data(&p)?;
                        send_to_writer!(frame);
                    }
                    None => {
                        tracing::info!(session_id = sid, "router/nat ppp channel closed, closing session");
                        break Ok(());
                    }
                }
            }
            r = read_frame_async(&mut rh, &mut buf) => {
                let (frame, consumed) = match r {
                    Ok(v) => v,
                    Err(e) => {
                        // TLS/TCP EOF or I/O error: record the reason before teardown.
                        tracing::info!(
                            session_id = sid,
                            rx_frames = rx_count,
                            error = %e,
                            "sstp read ended (eof/io error), closing"
                        );
                        break Err(e);
                    }
                };
                buf.drain(..consumed);
                // Any received frame counts as activity for the keepalive.
                rx_count += 1;
                last_rx = Instant::now();
                awaiting_echo = false;
                next_hello = tokio::time::Instant::now() + hello_interval;
                match frame {
                    Frame::Data(data) => {
                        let (proto, payload) = match crate::ppp::split(&data) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        match proto {
                            crate::ppp::PROTO_IPV4 => {
                                // Input boundary: refuse new IPv4 input once the
                                // session is no longer ready.
                                if !gate.network_ready() {
                                    break Ok(());
                                }
                                // Single classification path: Internal (already
                                // delivered), Dropped (invalid/unassigned/spoof/
                                // c2c-off), or a fully validated External dest.
                                // Only External may reach the NAT, only if the
                                // egress ACL also permits it and we are ready.
                                // PPP split above: use the raw IPv4 entry
                                // directly (no re-wrap/re-parse); both the PPP
                                // and raw entries share one IPv4
                                // validation/classification core. The exit
                                // processing (permissions/fallbacks/ICMP
                                // continue) is the shared dispatch_route_exit.
                                match dispatch_route_exit(
                                    router.route_ipv4(sid, payload),
                                    &router,
                                    sid,
                                    ip,
                                    &gate,
                                    &acl,
                                    &nat,
                                    &vxlan,
                                    icmp_timeout,
                                )
                                .await
                                {
                                    RouteExit::Continue => continue,
                                    RouteExit::Proceed => {}
                                }
                            }
                            crate::ppp::PROTO_LCP => {
                                let l = match crate::ppp::parse_lcp(payload) {
                                    Ok(l) => l,
                                    Err(_) => break Err("bad LCP frame after open".into()),
                                };
                                let code = l.code;
                                if code == crate::ppp::LcpCode::EchoRequest as u8 {
                                    // Echo data = Magic-Number(4) + Data
                                    // (RFC 1661 §5.8). Validate the 4-byte
                                    // Magic-Number; reply with OUR Magic-Number
                                    // and the original Data.
                                    if l.data.len() < 4 {
                                        continue; // malformed -> silently discard
                                    }
                                    let mut reply = mru.our_magic.to_be_bytes().to_vec();
                                    reply.extend_from_slice(&l.data[4..]);
                                    let reply = crate::ppp::build_lcp(
                                        crate::ppp::LcpCode::EchoReply as u8,
                                        l.id,
                                        &reply,
                                    )?;
                                    let frame = crate::sstp::build_data(&ppp(
                                        crate::ppp::PROTO_LCP,
                                        &reply,
                                    ))?;
                                    send_to_writer!(frame);
                                } else if code == crate::ppp::LcpCode::TerminateRequest as u8 {
                                    tracing::info!(session_id = sid, "received lcp terminate request");
                                    let ack = crate::ppp::build_lcp(
                                        crate::ppp::LcpCode::TerminateAck as u8,
                                        l.id,
                                        &[],
                                    )?;
                                    let frame = crate::sstp::build_data(&ppp(
                                        crate::ppp::PROTO_LCP,
                                        &ack,
                                    ))?;
                                    let _ = term_tx.try_send(frame);
                                    tracing::info!(session_id = sid, "sent lcp terminate ack");
                                    break Ok(());
                                } else {
                                    // Any other LCP frame after open is a
                                    // renegotiation attempt: fail-closed.
                                    break Err("unexpected LCP frame after open".into());
                                }
                            }
                            crate::ppp::PROTO_PAP => {
                                // Post-authentication PAP retransmit
                                // (RFC 1334 §2.2.1): same credentials get a
                                // fresh Ack under the new Identifier with no
                                // backend re-verification; changed credentials
                                // fail the session without changing identity.
                                match &pap_state {
                                    Some(state) => {
                                        match pap_post_auth_decision(&data, state) {
                                            Ok(PapPostAuth::Ack(pkt)) => {
                                                let frame = crate::sstp::build_data(&ppp(
                                                    crate::ppp::PROTO_PAP,
                                                    &pkt,
                                                ))?;
                                                send_to_writer!(frame);
                                            }
                                            Ok(PapPostAuth::Reject(nak)) => {
                                                let frame = crate::sstp::build_data(&ppp(
                                                    crate::ppp::PROTO_PAP,
                                                    &nak,
                                                ))?;
                                                send_to_writer!(frame);
                                                break Err(
                                                    "PAP credentials changed after authentication"
                                                        .into(),
                                                );
                                            }
                                            Ok(PapPostAuth::NotPap) => {
                                                break Err("unexpected PAP frame".into())
                                            }
                                            Err(e) => break Err(e),
                                        }
                                    }
                                    None => {
                                        break Err("unexpected PAP frame after open".into())
                                    }
                                }
                            }
                            crate::ppp::PROTO_CCP | crate::ppp::PROTO_IPV6CP => {
                                // Unsupported protocol: send a Protocol-Reject.
                                let mut pr = proto.to_be_bytes().to_vec();
                                pr.extend_from_slice(payload);
                                let rej = crate::ppp::build_lcp(
                                    crate::ppp::LcpCode::ProtocolReject as u8,
                                    0,
                                    &pr,
                                )?;
                                let frame = crate::sstp::build_data(&ppp(
                                    crate::ppp::PROTO_LCP,
                                    &rej,
                                ))?;
                                send_to_writer!(frame);
                            }
                            // CHAP/IPCP after open is unexpected: close.
                            _ => break Err("unexpected PPP protocol after open".into()),
                        }
                    }
                    Frame::Control(c) => {
                        // Validate the per-message attribute rules before
                        // acting (MS-SSTP §2.2). An invalid message aborts the
                        // call (fail-closed) with a Status Info attribute.
                        if let Err(_e) = crate::sstp::validate_message(&c) {
                            tracing::info!(
                                session_id = sid,
                                msg_type = c.msg_type as u16,
                                "invalid sstp control message, sending call abort"
                            );
                            let abort = crate::sstp::build_control(
                                MessageType::CallAbort,
                                &[crate::sstp::status_info_attribute(
                                    crate::sstp::ATTR_STATUS_NO_ERROR,
                                    crate::sstp::STATUS_ATTRIB_NOT_SUPPORTED_IN_MSG,
                                )],
                            )?;
                            let _ = term_tx.try_send(abort);
                            break Err("invalid sstp control message".into());
                        }
                        match c.msg_type {
                            MessageType::EchoRequest => {
                                tracing::info!(session_id = sid, "received sstp echo request");
                                let resp = crate::sstp::build_control(MessageType::EchoResponse, &[])?;
                                send_to_writer!(resp);
                                tracing::info!(session_id = sid, "sent sstp echo response");
                            }
                            MessageType::EchoResponse => {
                                // keepalive reply
                                tracing::info!(session_id = sid, "received sstp echo response");
                            }
                            MessageType::CallDisconnect => {
                                tracing::info!(session_id = sid, "received sstp call disconnect");
                                let ack = crate::sstp::build_control(
                                    MessageType::CallDisconnectAck,
                                    &[],
                                )?;
                                let _ = term_tx.try_send(ack);
                                tracing::info!(session_id = sid, "sent sstp call disconnect ack");
                                break Ok(());
                            }
                            MessageType::CallAbort => {
                                tracing::info!(session_id = sid, "received sstp call abort");
                                break Ok(());
                            }
                            // Unexpected control message in established state:
                            // abort the call (fail-closed).
                            _ => {
                                tracing::info!(
                                    session_id = sid,
                                    msg_type = c.msg_type as u16,
                                    "unexpected sstp control message, sending call abort"
                                );
                                let abort = crate::sstp::build_control(
                                    MessageType::CallAbort,
                                    &[crate::sstp::status_info_attribute(
                                        crate::sstp::ATTR_STATUS_NO_ERROR,
                                        crate::sstp::STATUS_UNACCEPTED_FRAME_RECEIVED,
                                    )],
                                )?;
                                let _ = term_tx.try_send(abort);
                                break Err("unexpected sstp control message".into());
                            }
                        }
                    }
                }
            }
        }
    };
    // ---- ordered teardown (bounded) ----
    // 1. Invalidate the gate FIRST: the writer discards any queued normal data
    //    from this point on, while a termination frame already queued is still
    //    sent. Then drop the data sender so the writer's data queue closes.
    gate.close(); // shared closing flag -> network_ready() == false for clones
    drop(out_tx);
    drop(ppp_rx);
    drop(reg); // 2. unregister: stop router delivery, drop router's PPP sender
    if let Some(up) = &vxlan {
        // VXLAN return flows die with the session, so an IP reused by a new
        // session can never inherit stale flow state.
        up.purge_session(sid);
    }
    if let Some(mut nat) = nat.take() {
        // 3. stop NAT: abort+reap runner, TCP/UDP children and OS sockets.
        // Returns false if some task could not be confirmed within the grace
        // period; never treat an unconfirmed reclamation as success.
        if !nat.shutdown(SESSION_TEARDOWN_GRACE).await {
            tracing::debug!("nat teardown did not confirm all tasks within grace");
        }
    }
    // 4. stop+reap the PPP writer (rx closes once all senders are gone). If the
    // writer already finished in the select loop, do not poll it again.
    if !writer_finished {
        let mut writer = writer;
        if tokio::time::timeout(SESSION_TEARDOWN_GRACE, &mut writer.0)
            .await
            .is_err()
        {
            writer.0.abort();
            // Bounded post-abort join: never wait indefinitely. An unconfirmed
            // reaping is logged, not treated as a clean shutdown.
            if tokio::time::timeout(WRITER_ABORT_JOIN_GRACE, &mut writer.0)
                .await
                .is_err()
            {
                tracing::debug!(
                    "ppp writer did not confirm reaping within {:?} after abort",
                    WRITER_ABORT_JOIN_GRACE
                );
            }
        }
    }
    // 5. release the virtual IP + session id (Reservation::drop).
    drop(reservation);
    // Session-end summary (no secrets): reason, lifetime, received-frame count and
    // idle time since the last received frame. Distinguishes an idle/keepalive
    // timeout (large last_rx_age_ms, few rx_frames) from an active-then-dropped
    // session (recent last_rx).
    let reason = match &res {
        Ok(()) => "closed".to_string(),
        Err(e) => e.clone(),
    };
    tracing::info!(
        session_id = sid,
        user = %user,
        ip = %ip,
        duration_ms = started.elapsed().as_millis() as u64,
        rx_frames = rx_count,
        last_rx_age_ms = last_rx.elapsed().as_millis() as u64,
        reason = %reason,
        "sstp session ended"
    );
    res
}

/// Write one fully-built SSTP frame with a finite deadline. A stalled write
/// (test-only) never completes, so the deadline fires and the caller ends the
/// session rather than blocking forever. A partial write followed by an error
/// returns `Err`; the writer then closes the connection and never concatenates
/// another frame onto the incomplete one.
async fn write_frame<W>(
    wh: &mut W,
    frame: &[u8],
    write_timeout: Duration,
    stall_writer: bool,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    if stall_writer {
        // Simulate a write that never completes: the finite deadline must fire.
        let _ = tokio::time::timeout(write_timeout, std::future::pending::<()>()).await;
        return Err("write timeout".into());
    }
    tokio::time::timeout(write_timeout, wh.write_all(frame))
        .await
        .map_err(|_| "write timeout".to_string())?
        .map_err(|e| format!("write: {e}"))?;
    tokio::time::timeout(write_timeout, wh.flush())
        .await
        .map_err(|_| "flush timeout".to_string())?
        .map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

/// The single PPP writer. Normal data and termination control frames arrive on
/// separate queues: termination frames have priority (biased select) and are
/// never blocked by a full normal-data queue. Once the session gate is no longer
/// ready, unsent normal data is discarded; a termination frame is always sent
/// and then the writer closes the connection (no further frames are written).
async fn writer_loop<W>(
    mut wh: W,
    mut data_rx: mpsc::Receiver<Vec<u8>>,
    mut term_rx: mpsc::Receiver<Vec<u8>>,
    gate: SessionGate,
    write_timeout: Duration,
    stall_writer: bool,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    let mut term_open = true;
    loop {
        tokio::select! {
            biased;
            frame = async { term_rx.recv().await }, if term_open => {
                match frame {
                    Some(f) => {
                        // Always send a termination frame (never gated), then end
                        // the session without writing any further frame.
                        write_frame(&mut wh, &f, write_timeout, stall_writer).await?;
                        return Ok(());
                    }
                    None => term_open = false,
                }
            }
            frame = data_rx.recv() => {
                match frame {
                    Some(f) => {
                        // Discard unsent normal data once the session is closed.
                        if !gate.network_ready() {
                            continue;
                        }
                        write_frame(&mut wh, &f, write_timeout, stall_writer).await?;
                    }
                    None => return Ok(()),
                }
            }
        }
    }
}

async fn read_frame_async<R: tokio::io::AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut Vec<u8>,
) -> Result<(Frame, usize), String> {
    loop {
        match parse_frame(buf) {
            Ok((f, n)) => return Ok((f, n)),
            Err(ParseError::Incomplete) => {
                if buf.len() > MAX_PACKET_LEN {
                    return Err("frame too large".into());
                }
                let mut tmp = [0u8; 4096];
                let n = r.read(&mut tmp).await.map_err(|e| format!("read: {e}"))?;
                if n == 0 {
                    return Err("eof".into());
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(e) => return Err(format!("bad frame: {e:?}")),
        }
    }
}

/// Read one data packet (PPP frame) from the stream.
async fn read_data(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    loop {
        match parse_frame(buf) {
            Ok((f, n)) => {
                if let Frame::Data(d) = f {
                    buf.drain(..n);
                    return Ok(d);
                }
                return Err("expected data packet".into());
            }
            Err(ParseError::Incomplete) => read_more(tls, buf, deadline).await?,
            Err(e) => return Err(format!("bad frame: {e:?}")),
        }
    }
}

/// Read data frames until one with the wanted PPP protocol (bounded).
///
/// An LCP Configure-Request received while waiting for another protocol is an
/// LCP renegotiation: fail closed so the data path is never opened with stale
/// LCP state (AGENTS.md §5.4, R08c-1b).
async fn read_proto(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    want: u16,
) -> Result<Vec<u8>, String> {
    let mut tries = 0;
    loop {
        tries += 1;
        if tries > 16 {
            return Err("too many frames waiting for protocol".into());
        }
        let d = read_data(tls, buf, deadline).await?;
        let (proto, payload) = crate::ppp::split(&d)?;
        if proto == want {
            return Ok(d);
        }
        if proto == crate::ppp::PROTO_LCP {
            if let Ok(l) = crate::ppp::parse_lcp(payload) {
                if l.code == crate::ppp::LcpCode::ConfigureRequest as u8 {
                    return Err("LCP renegotiation during PPP phase".into());
                }
            }
        }
        // ignore unrelated control frames (e.g., LCP Ack)
    }
}

async fn write_data(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    ppp: &[u8],
) -> Result<(), String> {
    let pkt = crate::sstp::build_data(ppp)?;
    write_all_timeout(tls, &pkt).await
}

/// Write all bytes and flush, each bounded by [`WRITE_TIMEOUT`]. Used for every
/// handshake/session write so a stalled peer cannot block teardown.
async fn write_all_timeout(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    bytes: &[u8],
) -> Result<(), String> {
    timeout_at(Instant::now() + WRITE_TIMEOUT, tls.write_all(bytes))
        .await
        .map_err(|_| "write timeout".to_string())?
        .map_err(|e| format!("write: {e}"))?;
    timeout_at(Instant::now() + WRITE_TIMEOUT, tls.flush())
        .await
        .map_err(|_| "flush timeout".to_string())?
        .map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

fn ppp(proto: u16, payload: &[u8]) -> Vec<u8> {
    // Delegate to the canonical PPP frame builder (ppp::build_frame) so the
    // boundary between payload and PPP frame form has a single definition.
    crate::ppp::build_frame(proto, payload)
}

/// The per-session LCP values negotiated during LCP (AGENTS.md §5.3/§6.2).
///
/// - `local_recv_mru`: the largest IPv4 packet the **server** can receive.
/// - `peer_recv_mru`: the largest IPv4 packet the **client** can receive.
/// - `our_magic` / `peer_magic`: the LCP Magic-Numbers (RFC 1661 §6.4),
///   retained after negotiation so LCP Echo-Reply can set our Magic-Number.
///
/// Both MRUs are capped to [`crate::router::SSTP_MAX_IPV4`].
#[derive(Debug, Clone, Copy)]
struct MruSet {
    local_recv_mru: usize,
    peer_recv_mru: usize,
    our_magic: u32,
    #[allow(dead_code)]
    peer_magic: Option<u32>,
}

/// RFC 1661 default MRU when the peer does not advertise one.
const DEFAULT_PEER_MRU: usize = 1500;

/// Build the legitimate session gate for a completed SSTP session from the
/// live reservation. The PPP conditions are the ones already established by
/// [`ppp_negotiate`] (authentication, Crypto Binding, LCP and IPCP are all
/// opened). Binds the reservation identity (session id, generation and the
/// same alive-flag allocation) so the managed active-TCP endpoint cannot pair
/// this gate with a different reservation. Existing ready conditions and the
/// public gate API are unchanged.
fn gate_for_reservation(
    reservation: &crate::session::Reservation,
    closing: Arc<AtomicBool>,
) -> SessionGate {
    SessionGate::new()
        .with_authenticated()
        .with_crypto_binding_verified()
        .with_lcp_opened()
        .with_ipcp_opened()
        .with_unique_ip_reserved(reservation.alive_flag())
        .with_reservation_identity(reservation.session_id(), reservation.generation())
        .with_closing(closing)
}

/// LCP + MS-CHAPv2 + Call Connected (Crypto Binding) + IPCP.
/// Returns the (fully-gated) session gate, the reservation, and the negotiated
/// per-session MRU set.
#[allow(clippy::too_many_arguments)]
async fn ppp_negotiate(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    users: &UsersFile,
    cfg: &ResolvedConfig,
    gen: &TlsGeneration,
    nonce: &[u8; 32],
    reg: &Arc<crate::session::SessionRegistry>,
    closing: Arc<AtomicBool>,
    limiter: &Arc<crate::auth_limit::AuthLimiter>,
    hash_sem: &Arc<Semaphore>,
    sasl_client: Option<&Arc<crate::saslauthd::SaslauthdClient>>,
) -> Result<
    (
        crate::session::SessionGate,
        crate::session::Reservation,
        MruSet,
        Option<PapReuseState>,
    ),
    String,
> {
    use crate::ppp as p;

    // ---- LCP: full bidirectional Configure negotiation (RFC 1661) ----
    // The server advertises its receive MRU (capped to the SSTP frame capacity),
    // an Authentication-Protocol of MS-CHAPv2, and a random Magic Number. The
    // peer's options are validated: unsupported options are Rejected, a
    // non-MS-CHAPv2 auth protocol is Nak'd, and only a fully acceptable
    // Configure-Request is Ack'd. Our own Configure-Request must be Ack'd with
    // the exact options we sent before LCP is considered open both ways.
    let local_recv_mru = cfg.raw.network.mru.min(crate::router::SSTP_MAX_IPV4);
    // PPP Restart timer / Max-Configure (RFC 1661 §4.6), bounded by config.
    let restart = Duration::from_secs(cfg.raw.limits.lcp_restart_interval_sec.max(1));
    let max_configure = cfg.raw.limits.max_configure_retries.max(1);
    let lcp = lcp_negotiate(
        tls,
        buf,
        deadline,
        local_recv_mru,
        restart,
        max_configure,
        cfg.auth_mode.lcp_auth_protocol(),
    )
    .await?;
    tracing::info!("ppp lcp opened");
    let mru = MruSet {
        local_recv_mru: lcp.local_recv_mru,
        peer_recv_mru: lcp.peer_recv_mru,
        our_magic: lcp.our_magic,
        peer_magic: lcp.peer_magic,
    };

    // Authentication: exactly one mode, selected by server configuration
    // only (AGENTS.md §15.1). No fallback between modes.
    let (username, hlak, fixed_ip, pap_state) = match cfg.auth_mode {
        crate::config::AuthMode::Mschapv2 => {
            // ---- MS-CHAPv2 ----
            let server_challenge = crate::auth::random_bytes::<16>();
            let mut chap = vec![p::CHAP_CHALLENGE, 2, 0, 0, server_challenge.len() as u8];
            chap.extend_from_slice(&server_challenge);
            let clen = chap.len() as u16;
            chap[2..4].copy_from_slice(&clen.to_be_bytes());
            // CHAP is a PPP frame with protocol 0xC223.
            let chap_frame = {
                let mut f = p::PROTO_CHAP.to_be_bytes().to_vec();
                f.extend_from_slice(&chap);
                f
            };
            write_data(tls, &chap_frame).await?;

            let resp = read_proto(tls, buf, deadline, p::PROTO_CHAP).await?;
            let (_proto, payload) = p::split(&resp)?;
            let cr = match p::parse_chap(payload)? {
                p::Chap::ChallengeResponse(c) => c,
                _ => return Err("expected CHAP response".into()),
            };
            if cr.code != p::CHAP_RESPONSE || cr.value.len() != 49 {
                return Err("bad CHAP response".into());
            }
            if cr.id != 2 {
                return Err("CHAP identifier mismatch".into());
            }
            let username = String::from_utf8(cr.name.clone())
                .map_err(|_| "invalid username encoding".to_string())?;
            // Reserve an attempt slot (per-user + global). If locked out or the limits
            // are reached, send a CHAP Failure (E=691, no retry) and fail closed. This
            // is independent of the source IP (works behind an SNI proxy).
            let guard = match limiter.try_begin(&username) {
                Some(g) => g,
                None => {
                    let fail = p::build_chap_failure(cr.id, 691, false, &server_challenge, "");
                    let mut ff = p::PROTO_CHAP.to_be_bytes().to_vec();
                    ff.extend_from_slice(&fail);
                    write_data(tls, &ff).await?;
                    return Err("authentication locked".into());
                }
            };
            // Verify the user. Unknown/disabled users run the SAME MD4/DES work with a
            // dummy hash so the response time does not reveal whether the user exists
            // (timing side-channel suppression, best effort).
            let known = matches!(users.users.get(&username), Some(u) if crate::users::UsersFile::sstp_authorized(u));
            let nt_hash = users
                .users
                .get(&username)
                .filter(|u| crate::users::UsersFile::sstp_authorized(u))
                .and_then(|u| u.nt_hash.as_deref())
                .and_then(|h| crate::auth::parse_nt_hash(h).ok())
                .unwrap_or([0u8; 16]);
            let peer_challenge: [u8; 16] = cr.value[0..16].try_into().unwrap();
            let mut nt_response = [0u8; 24];
            nt_response.copy_from_slice(&cr.value[24..48]);
            let challenge =
                crate::mschapv2::challenge_hash(&peer_challenge, &server_challenge, &username);
            // ALWAYS run the crypto (no short-circuit) so unknown/disabled users take
            // the same time as a wrong password.
            let crypto_ok = crate::mschapv2::verify_nt_response(&nt_hash, &challenge, &nt_response);
            let verified = known && crypto_ok;
            if !verified {
                guard.failure();
                // Uniform MS-CHAPv2 Failure (E=691, retry allowed) for wrong password or
                // unknown user; do not reveal which.
                let fail = p::build_chap_failure(cr.id, 691, true, &server_challenge, "");
                let mut ff = p::PROTO_CHAP.to_be_bytes().to_vec();
                ff.extend_from_slice(&fail);
                write_data(tls, &ff).await?;
                return Err("authentication failed".into());
            }
            guard.success();
            tracing::info!(user = %username, "ppp authentication complete (ms-chapv2)");
            let user = users
                .users
                .get(&username)
                .ok_or_else(|| "unknown user".to_string())?;
            let nt_hash = crate::auth::parse_nt_hash(
                user.nt_hash
                    .as_deref()
                    .ok_or("nt_hash missing in mschapv2 mode")?,
            )?;
            let peer_challenge: [u8; 16] = cr.value[0..16].try_into().unwrap();
            let mut nt_response = [0u8; 24];
            nt_response.copy_from_slice(&cr.value[24..48]);
            let auth = crate::mschapv2::generate_authenticator_response_from_hash(
                &nt_hash,
                &nt_response,
                &peer_challenge,
                &server_challenge,
                &username,
            );
            let success = p::build_chap_success(cr.id, &auth, "");
            let mut success_frame = p::PROTO_CHAP.to_be_bytes().to_vec();
            success_frame.extend_from_slice(&success);
            write_data(tls, &success_frame).await?;

            let pwhashhash = crate::auth::nt_password_hash_hash(&nt_hash);
            let master = crate::mppe::master_key(&pwhashhash, &nt_response);
            let hlak = crate::mppe::server_hlak(&master)?;
            let fixed_ip = user
                .ip
                .as_ref()
                .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok());
            (username, hlak, fixed_ip, None)
        }
        pap_mode => {
            let (u, h, f, s) = pap_authenticate(
                tls,
                buf,
                deadline,
                users,
                cfg,
                limiter,
                hash_sem,
                sasl_client,
                pap_mode,
            )
            .await?;
            (u, h, f, Some(s))
        }
    };

    // ---- Call Connected (Crypto Binding) ----
    let (cc, cc_raw) = read_control_with_pap(tls, buf, deadline, pap_state.as_ref()).await?;
    if cc.msg_type != MessageType::CallConnected {
        return Err("expected Call Connected".into());
    }
    // Full per-message attribute validation (MS-SSTP §2.2.11): exactly one
    // Crypto Binding of 100 bytes, no duplicates/unknown attributes.
    validate_message(&cc)?;
    let cb = cc
        .attributes
        .iter()
        .find(|a| a.id == ATTR_CRYPTO_BINDING)
        .ok_or("missing crypto binding")?;
    if cc_raw.len() != 112 {
        return Err(format!(
            "Call Connected must be 112 bytes, got {}",
            cc_raw.len()
        ));
    }
    let v = &cb.value;
    if v.len() != 100 {
        return Err(format!(
            "crypto binding value must be 100 bytes, got {}",
            v.len()
        ));
    }
    if u32::from_be_bytes([v[0], v[1], v[2], v[3]]) != 2 {
        return Err("only SHA256 crypto binding supported".into());
    }
    if &v[4..36] != nonce {
        return Err("nonce mismatch".into());
    }
    let cert_hash = &v[36..68];
    let expected_cert = crate::tls::sha256(&gen.leaf_der);
    if cert_hash != expected_cert {
        return Err("certificate hash mismatch".into());
    }
    let mac = &v[68..100];
    // Use the ACTUAL received wire bytes (zero MAC field), not a re-serialization.
    let msg = zero_mac_112(&cc_raw)?;
    if !crate::crypto_binding::verify_compound_mac_sha256(&hlak, &msg, mac.try_into().unwrap()) {
        return Err("compound mac mismatch".into());
    }
    tracing::info!("crypto binding verified");

    // ---- reserve IP (RAII) ----
    let fixed = fixed_ip;
    let reservation = reg.reserve(&username, fixed)?;
    let assigned = reservation.ip();

    // ---- IPCP: both-side Configure, finite retries, absolute deadline ----
    // Server Configure-Request carries only the server IP-Address; DNS is
    // provided via Configure-Nak when the peer requests it (RFC 1877).
    let mut dns_opts: Vec<(u8, Vec<u8>)> = Vec::new();
    for (i, d) in cfg.raw.network.dns.iter().take(2).enumerate() {
        if let Ok(ip) = d.parse::<std::net::Ipv4Addr>() {
            let t = if i == 0 {
                p::IPCP_OPT_PRIMARY_DNS
            } else {
                p::IPCP_OPT_SECONDARY_DNS
            };
            dns_opts.push((t, ip.octets().to_vec()));
        }
    }
    ipcp_negotiate(
        tls,
        buf,
        deadline,
        assigned,
        cfg.server_ip,
        &dns_opts,
        restart,
        max_configure,
        pap_state.as_ref(),
    )
    .await?;
    // IPCP is Opened only now (both sides acknowledged).
    tracing::info!(
        session_id = reservation.session_id(),
        user = %username,
        ip = %assigned,
        "ipcp opened, virtual ip assigned"
    );

    let gate = gate_for_reservation(&reservation, closing);
    Ok((gate, reservation, mru, pap_state))
}

/// Result of LCP negotiation.
struct LcpNegotiated {
    /// Largest IPv4 packet the peer can receive (its advertised MRU, capped).
    peer_recv_mru: usize,
    /// The peer's Magic Number, if it advertised one (retained post-open).
    #[allow(dead_code)]
    peer_magic: Option<u32>,
    /// Our own confirmed Magic Number (0 if the option was rejected/removed).
    our_magic: u32,
    /// Our own confirmed receive MRU (the Ack'd value; RFC default 1500).
    local_recv_mru: usize,
}

/// Session-scoped PAP retransmit state (AGENTS.md §15.1.1, reworked per
/// reviewer A3): identifies a retransmitted exchange by a keyed MAC of the
/// credentials only, because RFC 1334 retransmits carry a *new* Identifier.
/// The key and MAC are zeroized on drop (RAII).
pub struct PapReuseState {
    key: zeroize::Zeroizing<[u8; 32]>,
    mac: zeroize::Zeroizing<[u8; 32]>,
}

/// HMAC-SHA256 over (username || 0x00 || password) under the session key.
fn pap_cred_mac(key: &[u8; 32], username: &[u8], password: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key");
    m.update(username);
    m.update(&[0]);
    m.update(password);
    let mut out = [0u8; 32];
    out.copy_from_slice(&m.finalize().into_bytes());
    out
}

async fn pap_send_frame(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    packet: Vec<u8>,
) -> Result<(), String> {
    let mut frame = crate::ppp::PROTO_PAP.to_be_bytes().to_vec();
    frame.extend_from_slice(&packet);
    write_data(tls, &frame).await
}

/// PAP authentication loop (AGENTS.md §15.1.1, RFC 1334). On success the
/// HLAK is 32 zero octets per MS-SSTP (PAP produces no PPP authentication
/// key); Crypto Binding verification downstream is unchanged.
///
/// Retransmits: the same credentials under any Identifier reuse the first
/// backend result (identified by a session-keyed credential MAC), so an
/// OTP-consuming backend is never invoked twice for one exchange. After a
/// Nak the peer may retry with a new Identifier or terminate; we keep the
/// exchange open subject to the attempt limiter and the handshake deadline
/// (RFC 1661 permits the authenticator to terminate after Nak, but bounded
/// retries are the interoperable choice). The returned reuse state lets
/// the Call Connected / IPCP phases re-Ack in-flight retransmits without
/// re-verifying.
#[allow(clippy::too_many_arguments)]
async fn pap_authenticate(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    users: &UsersFile,
    cfg: &ResolvedConfig,
    limiter: &Arc<crate::auth_limit::AuthLimiter>,
    hash_sem: &Arc<Semaphore>,
    sasl_client: Option<&Arc<crate::saslauthd::SaslauthdClient>>,
    mode: crate::config::AuthMode,
) -> Result<(String, [u8; 32], Option<std::net::Ipv4Addr>, PapReuseState), String> {
    use crate::ppp as p;
    use subtle::ConstantTimeEq;

    let key = zeroize::Zeroizing::new(crate::auth::random_bytes::<32>());
    // (credential MAC, result) of the most recent verified exchange.
    let mut reuse: Option<(zeroize::Zeroizing<[u8; 32]>, bool)> = None;

    loop {
        let mut resp = zeroize::Zeroizing::new(read_proto(tls, buf, deadline, p::PROTO_PAP).await?);
        let (_proto, payload) = p::split(&resp)?;
        let mut req = match p::parse_pap(payload) {
            Ok(p::PapMessage::Request(r)) => r,
            Ok(_) => {
                zeroize::Zeroize::zeroize(&mut *resp);
                return Err("expected PAP Authenticate-Request".into());
            }
            Err(e) => {
                zeroize::Zeroize::zeroize(&mut *resp);
                return Err(e);
            }
        };
        zeroize::Zeroize::zeroize(&mut *resp);
        let username = match String::from_utf8(req.username.clone()) {
            Ok(u) => u,
            Err(_) => {
                pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                zeroize::Zeroize::zeroize(&mut *req.password);
                continue;
            }
        };
        // Retransmit identification comes first: same credentials (any
        // Identifier) reuse the recorded result without touching the
        // limiter or any backend (no OTP double-spend).
        let mac = pap_cred_mac(&key, username.as_bytes(), &req.password);
        if let Some((rmac, rok)) = &reuse {
            if bool::from(rmac.ct_eq(&mac)) {
                let ok = *rok;
                zeroize::Zeroize::zeroize(&mut *req.password);
                if ok {
                    pap_send_frame(tls, p::build_pap_ack(req.id)).await?;
                    let fixed = pap_fixed_ip(users, &username);
                    return Ok((
                        username,
                        [0u8; 32],
                        fixed,
                        PapReuseState {
                            key,
                            mac: zeroize::Zeroizing::new(mac),
                        },
                    ));
                }
                pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                continue;
            }
        }
        // Limiter reservation precedes any backend/KDF/IPC work.
        let guard = match limiter.try_begin(&username) {
            Some(g) => g,
            None => {
                pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                zeroize::Zeroize::zeroize(&mut *req.password);
                return Err("authentication locked".into());
            }
        };
        if crate::auth::validate_pap_password(&req.password).is_err() {
            guard.failure();
            reuse = Some((zeroize::Zeroizing::new(mac), false));
            pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
            zeroize::Zeroize::zeroize(&mut *req.password);
            continue;
        }
        let local_entry = users.users.get(&username);
        let local_user = local_entry.filter(|u| crate::users::UsersFile::sstp_authorized(u));
        let ok: bool = match mode {
            crate::config::AuthMode::PapArgon2id => {
                let known = local_user.is_some();
                let phc = local_user
                    .and_then(|u| u.password_hash.clone())
                    .unwrap_or_else(|| crate::auth::DUMMY_ARGON2ID_PHC.to_string());
                // Bounded parallelism, no queue: reject when saturated.
                let permit = match hash_sem.clone().try_acquire_owned() {
                    Ok(p) => p,
                    Err(_) => {
                        pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                        zeroize::Zeroize::zeroize(&mut *req.password);
                        continue;
                    }
                };
                let mut pw = zeroize::Zeroizing::new(std::mem::take(&mut *req.password));
                let task = tokio::task::spawn_blocking(move || {
                    // Permit is held until the KDF actually finishes, even
                    // if the session task has already gone away.
                    let _permit = permit;
                    let r = crate::auth::verify_password_argon2id(&pw, &phc);
                    zeroize::Zeroize::zeroize(&mut *pw);
                    r
                });
                match timeout_at(deadline, task).await {
                    Ok(Ok(r)) => known && r,
                    _ => {
                        pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                        return Err("pap verification timeout".into());
                    }
                }
            }
            crate::config::AuthMode::PapDebugPlaintext => {
                // Reachable only in a gated debug build (config load enforces
                // feature + debug_assertions); still fail closed otherwise.
                if !cfg!(all(feature = "insecure-debug-pap", debug_assertions)) {
                    false
                } else {
                    match local_user.and_then(|u| u.password_plaintext.as_ref()) {
                        Some(stored) => {
                            stored.len() == req.password.len()
                                && bool::from(stored.as_bytes().ct_eq(req.password.as_slice()))
                        }
                        None => false,
                    }
                }
            }
            crate::config::AuthMode::PapSaslauthd => {
                // A locally registered-but-disabled user is always refused,
                // even if the backend would accept the credentials (A2).
                // backend_authorized may admit *unregistered* users only
                // under the canonical lowercase external ID shape.
                let admission = cfg
                    .saslauthd
                    .as_ref()
                    .map(|s| s.admission)
                    .unwrap_or(crate::config::SaslAdmission::LocalAllowlist);
                let allowed = crate::saslauthd::admission_allowed(
                    admission,
                    local_entry.is_some(),
                    local_user.is_some(),
                    &username,
                );
                if !allowed {
                    false
                } else {
                    match sasl_client {
                        Some(client) => {
                            match timeout_at(
                                deadline,
                                client.authenticate(&username, &req.password),
                            )
                            .await
                            {
                                Ok(Ok(r)) => r,
                                // Transport/unknown-state backend errors are
                                // fail-closed: Nak and terminate this
                                // exchange instead of inviting a credential
                                // resend that could double-spend an OTP (B3).
                                // Same-credential retransmits still reuse the
                                // recorded result via the MAC cache above.
                                Ok(Err(e)) => {
                                    tracing::debug!(error = %e, "pap saslauthd backend error");
                                    pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                                    zeroize::Zeroize::zeroize(&mut *req.password);
                                    return Err("saslauthd backend error".into());
                                }
                                Err(()) => {
                                    pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
                                    zeroize::Zeroize::zeroize(&mut *req.password);
                                    return Err("pap authentication timeout".into());
                                }
                            }
                        }
                        None => false,
                    }
                }
            }
            crate::config::AuthMode::Mschapv2 => false,
        };
        reuse = Some((zeroize::Zeroizing::new(mac), ok));
        zeroize::Zeroize::zeroize(&mut *req.password);
        if ok {
            guard.success();
            tracing::info!(user = %username, "ppp authentication complete (pap)");
            pap_send_frame(tls, p::build_pap_ack(req.id)).await?;
            let fixed = pap_fixed_ip(users, &username);
            return Ok((
                username,
                [0u8; 32],
                fixed,
                PapReuseState {
                    key,
                    mac: zeroize::Zeroizing::new(mac),
                },
            ));
        }
        guard.failure();
        pap_send_frame(tls, p::build_pap_nak(req.id)).await?;
    }
}

/// Decision for a post-authentication PAP frame (pure, transport-free):
/// re-Ack the same credentials under the new Identifier (never re-verify),
/// or reject changed credentials.
enum PapPostAuth {
    NotPap,
    Ack(Vec<u8>),
    Reject(Vec<u8>),
}

/// Classify a PPP frame (protocol field included, SSTP header already
/// stripped by the caller) arriving after PAP authentication succeeded.
fn pap_post_auth_decision(frame: &[u8], state: &PapReuseState) -> Result<PapPostAuth, String> {
    use crate::ppp as p;
    use subtle::ConstantTimeEq;
    let frame_buf = zeroize::Zeroizing::new(frame.to_vec());
    let (proto, payload) = p::split(&frame_buf)?;
    if proto != p::PROTO_PAP {
        return Ok(PapPostAuth::NotPap);
    }
    let mut req = match p::parse_pap(payload)? {
        p::PapMessage::Request(r) => r,
        _ => return Err("unexpected PAP packet after authentication".into()),
    };
    let mac = pap_cred_mac(&state.key, &req.username, &req.password);
    zeroize::Zeroize::zeroize(&mut *req.password);
    if bool::from(state.mac.ct_eq(&mac)) {
        Ok(PapPostAuth::Ack(p::build_pap_ack(req.id)))
    } else {
        Ok(PapPostAuth::Reject(p::build_pap_nak(req.id)))
    }
}

/// Handle a stray PAP retransmit during negotiation phases where the TLS
/// stream is still directly owned (Call Connected / IPCP). Returns
/// Ok(true) when handled, Ok(false) when the frame was not PAP.
async fn pap_handle_retransmit(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    frame: &[u8],
    state: &PapReuseState,
) -> Result<bool, String> {
    match pap_post_auth_decision(frame, state)? {
        PapPostAuth::NotPap => Ok(false),
        PapPostAuth::Ack(packet) => {
            pap_send_frame(tls, packet).await?;
            Ok(true)
        }
        PapPostAuth::Reject(nak) => {
            let _ = pap_send_frame(tls, nak).await;
            Err("PAP credentials changed after authentication".into())
        }
    }
}

/// Like [`read_control`], but transparently re-Acks PAP retransmits of the
/// authenticated exchange instead of failing the session (A3).
async fn read_control_with_pap(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    pap_state: Option<&PapReuseState>,
) -> Result<(ControlPacket, Vec<u8>), String> {
    loop {
        match parse_frame(buf) {
            Ok((f, n)) => {
                match f {
                    Frame::Control(c) => {
                        let raw = buf[..n].to_vec();
                        buf.drain(..n);
                        return Ok((c, raw));
                    }
                    Frame::Data(d) => {
                        // d is the PPP frame with the SSTP header stripped
                        // by parse_frame -- exactly what the PAP parser wants.
                        buf.drain(..n);
                        match pap_state {
                            Some(state) => {
                                if pap_handle_retransmit(tls, &d, state).await? {
                                    continue;
                                }
                                return Err("expected control packet".into());
                            }
                            None => return Err("expected control packet".into()),
                        }
                    }
                }
            }
            Err(ParseError::Incomplete) => read_more(tls, buf, deadline).await?,
            Err(e) => return Err(format!("bad frame: {e:?}")),
        }
    }
}

fn pap_fixed_ip(users: &UsersFile, username: &str) -> Option<std::net::Ipv4Addr> {
    users
        .users
        .get(username)
        .and_then(|u| u.ip.as_ref())
        .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
}

/// Our initial LCP Configure-Request option pairs for the given Magic-Number.
fn lcp_opt_pairs(mru: usize, magic: u32, auth_protocol: &[u8]) -> Vec<(u8, Vec<u8>)> {
    use crate::ppp as p;
    vec![
        (p::LCP_OPT_MRU, (mru as u16).to_be_bytes().to_vec()),
        (p::LCP_OPT_AUTH_PROTOCOL, auth_protocol.to_vec()),
        (p::LCP_OPT_MAGIC_NUMBER, magic.to_be_bytes().to_vec()),
    ]
}

/// Set (replace or append) an option value in a proposed option list.
fn opt_set(opts: &mut Vec<(u8, Vec<u8>)>, t: u8, v: Vec<u8>) {
    if let Some(e) = opts.iter_mut().find(|(ot, _)| *ot == t) {
        e.1 = v;
    } else {
        opts.push((t, v));
    }
}

/// Remove an option type from a proposed option list (never resurrected).
fn opt_remove(opts: &mut Vec<(u8, Vec<u8>)>, t: u8) {
    opts.retain(|(ot, _)| *ot != t);
}

/// Send an LCP Configure-Request.
async fn lcp_send_config_req(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    id: u8,
    opts: &[u8],
) -> Result<(), String> {
    use crate::ppp as p;
    write_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, id, opts)?,
        ),
    )
    .await
}

/// LCP bidirectional Configure negotiation (RFC 1661 §5, §6.4).
///
/// Maintains three distinct option sets: the initial defaults, the currently
/// proposed options (mutated on Nak/Reject and never resurrecting a rejected
/// option), and the confirmed set (the proposed set once Ack'd). The peer's
/// options are validated independently: a bad Configure-Request is Nak'd or
/// Rejected and the peer's opened state is invalidated; only a fully acceptable
/// one is Ack'd and confirms the peer's opened state. A Magic-Number collision
/// is answered with a Configure-Nak carrying a new, different Magic-Number
/// (§6.4). Our own direction opens only on an Ack of the exact options and
/// Identifier we last sent; a Nak/Reject invalidates our opened state, updates
/// the proposed options and retransmits with a new Identifier. Terminate is
/// Terminate-Ack'd and fails; Echo before Open is discarded (§5.8);
/// Code-Reject/Protocol-Reject fail; an unsupported network protocol
/// (CCP/IPv6CP) is Protocol-Rejected; an unanswered request is retransmitted on
/// the Restart timer up to Max-Configure times, then the negotiation fails.
#[allow(clippy::too_many_arguments)]
async fn lcp_negotiate(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    local_recv_mru: usize,
    restart_interval: Duration,
    max_configure: u8,
    auth_protocol: &[u8],
) -> Result<LcpNegotiated, String> {
    use crate::ppp as p;

    // Our Magic-Number: a random nonzero 32-bit value (loop detection aid).
    let mut our_magic = loop {
        let v = u32::from_be_bytes(crate::auth::random_bytes::<4>());
        if v != 0 {
            break v;
        }
    };
    let mut our_id = 1u8;
    // Currently proposed options (persistent; mutated on Nak/Reject).
    let mut our_opts = lcp_opt_pairs(local_recv_mru, our_magic, auth_protocol);
    lcp_send_config_req(tls, our_id, &p::build_options(&our_opts)?).await?;

    let mut server_confirmed = false; // our proposed options Ack'd
    let mut client_confirmed = false; // we Ack'd a good peer Configure-Request
    let mut peer_recv_mru = DEFAULT_PEER_MRU;
    let mut peer_magic: Option<u32> = None;
    let mut retries = 0u8;
    let mut restart = Instant::now() + restart_interval;

    while !(server_confirmed && client_confirmed) {
        // Wait for a frame, bounded by the Restart timer.
        let d = match timeout_at(restart, read_data(tls, buf, deadline)).await {
            Err(()) => {
                // Restart timer expired: retransmit our Configure-Request.
                retries += 1;
                if retries > max_configure {
                    return Err("LCP restart timer expired".into());
                }
                lcp_send_config_req(tls, our_id, &p::build_options(&our_opts)?).await?;
                restart = Instant::now() + restart_interval;
                continue;
            }
            Ok(Err(e)) => return Err(e),
            Ok(Ok(d)) => d,
        };
        let (proto, payload) = p::split(&d)?;
        if proto != p::PROTO_LCP {
            // Unsupported network protocol during LCP: Protocol-Reject it.
            if proto == p::PROTO_CCP || proto == p::PROTO_IPV6CP {
                let mut pr = proto.to_be_bytes().to_vec();
                pr.extend_from_slice(payload);
                write_data(
                    tls,
                    &ppp(
                        p::PROTO_LCP,
                        &p::build_lcp(p::LcpCode::ProtocolReject as u8, 0, &pr)?,
                    ),
                )
                .await?;
            }
            continue;
        }
        let l = p::parse_lcp(payload)?;
        match l.code {
            c if c == p::LcpCode::ConfigureRequest as u8 => {
                let copts = p::parse_options(&l.data)?;
                // Magic-Number collision / loop detection (§6.4): if the peer's
                // Magic-Number equals the one we last proposed, the link may be
                // looped back. Reply with a Configure-Nak carrying a new,
                // different Magic-Number, update our proposed options, and
                // invalidate our opened state. Do not send a new
                // Configure-Request yet (§6.4).
                let mut collision = false;
                for (t, v) in &copts {
                    if *t == p::LCP_OPT_MAGIC_NUMBER && v.len() == 4 {
                        let m = u32::from_be_bytes([v[0], v[1], v[2], v[3]]);
                        if m == our_magic {
                            collision = true;
                        }
                    }
                }
                if collision {
                    our_magic = loop {
                        let v = u32::from_be_bytes(crate::auth::random_bytes::<4>());
                        if v != 0 && v != our_magic {
                            break v;
                        }
                    };
                    opt_set(
                        &mut our_opts,
                        p::LCP_OPT_MAGIC_NUMBER,
                        our_magic.to_be_bytes().to_vec(),
                    );
                    server_confirmed = false;
                    let nak_opts = p::build_options(&[(
                        p::LCP_OPT_MAGIC_NUMBER,
                        our_magic.to_be_bytes().to_vec(),
                    )])?;
                    write_data(
                        tls,
                        &ppp(
                            p::PROTO_LCP,
                            &p::build_lcp(p::LcpCode::ConfigureNak as u8, l.id, &nak_opts)?,
                        ),
                    )
                    .await?;
                    continue;
                }
                let mut nak: Vec<(u8, Vec<u8>)> = Vec::new();
                let mut reject: Vec<(u8, Vec<u8>)> = Vec::new();
                let mut mru_val: Option<usize> = None;
                let mut seen_mru = false;
                for (t, v) in &copts {
                    match *t {
                        p::LCP_OPT_MRU => {
                            if seen_mru || v.len() != 2 {
                                reject.push((*t, v.clone()));
                            } else {
                                seen_mru = true;
                                let m = u16::from_be_bytes([v[0], v[1]]) as usize;
                                if m == 0 {
                                    nak.push((
                                        p::LCP_OPT_MRU,
                                        (DEFAULT_PEER_MRU as u16).to_be_bytes().to_vec(),
                                    ));
                                } else {
                                    mru_val = Some(m);
                                }
                            }
                        }
                        p::LCP_OPT_AUTH_PROTOCOL => {
                            if v.as_slice() != auth_protocol {
                                nak.push((p::LCP_OPT_AUTH_PROTOCOL, auth_protocol.to_vec()));
                            }
                        }
                        p::LCP_OPT_MAGIC_NUMBER => {
                            if v.len() == 4 {
                                peer_magic = Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]));
                            } else {
                                reject.push((*t, v.clone()));
                            }
                        }
                        _ => reject.push((*t, v.clone())),
                    }
                }
                if !nak.is_empty() {
                    write_data(
                        tls,
                        &ppp(
                            p::PROTO_LCP,
                            &p::build_lcp(
                                p::LcpCode::ConfigureNak as u8,
                                l.id,
                                &p::build_options(&nak)?,
                            )?,
                        ),
                    )
                    .await?;
                    client_confirmed = false; // bad request invalidates peer state
                } else if !reject.is_empty() {
                    write_data(
                        tls,
                        &ppp(
                            p::PROTO_LCP,
                            &p::build_lcp(
                                p::LcpCode::ConfigureReject as u8,
                                l.id,
                                &p::build_options(&reject)?,
                            )?,
                        ),
                    )
                    .await?;
                    client_confirmed = false; // bad request invalidates peer state
                } else {
                    peer_recv_mru = mru_val
                        .unwrap_or(DEFAULT_PEER_MRU)
                        .min(crate::router::SSTP_MAX_IPV4);
                    write_data(
                        tls,
                        &ppp(
                            p::PROTO_LCP,
                            &p::build_lcp(p::LcpCode::ConfigureAck as u8, l.id, &l.data)?,
                        ),
                    )
                    .await?;
                    client_confirmed = true;
                }
            }
            c if c == p::LcpCode::ConfigureAck as u8 => {
                // Only an Ack of the exact options and Identifier we last sent
                // confirms our direction; stale Acks are ignored.
                if l.id == our_id && l.data == p::build_options(&our_opts)? {
                    server_confirmed = true;
                }
            }
            c if c == p::LcpCode::ConfigureNak as u8 || c == p::LcpCode::ConfigureReject as u8 => {
                if l.id != our_id {
                    continue; // stale Nak/Reject
                }
                let ropts = p::parse_options(&l.data)?;
                // A Magic-Number in a Nak: choose a NEW Magic-Number (do not
                // adopt the peer's value) and send a new Configure-Request
                // (§6.4). This invalidates our opened state.
                let magic_nak = c == p::LcpCode::ConfigureNak as u8
                    && ropts
                        .iter()
                        .any(|(t, v)| *t == p::LCP_OPT_MAGIC_NUMBER && v.len() == 4);
                if magic_nak {
                    our_magic = loop {
                        let v = u32::from_be_bytes(crate::auth::random_bytes::<4>());
                        if v != 0 && v != our_magic {
                            break v;
                        }
                    };
                    opt_set(
                        &mut our_opts,
                        p::LCP_OPT_MAGIC_NUMBER,
                        our_magic.to_be_bytes().to_vec(),
                    );
                    server_confirmed = false;
                    our_id = our_id.wrapping_add(1);
                    retries += 1;
                    if retries > max_configure {
                        return Err("LCP negotiation retries exceeded".into());
                    }
                    lcp_send_config_req(tls, our_id, &p::build_options(&our_opts)?).await?;
                    restart = Instant::now() + restart_interval;
                    continue;
                }
                // Reject of our Authentication-Protocol is fatal: we cannot
                // authenticate the peer without the configured protocol.
                if c == p::LcpCode::ConfigureReject as u8
                    && ropts.iter().any(|(t, _)| *t == p::LCP_OPT_AUTH_PROTOCOL)
                {
                    return Err("LCP authentication protocol rejected".into());
                }
                if c == p::LcpCode::ConfigureReject as u8 {
                    // Verify the Reject is an in-order, verbatim copy of a
                    // subset of the options we actually sent (type, value and
                    // order must match; RFC 1661 §5.4).
                    let mut oi = 0usize;
                    for (rt, rv) in &ropts {
                        let mut matched = false;
                        while oi < our_opts.len() {
                            let (ot, ov) = &our_opts[oi];
                            oi += 1;
                            if ot == rt && ov == rv {
                                matched = true;
                                break;
                            }
                            if ot == rt && ov != rv {
                                return Err("LCP Reject value mismatch".into());
                            }
                        }
                        if !matched {
                            return Err("LCP Reject of unsent option".into());
                        }
                    }
                    // Drop rejected options; never resurrect them.
                    for (t, _) in &ropts {
                        opt_remove(&mut our_opts, *t);
                    }
                } else {
                    // Nak: adopt offered values, but never an invalid MRU or a
                    // non-configured Authentication-Protocol.
                    for (t, v) in &ropts {
                        if !our_opts.iter().any(|(ot, _)| ot == t) {
                            continue; // only for options we sent
                        }
                        match *t {
                            p::LCP_OPT_MRU => {
                                if v.len() == 2 {
                                    let m = u16::from_be_bytes([v[0], v[1]]);
                                    if m != 0 {
                                        opt_set(&mut our_opts, *t, v.clone());
                                    }
                                }
                            }
                            p::LCP_OPT_AUTH_PROTOCOL => {
                                if v.as_slice() == auth_protocol {
                                    opt_set(&mut our_opts, *t, v.clone());
                                } else {
                                    return Err("LCP Nak offered unsupported auth protocol".into());
                                }
                            }
                            _ => opt_set(&mut our_opts, *t, v.clone()),
                        }
                    }
                }
                if !our_opts.iter().any(|(t, _)| *t == p::LCP_OPT_AUTH_PROTOCOL) {
                    return Err("LCP authentication protocol rejected".into());
                }
                server_confirmed = false; // renegotiation invalidates our state
                our_id = our_id.wrapping_add(1);
                retries += 1;
                if retries > max_configure {
                    return Err("LCP negotiation retries exceeded".into());
                }
                lcp_send_config_req(tls, our_id, &p::build_options(&our_opts)?).await?;
                restart = Instant::now() + restart_interval;
            }
            c if c == p::LcpCode::TerminateRequest as u8 => {
                write_data(
                    tls,
                    &ppp(
                        p::PROTO_LCP,
                        &p::build_lcp(p::LcpCode::TerminateAck as u8, l.id, &[])?,
                    ),
                )
                .await?;
                return Err("LCP terminated by peer".into());
            }
            c if c == p::LcpCode::EchoRequest as u8 => {
                // Echo before LCP Opened: silently discard (§5.8).
            }
            c if c == p::LcpCode::CodeReject as u8 => {
                return Err("LCP code rejected by peer".into());
            }
            c if c == p::LcpCode::ProtocolReject as u8 => {
                return Err("LCP protocol rejected by peer".into());
            }
            _ => {
                // Unknown LCP code: Code-Reject the offending packet.
                write_data(
                    tls,
                    &ppp(
                        p::PROTO_LCP,
                        &p::build_lcp(p::LcpCode::CodeReject as u8, l.id, payload)?,
                    ),
                )
                .await?;
            }
        }
    }
    // Confirmed values come from the Ack'd option set (RFC 1661 defaults when
    // an option was rejected/removed: MRU 1500, Magic-Number 0).
    let confirmed_local_mru = our_opts
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MRU)
        .and_then(|(_, v)| {
            if v.len() == 2 {
                Some(u16::from_be_bytes([v[0], v[1]]) as usize)
            } else {
                None
            }
        })
        .unwrap_or(DEFAULT_PEER_MRU)
        .min(crate::router::SSTP_MAX_IPV4);
    let confirmed_magic = our_opts
        .iter()
        .find(|(t, _)| *t == p::LCP_OPT_MAGIC_NUMBER)
        .and_then(|(_, v)| {
            if v.len() == 4 {
                Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
            } else {
                None
            }
        })
        .unwrap_or(0);
    Ok(LcpNegotiated {
        peer_recv_mru,
        peer_magic,
        our_magic: confirmed_magic,
        local_recv_mru: confirmed_local_mru,
    })
}

/// IPCP both-side Configure negotiation (RFC 1332/1877, RFC 1661 §4.6).
///
/// The server requests only its own IP-Address, which is the configured virtual
/// router address and MUST NOT be changed by the client. A peer request is Ack'd
/// only if the requested address equals the reserved address and every DNS
/// option is acceptable (duplicate options are rejected by the parser); an
/// unconfigured DNS type is Rejected and a wrong/zero value is Nak'd. Our
/// request is confirmed only by an Ack of the exact options and Identifier we
/// last sent (stale Acks are ignored). A Nak to our request must offer the
/// configured server IP (the client cannot change it); a Reject of the
/// IP-Address is fatal. A Nak/Reject invalidates our opened state and
/// retransmits with a new Identifier. Terminate is Terminate-Ack'd and fails;
/// Code-Reject fails; an LCP Configure-Request (renegotiation) or an unsupported
/// protocol (CCP/IPv6CP) fails / is Protocol-Rejected; an unanswered request is
/// retransmitted on the Restart timer up to Max-Configure times, then the
/// negotiation fails.
#[allow(clippy::too_many_arguments)]
async fn ipcp_negotiate(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
    assigned: std::net::Ipv4Addr,
    server_ip: std::net::Ipv4Addr,
    dns_opts: &[(u8, Vec<u8>)],
    restart_interval: Duration,
    max_configure: u8,
    pap_state: Option<&PapReuseState>,
) -> Result<(), String> {
    use crate::ppp as p;

    // Our IPCP options: only the configured server IP-Address.
    let ipcp_opts = vec![(p::IPCP_OPT_IP_ADDRESS, server_ip.octets().to_vec())];
    let mut our_id = 3u8;
    write_data(
        tls,
        &ppp(p::PROTO_IPCP, &p::build_ipcp_request(our_id, &ipcp_opts)?),
    )
    .await?;

    let mut server_confirmed = false; // our request Ack'd
    let mut client_confirmed = false; // we Ack'd a good peer request
    let mut retries = 0u8;
    let mut restart = Instant::now() + restart_interval;
    while !(server_confirmed && client_confirmed) {
        let d = match timeout_at(restart, read_data(tls, buf, deadline)).await {
            Err(()) => {
                retries += 1;
                if retries > max_configure {
                    return Err("IPCP restart timer expired".into());
                }
                write_data(
                    tls,
                    &ppp(p::PROTO_IPCP, &p::build_ipcp_request(our_id, &ipcp_opts)?),
                )
                .await?;
                restart = Instant::now() + restart_interval;
                continue;
            }
            Ok(Err(e)) => return Err(e),
            Ok(Ok(d)) => d,
        };
        let (proto, payload) = p::split(&d)?;
        if proto != p::PROTO_IPCP {
            // PAP retransmit of the authenticated exchange: re-Ack under the
            // new Identifier without re-verifying (RFC 1334 §2.2.1); changed
            // credentials fail the session. `d` is the PPP frame (SSTP
            // header already stripped by read_data).
            if proto == p::PROTO_PAP {
                if let Some(state) = pap_state {
                    pap_handle_retransmit(tls, &d, state).await?;
                }
                continue;
            }
            if proto == p::PROTO_LCP {
                // LCP renegotiation during IPCP: fail closed (do not open the
                // data path with stale LCP state).
                return Err("LCP renegotiation during IPCP".into());
            }
            if proto == p::PROTO_CCP || proto == p::PROTO_IPV6CP {
                let mut pr = proto.to_be_bytes().to_vec();
                pr.extend_from_slice(payload);
                write_data(
                    tls,
                    &ppp(
                        p::PROTO_LCP,
                        &p::build_lcp(p::LcpCode::ProtocolReject as u8, 0, &pr)?,
                    ),
                )
                .await?;
            }
            continue;
        }
        let r = p::parse_ipcp_configure(payload)?;
        match r.code {
            p::IPCP_ACK if r.id == our_id => {
                // Identifier AND full option content must match what we sent.
                if r.options == ipcp_opts {
                    server_confirmed = true;
                }
            }
            p::IPCP_NAK if r.id == our_id => {
                // The client cannot change the server IP: a Nak must offer the
                // configured server address.
                let nak_ip = r
                    .options
                    .iter()
                    .find(|(t, _)| *t == p::IPCP_OPT_IP_ADDRESS)
                    .and_then(|(_, v)| -> Option<std::net::Ipv4Addr> {
                        if v.len() == 4 {
                            let a: [u8; 4] = v[..4].try_into().ok()?;
                            Some(std::net::Ipv4Addr::from(a))
                        } else {
                            None
                        }
                    });
                if nak_ip != Some(server_ip) {
                    return Err("IPCP Nak changed server IP".into());
                }
                server_confirmed = false;
                our_id = our_id.wrapping_add(1);
                retries += 1;
                if retries > max_configure {
                    return Err("IPCP negotiation retries exceeded".into());
                }
                write_data(
                    tls,
                    &ppp(p::PROTO_IPCP, &p::build_ipcp_request(our_id, &ipcp_opts)?),
                )
                .await?;
                restart = Instant::now() + restart_interval;
            }
            p::IPCP_REJECT if r.id == our_id => {
                // We sent only the IP-Address; a Reject of it (or of an option
                // we did not send) is fatal.
                return Err("IPCP IP-Address rejected".into());
            }
            p::IPCP_TERM_REQ => {
                write_data(tls, &ppp(p::PROTO_IPCP, &p::build_ipcp_term_ack(r.id)?)).await?;
                return Err("IPCP terminated by peer".into());
            }
            p::IPCP_CODE_REJECT => {
                return Err("IPCP code rejected by peer".into());
            }
            p::IPCP_REQ => {
                let req_ip = r
                    .options
                    .iter()
                    .find(|(t, _)| *t == p::IPCP_OPT_IP_ADDRESS)
                    .and_then(|(_, v)| -> Option<std::net::Ipv4Addr> {
                        if v.len() == 4 {
                            let a: [u8; 4] = v[..4].try_into().ok()?;
                            Some(std::net::Ipv4Addr::from(a))
                        } else {
                            None
                        }
                    });
                let unknown = r.options.iter().any(|(t, _)| {
                    *t != p::IPCP_OPT_IP_ADDRESS
                        && *t != p::IPCP_OPT_PRIMARY_DNS
                        && *t != p::IPCP_OPT_SECONDARY_DNS
                });
                // Validate each requested DNS option value individually.
                let mut dns_bad = false;
                let mut dns_unsupported = false;
                for (t, v) in r.options.iter() {
                    if *t == p::IPCP_OPT_PRIMARY_DNS || *t == p::IPCP_OPT_SECONDARY_DNS {
                        match dns_opts.iter().find(|(ct, _)| ct == t) {
                            None => dns_unsupported = true, // unconfigured type -> Reject
                            Some((_, cfg)) => {
                                if v.is_empty() || v == &[0u8, 0, 0, 0] || v != cfg {
                                    dns_bad = true; // 0.0.0.0 or wrong value -> Nak
                                }
                            }
                        }
                    }
                }
                let dns_ok = !dns_bad && !dns_unsupported;
                if unknown || dns_unsupported {
                    let rej: Vec<(u8, Vec<u8>)> = r
                        .options
                        .iter()
                        .filter(|(t, _)| {
                            let known = *t == p::IPCP_OPT_IP_ADDRESS
                                || dns_opts.iter().any(|(ct, _)| ct == t);
                            !known
                        })
                        .cloned()
                        .collect();
                    client_confirmed = false;
                    write_data(tls, &ppp(p::PROTO_IPCP, &p::build_ipcp_reject(r.id, &rej)?))
                        .await?;
                } else if req_ip == Some(assigned) && dns_ok {
                    client_confirmed = true;
                    write_data(
                        tls,
                        &ppp(p::PROTO_IPCP, &p::build_ipcp_ack(r.id, &r.options)?),
                    )
                    .await?;
                } else {
                    client_confirmed = false;
                    let mut nak = vec![(p::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())];
                    nak.extend(dns_opts.iter().cloned());
                    write_data(tls, &ppp(p::PROTO_IPCP, &p::build_ipcp_nak(r.id, &nak)?)).await?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether `ipv4` is an IPv4 packet carrying ICMP (protocol 1).
pub(crate) fn is_icmpv4_packet(ipv4: &[u8]) -> bool {
    use netstack_smoltcp::smoltcp::wire::{IpProtocol, Ipv4Packet};
    match Ipv4Packet::new_checked(ipv4) {
        Ok(ip) => ip.next_header() == IpProtocol::Icmp,
        Err(_) => false,
    }
}

/// Parse a well-formed IPv4 ICMPv4 Echo Request (type 8, code 0) into
/// (ident, seq, payload). Verifies the ICMP checksum. Returns `None` for
/// non-ICMP, non-Echo, bad code, bad length, or bad checksum.
pub(crate) fn parse_icmp_echo_request(ipv4: &[u8]) -> Option<(u16, u16, Vec<u8>)> {
    use netstack_smoltcp::smoltcp::wire::{Icmpv4Message, Icmpv4Packet, IpProtocol, Ipv4Packet};
    let ip = Ipv4Packet::new_checked(ipv4).ok()?;
    if ip.next_header() != IpProtocol::Icmp {
        return None;
    }
    let ic = Icmpv4Packet::new_checked(ip.payload()).ok()?;
    if ic.msg_type() != Icmpv4Message::EchoRequest || ic.msg_code() != 0 {
        return None;
    }
    if !ic.verify_checksum() {
        return None;
    }
    Some((ic.echo_ident(), ic.echo_seq_no(), ic.data().to_vec()))
}

fn zero_mac_112(raw: &[u8]) -> Result<Vec<u8>, String> {
    // Use the actual received wire bytes; zero the SHA-256 MAC field [80..112].
    let mut msg = raw.to_vec();
    if msg.len() == 112 {
        for b in &mut msg[80..112] {
            *b = 0;
        }
        Ok(msg)
    } else {
        Err(format!("unexpected Call Connected length {}", msg.len()))
    }
}

async fn read_more(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<(), String> {
    if buf.len() > MAX_PACKET_LEN + MAX_HEAD {
        return Err("buffer overflow".into());
    }
    let mut tmp = [0u8; 4096];
    let r = timeout_at(deadline, tls.read(&mut tmp))
        .await
        .map_err(|_| "read timeout".to_string())?
        .map_err(|e| format!("read: {e}"))?;
    if r == 0 {
        return Err("unexpected EOF".into());
    }
    buf.extend_from_slice(&tmp[..r]);
    Ok(())
}

async fn read_control(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> Result<(ControlPacket, Vec<u8>), String> {
    loop {
        match parse_frame(buf) {
            Ok((f, n)) => {
                if let Frame::Control(c) = f {
                    let raw = buf[..n].to_vec();
                    buf.drain(..n); // consume only what was used
                    return Ok((c, raw));
                }
                return Err("expected control packet".into());
            }
            Err(ParseError::Incomplete) => read_more(tls, buf, deadline).await?,
            Err(e) => return Err(format!("bad frame: {e:?}")),
        }
    }
}

async fn send_abort(tls: &mut tokio_rustls::server::TlsStream<TcpStream>) {
    if let Ok(p) = build_control(MessageType::CallAbort, &[]) {
        let _ = write_all_timeout(tls, &p).await;
    }
}

async fn timeout_at<F: std::future::Future>(deadline: Instant, f: F) -> Result<F::Output, ()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(());
    }
    tokio::time::timeout(deadline - now, f)
        .await
        .map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The per-stage teardown bounds must be explicit and the parent (supervisor)
    /// deadlines must be derived to contain the worst-case child teardown, not
    /// merely extended past it. This guards the parent/child alignment.
    #[test]
    fn shutdown_deadlines_are_aligned() {
        // Worst-case single-session teardown = NAT (coop + abort join) + writer
        // (coop + abort join).
        let session_max = SESSION_TEARDOWN_GRACE.as_secs() * 2
            + SESSION_TEARDOWN_GRACE.as_secs()
            + WRITER_ABORT_JOIN_GRACE.as_secs();
        assert_eq!(
            SESSION_TEARDOWN_MAX.as_secs(),
            session_max,
            "SESSION_TEARDOWN_MAX must equal the sum of the per-stage bounds"
        );
        // Parent cooperative drain must exceed the child's worst case.
        assert!(
            SHUTDOWN_GRACE > SESSION_TEARDOWN_MAX,
            "SHUTDOWN_GRACE must exceed SESSION_TEARDOWN_MAX to align parent/child"
        );
        // The hard deadline must contain the cooperative drain + abort-confirm,
        // and the post-hard abort join must itself be bounded.
        assert!(
            SUPERVISOR_HARD > SHUTDOWN_GRACE + SUPERVISOR_ABORT_GRACE,
            "SUPERVISOR_HARD must exceed SHUTDOWN_GRACE + SUPERVISOR_ABORT_GRACE"
        );
        assert!(
            SUPERVISOR_ABORT_JOIN_GRACE > Duration::ZERO,
            "the post-hard abort join must be bounded (non-zero, finite)"
        );
    }

    /// After the gate is invalidated, unsent normal data is discarded (nothing
    /// is written to the wire).
    #[tokio::test]
    async fn writer_discards_data_after_gate_close() {
        let (mut client, server) = tokio::io::duplex(64);
        let (data_tx, data_rx) = mpsc::channel::<Vec<u8>>(8);
        let (term_tx, term_rx) = mpsc::channel::<Vec<u8>>(8);
        let gate = SessionGate::new(); // not ready
        let w = tokio::spawn(writer_loop(
            server,
            data_rx,
            term_rx,
            gate,
            Duration::from_secs(1),
            false,
        ));
        data_tx.send(b"data".to_vec()).await.unwrap();
        drop(data_tx);
        drop(term_tx);
        assert!(w.await.unwrap().is_ok());
        let mut buf = Vec::new();
        client.read_to_end(&mut buf).await.unwrap();
        assert!(
            buf.is_empty(),
            "no normal data written after gate close: {buf:?}"
        );
    }

    /// A termination control frame is always sent, even after the gate is
    /// invalidated.
    #[tokio::test]
    async fn writer_sends_terminate_after_gate_close() {
        let (mut client, server) = tokio::io::duplex(64);
        let (data_tx, data_rx) = mpsc::channel::<Vec<u8>>(8);
        let (term_tx, term_rx) = mpsc::channel::<Vec<u8>>(8);
        let gate = SessionGate::new(); // not ready
        let w = tokio::spawn(writer_loop(
            server,
            data_rx,
            term_rx,
            gate,
            Duration::from_secs(1),
            false,
        ));
        term_tx.send(b"BYE".to_vec()).await.unwrap();
        drop(data_tx);
        drop(term_tx);
        assert!(w.await.unwrap().is_ok());
        let mut buf = Vec::new();
        client.read_to_end(&mut buf).await.unwrap();
        assert_eq!(buf, b"BYE", "termination frame must not be gated");
    }

    /// A termination frame is not blocked by a full normal-data queue: it uses a
    /// separate queue and is prioritised (biased select).
    #[tokio::test]
    async fn writer_terminate_not_blocked_by_full_data_queue() {
        let (mut client, server) = tokio::io::duplex(64);
        let (data_tx, data_rx) = mpsc::channel::<Vec<u8>>(2);
        let (term_tx, term_rx) = mpsc::channel::<Vec<u8>>(2);
        let gate = SessionGate::ready_for_test();
        // Fill the normal-data queue to capacity.
        data_tx.try_send(b"d1".to_vec()).unwrap();
        data_tx.try_send(b"d2".to_vec()).unwrap();
        assert!(data_tx.try_send(b"d3".to_vec()).is_err(), "data queue full");
        // The termination frame enqueue must NOT be blocked by the full data queue.
        term_tx
            .try_send(b"BYE".to_vec())
            .expect("term enqueue must not be blocked by a full data queue");
        let w = tokio::spawn(writer_loop(
            server,
            data_rx,
            term_rx,
            gate,
            Duration::from_secs(1),
            false,
        ));
        drop(data_tx);
        drop(term_tx);
        assert!(w.await.unwrap().is_ok());
        let mut buf = Vec::new();
        client.read_to_end(&mut buf).await.unwrap();
        // Term is prioritised and ends the writer; queued data is not written.
        assert_eq!(buf, b"BYE");
    }

    /// A stalled write ends the writer within the finite write deadline.
    #[tokio::test]
    async fn writer_stalled_write_ends_in_finite_time() {
        let (_client, server) = tokio::io::duplex(64);
        let (data_tx, data_rx) = mpsc::channel::<Vec<u8>>(8);
        let (term_tx, term_rx) = mpsc::channel::<Vec<u8>>(8);
        let gate = SessionGate::ready_for_test();
        let w = tokio::spawn(writer_loop(
            server,
            data_rx,
            term_rx,
            gate,
            Duration::from_millis(300),
            true,
        ));
        data_tx.send(b"data".to_vec()).await.unwrap();
        drop(data_tx);
        drop(term_tx);
        let r = tokio::time::timeout(Duration::from_secs(2), w)
            .await
            .expect("writer must end within a finite time")
            .unwrap();
        assert!(r.is_err(), "a stalled write must report a write timeout");
    }

    /// Deterministic pseudo-random fuzz of the ICMP parsers (real production
    /// functions). A panic fails the test with the offending input.
    #[test]
    fn fuzz_icmp_parsers_no_panic() {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };
        for i in 0..12_000 {
            let n = (next() as usize) % 600;
            let b: Vec<u8> = (0..n).map(|_| (next() >> 33) as u8).collect();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = is_icmpv4_packet(&b);
                let _ = parse_icmp_echo_request(&b);
            }));
            if r.is_err() {
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                panic!("icmp parser panicked at iter {i}: {hex}");
            }
        }
    }
    #[test]
    fn super_crazy_banner_is_verbatim() {
        // AGENDA §10.2.6 banner must be preserved byte-for-byte
        // (project owner's intentional wording); do not edit casually.
        let expected = concat!(
            " .~~~~.\n",
            " i====i_   [WARNING: HOLD MY OWN BEER MODE]\n",
            " |cccc|_)  Bypassing mandatory Argon2id \u{2014} way beyond CHAP RC4 \u{2014}\n",
            " |cccc|    to save SSTP PAP passwords in PLAINTEXT to disk?!\n",
            " `-==-'    (That's for pre-SASL debug only! Author NEVER used this in prod.)\n",
            " Good luck, you crazy fool!"
        );
        assert_eq!(super::SUPER_CRAZY_BANNER, expected);
        assert_eq!(
            super::SUPER_CRAZY_FLAG,
            "--i-am-a-crazy-fool-holding-my-own-beer-without-security"
        );
    }

    #[test]
    fn real_session_gate_is_bound_to_live_reservation() {
        use crate::session::{IpAllocator, SessionRegistry};
        use std::sync::atomic::AtomicU64;

        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-gate-{}-{id}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg_path = dir.join("config.toml");
        std::fs::write(
            &cfg_path,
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
pool_end = "10.100.0.102"
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&cfg_path).unwrap();
        let users: UsersFile = toml::from_str("").unwrap();
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(alloc);
        let a = reg.reserve("alice", None).unwrap();
        let b = reg.reserve("bob", None).unwrap();

        let closing = Arc::new(AtomicBool::new(false));
        let gate_a = gate_for_reservation(&a, closing.clone());
        assert!(gate_a.tied_to_reservation(&a));
        assert!(gate_a.network_ready());
        assert!(!gate_a.tied_to_reservation(&b));

        let gate_b = gate_for_reservation(&b, Arc::new(AtomicBool::new(false)));
        assert!(gate_b.tied_to_reservation(&b));
        assert!(!gate_b.tied_to_reservation(&a));

        // A gate with all ready conditions but no reservation identity is not
        // tied: the managed active-TCP endpoint must reject it.
        let bare = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved(a.alive_flag());
        assert!(!bare.tied_to_reservation(&a));
    }
}
