//! Users-mode WSTP server runtime (shared by the standalone PoC
//! binary and the integrated sstp-usernet server): hot-reloadable
//! user store, per-user session limits, revocation termination.
//!
//! Termination policy on reload: sessions whose key no longer
//! authenticates OR whose user lost the socks5-e1 grant are
//! terminated. Egress ACL changes apply at connect time only;
//! already-established upstream connections are not re-evaluated
//! against a new ACL.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::adapter::PipeStream;
use crate::relay::EgressPolicy;
use crate::users::UserStore;

#[derive(Clone)]
pub struct UsersRuntime {
    store: Arc<crate::users::UserStore>,
    tracker: Arc<std::sync::Mutex<crate::users::SessionTracker>>,
    registry:
        Arc<std::sync::Mutex<std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>>>>,
    base_policy: crate::relay::EgressPolicy,
    gateway: crate::relay::GatewayConfig,
    internal_resolver: Option<Arc<dyn crate::relay::InternalResolver>>,
    next_sid: Arc<std::sync::atomic::AtomicU64>,
}

/// RAII session registration: release + registry removal happen on
/// drop, including panic/abort paths after registration.
struct SessionGuard {
    tracker: Arc<std::sync::Mutex<crate::users::SessionTracker>>,
    registry:
        Arc<std::sync::Mutex<std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>>>>,
    user: String,
    sid: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .release(&self.user, self.sid);
        self.registry
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.sid);
    }
}

/// RAII ownership guard for one CONNECT's resolver context. When the CONNECT
/// scope ends (normal completion, early error, or cancellation), setting the
/// per-CONNECT cancel flag lets an internal resolver that still holds the
/// context (or a task it spawned) observe that this CONNECT is over.
/// Revocation keeps its explicit `term_rx` handling; each CONNECT has its own
/// flag, so one CONNECT's normal end cannot affect another CONNECT's lifetime.
struct ResolverCancelGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for ResolverCancelGuard {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Runs one WSTP CONNECT (or UDP stream) after the caller has registered the
/// session, re-authorizes against the latest store generation, and relays the
/// connection. This is the real users-mode CONNECT path. For TCP CONNECTs it
/// installs the per-CONNECT resolver cancel guard so normal termination is
/// propagated to a resolver holding the context, not just revocation.
async fn users_connect_relay<S>(
    mut tls: S,
    rt: &UsersRuntime,
    spki: &[u8],
    username: &str,
    sid: u64,
    term_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), ()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tokio::io::AsyncWriteExt as _;

    let opcode_req =
        tokio::time::timeout(Duration::from_secs(10), crate::relay::read_opcode(&mut tls)).await;
    let opcode = match opcode_req {
        Ok(Ok(op)) => op,
        _ => return Err(()),
    };

    if opcode == crate::relay::CONTROL_UDP {
        let snap2 = rt.store.snapshot();
        let user2 = match snap2.authenticate(spki) {
            Some(u) if u.name == username && snap2.authorize(spki, "socks5-e1") => u.clone(),
            _ => {
                let _ = tls.write_all(&[crate::relay::STATUS_DENIED]).await;
                return Err(());
            }
        };
        let eff_policy =
            crate::relay::EgressPolicy::restrict_by_user(&rt.base_policy, &user2.allow_cidrs);
        if tls.write_all(&[crate::relay::STATUS_OK]).await.is_err() {
            return Err(());
        }
        let _ = tls.flush().await;
        let udp_fut =
            crate::relay::handle_udp_stream_with_gateway(tls, eff_policy, rt.gateway.clone());
        tokio::pin!(udp_fut);
        tokio::select! {
            biased;
            _ = term_rx.changed() => {
                eprintln!("wstp-serve[users]: udp session {sid} terminated by reload/revocation");
            }
            _ = &mut udp_fut => {}
        }
        return Ok(());
    }

    let (addr, port) = match tokio::time::timeout(
        Duration::from_secs(10),
        crate::relay::read_connect_rest(&mut tls, opcode, 255),
    )
    .await
    {
        Ok(Ok(v)) => v,
        _ => return Err(()),
    };

