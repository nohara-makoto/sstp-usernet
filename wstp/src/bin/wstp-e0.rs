#![forbid(unsafe_code)]
//! WSTP E0 PoC binary: genkey / serve / connect.
//! Inner TLS 1.3 RPK over Engine.IO v4 (WebSocket or Polling).
use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use wstp_experimental::keys::{generate_identity, identity_from_der, IdentityKey};
use wstp_experimental::rpk::{client_config, server_config, server_name};

#[cfg(feature = "engineio-client")]
async fn engine_connect(
    url: &str,
    transport: wstp_experimental::engine_client::ClientTransport,
    outer_ca: Option<Vec<u8>>,
) -> Result<
    (
        socketio_next::engineio::Client,
        wstp_experimental::adapter::PipeStream,
    ),
    String,
> {
    wstp_experimental::engine_client::connect_with_outer_ca(
        url,
        transport,
        wstp_experimental::adapter::DEFAULT_QUEUE_CAPACITY,
        wstp_experimental::adapter::DEFAULT_MAX_MESSAGE,
        outer_ca.as_deref(),
    )
    .await
}

fn apply_cli_path(url: String, args: &[String]) -> String {
    match arg(args, "--path") {
        Some(p) => match wstp_experimental::engine_client::apply_path(&url, &p) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("--path: {e}");
                std::process::exit(2);
            }
        },
        None => url,
    }
}

fn outer_ca_arg(args: &[String]) -> Option<Vec<u8>> {
    arg(args, "--outer-ca").map(|p| std::fs::read(&p).expect("--outer-ca file readable"))
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn load_identity(prefix: &str) -> IdentityKey {
    let pkcs8 = std::fs::read(format!("{prefix}.pkcs8.der")).expect("read pkcs8");
    let spki = std::fs::read(format!("{prefix}.spki.der")).expect("read spki");
    let identity = identity_from_der(pkcs8, spki);
    wstp_experimental::keys::verify_pair(&identity).expect("key pair correspondence");
    identity
}

fn write_new(path: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("create {path}: {e}"))?;
    f.write_all(bytes)
        .map_err(|e| format!("write {path}: {e}"))?;
    Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "genkey" => {
            let out = arg(&args, "--out").expect("--out PREFIX");
            let id = generate_identity().expect("genkey");
            wstp_experimental::keys::verify_pair(&id).expect("generated pair correspondence");
            // Never overwrite: create_new + restrictive modes from creation.
            if let Err(e) = write_new(&format!("{out}.pkcs8.der"), &id.pkcs8_der, 0o600) {
                eprintln!("genkey: {e}");
                std::process::exit(1);
            }
            if let Err(e) = write_new(&format!("{out}.spki.der"), &id.spki_der, 0o644) {
                eprintln!("genkey: {e} (private key file was created; remove both and retry)");
                std::process::exit(1);
            }
            println!(
                "wrote {out}.pkcs8.der {out}.spki.der spki_len={}",
                id.spki_der.len()
            );
        }
        "serve" => serve(&args).await,
        "connect" => connect(&args).await,
        "socks5" => socks5_cmd(&args).await,
        "http-connect" => http_connect_cmd(&args).await,
        "pubkey" => pubkey_cmd(&args),
        "admin-add-user" => admin_cmd(&args, AdminOp::AddUser),
        "admin-revoke" => admin_cmd(&args, AdminOp::Revoke),
        "admin-disable" => admin_cmd(&args, AdminOp::SetDisabled(true)),
        "admin-enable" => admin_cmd(&args, AdminOp::SetDisabled(false)),
        "admin-list" => admin_cmd(&args, AdminOp::List),
        _ => {
            eprintln!("usage: wstp-e0 genkey --out PREFIX | serve --listen ADDR --transport ws|polling|both [--mode echo|relay] [--allow-cidr NET/PREFIX] --key PREFIX --peer-spki FILE | connect --url URL --transport ws|polling --key PREFIX --peer-spki FILE | socks5 --listen 127.0.0.1:1080 --url URL --transport ws|polling --key PREFIX --peer-spki FILE");
            std::process::exit(2);
        }
    }
}

