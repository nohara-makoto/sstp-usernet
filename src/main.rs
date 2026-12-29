//! sstp-usernet entry point.
//!
//! v0.1 CLI surface (see AGENTS.md §7.3): `init`, `serve`, `check-config`,
//! `hash-password`, `--version`, `--help`. Implemented so far: `hash-password`
//! (Phase 2) plus development self-test subcommands. The remaining subcommands
//! are added in later phases.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;
use zeroize::Zeroize;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    // Pin the process-default CryptoProvider to aws-lc-rs: the WSTP
    // dependency graph also enables rustls's `ring` feature, which
    // would otherwise make the process-default provider ambiguous.
    let _ = rustls::crypto::CryptoProvider::install_default(
        rustls::crypto::aws_lc_rs::default_provider(),
    );
    // Initialise logging (single backend: tracing). Secrets/payloads are never
    // logged; this only controls verbosity.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .try_init();

    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") | Some("help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("--version") | Some("-V") => {
            println!("sstp-usernet {VERSION}");
            ExitCode::SUCCESS
        }
        // Development-only: prove all Phase 0 dependencies link and run.
        Some("phase0-selftest") => {
            let report = sstp_usernet::phase0::run();
            print!("{}", report.render());
            if report.all_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        // Development-only: Phase 1 user-mode NAT PoC.
        Some("phase1-poc") => {
            let report = sstp_usernet::poc_phase1::run();
            print!("{}", report.render());
            if report.all_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        #[cfg(feature = "wstp")]
        Some(
            "genkey" | "pubkey" | "admin-add-user" | "admin-revoke" | "admin-disable"
            | "admin-enable" | "admin-list" | "connect" | "socks5" | "http-connect",
        ) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(wstp_experimental::cli::run(std::env::args().collect()));
            ExitCode::SUCCESS
        }
        Some("hash-password") => cmd_hash_password(&args[1..]),
        Some("check-config") => cmd_check_config(&args[1..]),
        Some("init") => cmd_init(&args[1..]),
        Some("serve") => cmd_serve(&args[1..]),
        Some(other) => {
            eprintln!("sstp-usernet: unknown subcommand '{other}'");
            eprintln!("try 'sstp-usernet --help'");
            ExitCode::from(2)
        }
    }
}

/// `hash-password --user NAME`: read a password twice (hidden), emit a TOML
/// fragment for `users.toml`. Never touches config/cert files or the network.
/// Parse a CLI `--auth-mode` value for credential generation. Only local
/// credential modes can be generated; saslauthd/debug modes never mint
/// credentials from the CLI (AGENTS.md §15.1.2/§15.1.3).
fn parse_cli_auth_mode(v: &str) -> Result<sstp_usernet::config::AuthMode, String> {
    use sstp_usernet::config::AuthMode;
    match v {
        "mschapv2" => Ok(AuthMode::Mschapv2),
        "pap_argon2id" => Ok(AuthMode::PapArgon2id),
        _ => Err(format!(
            "unsupported --auth-mode '{v}' (expected mschapv2 or pap_argon2id)"
        )),
    }
}