    let snap2 = rt.store.snapshot();
    let user2 = match snap2.authenticate(spki) {
        Some(u) if u.name == username && snap2.authorize(spki, "socks5-e1") => u.clone(),
        _ => {
            let _ = tls.write_all(&[crate::relay::STATUS_DENIED]).await;
            return Err(());
        }
    };
    // Per-user allow_cidrs restrict the base (R1); empty = no restriction.
    let eff_policy =
        crate::relay::EgressPolicy::restrict_by_user(&rt.base_policy, &user2.allow_cidrs);

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _cancel_guard = ResolverCancelGuard(Arc::clone(&cancel));
    // internal_resolver is intentionally still None: the real server has no
    // reservation binding at this call site. Passing an unbound binding keeps
    // the resolver fail-closed if a future wiring enables it; the external
    // path is unaffected because no resolver is consulted.
    let ctx = crate::relay::ResolverContext {
        addr: addr.clone(),
        port,
        principal: username.to_string(),
        session_id: sid,
        authz_generation: snap2.generation,
        policy: eff_policy.clone(),
        binding: crate::relay::SessionBinding::unbound(),
        deadline: Instant::now() + Duration::from_secs(10),
        cancel: Arc::clone(&cancel),
    };
    let connect_fut = crate::relay::connect_egress_with_internal(
        ctx,
        &eff_policy,
        Some(&rt.gateway),
        rt.internal_resolver.as_deref(),
        Duration::from_secs(10),
    );
    tokio::pin!(connect_fut);
    let upstream = match tokio::select! {
        biased;
        _ = term_rx.changed() => {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!("wstp-serve[users]: session {sid} terminated before connect completed");
            return Err(());
        }
        r = &mut connect_fut => r,
    } {
        Ok(upstream) => upstream,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let _ = tls.write_all(&[crate::relay::STATUS_DENIED]).await;
            return Err(());
        }
        Err(_) => {
            let _ = tls.write_all(&[crate::relay::STATUS_FAILED]).await;
            return Err(());
        }
    };
    if tls.write_all(&[crate::relay::STATUS_OK]).await.is_err() {
        return Err(());
    }
    let _ = tls.flush().await;
    let relay_fut =
        crate::relay::relay_bidirectional(tls, upstream, crate::relay::RelayLimits::disabled(), 0);
    tokio::pin!(relay_fut);
    tokio::select! {
        biased;
        _ = term_rx.changed() => {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!("wstp-serve[users]: session {sid} terminated by reload/revocation");
        }
        r = &mut relay_fut => {
            if let Err(e) = r {
                eprintln!("wstp-serve[users]: relay ended: {e}");
            }
        }
    }
    Ok(())
}

pub async fn handle_users_stream(
    tls: tokio_rustls::server::TlsStream<crate::adapter::PipeStream>,
    rt: UsersRuntime,
    sid: u64,
) {
    let spki = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.as_ref().to_vec());
    let Some(spki) = spki else {
        eprintln!("wstp-serve[users]: no client SPKI presented");
        return;
    };
    let (username, max_sessions) = {
        let snap = rt.store.snapshot();
        match snap.authenticate(&spki) {
            Some(u) if snap.authorize(&spki, "socks5-e1") => (u.name.clone(), u.max_sessions),
            _ => {
                eprintln!("wstp-serve[users]: authentication/authorization failed");
                return;
            }
        }
    };
    if !rt
        .tracker
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .try_acquire(&username, &spki, sid, max_sessions)
    {
        eprintln!("wstp-serve[users]: per-user session limit reached for {username}");
        return;
    }
    let (term_tx, mut term_rx) = tokio::sync::watch::channel(false);
    rt.registry
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(sid, term_tx);
    let _guard = SessionGuard {
        tracker: rt.tracker.clone(),
        registry: rt.registry.clone(),
        user: username.clone(),
        sid,
    };
    // The real CONNECT path: re-authorizes against the latest store
    // generation, installs the per-CONNECT resolver cancel guard for TCP
    // CONNECTs, and relays. Normal completion propagates termination to a
    // resolver holding the context; revocation keeps its explicit term_rx
    // handling. _guard drops here: tracker release + registry removal (RAII).
    let relay_result = users_connect_relay(tls, &rt, &spki, &username, sid, &mut term_rx).await;
    let _ = relay_result;
}

