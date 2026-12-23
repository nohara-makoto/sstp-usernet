//! WSTP client/key-management CLI commands, shared by the standalone
//! `wstp-e0` binary and the integrated `sstp-usernet` binary.
//! Entry point: `run(args)` where args[0] is the program name and
//! args[1] the subcommand (same convention as the standalone bin).

#[cfg(feature = "engineio-client")]
use std::path::PathBuf;
use std::sync::Arc;

use crate::keys::{generate_identity, identity_from_der, IdentityKey};
use crate::rpk::server_config;
#[cfg(feature = "engineio-client")]
use crate::rpk::{client_config, server_name};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;
#[cfg(feature = "engineio-client")]
use tokio_rustls::TlsConnector;

#[cfg(feature = "engineio-client")]
async fn engine_connect(
    url: &str,
    transport: crate::engine_client::ClientTransport,
    queue_capacity: usize,
    outer_ca: Option<Vec<u8>>,
) -> Result<(socketio_next::engineio::Client, crate::adapter::PipeStream), String> {
    crate::engine_client::connect_with_outer_ca(
        url,
        transport,
        queue_capacity,
        crate::adapter::DEFAULT_MAX_MESSAGE,
        outer_ca.as_deref(),
    )
    .await
}

/// Bounded Engine.IO queue capacity for CLI fronts/servers (1..=4096).
/// Default is the adapter default (256); 512/4096 are comparison configs. This is the WSTP analogue of the
/// SSTP inject-queue override and is never unbounded.
fn queue_capacity_arg(args: &[String]) -> usize {
    match arg(args, "--queue-capacity") {
        Some(s) => match s.parse::<usize>() {
            Ok(1..=4096) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("--queue-capacity must be 1..=4096");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("--queue-capacity must be an integer");
                std::process::exit(2);
            }
        },
        None => crate::adapter::DEFAULT_QUEUE_CAPACITY,
    }
}

#[cfg(feature = "engineio-client")]
fn apply_cli_path(url: String, args: &[String]) -> String {
    match arg(args, "--path") {
        Some(p) => match crate::engine_client::apply_path(&url, &p) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("--path: {e}");
                std::process::exit(2);
            }
        },
        None => url,
    }
}

#[cfg(feature = "engineio-client")]
fn outer_ca_arg(args: &[String]) -> Option<Vec<u8>> {
    arg(args, "--outer-ca").map(|p| std::fs::read(&p).expect("--outer-ca file readable"))
}

/// R29 P5 credit window (this side's advertised rx_capacity, per direction).
#[cfg(feature = "credits")]
fn credit_window_arg(args: &[String]) -> u64 {
    match arg(args, "--credit-window") {
        Some(s) => match s.parse::<u64>() {
            Ok(1..=16777216) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("--credit-window must be 1..=16777216");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("--credit-window must be an integer");
                std::process::exit(2);
            }
        },
        None => 65536,
    }
}

#[cfg(feature = "credits")]
fn credit_timeout_arg(args: &[String]) -> std::time::Duration {
    let secs: u64 = match arg(args, "--credit-timeout-sec") {
        Some(s) => match s.parse::<u64>() {
            Ok(1..=3600) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("--credit-timeout-sec must be 1..=3600");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("--credit-timeout-sec must be an integer");
                std::process::exit(2);
            }
        },
        None => 30,
    };
    std::time::Duration::from_secs(secs)
}

/// Per-session max TOTAL BYTES budget (not memory: in-flight memory is bounded
/// by window/max_frame/buffers; this bounds cumulative bytes per credit session).
/// Default 1 GiB (was 16 MiB, which capped every relay-credit session at
/// 16 MiB). Tunable via `--relay-credit-max-total` / `--credit-max-total`.
/// Raised to fix the R34 16 MiB transfer limitation; the memory, concurrency,
/// rate-limit and authentication bounds are unchanged.
#[cfg(any(feature = "relay-credits", feature = "credits"))]
fn credit_max_total(args: &[String], flag: &str) -> u64 {
    const MAX_TOTAL: u64 = 1 << 48; // 256 TiB; total-bytes budget, not memory
    match arg(args, flag) {
        Some(s) => match s.parse::<u64>() {
            Ok(1..=MAX_TOTAL) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("{flag} must be 1..={MAX_TOTAL}");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("{flag} must be an integer");
                std::process::exit(2);
            }
        },
        None => u64::MAX, // unlimited by default (P2: no session-terminating cumulative cap)
    }
}