#[derive(Clone)]
struct UsersRuntime {
    store: Arc<wstp_experimental::users::UserStore>,
    tracker: Arc<std::sync::Mutex<wstp_experimental::users::SessionTracker>>,
    registry:
        Arc<std::sync::Mutex<std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>>>>,
    base_policy: wstp_experimental::relay::EgressPolicy,
    next_sid: Arc<std::sync::atomic::AtomicU64>,
}

/// RAII session registration: release + registry removal happen on
/// drop, including panic/abort paths after registration.
struct SessionGuard {
    tracker: Arc<std::sync::Mutex<wstp_experimental::users::SessionTracker>>,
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

async fn handle_users_stream(
    mut tls: tokio_rustls::server::TlsStream<wstp_experimental::adapter::PipeStream>,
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

    // Opcode (bounded), then re-authorize against the LATEST
    // generation before any relay starts.
    let opcode_req = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wstp_experimental::relay::read_opcode(&mut tls),
    )
    .await;
    let relay_result: Result<(), ()> = async move {
        let opcode = opcode_req.map_err(|_| ())?.map_err(|_| ())?;
        if opcode == wstp_experimental::relay::CONTROL_UDP {
            let snap2 = rt.store.snapshot();
            let user2 = match snap2.authenticate(&spki) {
                Some(u) if u.name == username && snap2.authorize(&spki, "socks5-e1") => u.clone(),
                _ => {
                    let _ = tls
                        .write_all(&[wstp_experimental::relay::STATUS_DENIED])
                        .await;
                    return Err(());
                }
            };
            let mut eff_policy = rt.base_policy.clone();
            eff_policy
                .allow_cidrs
                .extend(user2.allow_cidrs.iter().copied());
            if tls
                .write_all(&[wstp_experimental::relay::STATUS_OK])
                .await
                .is_err()
            {
                return Err(());
            }
            let _ = tls.flush().await;
            let udp_fut = wstp_experimental::relay::handle_udp_stream(tls, eff_policy);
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
        let (addr, port) = wstp_experimental::relay::read_connect_rest(&mut tls, opcode, 255)
            .await
            .map_err(|_| ())?;
        let snap2 = rt.store.snapshot();
        let user2 = match snap2.authenticate(&spki) {
            Some(u)
                if u.name == username && snap2.authorize(&spki, "socks5-e1") =>
            {
                u.clone()
            }
            _ => {
                let _ = tls.write_all(&[wstp_experimental::relay::STATUS_DENIED]).await;
                return Err(());
            }
        };
        let mut eff_policy = rt.base_policy.clone();
        eff_policy.allow_cidrs.extend(user2.allow_cidrs.iter().copied());
        match wstp_experimental::relay::connect_egress(&addr, port, &eff_policy, std::time::Duration::from_secs(10)).await {
            Ok(upstream) => {
                if tls.write_all(&[wstp_experimental::relay::STATUS_OK]).await.is_err() {
                    return Err(());
                }
                let _ = tls.flush().await;
                let relay_fut = wstp_experimental::relay::relay_bidirectional(
                    tls,
                    upstream,
                    std::time::Duration::from_secs(300),
                );
                tokio::pin!(relay_fut);
                tokio::select! {
                    biased;
                    _ = term_rx.changed() => {
                        eprintln!("wstp-serve[users]: session {sid} terminated by reload/revocation");
                    }
                    r = &mut relay_fut => {
                        let _ = r;
                    }
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let _ = tls.write_all(&[wstp_experimental::relay::STATUS_DENIED]).await;
                Err(())
            }
            Err(_) => {
                let _ = tls.write_all(&[wstp_experimental::relay::STATUS_FAILED]).await;
                Err(())
            }
        }
    }
    .await;
    let _ = relay_result;
    // _guard drops here: tracker release + registry removal (RAII).
}

async fn serve(args: &[String]) {
    let listen = arg(args, "--listen").expect("--listen");
    let transport = arg(args, "--transport").unwrap_or_else(|| "both".into());
    let key_prefix = arg(args, "--key").expect("--key");
    let identity = load_identity(&key_prefix);
    let users_path = arg(args, "--users");
    let peer_spki_arg = arg(args, "--peer-spki");
    if users_path.is_some() && peer_spki_arg.is_some() {
        eprintln!("serve: --users and --peer-spki are mutually exclusive");
        std::process::exit(2);
    }
    let reload_sec: u64 = match arg(args, "--users-reload-sec") {
        Some(v) => {
            if users_path.is_none() {
                eprintln!("serve: --users-reload-sec requires --users");
                std::process::exit(2);
            }
            let n: u64 = v.parse().expect("--users-reload-sec must be a number");
            if n == 0 {
                eprintln!("serve: --users-reload-sec must be >= 1");
                std::process::exit(2);
            }
            n
        }
        None => 5,
    };
    let users_store: Option<Arc<wstp_experimental::users::UserStore>> = match &users_path {
        Some(path) => {
            let snap = wstp_experimental::users::load_users_file(std::path::Path::new(path))
                .unwrap_or_else(|e| {
                    eprintln!("serve: failed to load --users {path}: {e}");
                    std::process::exit(1);
                });
            eprintln!(
                "wstp-e0 serve: loaded users file {path} ({} users, generation {})",
                snap.user_count(),
                snap.generation
            );
            Some(Arc::new(
                wstp_experimental::users::UserStore::from_snapshot(snap),
            ))
        }
        None => None,
    };
    let scfg = match &users_store {
        Some(store) => wstp_experimental::rpk::server_config_users(&identity, store.clone())
            .expect("server config (users)"),
        None => {
            let peer_spki =
                std::fs::read(peer_spki_arg.expect("--peer-spki required without --users"))
                    .unwrap();
            server_config(&identity, &peer_spki).expect("server config")
        }
    };
    let acceptor = TlsAcceptor::from(scfg);
    let mode = arg(args, "--mode").unwrap_or_else(|| "echo".into());
    if mode == "raw" && !cfg!(feature = "raw-echo") {
        eprintln!("serve: --mode raw is a test-only mode requiring --features raw-echo");
        std::process::exit(2);
    }
    if mode != "echo" && mode != "relay" && mode != "raw" {
        eprintln!("serve: unknown --mode {mode:?} (expected echo|relay|raw)");
        std::process::exit(2);
    }
    let mut policy = wstp_experimental::relay::EgressPolicy::default();
    if let Some(cidr) = arg(args, "--allow-cidr") {
        let (net_s, prefix_s) = cidr.split_once('/').expect("--allow-cidr NET/PREFIX");
        let net: std::net::Ipv4Addr = net_s.parse().expect("cidr network");
        let prefix: u8 = prefix_s.parse().expect("cidr prefix");
        if prefix > 32 {
            eprintln!("serve: --allow-cidr prefix must be <= 32");
            std::process::exit(2);
        }
        let mask: u32 = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        if u32::from(net) & !mask != 0 {
            eprintln!("serve: --allow-cidr {cidr} is not a network address (host bits set)");
            std::process::exit(2);
        }
        policy.allow_cidrs.push((net, prefix));
    }
    let users_runtime: Option<UsersRuntime> = users_store.as_ref().map(|store| UsersRuntime {
        store: store.clone(),
        tracker: Arc::new(std::sync::Mutex::new(
            wstp_experimental::users::SessionTracker::new(),
        )),
        registry: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        base_policy: policy.clone(),
        next_sid: Arc::new(std::sync::atomic::AtomicU64::new(1)),
    });
    // Hot-reload task: validate new file, swap on success only, then
    // terminate sessions whose key no longer authenticates.
    if let (Some(rt), Some(path)) = (users_runtime.clone(), users_path.clone()) {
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
                            eprintln!("wstp-serve[users]: reload of {path} rejected, keeping previous generation: {msg}");
                            last_err = msg;
                        }
                        continue;
                    }
                };
                if last_text.as_deref() == Some(text.as_str()) {
                    continue; // unchanged: no generation bump, no sweep
                }
                match wstp_experimental::users::load_users_str(&text) {
                    Ok(snap) => {
                        last_text = Some(text);
                        rt.store.replace(snap);
                        let current = rt.store.snapshot();
                        eprintln!(
                            "wstp-serve[users]: reloaded {path} generation={}",
                            current.generation
                        );
                        let sessions = rt
                            .tracker
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .all_sessions();
                        for (sid, spki) in sessions {
                            // Termination policy on reload: sessions whose
                            // key no longer authenticates OR whose user lost
                            // the socks5-e1 grant are terminated. Egress ACL
                            // changes apply at connect time only; already
                            // established upstream connections are not
                            // re-evaluated against the new ACL.
                            if !current.authorize(&spki, "socks5-e1") {
                                if let Some(tx) = rt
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
                            eprintln!("wstp-serve[users]: reload of {path} rejected, keeping previous generation: {e}");
                            last_err = e;
                        }
                    }
                }
            }
        });
    }
    let on_stream = Arc::new(move |stream: wstp_experimental::adapter::PipeStream| {
        let acceptor = acceptor.clone();
        let policy = policy.clone();
        let mode = mode.clone();
        let users_runtime = users_runtime.clone();
        tokio::spawn(async move {
            #[cfg(feature = "raw-echo")]
            if mode == "raw" {
                // No inner TLS: raw Engine.IO binary echo (interop tests).
                let mut stream = stream;
                let mut buf = [0u8; 8192];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                            let _ = stream.flush().await;
                        }
                    }
                }
                return;
            }
            match tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(stream))
                .await
            {
                Ok(Ok(mut tls)) => {
                    eprintln!(
                        "wstp-e0 serve: inner TLS established {:?}",
                        tls.get_ref().1.protocol_version()
                    );
                    if let Some(rt) = &users_runtime {
                        let sid = rt
                            .next_sid
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        handle_users_stream(tls, rt.clone(), sid).await;
                        return;
                    }
                    if mode == "relay" {
                        wstp_experimental::relay::handle_stream(
                            tls,
                            policy,
                            std::time::Duration::from_secs(10),
                            std::time::Duration::from_secs(300),
                        )
                        .await;
                        return;
                    }
                    let mut buf = [0u8; 8192];
                    loop {
                        match tls.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if tls.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                                let _ = tls.flush().await;
                            }
                        }
                    }
                }
                Ok(Err(e)) => eprintln!("wstp-e0 serve: inner TLS rejected: {e}"),
                Err(_) => eprintln!("wstp-e0 serve: inner TLS handshake timeout"),
            }
        });
    }) as wstp_experimental::engine_server::StreamHandler;
    let handler = Arc::new(wstp_experimental::engine_server::WstpHandler::new(
        on_stream,
    ));
    let transports = match transport.as_str() {
        "ws" | "websocket" => vec![engineioxide::TransportType::Websocket],
        "polling" => vec![engineioxide::TransportType::Polling],
        "both" => vec![
            engineioxide::TransportType::Polling,
            engineioxide::TransportType::Websocket,
        ],
        other => {
            eprintln!("serve: unknown --transport {other:?} (expected ws|polling|both)");
            std::process::exit(2);
        }
    };
    let app = match arg(args, "--path") {
        Some(p) => {
            if let Err(e) = wstp_experimental::engine_server::validate_engine_path(&p) {
                eprintln!("serve: --path: {e}");
                std::process::exit(2);
            }
            wstp_experimental::engine_server::router_with_path(handler, transports, 128, Some(&p))
        }
        None => wstp_experimental::engine_server::router(handler, transports, 128),
    };
    let outer_cert = arg(args, "--outer-tls-cert");
    let outer_key = arg(args, "--outer-tls-key");
    if outer_cert.is_some() != outer_key.is_some() {
        eprintln!("serve: --outer-tls-cert and --outer-tls-key must be given together");
        std::process::exit(2);
    }
    if let (Some(cert), Some(key)) = (outer_cert, outer_key) {
        let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key)
            .await
            .expect("outer TLS config from PEM");
        eprintln!("wstp-e0 serve: listening on {listen} transport={transport} outer-tls=on");
        axum_server::bind_rustls::<std::net::SocketAddr>(
            listen.parse().expect("listen addr"),
            tls_config,
        )
        .serve(app.into_make_service())
        .await
        .expect("serve (tls)");
        return;
    }
    let listener = tokio::net::TcpListener::bind(&listen).await.expect("bind");
    eprintln!("wstp-e0 serve: listening on {listen} transport={transport}");
    axum::serve(listener, app).await.expect("serve");
}

