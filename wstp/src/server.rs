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

pub async fn handle_users_stream(
    mut tls: tokio_rustls::server::TlsStream<crate::adapter::PipeStream>,
    rt: UsersRuntime,
    sid: u64,
) {
    use tokio::io::AsyncWriteExt as _;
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
    let gateway = rt.gateway.clone();
    let internal_resolver = rt.internal_resolver.clone();

    // Opcode (bounded), then re-authorize against the LATEST
    // generation before any relay starts.
    let opcode_req = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::relay::read_opcode(&mut tls),
    )
    .await;
    let relay_result: Result<(), ()> = async move {
        let opcode = opcode_req.map_err(|_| ())?.map_err(|_| ())?;
        if opcode == crate::relay::CONTROL_UDP {
            let snap2 = rt.store.snapshot();
            let user2 = match snap2.authenticate(&spki) {
                Some(u) if u.name == username && snap2.authorize(&spki, "socks5-e1") => u.clone(),
                _ => {
                    let _ = tls
                        .write_all(&[crate::relay::STATUS_DENIED])
                        .await;
                    return Err(());
                }
            };
            // Per-user allow_cidrs are a restriction on the base policy (R1):
            // non-empty intersects (no expansion), empty = no restriction.
            // Deny and global allow_public semantics remain base-owned.
            let eff_policy = crate::relay::EgressPolicy::restrict_by_user(
                &rt.base_policy,
                &user2.allow_cidrs,
            );
            if tls
                .write_all(&[crate::relay::STATUS_OK])
                .await
                .is_err()
            {
                return Err(());
            }
            let _ = tls.flush().await;
            let udp_fut =
                crate::relay::handle_udp_stream_with_gateway(tls, eff_policy, gateway.clone());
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
            std::time::Duration::from_secs(10),
            crate::relay::read_connect_rest(&mut tls, opcode, 255),
        )
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => return Err(()),
            Err(_) => return Err(()),
        };
        let snap2 = rt.store.snapshot();
        let user2 = match snap2.authenticate(&spki) {
            Some(u)
                if u.name == username && snap2.authorize(&spki, "socks5-e1") =>
            {
                u.clone()
            }
            _ => {
                let _ = tls.write_all(&[crate::relay::STATUS_DENIED]).await;
                return Err(());
            }
        };
        // Per-user allow_cidrs restrict the base (R1); empty = no restriction.
        let eff_policy = crate::relay::EgressPolicy::restrict_by_user(
            &rt.base_policy,
            &user2.allow_cidrs,
        );
        // R2/R5: pass the authenticated principal/session/authz generation and a
        // shared deadline/cancel to the resolver. The connect/relay are bounded
        // by the shared deadline/cancel; term/revocation cancels before/during
        // the connect and the relay. The resolver is fail-closed.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = crate::relay::ResolverContext {
            addr: addr.clone(),
            port,
            principal: username.clone(),
            session_id: sid,
            authz_generation: snap2.generation,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
            cancel: Arc::clone(&cancel),
        };
        let connect_fut = crate::relay::connect_egress_with_internal(
            ctx,
            &eff_policy,
            Some(&gateway),
            internal_resolver.as_deref(),
            std::time::Duration::from_secs(10),
        );
        tokio::pin!(connect_fut);
        let upstream = match tokio::select! {
            biased;
            _ = term_rx.changed() => {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                eprintln!(
                    "wstp-serve[users]: session {sid} terminated before connect completed"
                );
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
        let relay_fut = crate::relay::relay_bidirectional(
            tls,
            upstream,
            crate::relay::RelayLimits::disabled(),
            0,
        );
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
    .await;
    let _ = relay_result;
    // _guard drops here: tracker release + registry removal (RAII).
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