/// Full users-mode serve loop: Engine.IO (axum or axum-server TLS)
/// with hot-reload task. Returns only on bind failure or shutdown of
/// the underlying server.
pub async fn serve_users(listen: SocketAddr, cfg: UsersServeConfig) -> io::Result<()> {
    let rt = UsersRuntime {
        store: cfg.store.clone(),
        tracker: Arc::new(Mutex::new(crate::users::SessionTracker::new())),
        registry: Arc::new(Mutex::new(HashMap::new())),
        base_policy: cfg.base_policy.clone(),
        gateway: cfg.gateway.clone(),
        internal_resolver: cfg.internal_resolver.clone(),
        next_sid: Arc::new(AtomicU64::new(1)),
    };
    if let Some(path) = &cfg.users_path {
        let rt2 = rt.clone();
        let path = path.clone();
        let reload_sec = cfg.reload_sec.max(1);
        tokio::spawn(async move {
            let mut last_err = String::new();
            let mut last_text: Option<String> = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(reload_sec)).await;
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) => {
                        let msg = format!("read users file: {e}");
                        if msg != last_err {
                            eprintln!("wstp-serve[users]: reload of {} rejected, keeping previous generation: {msg}", path.display());
                            last_err = msg;
                        }
                        continue;
                    }
                };
                if last_text.as_deref() == Some(text.as_str()) {
                    continue;
                }
                match crate::users::load_users_str(&text) {
                    Ok(snap) => {
                        last_text = Some(text);
                        rt2.store.replace(snap);
                        let current = rt2.store.snapshot();
                        eprintln!(
                            "wstp-serve[users]: reloaded {} generation={}",
                            path.display(),
                            current.generation
                        );
                        let sessions = rt2
                            .tracker
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .all_sessions();
                        for (sid, spki) in sessions {
                            if !current.authorize(&spki, "socks5-e1") {
                                if let Some(tx) = rt2
                                    .registry
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .get(&sid)
                                {
                                    let _ = tx.send(true);
                                }
                            }
                        }
                        last_err.clear();
                    }
                    Err(e) => {
                        if e != last_err {
                            eprintln!("wstp-serve[users]: reload of {} rejected, keeping previous generation: {e}", path.display());
                            last_err = e;
                        }
                    }
                }
            }
        });
    }
    let scfg = crate::rpk::server_config_users(&cfg.identity, cfg.store.clone())
        .map_err(io::Error::other)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(scfg);
    let on_stream = Arc::new(move |stream: PipeStream| {
        let acceptor = acceptor.clone();
        let rt = rt.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(stream))
                .await
            {
                Ok(Ok(tls)) => {
                    eprintln!(
                        "wstp-e0 serve: inner TLS established {:?}",
                        tls.get_ref().1.protocol_version()
                    );
                    let sid = rt
                        .next_sid
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    handle_users_stream(tls, rt, sid).await;
                }
                Ok(Err(e)) => eprintln!("wstp-e0 serve: inner TLS rejected: {e}"),
                Err(_) => eprintln!("wstp-e0 serve: inner TLS handshake timeout"),
            }
        });
    }) as crate::engine_server::StreamHandler;
    let handler = Arc::new(
        crate::engine_server::WstpHandler::new(on_stream)
            .with_limits(cfg.queue_capacity, cfg.max_message)
            .with_max_sessions(cfg.max_sessions),
    );
    let app = crate::engine_server::router_with_path(
        handler,
        cfg.transports.clone(),
        cfg.engine_max_buffer,
        cfg.req_path.as_deref(),
    );
    if let Some((cert, key)) = &cfg.outer_tls {
        let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key)
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        axum_server::bind_rustls::<SocketAddr>(listen, tls_config)
            .serve(app.into_make_service())
            .await
    } else {
        let listener = tokio::net::TcpListener::bind(listen).await?;
        axum::serve(listener, app).await
    }
}

