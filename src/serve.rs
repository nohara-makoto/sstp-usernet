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

use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

/// Bounded grace period for session teardown during server shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// Bounded grace period for a single session's NAT/writer teardown.
const SESSION_TEARDOWN_GRACE: Duration = Duration::from_secs(2);
/// Finite deadline for a single PPP writer write+flush.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard deadline for the supervisor to finish during server shutdown.
const SUPERVISOR_HARD: Duration = Duration::from_secs(6);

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
    alloc: Arc<crate::session::IpAllocator>,
    users: Arc<UsersFile>,
    router: Arc<crate::router::Router>,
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
                    let id = next_id;
                    next_id = next_id.wrapping_add(1);
                    let closing = Arc::new(AtomicBool::new(false));
                    let notify = Arc::new(Notify::new());
                    metas.insert(id, SessionMeta { closing: closing.clone(), notify: notify.clone() });
                    let store = store.clone();
                    let cfg = cfg.clone();
                    let reg = reg.clone();
                    let alloc = alloc.clone();
                    let users = users.clone();
                    let router = router.clone();
                    let abort = set.spawn(async move {
                        handle_connection(
                            tcp, store, cfg, permit, reg, alloc, users, router, closing, notify,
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
    let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
    loop {
        match tokio::time::timeout_at(deadline, set.join_next()).await {
            Ok(Some(Ok(id))) => {
                metas.remove(&id);
            }
            Ok(Some(Err(_))) => { /* aborted task; its meta is dropped with the set */ }
            Ok(None) => break,
            Err(_) => {
                set.abort_all();
                break;
            }
        }
    }
}

/// Handle to a running server. Dropping it aborts the supervisor and reloader
/// (best effort, no detach); call [`ServerHandle::shutdown`] for a graceful,
/// awaited teardown, or [`ServerHandle::wait`] to await the supervisor only.
pub struct ServerHandle {
    supervisor: Option<JoinHandle<()>>,
    stop: watch::Sender<bool>,
    reloader: Option<JoinHandle<()>>,
    store: Arc<TlsStore>,
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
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
    }
}

impl ServerHandle {
    /// Stop the server gracefully: stop the reloader, signal the supervisor to
    /// stop accepting and close all sessions, then await the supervisor within
    /// [`SUPERVISOR_HARD`] (aborting it if it overruns).
    pub async fn shutdown(mut self) {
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
                let _ = (&mut h.0).await;
            }
        }
        if let Some(h) = self.reloader.take() {
            let mut h = AbortOnDrop(h);
            h.0.abort();
            let _ = (&mut h.0).await;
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
}

/// Run the server until a shutdown signal (SIGINT/SIGTERM).
pub async fn run(cfg: ResolvedConfig) -> Result<(), String> {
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

/// Like [`run_on`], but returns a [`ServerHandle`] immediately so a test can
/// shut the server down and await full teardown.
pub async fn run_on_managed(
    listener: TcpListener,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
) -> Result<ServerHandle, String> {
    let sem = Arc::new(Semaphore::new(cfg.raw.server.max_clients.max(1)));
    let users = Arc::new(UsersFile::load(&cfg.users_file)?);
    users.validate(&cfg)?;
    let reg = crate::session::SessionRegistry::new();
    let alloc = Arc::new(crate::session::IpAllocator::new(&cfg, &users)?);
    let router = crate::router::Router::new(
        cfg.server_ip,
        cfg.subnet,
        cfg.subnet_prefix,
        cfg.raw.network.client_to_client,
        cfg.raw.network.mru.min(4089),
    );
    let reloader = spawn_reloader(
        store.clone(),
        cfg.cert_file.clone(),
        cfg.key_file.clone(),
        cfg.raw.tls.server_name.clone(),
        Duration::from_secs(cfg.raw.tls.reload_interval_sec),
    );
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
        alloc,
        users,
        router,
    ));
    Ok(ServerHandle {
        supervisor: Some(supervisor),
        stop: stop_tx,
        reloader: Some(reloader),
        store,
    })
}