/// R32 relay-credit configuration from CLI (feature-gated).
#[cfg(feature = "relay-credits")]
fn relay_credit_config(args: &[String]) -> crate::relay_credit::Config {
    let window: u64 = match arg(args, "--relay-credit-window") {
        Some(s) => match s.parse::<u64>() {
            Ok(1..=16_777_216) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("--relay-credit-window must be 1..=16777216");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("--relay-credit-window must be an integer");
                std::process::exit(2);
            }
        },
        None => 65536,
    };
    let idle_secs: u64 = match arg(args, "--relay-credit-idle-sec") {
        Some(s) => match s.parse::<u64>() {
            Ok(1..=3600) => s.parse().expect("range checked"),
            Ok(_) => {
                eprintln!("--relay-credit-idle-sec must be 1..=3600");
                std::process::exit(2);
            }
            Err(_) => {
                eprintln!("--relay-credit-idle-sec must be an integer");
                std::process::exit(2);
            }
        },
        None => 300,
    };
    crate::relay_credit::Config::new(
        window,
        65536,
        u32::MAX,
        credit_max_total(args, "--relay-credit-max-total"),
        std::time::Duration::from_secs(idle_secs),
    )
}

/// R32 credit option for a client front (feature-gated). `None` = legacy.
#[cfg(feature = "relay-credits")]
fn cli_relay_credit(args: &[String]) -> Option<crate::relay_credit::Config> {
    if args.iter().any(|a| a == "--credits") {
        Some(relay_credit_config(args))
    } else {
        None
    }
}

#[cfg(not(feature = "relay-credits"))]
#[allow(dead_code)] // stub for builds without the credit client paths
fn cli_relay_credit(args: &[String]) -> Option<()> {
    if args.iter().any(|a| a == "--credits") {
        eprintln!("--credits requires --features relay-credits");
        std::process::exit(2);
    }
    None
}

fn relay_limits_from_args(args: &[String]) -> crate::relay::RelayLimits {
    let parse = |flag: &str, name: &str| -> Option<std::time::Duration> {
        match arg(args, flag) {
            Some(s) => match s.parse::<u64>() {
                Ok(v) if (1..=3600).contains(&v) => Some(std::time::Duration::from_secs(v)),
                Ok(_) => {
                    eprintln!("{name} must be 1..=3600");
                    std::process::exit(2);
                }
                Err(_) => {
                    eprintln!("{name} must be an integer");
                    std::process::exit(2);
                }
            },
            None => None,
        }
    };
    crate::relay::RelayLimits::with_limits(
        parse("--relay-idle-sec", "--relay-idle-sec"),
        parse("--relay-write-stall-sec", "--relay-write-stall-sec"),
        parse("--relay-flush-stall-sec", "--relay-flush-stall-sec"),
    )
}