pub struct UsersServeConfig {
    pub identity: crate::keys::IdentityKey,
    pub store: Arc<UserStore>,
    pub users_path: Option<PathBuf>,
    pub reload_sec: u64,
    pub base_policy: EgressPolicy,
    pub gateway: crate::relay::GatewayConfig,
    pub internal_resolver: Option<Arc<dyn crate::relay::InternalResolver>>,
    pub max_sessions: usize,
    pub queue_capacity: usize,
    pub max_message: usize,
    pub transports: Vec<engineioxide::TransportType>,
    pub req_path: Option<String>,
    pub outer_tls: Option<(PathBuf, PathBuf)>,
    pub engine_max_buffer: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::{
        AllowList, BoxedStream, GatewayConfig, InternalResolver, ResolveFuture, ResolverContext,
    };
    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};
    use tokio::sync::watch;

    fn test_spki() -> Vec<u8> {
        let mut k = [
            0x30u8, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ]
        .to_vec();
        k.extend_from_slice(&[0x11u8; 32]);
        k
    }

    struct RecordingResolver {
        seen: Arc<Mutex<Option<ResolverContext>>>,
        held_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
        stream: Arc<Mutex<Option<BoxedStream>>>,
    }

    impl InternalResolver for RecordingResolver {
        fn resolve(&self, ctx: ResolverContext) -> ResolveFuture {
            *self.seen.lock().unwrap() = Some(ctx.clone());
            *self.held_cancel.lock().unwrap() = Some(Arc::clone(&ctx.cancel));
            let stream = self.stream.clone();
            Box::pin(async move {
                let s = stream.lock().unwrap().take().expect("mock stream");
                Ok(Some(s))
            })
        }
    }

    fn test_runtime_with_policy<R: InternalResolver + 'static>(
        resolver: Option<Arc<R>>,
        base_policy: EgressPolicy,
    ) -> UsersRuntime {
        let spki = test_spki();
        let text = format!(
            "[users.alice]\nkeys = [\"{}\"]\ngrants = [\"socks5-e1\"]\n",
            hex::encode(spki)
        );
        let snap = crate::users::load_users_str(&text).expect("test users");
        UsersRuntime {
            store: Arc::new(crate::users::UserStore::from_snapshot(snap)),
            tracker: Arc::new(Mutex::new(crate::users::SessionTracker::new())),
            registry: Arc::new(Mutex::new(HashMap::new())),
            base_policy,
            gateway: GatewayConfig::default(),
            internal_resolver: resolver.map(|r| r as Arc<dyn InternalResolver>),
            next_sid: Arc::new(AtomicU64::new(1)),
        }
    }

    fn test_runtime<R: InternalResolver + 'static>(resolver: Option<Arc<R>>) -> UsersRuntime {
        test_runtime_with_policy(
            resolver,
            EgressPolicy {
                allow: AllowList::Unset,
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
        )
    }

    #[tokio::test]
    async fn users_connect_normal_end_cancels_own_resolver() {
        let (mut client, server_side) = duplex(1024);
        let (resolver_side, mut peer) = duplex(1024);
        let resolver = Arc::new(RecordingResolver {
            seen: Arc::new(Mutex::new(None)),
            held_cancel: Arc::new(Mutex::new(None)),
            stream: Arc::new(Mutex::new(Some(Box::pin(resolver_side)))),
        });
        let rt = test_runtime(Some(Arc::clone(&resolver)));
        let (_term_tx, mut term_rx) = watch::channel(false);
        let spki = test_spki();

        client
            .write_all(&crate::relay::encode_connect("127.0.0.1", 12345))
            .await
            .unwrap();

        let handle = tokio::spawn(async move {
            users_connect_relay(server_side, &rt, &spki, "alice", 42, &mut term_rx).await
        });

        let mut status = [0u8; 1];
        client.read_exact(&mut status).await.unwrap();
        assert_eq!(status[0], crate::relay::STATUS_OK);

        client.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        peer.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        // Normal end: half-close the client direction and drop the resolver
        // peer so both relay directions reach EOF and the helper returns.
        client.shutdown().await.unwrap();
        drop(peer);
        handle.await.unwrap().expect("normal CONNECT completion");

        let seen = resolver.seen.lock().unwrap().clone().expect("seen ctx");
        assert_eq!(seen.principal, "alice");
        assert_eq!(seen.session_id, 42);
        let held = resolver
            .held_cancel
            .lock()
            .unwrap()
            .clone()
            .expect("held cancel");
        assert!(held.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn users_connect_cancel_is_per_connect() {
        // CONNECT 1 ends normally; its resolver flag is true.
        let (mut c1, s1) = duplex(1024);
        let (r1, mut p1) = duplex(1024);
        let res1 = Arc::new(RecordingResolver {
            seen: Arc::new(Mutex::new(None)),
            held_cancel: Arc::new(Mutex::new(None)),
            stream: Arc::new(Mutex::new(Some(Box::pin(r1)))),
        });
        let rt1 = test_runtime(Some(Arc::clone(&res1)));
        let (_tx1, mut tr1) = watch::channel(false);
        let spki1 = test_spki();
        c1.write_all(&crate::relay::encode_connect("127.0.0.1", 1))
            .await
            .unwrap();
        let h1 = tokio::spawn(async move {
            users_connect_relay(s1, &rt1, &spki1, "alice", 42, &mut tr1).await
        });
        let mut st = [0u8; 1];
        c1.read_exact(&mut st).await.unwrap();
        assert_eq!(st[0], crate::relay::STATUS_OK);
        c1.write_all(b"a").await.unwrap();
        let mut b = [0u8; 1];
        p1.read_exact(&mut b).await.unwrap();
        c1.shutdown().await.unwrap();
        drop(p1);
        h1.await.unwrap().expect("CONNECT 1 normal completion");
        let cancel1 = res1.held_cancel.lock().unwrap().clone().expect("cancel1");

        // CONNECT 2 starts while cancel1 is already true; its own flag must be
        // false until its normal end, then true. This proves per-CONNECT state.
        let (mut c2, s2) = duplex(1024);
        let (r2, mut p2) = duplex(1024);
        let res2 = Arc::new(RecordingResolver {
            seen: Arc::new(Mutex::new(None)),
            held_cancel: Arc::new(Mutex::new(None)),
            stream: Arc::new(Mutex::new(Some(Box::pin(r2)))),
        });
        let rt2 = test_runtime(Some(Arc::clone(&res2)));
        let (_tx2, mut tr2) = watch::channel(false);
        let spki2 = test_spki();
        c2.write_all(&crate::relay::encode_connect("127.0.0.1", 2))
            .await
            .unwrap();
        let h2 = tokio::spawn(async move {
            users_connect_relay(s2, &rt2, &spki2, "alice", 43, &mut tr2).await
        });
        let mut st = [0u8; 1];
        c2.read_exact(&mut st).await.unwrap();
        assert_eq!(st[0], crate::relay::STATUS_OK);
        {
            let held = res2.held_cancel.lock().unwrap().clone().expect("cancel2");
            assert!(!held.load(std::sync::atomic::Ordering::SeqCst));
        }
        c2.write_all(b"b").await.unwrap();
        let mut b = [0u8; 1];
        p2.read_exact(&mut b).await.unwrap();
        c2.shutdown().await.unwrap();
        drop(p2);
        h2.await.unwrap().expect("CONNECT 2 normal completion");
        let cancel2 = res2.held_cancel.lock().unwrap().clone().expect("cancel2");
        assert!(cancel2.load(std::sync::atomic::Ordering::SeqCst));
        assert!(cancel1.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn users_connect_none_resolver_uses_external_path() {
        // Default path: internal_resolver = None must still connect out and
        // relay normally, with the per-CONNECT guard not interfering.
        let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = echo.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).await.unwrap();
            stream.write_all(&buf[..n]).await.unwrap();
        });

        let (mut client, server_side) = duplex(1024);
        let rt = test_runtime_with_policy(
            None::<Arc<RecordingResolver>>,
            EgressPolicy {
                allow: AllowList::Explicit(vec![(Ipv4Addr::new(127, 0, 0, 1), 32)]),
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
        );
        let (_term_tx, mut term_rx) = watch::channel(false);
        let spki = test_spki();
        client
            .write_all(&crate::relay::encode_connect(
                &echo_addr.ip().to_string(),
                echo_addr.port(),
            ))
            .await
            .unwrap();

        let handle = tokio::spawn(async move {
            users_connect_relay(server_side, &rt, &spki, "alice", 44, &mut term_rx).await
        });

        let mut status = [0u8; 1];
        client.read_exact(&mut status).await.unwrap();
        assert_eq!(status[0], crate::relay::STATUS_OK);

        client.write_all(b"ext").await.unwrap();
        let mut buf = [0u8; 3];
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ext");

        client.shutdown().await.unwrap();
        handle
            .await
            .unwrap()
            .expect("normal external CONNECT completion");
    }
}