async fn shutdown_signal() {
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

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    tcp: TcpStream,
    store: Arc<TlsStore>,
    cfg: ResolvedConfig,
    _permit: OwnedSemaphorePermit,
    reg: Arc<crate::session::SessionRegistry>,
    alloc: Arc<crate::session::IpAllocator>,
    users: Arc<UsersFile>,
    router: Arc<crate::router::Router>,
    closing: Arc<AtomicBool>,
    notify: Arc<Notify>,
) {
    let deadline = Instant::now() + Duration::from_secs(cfg.raw.limits.handshake_timeout_sec);
    if let Err(e) = connection(
        tcp, store, &cfg, deadline, reg, alloc, &users, router, closing, notify,
    )
    .await
    {
        tracing::debug!("connection ended: {e}");
    }
}

#[allow(unused_assignments)]
#[allow(clippy::too_many_arguments)]
async fn connection(
    tcp: TcpStream,
    store: Arc<TlsStore>,
    cfg: &ResolvedConfig,
    deadline: Instant,
    reg: Arc<crate::session::SessionRegistry>,
    alloc: Arc<crate::session::IpAllocator>,
    users: &UsersFile,
    router: Arc<crate::router::Router>,
    closing: Arc<AtomicBool>,
    notify: Arc<Notify>,
) -> Result<(), String> {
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
    tls.write_all(HTTP_200)
        .await
        .map_err(|e| format!("write 200: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;
    buf.drain(..consumed); // keep leftover SSTP bytes

    // ---- SSTP Call Connect Request → Ack ----
    state = State::WaitingCallConnect;
    let (req, _raw) = read_control(&mut tls, &mut buf, deadline).await?;
    if req.msg_type != MessageType::CallConnectRequest {
        send_abort(&mut tls).await;
        return Err("expected Call Connect Request".into());
    }
    if let Err(e) = validate_message(&req) {
        let nak = build_control(MessageType::CallConnectNak, &[])?;
        let _ = tls.write_all(&nak).await;
        return Err(format!("invalid Call Connect Request: {e}"));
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
    tls.write_all(&ack)
        .await
        .map_err(|e| format!("write ack: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;

    // ---- PPP LCP / MS-CHAPv2 / Crypto Binding / IPCP (R03-05) ----
    state = State::Ppp;
    let (gate, reservation, mru) = ppp_negotiate(
        &mut tls, &mut buf, deadline, users, cfg, &gen, &nonce, &reg, &alloc, closing,
    )
    .await?;
    state = State::Open;
    let _ = state;
    run_session(tls, buf, router, reservation, gate, mru, cfg, notify).await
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
) -> Result<(), String> {
    if !gate.network_ready() {
        return Err("network not ready".into());
    }
    // Test-only fault injection (never compiled without the feature): panic for
    // a chosen user to exercise supervisor JoinError recovery.
    #[cfg(feature = "fault-injection")]
    {
        if let Ok(u) = std::env::var("SSTP_FAULT_PANIC_USER") {
            if u == reservation.username {
                panic!("fault-injection: panic for user {u}");
            }
        }
    }
    let sid = reservation.session_id();
    let ip = reservation.ip;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let acl = Arc::new(crate::acl::Acl::new(cfg)?);
    // External relay is only available when `external_access` is enabled. When
    // disabled, no NAT (and therefore no external OS socket) is ever created.
    // Test-only fault injection (never enabled without the feature): pick
    // per-user fault switches so only this session is affected.
    #[cfg(feature = "fault-injection")]
    let fault = {
        let user = reservation.username.as_str();
        let eq = |k: &str| std::env::var(k).ok().as_deref() == Some(user);
        crate::usernet::FaultFlags {
            kill_runner: eq("SSTP_FAULT_KILL_RUNNER"),
            panic_base: eq("SSTP_FAULT_PANIC_BASE"),
            panic_writer: eq("SSTP_FAULT_PANIC_UDP_WRITER"),
            panic_flow: eq("SSTP_FAULT_PANIC_UDP_FLOW"),
            slow_writer: eq("SSTP_FAULT_SLOW_WRITER"),
        }
    };
    #[cfg(not(feature = "fault-injection"))]
    let fault = crate::usernet::FaultFlags::none();
    let mut nat = if cfg.raw.network.external_access {
        Some(crate::usernet::spawn(
            cfg,
            acl.clone(),
            tx.clone(),
            mru.local_recv_mru,
            mru.peer_recv_mru,
            fault,
        )?)
    } else {
        None
    };
    // A base NAT task ending unexpectedly is a fatal session error. Clone the
    // receiver so the select below can await it without borrowing `nat`.
    let mut nat_fatal = nat.as_ref().map(|n| n.fatal_receiver());
    // The router enforces this session's advertised receive MRU (peer_recv_mru)
    // on every packet delivered to it.
    let reg = router.register(sid, ip, mru.peer_recv_mru, tx)?;
    let (mut rh, mut wh) = tokio::io::split(tls);
    let mut writer = AbortOnDrop(tokio::spawn(async move {
        while let Some(ppp) = rx.recv().await {
            let pkt = crate::sstp::build_data(&ppp)?;
            // Finite deadline so a stalled write cannot block teardown forever.
            tokio::time::timeout(WRITE_TIMEOUT, wh.write_all(&pkt))
                .await
                .map_err(|_| "write timeout".to_string())?
                .map_err(|e| format!("write: {e}"))?;
            tokio::time::timeout(WRITE_TIMEOUT, wh.flush())
                .await
                .map_err(|_| "flush timeout".to_string())?
                .map_err(|e| format!("flush: {e}"))?;
        }
        Ok::<(), String>(())
    }));
    let mut buf = buf;
    let mut writer_finished = false;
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
                break Err("nat fatal".into());
            }
            r = read_frame_async(&mut rh, &mut buf) => {
                let (frame, consumed) = match r {
                    Ok(v) => v,
                    Err(e) => break Err(e),
                };
                buf.drain(..consumed);
                match frame {
                    Frame::Data(ppp) => {
                        // Single classification path: Internal (already
                        // delivered), Dropped (invalid/unassigned/spoof/
                        // c2c-off), or a fully validated External destination.
                        // Only External may reach the NAT, only if the egress
                        // ACL also permits it and the session is still ready.
                        match router.route(sid, &ppp) {
                            crate::router::Route::Internal
                            | crate::router::Route::Dropped => {}
                            crate::router::Route::External { dst, ipv4 } => {
                                if gate.network_ready() {
                                    if let Some(nat) = &nat {
                                        if acl.is_external_allowed(dst) {
                                            // Non-blocking: a full inject queue
                                            // must not stall termination.
                                            if let Err(e) = nat.inject(ipv4) {
                                                tracing::debug!("nat inject: {e}");
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Frame::Control(c) => match c.msg_type {
                        MessageType::CallAbort | MessageType::CallDisconnect => break Ok(()),
                        _ => {}
                    },
                }
            }
        }
    };

    // ---- ordered teardown (bounded) ----
    gate.close(); // 1. shared closing flag -> network_ready() == false for clones
    drop(reg); // 2. unregister: stop router delivery, drop router's PPP sender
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
            let _ = (&mut writer.0).await;
        }
    }
    // 5. release the virtual IP + session id (Reservation::drop).
    drop(reservation);
    res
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
        let (proto, _payload) = crate::ppp::split(&d)?;
        if proto == want {
            return Ok(d);
        }
        // ignore unrelated control frames (e.g., LCP Ack)
    }
}

async fn write_data(
    tls: &mut tokio_rustls::server::TlsStream<TcpStream>,
    ppp: &[u8],
) -> Result<(), String> {
    let pkt = crate::sstp::build_data(ppp)?;
    tls.write_all(&pkt)
        .await
        .map_err(|e| format!("write data: {e}"))?;
    tls.flush().await.map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

fn ppp(proto: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = proto.to_be_bytes().to_vec();
    f.extend_from_slice(payload);
    f
}

/// The per-session MRU values negotiated during LCP (AGENTS.md §5.3/§6.2).
///
/// - `local_recv_mru`: the largest IPv4 packet the **server** can receive (the
///   receive MRU it advertised to the client).
/// - `peer_recv_mru`: the largest IPv4 packet the **client** can receive (the
///   receive MRU the client advertised).
///
/// Both are capped to [`crate::router::SSTP_MAX_IPV4`]. The receive direction
/// of each side is bounded by its own advertised MRU; a packet is only
/// forwarded to a session if it fits that session's advertised MRU.
#[derive(Debug, Clone, Copy)]
struct MruSet {
    local_recv_mru: usize,
    peer_recv_mru: usize,
}

/// LCP option type 1 = Maximum-Receive-Unit (RFC 1661 §4.2).
const LCP_OPT_MRU: u8 = 1;
/// RFC 1661 default MRU when the peer does not advertise one.
const DEFAULT_PEER_MRU: usize = 1500;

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
    alloc: &crate::session::IpAllocator,
    closing: Arc<AtomicBool>,
) -> Result<
    (
        crate::session::SessionGate,
        crate::session::Reservation,
        MruSet,
    ),
    String,
> {
    use crate::ppp as p;

    // ---- LCP: both-side Configure ----
    // Server Configure-Request (MRU option type 1). The advertised receive MRU
    // is capped to the SSTP frame capacity so we never promise more than we can
    // receive.
    let local_recv_mru = cfg.raw.network.mru.min(crate::router::SSTP_MAX_IPV4);
    let mut lcp_opts = vec![1u8, 4u8];
    lcp_opts.extend_from_slice(&(local_recv_mru as u16).to_be_bytes());
    // Authentication-Protocol: CHAP (0xC223), algorithm MS-CHAPv2 (0x81).
    lcp_opts.extend_from_slice(&[0x03, 0x05, 0xC2, 0x23, 0x81]);
    write_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(p::LcpCode::ConfigureRequest as u8, 1, &lcp_opts)?,
        ),
    )
    .await?;

    let _cl = read_data(tls, buf, deadline).await?;
    let (_cp, _clp) = p::split(&_cl)?;
    let client_lcp = p::parse_lcp(_clp)?;
    if client_lcp.code != p::LcpCode::ConfigureRequest as u8 {
        return Err("expected LCP Configure-Request".into());
    }
    let client_opts = p::parse_options(&client_lcp.data)?;
    // Validate the peer receive MRU option (type 1): at most one, exactly 2
    // bytes, nonzero. Reject malformed values so an abnormal MTU never reaches
    // the stack. (Full LCP state-machine hardening is R08c.)
    let mut mru_seen = false;
    let mut peer_mru: Option<usize> = None;
    for (t, v) in &client_opts {
        if *t == LCP_OPT_MRU {
            if mru_seen {
                return Err("duplicate LCP MRU option".into());
            }
            mru_seen = true;
            if v.len() != 2 {
                return Err("LCP MRU option must be 2 bytes".into());
            }
            let m = u16::from_be_bytes([v[0], v[1]]) as usize;
            if m == 0 {
                return Err("LCP MRU must be nonzero".into());
            }
            peer_mru = Some(m);
        }
    }
    // Default to the RFC 1661 value if the client did not advertise one, and cap
    // to the SSTP frame capacity.
    let peer_recv_mru = peer_mru
        .unwrap_or(DEFAULT_PEER_MRU)
        .min(crate::router::SSTP_MAX_IPV4);
    let mru = MruSet {
        local_recv_mru,
        peer_recv_mru,
    };
    write_data(
        tls,
        &ppp(
            p::PROTO_LCP,
            &p::build_lcp(
                p::LcpCode::ConfigureAck as u8,
                client_lcp.id,
                &client_lcp.data,
            )?,
        ),
    )
    .await?;

    // Wait for the client's Configure-Ack of OUR Configure-Request (id 1).
    // Do NOT proceed to CHAP until LCP is opened both ways.
    let mut lcp_opened = false;
    let mut tries = 0;
    while !lcp_opened {
        tries += 1;
        if tries > 16 {
            return Err("LCP not acknowledged".into());
        }
        let d = read_proto(tls, buf, deadline, p::PROTO_LCP).await?;
        let (_lp, lpay) = p::split(&d)?;
        let l = p::parse_lcp(lpay)?;
        if l.code == p::LcpCode::ConfigureAck as u8 && l.id == 1 && l.data == lcp_opts {
            lcp_opened = true;
        }
    }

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
    let username =
        String::from_utf8(cr.name.clone()).map_err(|_| "invalid username encoding".to_string())?;
    let user = users
        .users
        .get(&username)
        .ok_or_else(|| "unknown user".to_string())?;
    if !user.enabled {
        return Err("user disabled".into());
    }
    let nt_hash = crate::auth::parse_nt_hash(&user.nt_hash)?;
    let peer_challenge: [u8; 16] = cr.value[0..16].try_into().unwrap();
    let mut nt_response = [0u8; 24];
    nt_response.copy_from_slice(&cr.value[24..48]);
    let challenge = crate::mschapv2::challenge_hash(&peer_challenge, &server_challenge, &username);
    if !crate::mschapv2::verify_nt_response(&nt_hash, &challenge, &nt_response) {
        return Err("authentication failed".into());
    }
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

    // ---- Call Connected (Crypto Binding) ----
    let (cc, cc_raw) = read_control(tls, buf, deadline).await?;
    if cc.msg_type != MessageType::CallConnected {
        return Err("expected Call Connected".into());
    }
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

    // ---- reserve IP (RAII) ----
    let fixed = user
        .ip
        .as_ref()
        .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok());
    let reservation = reg.reserve(&username, fixed, alloc)?;
    let assigned = reservation.ip;

    // ---- IPCP: both-side Configure, finite retries, absolute deadline ----
    // Server Configure-Request carries only the server IP-Address; DNS is
    // provided via Configure-Nak when the peer requests it (RFC 1877).
    let ipcp_opts = vec![(p::IPCP_OPT_IP_ADDRESS, cfg.server_ip.octets().to_vec())];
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
    write_data(
        tls,
        &ppp(p::PROTO_IPCP, &p::build_ipcp_request(3, &ipcp_opts)?),
    )
    .await?;
    let mut server_ack_ok = false;
    let mut client_ack_ok = false;
    let mut tries = 0;
    while !(server_ack_ok && client_ack_ok) {
        tries += 1;
        if tries > 16 {
            return Err("IPCP negotiation failed".into());
        }
        let d = read_proto(tls, buf, deadline, p::PROTO_IPCP).await?;
        let (_pr, cpl) = p::split(&d)?;
        let r = p::parse_ipcp_configure(cpl)?;
        match r.code {
            p::IPCP_ACK if r.id == 3 => {
                // Identifier AND full option content must match what we sent.
                if r.options == ipcp_opts {
                    server_ack_ok = true;
                }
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
                    client_ack_ok = false;
                    write_data(tls, &ppp(p::PROTO_IPCP, &p::build_ipcp_reject(r.id, &rej)?))
                        .await?;
                } else if req_ip == Some(assigned) && dns_ok {
                    client_ack_ok = true;
                    write_data(
                        tls,
                        &ppp(p::PROTO_IPCP, &p::build_ipcp_ack(r.id, &r.options)?),
                    )
                    .await?;
                } else {
                    client_ack_ok = false;
                    let mut nak = vec![(p::IPCP_OPT_IP_ADDRESS, assigned.octets().to_vec())];
                    nak.extend(dns_opts.iter().cloned());
                    write_data(tls, &ppp(p::PROTO_IPCP, &p::build_ipcp_nak(r.id, &nak)?)).await?;
                }
            }
            _ => {}
        }
    }
    // IPCP is Opened only now (both sides acknowledged).

    let gate = crate::session::SessionGate::new()
        .with_authenticated()
        .with_crypto_binding_verified()
        .with_lcp_opened()
        .with_ipcp_opened()
        .with_unique_ip_reserved(reservation.alive_flag())
        .with_closing(closing);
    Ok((gate, reservation, mru))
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
        let _ = tls.write_all(&p).await;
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