#[cfg(feature = "engineio-client")]
async fn connect(args: &[String]) {
    use wstp_experimental::engine_client::ClientTransport;
    let url = arg(args, "--url").expect("--url");
    if args.iter().any(|a| a == "--proxy-required") {
        if let Err(e) = wstp_experimental::engine_client::check_proxy_required(&url) {
            eprintln!("wstp-e0: {e}");
            std::process::exit(1);
        }
    }
    let url = apply_cli_path(url, args);
    let transport_s = arg(args, "--transport").unwrap_or_else(|| "ws".into());
    let transport = match transport_s.as_str() {
        "polling" => ClientTransport::Polling,
        "ws" | "websocket" => ClientTransport::WebSocket,
        other => {
            eprintln!("connect/socks5: unknown --transport {other:?} (expected ws|polling)");
            std::process::exit(2);
        }
    };
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let ccfg = client_config(&identity, &peer_spki).expect("client config");
    let out_file: Option<PathBuf> = arg(args, "--out-file").map(PathBuf::from);
    let (_client, stream) = engine_connect(&url, transport, outer_ca_arg(args))
        .await
        .expect("engine.io connect");
    let connector = TlsConnector::from(ccfg);
    let mut tls = connector
        .connect(server_name(), stream)
        .await
        .expect("inner TLS connect");
    eprintln!(
        "wstp-e0 connect: inner TLS established {:?}",
        tls.get_ref().1.protocol_version()
    );
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    tls.write_all(&payload).await.expect("write");
    tls.flush().await.expect("flush");
    let mut got = vec![0u8; payload.len()];
    if let Err(e) = tls.read_exact(&mut got).await {
        eprintln!("wstp-e0 connect: echo read failed (peer rejected?): {e}");
        std::process::exit(1);
    }
    assert_eq!(got, payload, "echo mismatch");
    if let Some(p) = out_file {
        std::fs::write(p, &got).unwrap();
    }
    println!(
        "WSTP_E0_CONNECT_OK transport={transport_s} bytes={}",
        got.len()
    );
}