fn relay_option_present(args: &[String]) -> bool {
    [
        "--relay-idle-sec",
        "--relay-write-stall-sec",
        "--relay-flush-stall-sec",
    ]
    .iter()
    .any(|f| arg(args, f).is_some())
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn load_identity(prefix: &str) -> IdentityKey {
    let pkcs8 = std::fs::read(format!("{prefix}.pkcs8.der")).expect("read pkcs8");
    let spki = std::fs::read(format!("{prefix}.spki.der")).expect("read spki");
    let identity = identity_from_der(pkcs8, spki);
    crate::keys::verify_pair(&identity).expect("key pair correspondence");
    identity
}

fn write_new(path: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    let mut oo = std::fs::OpenOptions::new();
    oo.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        oo.mode(mode);
    }
    let mut f = oo.open(path).map_err(|e| format!("create {path}: {e}"))?;
    #[cfg(windows)]
    {
        // Harden BEFORE writing any secret bytes: the file exists
        // empty under the default inherited ACL only until this runs;
        // no key material is ever written before the ACL is restricted.
        // On failure the empty file is removed (fail closed, no
        // secret residue).
        if mode == 0o600 {
            if let Err(e) = harden_windows_file(path) {
                drop(f);
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
        }
    }
    if let Err(e) = f.write_all(bytes) {
        #[cfg(windows)]
        if mode == 0o600 {
            drop(f);
            let _ = std::fs::remove_file(path);
        }
        return Err(format!("write {path}: {e}"));
    }
    Ok(())
}

#[cfg(windows)]
fn harden_windows_file(path: &str) -> Result<(), String> {
    let user = std::env::var("USERNAME").map_err(|_| "USERNAME not set".to_string())?;
    let st = std::process::Command::new("icacls")
        .args([path, "/inheritance:r", "/grant:r", &format!("{user}:F")])
        .output()
        .map_err(|e| format!("icacls spawn: {e}"))?;
    if !st.status.success() {
        return Err(format!(
            "icacls failed ({}): {}",
            st.status,
            String::from_utf8_lossy(&st.stderr).trim()
        ));
    }
    Ok(())
}

pub async fn run(args: Vec<String>) {
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "genkey" => {
            let out = arg(&args, "--out").expect("--out PREFIX");
            let id = generate_identity().expect("genkey");
            crate::keys::verify_pair(&id).expect("generated pair correspondence");
            // Never overwrite: create_new + restrictive modes from creation.
            if let Err(e) = write_new(&format!("{out}.pkcs8.der"), &id.pkcs8_der, 0o600) {
                eprintln!("genkey: {e}");
                std::process::exit(1);
            }
            if let Err(e) = write_new(&format!("{out}.spki.der"), &id.spki_der, 0o644) {
                // No orphaned half-pair: remove the private key just
                // created so a retry starts from a clean slate.
                let _ = std::fs::remove_file(format!("{out}.pkcs8.der"));
                eprintln!("genkey: {e} (rolled back private key file)");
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
            eprintln!("usage: wstp-e0 genkey --out PREFIX | serve --listen ADDR --transport ws|polling|both [--mode echo|relay|credit] [--allow-cidr NET/PREFIX] --key PREFIX --peer-spki FILE | connect --url URL --transport ws|polling [--credit [--credit-bytes N]] --key PREFIX --peer-spki FILE | socks5 --listen 127.0.0.1:1080 --url URL --transport ws|polling --key PREFIX --peer-spki FILE");
            std::process::exit(2);
        }
    }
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
    let users_store: Option<Arc<crate::users::UserStore>> = match &users_path {
        Some(path) => {
            let snap =
                crate::users::load_users_file(std::path::Path::new(path)).unwrap_or_else(|e| {
                    eprintln!("serve: failed to load --users {path}: {e}");
                    std::process::exit(1);
                });
            eprintln!(
                "wstp-e0 serve: loaded users file {path} ({} users, generation {})",
                snap.user_count(),
                snap.generation
            );
            Some(Arc::new(crate::users::UserStore::from_snapshot(snap)))
        }
        None => None,
    };
    let scfg = match &users_store {
        Some(store) => crate::rpk::server_config_users(&identity, store.clone())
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
    if mode == "credit" && !cfg!(feature = "credits") {
        eprintln!("serve: --mode credit requires --features credits");
        std::process::exit(2);
    }
    if mode == "relay-credit" && !cfg!(feature = "relay-credits") {
        eprintln!("serve: --mode relay-credit requires --features relay-credits");
        std::process::exit(2);
    }
    if mode == "relay-yamux" && !cfg!(feature = "yamux-poc") {
        eprintln!("serve: --mode relay-yamux requires --features yamux-poc");
        std::process::exit(2);
    }
    if mode != "echo"
        && mode != "relay"
        && mode != "raw"
        && mode != "credit"
        && mode != "relay-credit"
        && mode != "relay-yamux"
    {
        eprintln!("serve: unknown --mode {mode:?} (expected echo|relay|raw|credit|relay-credit|relay-yamux)");
        std::process::exit(2);
    }
    #[cfg(feature = "relay-credits")]
    let relay_credit_cfg = if mode == "relay-credit" {
        Some(relay_credit_config(args))
    } else {
        None
    };
    #[cfg(feature = "credits")]
    let (credit_window, credit_timeout) = (credit_window_arg(args), credit_timeout_arg(args));
    let mut policy = crate::relay::EgressPolicy::default();
    let mut allow_cidrs: Vec<(std::net::Ipv4Addr, u8)> = Vec::new();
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
        allow_cidrs.push((net, prefix));
    }
    policy.allow = crate::relay::AllowList::from_input(allow_cidrs);
    // Users mode is delegated to the library runtime (shared with
    // the integrated sstp-usernet server).
    if let Some(store) = &users_store {
        if mode == "raw" || mode == "relay-credit" {
            eprintln!(
                "serve: --mode {} is incompatible with --users",
                if mode == "raw" { "raw" } else { "relay-credit" }
            );
            std::process::exit(2);
        }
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
        let outer_tls = match (arg(args, "--outer-tls-cert"), arg(args, "--outer-tls-key")) {
            (Some(c), Some(k)) => Some((std::path::PathBuf::from(c), std::path::PathBuf::from(k))),
            (None, None) => None,
            _ => {
                eprintln!("serve: --outer-tls-cert and --outer-tls-key must be given together");
                std::process::exit(2);
            }
        };
        let listen_addr: std::net::SocketAddr = listen.parse().expect("listen addr");
        let cfg = crate::server::UsersServeConfig {
            identity: crate::keys::identity_from_der(
                identity.pkcs8_der.clone(),
                identity.spki_der.clone(),
            ),
            store: store.clone(),
            users_path: users_path.as_ref().map(std::path::PathBuf::from),
            reload_sec,
            base_policy: policy.clone(),
            gateway: crate::relay::GatewayConfig::default(),
            internal_resolver: None,
            max_sessions: 64,
            queue_capacity: queue_capacity_arg(args),
            max_message: crate::adapter::DEFAULT_MAX_MESSAGE,
            transports,
            req_path: arg(args, "--path"),
            outer_tls,
            engine_max_buffer: 128,
        };
        eprintln!("wstp-e0 serve: listening on {listen} transport={transport} (users mode)");
        crate::server::serve_users(listen_addr, cfg)
            .await
            .expect("serve users");
        return;
    }
    #[cfg(feature = "credits")]
    // Hoisted to an owned value so the spawned task below captures a 'static
    // value instead of the `args` borrow (which would not outlive 'static).
    let credit_max_total_owned = credit_max_total(args, "--credit-max-total");
    let relay_limits = relay_limits_from_args(args);
    if (mode == "credit" || mode == "relay-credit") && relay_option_present(args) {
        eprintln!("--relay-idle-sec/--relay-write-stall-sec/--relay-flush-stall-sec are not applied to --mode credit/relay-credit; that path uses its own credit idle config");
        std::process::exit(2);
    }
    let on_stream = Arc::new(move |stream: crate::adapter::PipeStream| {
        let acceptor = acceptor.clone();
        let policy = policy.clone();
        let mode = mode.clone();
        #[cfg(feature = "relay-credits")]
        let rcfg = relay_credit_cfg.clone();
        let _session_token = stream.session_token();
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
                    #[cfg(feature = "relay-credits")]
                    if mode == "relay-credit" {
                        let cfg = rcfg.as_ref().expect("relay-credit config");
                        // R38 P3: do NOT wrap the session in an ABSOLUTE
                        // timeout == idle_timeout; that killed continuous-traffic
                        // sessions at idle_sec (pre-fix: 40MiB drip killed ~5.7s
                        // with idle-sec 5 despite no 5s idle gap). Rely on the
                        // inner credit_bridge PROGRESS-BASED idle
                        // (last_progress + idle_timeout) instead; the 10s arg is
                        // the connect/read timeout. Truly-idle sessions still
                        // close via the inner progress-based idle.
                        match crate::relay_credit::serve_session(
                            tls,
                            policy,
                            None,
                            std::time::Duration::from_secs(10),
                            cfg,
                        )
                        .await
                        {
                            Ok(()) => {}
                            Err(e) => {
                                eprintln!("wstp-e0 serve: relay-credit session ended: {e}")
                            }
                        }
                        return;
                    }
                    if mode == "credit" {
                        #[cfg(feature = "credits")]
                        {
                            let cfg = crate::credit::Config::new(
                                credit_window,
                                65536,
                                u32::MAX,
                                credit_max_total_owned,
                                credit_timeout,
                            );
                            match tokio::time::timeout(
                                cfg.idle_timeout,
                                crate::credit::run_server(&mut tls, &cfg),
                            )
                            .await
                            {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => {
                                    eprintln!("wstp-e0 serve: credit session failed: {e}")
                                }
                                Err(_) => eprintln!("wstp-e0 serve: credit session timeout"),
                            }
                        }
                        #[cfg(not(feature = "credits"))]
                        eprintln!("wstp-e0 serve: --mode credit requires --features credits");
                        return;
                    }
                    #[cfg(feature = "yamux-poc")]
                    if mode == "relay-yamux" {
                        crate::relay::handle_stream_yamux(
                            tls,
                            policy,
                            std::time::Duration::from_secs(10),
                            relay_limits,
                            _session_token.clone(),
                        )
                        .await;
                        return;
                    }
                    if mode == "relay" {
                        crate::relay::handle_stream(
                            tls,
                            policy,
                            std::time::Duration::from_secs(10),
                            relay_limits,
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
    }) as crate::engine_server::StreamHandler;
    let handler = Arc::new(
        crate::engine_server::WstpHandler::new(on_stream).with_limits(
            queue_capacity_arg(args),
            crate::adapter::DEFAULT_MAX_MESSAGE,
        ),
    );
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
            if let Err(e) = crate::engine_server::validate_engine_path(&p) {
                eprintln!("serve: --path: {e}");
                std::process::exit(2);
            }
            crate::engine_server::router_with_path(handler, transports, 128, Some(&p))
        }
        None => crate::engine_server::router(handler, transports, 128),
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
    use crate::engine_client::ClientTransport;
    let url = arg(args, "--url").expect("--url");
    if args.iter().any(|a| a == "--proxy-required") {
        if let Err(e) = crate::engine_client::check_proxy_required(&url) {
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
    let queue_capacity = queue_capacity_arg(args);
    let (_client, stream) = engine_connect(&url, transport, queue_capacity, outer_ca_arg(args))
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
    if arg(args, "--credit").is_some() {
        #[cfg(feature = "credits")]
        {
            let bytes: usize = match arg(args, "--credit-bytes") {
                Some(s) => match s.parse::<usize>() {
                    Ok(1..=16777216) => s.parse().expect("range checked"),
                    Ok(_) => {
                        eprintln!("--credit-bytes must be 1..=16777216");
                        std::process::exit(2);
                    }
                    Err(_) => {
                        eprintln!("--credit-bytes must be an integer");
                        std::process::exit(2);
                    }
                },
                None => 5000,
            };
            let payload: Vec<u8> = (0..bytes as u32).map(|i| (i % 251) as u8).collect();
            let cfg = crate::credit::Config::new(
                credit_window_arg(args),
                65536,
                u32::MAX,
                credit_max_total(args, "--credit-max-total"),
                credit_timeout_arg(args),
            );
            match tokio::time::timeout(
                cfg.idle_timeout,
                crate::credit::run_client(&mut tls, &payload, &cfg),
            )
            .await
            {
                Ok(Ok(())) => println!(
                    "WSTP_E0_CREDIT_OK transport={transport_s} bytes={}",
                    payload.len()
                ),
                Ok(Err(e)) => {
                    eprintln!("wstp-e0 connect: credit failed: {e}");
                    std::process::exit(1);
                }
                Err(_) => {
                    eprintln!("wstp-e0 connect: credit timeout");
                    std::process::exit(1);
                }
            }
            return;
        }
        #[cfg(not(feature = "credits"))]
        {
            eprintln!("connect --credit requires --features credits");
            std::process::exit(2);
        }
    }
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
    use crate::engine_client::ClientTransport;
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
        if let Err(e) = crate::engine_client::check_proxy_required(&url) {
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
    let queue_capacity = queue_capacity_arg(args);
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        let outer_ca = outer_ca.clone();
        async move {
            let (_c, stream) = engine_connect(&url, transport, queue_capacity, outer_ca)
                .await
                .map_err(std::io::Error::other)?;
            connector
                .connect(server_name(), stream)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))
        }
    };
    let credit = cli_relay_credit(args);
    let relay_limits = relay_limits_from_args(args);
    if credit.is_some() && relay_option_present(args) {
        eprintln!("--relay-idle-sec/--relay-write-stall-sec/--relay-flush-stall-sec are not applied to the credit bridge; remove them or use the plain/Yamux relay");
        std::process::exit(2);
    }
    let yamux = args.iter().any(|a| a == "--yamux");
    #[cfg(not(feature = "yamux-poc"))]
    if yamux {
        eprintln!("socks5 --yamux requires --features yamux-poc");
        std::process::exit(2);
    }
    eprintln!("wstp-e0 socks5: listening on {listen} (loopback only)");
    let _ = crate::socks5::run_socks5_limited(
        listen,
        Arc::new(factory),
        std::time::Duration::from_secs(15),
        crate::socks5::DEFAULT_MAX_FLOWS,
        if yamux { None } else { credit },
        yamux,
        relay_limits,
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
    use crate::engine_client::ClientTransport;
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
        if let Err(e) = crate::engine_client::check_proxy_required(&url) {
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
    let queue_capacity = queue_capacity_arg(args);
    let factory = move || {
        let url = url.clone();
        let connector = connector.clone();
        let outer_ca = outer_ca.clone();
        async move {
            let (_c, stream) = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                engine_connect(&url, transport, queue_capacity, outer_ca),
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
    let credit = cli_relay_credit(args);
    let relay_limits = relay_limits_from_args(args);
    if credit.is_some() && relay_option_present(args) {
        eprintln!("--relay-idle-sec/--relay-write-stall-sec/--relay-flush-stall-sec are not applied to the credit bridge; remove them or use the plain/Yamux relay");
        std::process::exit(2);
    }
    eprintln!("wstp-e0 http-connect: listening on {listen} (loopback only)");
    let _ = crate::http_connect::run_http_connect(
        listen,
        Arc::new(factory),
        std::time::Duration::from_secs(15),
        256,
        credit,
        relay_limits,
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
    if let Err(e) = crate::users::validate_spki_format(&identity.spki_der) {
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
        crate::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    if let Some(f) = arg(args, "--pubkey-file") {
        let raw = std::fs::read(&f).map_err(|e| format!("read pubkey file: {e}"))?;
        let b = decode_pubkey_bytes(&raw)?;
        crate::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    // --key PREFIX: read only the .spki.der side; never prints/loads the private half here.
    if let Some(prefix) = arg(args, "--key") {
        let b = std::fs::read(format!("{prefix}.spki.der"))
            .map_err(|e| format!("read spki file: {e}"))?;
        crate::users::validate_spki_format(&b)?;
        return Ok(b);
    }
    Err("one of --pubkey-hex/--pubkey-file/--key is required".into())
}

/// Load-modify-validate-atomic-replace of the users file. Concurrent
/// modification is detected by comparing file content before rename.
fn users_file_edit<F>(path: &str, edit: F) -> Result<String, String>
where
    F: FnOnce(&mut crate::users::UsersTomlFile) -> Result<(), String>,
{
    let orig_text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::from("[users]\n"),
        Err(e) => return Err(format!("read users file: {e}")),
    };
    let mut file = crate::users::parse_users_toml(&orig_text)?;
    edit(&mut file)?;
    let new_text = crate::users::render_users_toml(&file)?;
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
                let file = crate::users::parse_users_toml(&text)?;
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

#[cfg(feature = "client-bin")]
#[path = "client_cli.rs"]
pub mod client_cli;