fn cmd_hash_password(rest: &[String]) -> ExitCode {
    let mut user: Option<String> = None;
    let mut mode = sstp_usernet::config::AuthMode::Mschapv2;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--user" => {
                if i + 1 >= rest.len() {
                    eprintln!("hash-password: --user requires a value");
                    return ExitCode::from(2);
                }
                user = Some(rest[i + 1].clone());
                i += 2;
            }
            "--auth-mode" => {
                if i + 1 >= rest.len() {
                    eprintln!("hash-password: --auth-mode requires a value");
                    return ExitCode::from(2);
                }
                match parse_cli_auth_mode(&rest[i + 1]) {
                    Ok(m) => mode = m,
                    Err(e) => {
                        eprintln!("hash-password: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            other => {
                eprintln!("hash-password: unexpected argument '{other}'");
                return ExitCode::from(2);
            }
        }
    }

    let username = match user {
        Some(u) => u,
        None => {
            eprintln!("hash-password: --user <USERNAME> is required");
            return ExitCode::from(2);
        }
    };

    if let Err(e) = sstp_usernet::auth::validate_username(&username) {
        eprintln!("hash-password: invalid username: {e}");
        return ExitCode::from(2);
    }

    // Hidden TTY input, twice. On any failure, abort without emitting secrets.
    let password = match read_password_twice() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("hash-password: {e}");
            return ExitCode::FAILURE;
        }
    };

    use sstp_usernet::config::AuthMode;
    let fragment = match mode {
        AuthMode::Mschapv2 => {
            if let Err(e) = sstp_usernet::auth::validate_password(&password) {
                eprintln!("hash-password: invalid password: {e}");
                return ExitCode::FAILURE;
            }
            let mut nt_hash = sstp_usernet::auth::nt_password_hash(&password);
            let f = render_user_fragment(&username, &nt_hash);
            nt_hash.zeroize();
            f
        }
        AuthMode::PapArgon2id => {
            if let Err(e) = sstp_usernet::auth::validate_pap_password(password.as_bytes()) {
                eprintln!("hash-password: invalid password: {e}");
                return ExitCode::FAILURE;
            }
            match sstp_usernet::auth::hash_password_argon2id(password.as_bytes()) {
                Ok(phc) => render_user_fragment_phc(&username, &phc),
                Err(e) => {
                    eprintln!("hash-password: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        _ => {
            eprintln!("hash-password: unsupported auth mode for credential generation");
            return ExitCode::from(2);
        }
    };

    // Only the TOML fragment goes to stdout.
    print!("{fragment}");
    ExitCode::SUCCESS
}

/// `check-config --config PATH`: validate config, users, and TLS pair.
/// Opens no sockets and prints no secrets.
fn cmd_check_config(rest: &[String]) -> ExitCode {
    let mut config: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--config" => {
                if i + 1 >= rest.len() {
                    eprintln!("check-config: --config requires a value");
                    return ExitCode::from(2);
                }
                config = Some(rest[i + 1].clone());
                i += 2;
            }
            other => {
                eprintln!("check-config: unexpected argument '{other}'");
                return ExitCode::from(2);
            }
        }
    }
    let path = match config {
        Some(p) => p,
        None => {
            eprintln!("check-config: --config <PATH> is required");
            return ExitCode::from(2);
        }
    };

    match check_config(Path::new(&path)) {
        Ok(()) => {
            println!("configuration OK: {}", path);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("check-config: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `init [--output-dir PATH]`: interactive initial setup.
fn cmd_init(rest: &[String]) -> ExitCode {
    let mut output: Option<PathBuf> = None;
    let mut mode = sstp_usernet::config::AuthMode::Mschapv2;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--output-dir" => {
                if i + 1 >= rest.len() {
                    eprintln!("init: --output-dir requires a value");
                    return ExitCode::from(2);
                }
                output = Some(PathBuf::from(&rest[i + 1]));
                i += 2;
            }
            "--auth-mode" => {
                if i + 1 >= rest.len() {
                    eprintln!("init: --auth-mode requires a value");
                    return ExitCode::from(2);
                }
                match parse_cli_auth_mode(&rest[i + 1]) {
                    Ok(m) => mode = m,
                    Err(e) => {
                        eprintln!("init: {e}");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            other => {
                eprintln!("init: unexpected argument '{other}'");
                return ExitCode::from(2);
            }
        }
    }
    match sstp_usernet::init::run_interactive(output, mode) {
        Ok(info) => {
            println!("Created:");
            println!("  {}", info.config_path.display());
            println!("  {}", info.users_path.display());
            println!("  {}", info.cert_path.display());
            println!("  {}", info.key_path.display());
            if let Some(p) = &info.test_ca_path {
                println!("  {}", p.display());
            }
            if let Some(fp) = &info.test_ca_fingerprint {
                println!("test CA SHA-256: {fp}");
            }
            println!("Configuration validated locally. Server not started.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("init: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `serve --config PATH`: start the server.
fn cmd_serve(rest: &[String]) -> ExitCode {
    let mut config: Option<String> = None;
    let mut super_crazy = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--config" => {
                if i + 1 >= rest.len() {
                    eprintln!("serve: --config requires a value");
                    return ExitCode::from(2);
                }
                config = Some(rest[i + 1].clone());
                i += 2;
            }
            "--i-am-a-crazy-fool-holding-my-own-beer-without-security" => {
                super_crazy = true;
                i += 1;
            }
            other => {
                eprintln!("serve: unexpected argument '{other}'");
                return ExitCode::from(2);
            }
        }
    }
    let path = match config {
        Some(p) => p,
        None => {
            eprintln!("serve: --config <PATH> is required");
            return ExitCode::from(2);
        }
    };
    let mut cfg = match sstp_usernet::config::ResolvedConfig::load(Path::new(&path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("serve: {e}");
            return ExitCode::FAILURE;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("serve: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    cfg.super_crazy = super_crazy;
    match rt.block_on(sstp_usernet::serve::run(cfg)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("serve: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check_config(path: &Path) -> Result<(), String> {
    let cfg = sstp_usernet::config::ResolvedConfig::load(path)?;
    let users = sstp_usernet::users::UsersFile::load(&cfg.users_file)?;
    users.validate(&cfg)?;
    // Build and release the optional L2 owner through the same path as
    // serve (memory-only, no socket) so explicit MAC ownership/cap failures
    // are reported before startup; a failure is a config error.
    if let Some(spec) = cfg.l2_lifecycle_spec() {
        let mut owner = sstp_usernet::l2_lifecycle::owner_for_run(Some(spec.clone()))?;
        let _ = owner.close();
    }
    // Verify the TLS certificate/key pair (no socket is opened).
    // In WSTP-only mode ([server] enabled=false) no SSTP TLS material
    // is required or loaded.
    if cfg.server_enabled {
        let _store = sstp_usernet::tls::TlsStore::load(
            &cfg.cert_file,
            &cfg.key_file,
            cfg.raw.tls.server_name.as_deref(),
        )?;
    }
    #[cfg(feature = "wstp")]
    if let Some(w) = &cfg.wstp {
        // WSTP users file must load under the WSTP loader, and the
        // server key pair must correspond (no listener is opened).
        let _snap = wstp_experimental::users::load_users_file(&w.users_file)
            .map_err(|e| format!("wstp users: {e}"))?;
        let pkcs8 = std::fs::read(format!("{}.pkcs8.der", w.key_prefix.display()))
            .map_err(|e| format!("wstp server key read: {e}"))?;
        let spki = std::fs::read(format!("{}.spki.der", w.key_prefix.display()))
            .map_err(|e| format!("wstp server spki read: {e}"))?;
        let identity = wstp_experimental::keys::identity_from_der(pkcs8, spki);
        wstp_experimental::keys::verify_pair(&identity)
            .map_err(|e| format!("wstp server key pair: {e}"))?;
    }
    Ok(())
}

/// Read a password twice with echo disabled, requiring an exact match.
fn read_password_twice() -> Result<String, String> {
    let first = rpassword::prompt_password("Password: ")
        .map_err(|e| format!("failed to read password: {e}"))?;
    let second = rpassword::prompt_password("Retype password: ")
        .map_err(|e| format!("failed to read password: {e}"))?;
    if first != second {
        return Err("passwords do not match".into());
    }
    Ok(first)
}

#[derive(Serialize)]
struct UserEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    nt_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password_hash: Option<String>,
    enabled: bool,
}

#[derive(Serialize)]
struct UsersDoc {
    users: BTreeMap<String, UserEntry>,
}

/// Render the `[users.<name>]` TOML fragment using the shared serializer.
fn render_user_fragment(username: &str, nt_hash: &[u8; 16]) -> String {
    let mut users = BTreeMap::new();
    users.insert(
        username.to_string(),
        UserEntry {
            nt_hash: Some(sstp_usernet::auth::format_nt_hash(nt_hash)),
            password_hash: None,
            enabled: true,
        },
    );
    let doc = UsersDoc { users };
    toml::to_string(&doc).unwrap_or_default()
}

/// Render an Argon2id `[users.<name>]` fragment (PHC string only).
fn render_user_fragment_phc(username: &str, phc: &str) -> String {
    let mut users = BTreeMap::new();
    users.insert(
        username.to_string(),
        UserEntry {
            nt_hash: None,
            password_hash: Some(phc.to_string()),
            enabled: true,
        },
    );
    let doc = UsersDoc { users };
    toml::to_string(&doc).unwrap_or_default()
}

fn print_help() {
    println!(
        "sstp-usernet {VERSION} - minimal, unprivileged, fully userspace SSTP VPN server

USAGE:
    sstp-usernet <COMMAND> [OPTIONS]

COMMANDS (v0.1 target):
    init [--output-dir PATH] [--auth-mode MODE]
                                Interactive initial setup
    serve --config PATH           Start the server
    check-config --config PATH    Validate configuration
    hash-password --user NAME [--auth-mode MODE]
                                Generate a credential TOML fragment
    --version, -V                 Print version
    --help, -h                    Print this help

DEVELOPMENT:
    phase0-selftest               Verify Phase 0 dependencies link and run
    phase1-poc                    Phase 1 user-mode NAT PoC (UDP/TCP relay, ICMP)"
    );
}