#[cfg(not(feature = "engineio-client"))]
async fn connect(_args: &[String]) {
    eprintln!("connect requires --features engineio-client");
    std::process::exit(2);
}

#[cfg(feature = "engineio-client")]
async fn socks5_cmd(args: &[String]) {
    use wstp_experimental::engine_client::ClientTransport;
    let listen: std::net::SocketAddr = arg(args, "--listen")
        .expect("--listen")
        .parse()
        .expect("listen addr");
    assert!(
        listen.ip().is_loopback(),
        "socks5 listener must be loopback-only"
    );
    let url = arg(args, "--url").expect("--url");
    if args.iter().any(|a| a == "--proxy-required") {
        if let Err(e) = wstp_experimental::engine_client::check_proxy_required(&url) {
            eprintln!("wstp-e0: {e}");
            std::process::exit(1);
        }
    }
    let url = apply_cli_path(url, args);
    let transport_s = arg(args, "--transport").unwrap_or_else(|| "ws".into());
    let transport = match transport_s.as_str() {
        "polling" => ClientTransport::Polling,
        "ws" | "websocket" => ClientTransport::WebSocket,
        other => {
            eprintln!("connect/socks5: unknown --transport {other:?} (expected ws|polling)");
            std::process::exit(2);
        }
    };
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let ccfg = client_config(&identity, &peer_spki).expect("client config");
    let connector = TlsConnector::from(ccfg);
    let outer_ca = outer_ca_arg(args);
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        let outer_ca = outer_ca.clone();
        async move {
            let (_c, stream) = engine_connect(&url, transport, outer_ca)
                .await
                .map_err(std::io::Error::other)?;
            connector
                .connect(server_name(), stream)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
        }
    };
    eprintln!("wstp-e0 socks5: listening on {listen} (loopback only)");
    let _ = wstp_experimental::socks5::run_socks5(
        listen,
        Arc::new(factory),
        std::time::Duration::from_secs(15),
    )
    .await;
    std::process::exit(1);
}

#[cfg(not(feature = "engineio-client"))]
async fn socks5_cmd(_args: &[String]) {
    eprintln!("socks5 requires --features engineio-client");
    std::process::exit(2);
}

#[cfg(feature = "engineio-client")]
async fn http_connect_cmd(args: &[String]) {
    use wstp_experimental::engine_client::ClientTransport;
    let listen: std::net::SocketAddr = arg(args, "--listen")
        .expect("--listen")
        .parse()
        .expect("listen addr");
    assert!(
        listen.ip().is_loopback(),
        "http-connect listener must be loopback-only"
    );
    let url = arg(args, "--url").expect("--url");
    if args.iter().any(|a| a == "--proxy-required") {
        if let Err(e) = wstp_experimental::engine_client::check_proxy_required(&url) {
            eprintln!("wstp-e0: {e}");
            std::process::exit(1);
        }
    }
    let url = apply_cli_path(url, args);
    let transport_s = arg(args, "--transport").unwrap_or_else(|| "ws".into());
    let transport = match transport_s.as_str() {
        "polling" => ClientTransport::Polling,
        "ws" | "websocket" => ClientTransport::WebSocket,
        other => {
            eprintln!("http-connect: unknown --transport {other:?} (expected ws|polling)");
            std::process::exit(2);
        }
    };
    let key_prefix = arg(args, "--key").expect("--key");
    let peer_spki = std::fs::read(arg(args, "--peer-spki").expect("--peer-spki")).unwrap();
    let identity = load_identity(&key_prefix);
    let ccfg = client_config(&identity, &peer_spki).expect("client config");
    let connector = TlsConnector::from(ccfg);
    let outer_ca = outer_ca_arg(args);
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        let outer_ca = outer_ca.clone();
        async move {
            let (_c, stream) = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                engine_connect(&url, transport, outer_ca),
            )
            .await
            .map_err(|_| std::io::Error::other("engine.io connect timeout"))?
            .map_err(std::io::Error::other)?;
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                connector.connect(server_name(), stream),
            )
            .await
            .map_err(|_| std::io::Error::other("inner TLS timeout"))?
            .map_err(|e| std::io::Error::other(e.to_string()))
        }
    };
    eprintln!("wstp-e0 http-connect: listening on {listen} (loopback only)");
    let _ = wstp_experimental::http_connect::run_http_connect(
        listen,
        Arc::new(factory),
        std::time::Duration::from_secs(15),
        256,
    )
    .await;
    std::process::exit(1);
}

#[cfg(not(feature = "engineio-client"))]
async fn http_connect_cmd(_args: &[String]) {
    eprintln!("http-connect requires --features engineio-client");
    std::process::exit(2);
}

fn spki_fingerprint_hex(spki: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(spki);
    hex::encode(digest)
}

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn spki_pem(spki: &[u8]) -> String {
    let b64 = b64_encode(spki);
    let mut pem = String::from("-----BEGIN PUBLIC KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).unwrap());
        pem.push('\n');
    }
    pem.push_str("-----END PUBLIC KEY-----\n");
    pem
}

/// Print public-key material only (never the private key): PEM SPKI,
/// SHA-256 fingerprint, and a users.toml fragment for the admin.
fn pubkey_cmd(args: &[String]) {
    let key_prefix = arg(args, "--key").expect("--key PREFIX");
    let identity = load_identity(&key_prefix);
    if let Err(e) = wstp_experimental::users::validate_spki_format(&identity.spki_der) {
        eprintln!("pubkey: {e}");
        std::process::exit(1);
    }
    print!("{}", spki_pem(&identity.spki_der));
    println!(
        "fingerprint-sha256: {}",
        spki_fingerprint_hex(&identity.spki_der)
    );
    let hex_key = hex::encode(&identity.spki_der);
    println!("spki-hex: {hex_key}");
    if let Some(user) = arg(args, "--user") {
        println!("# paste into users.toml under [users.{user}] (public key only)");
        println!("keys = [\"{hex_key}\"]");
    }
}

#[derive(Clone, Copy)]
enum AdminOp {
    AddUser,
    Revoke,
    SetDisabled(bool),
    List,
}

fn admin_pubkey_bytes(args: &[String]) -> Result<Vec<u8>, String> {
    if let Some(h) = arg(args, "--pubkey-hex") {
        let b = hex::decode(h.trim()).map_err(|e| format!("bad --pubkey-hex: {e}"))?;
        wstp_experimental::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    if let Some(f) = arg(args, "--pubkey-file") {
        let raw = std::fs::read(&f).map_err(|e| format!("read pubkey file: {e}"))?;
        let b = decode_pubkey_bytes(&raw)?;
        wstp_experimental::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    // --key PREFIX: read only the .spki.der side; never prints/loads the private half here.
    if let Some(prefix) = arg(args, "--key") {
        let b = std::fs::read(format!("{prefix}.spki.der"))
            .map_err(|e| format!("read spki file: {e}"))?;
        wstp_experimental::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    Err("one of --pubkey-hex/--pubkey-file/--key is required".into())
}

/// Load-modify-validate-atomic-replace of the users file. Concurrent
/// modification is detected by comparing file content before rename.
fn users_file_edit<F>(path: &str, edit: F) -> Result<String, String>
where
    F: FnOnce(&mut wstp_experimental::users::UsersTomlFile) -> Result<(), String>,
{
    let orig_text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::from("[users]\n"),
        Err(e) => return Err(format!("read users file: {e}")),
    };
    let mut file = wstp_experimental::users::parse_users_toml(&orig_text)?;
    edit(&mut file)?;
    let new_text = wstp_experimental::users::render_users_toml(&file)?;
    if new_text == orig_text {
        return Ok("unchanged".into());
    }
    let cur = std::fs::read_to_string(path).unwrap_or_default();
    let cur_cmp = if cur.is_empty() && orig_text == "[users]\n" {
        cur.clone()
    } else {
        cur
    };
    if cur_cmp != orig_text && !(orig_text == "[users]\n" && cur_cmp.is_empty()) {
        return Err("users file changed during edit; refusing to overwrite".into());
    }
    let tmp_path = format!("{path}.tmp.{}", std::process::id());
    write_new(&tmp_path, new_text.as_bytes(), 0o600)?;
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("rename users file: {e}")
    })?;
    Ok(format!("updated {path}"))
}

fn admin_cmd(args: &[String], op: AdminOp) {
    let path = arg(args, "--users").expect("--users FILE");
    let run = || -> Result<String, String> {
        match op {
            AdminOp::List => {
                let text =
                    std::fs::read_to_string(&path).map_err(|e| format!("read users file: {e}"))?;
                let file = wstp_experimental::users::parse_users_toml(&text)?;
                let mut out = String::new();
                for (name, u) in &file.users {
                    out.push_str(&format!(
                        "user {name} disabled={} max_sessions={} grants={} keys={} revoked={}\n",
                        u.disabled,
                        u.max_sessions,
                        u.grants.join(","),
                        u.keys.len(),
                        u.revoked_keys.len()
                    ));
                    for k in &u.keys {
                        let b = hex::decode(k).unwrap_or_default();
                        out.push_str(&format!(
                            "  key sha256:{}...\n",
                            &spki_fingerprint_hex(&b)[..16]
                        ));
                    }
                }
                Ok(out)
            }
            AdminOp::AddUser => {
                let name = arg(args, "--user").ok_or("--user required")?;
                let key = admin_pubkey_bytes(args)?;
                let hexkey = hex::encode(&key);
                users_file_edit(&path, |file| {
                    let entry = file.users.entry(name.clone()).or_default();
                    if entry.revoked_keys.iter().any(|k| k == &hexkey) {
                        eprintln!("admin: re-adding a previously revoked key for {name} (explicit reactivation)");
                        entry.revoked_keys.retain(|k| k != &hexkey);
                    }
                    if !entry.keys.contains(&hexkey) {
                        entry.keys.push(hexkey);
                    }
                    for grant in args
                        .windows(2)
                        .filter(|w| w[0] == "--grant")
                        .map(|w| w[1].clone())
                    {
                        if !entry.grants.contains(&grant) {
                            entry.grants.push(grant);
                        }
                    }
                    if let Some(ms) = arg(args, "--max-sessions") {
                        entry.max_sessions = ms
                            .parse()
                            .map_err(|_| "--max-sessions must be a number".to_string())?;
                    }
                    if let Some(cidr) = arg(args, "--allow-cidr") {
                        if !entry.allow_cidrs.contains(&cidr) {
                            entry.allow_cidrs.push(cidr);
                        }
                    }
                    Ok(())
                })
            }
            AdminOp::Revoke => {
                let name = arg(args, "--user").ok_or("--user required")?;
                let key = admin_pubkey_bytes(args)?;
                let hexkey = hex::encode(&key);
                users_file_edit(&path, |file| {
                    let entry = file.users.get_mut(&name).ok_or("unknown user")?;
                    if !entry.keys.contains(&hexkey) && !entry.revoked_keys.contains(&hexkey) {
                        return Err("key is not registered for this user".into());
                    }
                    entry.keys.retain(|k| k != &hexkey);
                    if !entry.revoked_keys.contains(&hexkey) {
                        entry.revoked_keys.push(hexkey);
                    }
                    Ok(())
                })
            }
            AdminOp::SetDisabled(disabled) => {
                let name = arg(args, "--user").ok_or("--user required")?;
                users_file_edit(&path, |file| {
                    let entry = file.users.get_mut(&name).ok_or("unknown user")?;
                    entry.disabled = disabled;
                    Ok(())
                })
            }
        }
    };
    match run() {
        Ok(msg) => print!("{msg}"),
        Err(e) => {
            eprintln!("admin: {e}");
            std::process::exit(1);
        }
    }
}

/// Decode a public key given as SPKI DER or PEM ("BEGIN PUBLIC KEY").
/// PEM is the distribution format from `pubkey`; DER/HEX remain
/// accepted for existing registrations. No private key material is
/// ever accepted here (PEM PRIVATE KEY blocks are rejected).
fn decode_pubkey_bytes(raw: &[u8]) -> Result<Vec<u8>, String> {
    let text = String::from_utf8_lossy(raw);
    if text.contains("BEGIN PUBLIC KEY") {
        let b64: String = text
            .lines()
            .filter(|l| !l.contains("-----"))
            .collect::<Vec<_>>()
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        b64_decode(&b64).ok_or_else(|| "invalid PEM base64".to_string())
    } else if text.contains("PRIVATE KEY") {
        Err("private key material must never be registered or uploaded".into())
    } else {
        Ok(raw.to_vec())
    }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0;
    while i < bytes.len() {
        let chunk = &bytes[i..(i + 4).min(bytes.len())];
        if chunk.len() < 2 {
            return None;
        }
        let mut vals = [0u32; 4];
        for (j, &c) in chunk.iter().enumerate() {
            vals[j] = if c == b'=' { 0 } else { val(c)? };
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if chunk.len() > 2 && chunk[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 && chunk[3] != b'=' {
            out.push(n as u8);
        }
        i += 4;
    }
    Some(out)
}
