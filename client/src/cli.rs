//! C1.4 CLI: `run --profile <path>` connects one profile/session and serves
//! the loopback SOCKS5 CONNECT and HTTP CONNECT fronts concurrently.
//!
//! No plaintext password is stored in the profile. The PoC supports a TTY
//! prompt (`credential_ref = "tty"`) or a test/automation password file
//! (`file:/path`, recommended 0600). Production should use a credential
//! store/OS integration (a later increment); the file path is explicit and
//! never logged. Relative paths are resolved from the profile file directory.

#![forbid(unsafe_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use smoltcp::wire::{IpAddress, IpCidr};
use tokio::net::TcpListener;
use tokio::sync::watch;
use zeroize::Zeroize;

use crate::config::{load_profile, Profile};
use crate::policy::AllowList;
use crate::proxy::{serve_http_connect, serve_socks5, FrontDeps};
use crate::wire::{connect, WireConfig};

fn parse_subnet(s: &str) -> Result<IpCidr, String> {
    let (addr, prefix) = s
        .split_once('/')
        .ok_or_else(|| "vpn_subnet must be an IPv4 CIDR".to_string())?;
    let ip: Ipv4Addr = addr
        .parse()
        .map_err(|_| "vpn_subnet address is not IPv4".to_string())?;
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| "vpn_subnet prefix is not a number".to_string())?;
    if prefix > 32 {
        return Err("vpn_subnet prefix must be 0..=32".to_string());
    }
    let octets = ip.octets();
    Ok(IpCidr::new(
        IpAddress::v4(octets[0], octets[1], octets[2], octets[3]),
        prefix,
    ))
}

fn load_ca_der(path: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(path).map_err(|e| format!("read CA file {}: {e}", path.display()))?;
    // Prefer PEM; the generated test CA may be DER (.crt for Windows import),
    // so fall back to treating the file bytes as a single DER certificate.
    let mut reader = std::io::BufReader::new(raw.as_slice());
    if let Some(cert) = rustls_pemfile::certs(&mut reader)
        .next()
        .transpose()
        .map_err(|e| format!("parse CA PEM {}: {e}", path.display()))?
    {
        return Ok(cert.as_ref().to_vec());
    }
    Ok(raw)
}
fn resolve_password(credential_ref: &str, base: &Path) -> Result<String, String> {
    match credential_ref {
        "tty" => rpassword::prompt_password("VPN password: ")
            .map_err(|e| format!("TTY password input failed: {e}")),
        other => {
            if let Some(raw_path) = other.strip_prefix("file:") {
                let path = if Path::new(raw_path).is_absolute() {
                    PathBuf::from(raw_path)
                } else {
                    base.join(raw_path)
                };
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| format!("read password file {}: {e}", path.display()))?;
                // Strip one trailing newline sequence only; do not trim spaces
                // or otherwise alter the password.
                let pw = raw
                    .strip_suffix("\r\n")
                    .or_else(|| raw.strip_suffix('\n'))
                    .unwrap_or(&raw);
                if pw.is_empty() {
                    return Err(format!("password file {} is empty", path.display()));
                }
                Ok(pw.to_string())
            } else {
                Err(format!(
                    "credential_ref must be \"tty\" or \"file:<path>\" in this PoC (got {credential_ref:?})"
                ))
            }
        }
    }
}

fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Connect one profile and run both fronts until shutdown or a front exits.
/// Returns Ok on graceful shutdown, Err on setup/runtime failure.
pub async fn run_profile(path: &Path) -> Result<(), String> {
    let toml = std::fs::read_to_string(path)
        .map_err(|e| format!("read profile {}: {e}", path.display()))?;
    let profile: Profile = load_profile(&toml).map_err(|e| format!("profile: {e}"))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));

    let ca_path = resolve_path(base, &profile.ca_file);
    let ca_der = load_ca_der(&ca_path)?;
    let mut password = resolve_password(&profile.credential_ref, base)?;

    let server: SocketAddr = profile
        .server
        .parse()
        .map_err(|_| "profile server is not an IP:port".to_string())?;
    let gateway: Ipv4Addr = profile
        .gateway_ip
        .parse()
        .map_err(|_| "profile gateway_ip is not IPv4".to_string())?;

    let mut cfg = WireConfig::new(
        server,
        profile.server_name.clone(),
        ca_der,
        profile.username.clone(),
        password.clone(),
        Duration::from_secs(20),
    );
    password.zeroize();
    cfg.subnet = parse_subnet(&profile.vpn_subnet)?;
    cfg.gateway = gateway;
    cfg.mtu = profile.mtu;
    cfg.max_flows = profile.max_flows as usize;
    cfg.idle_timeout = Duration::from_millis(profile.idle_timeout_ms);

    let session = connect(cfg)
        .await
        .map_err(|e| format!("SSTP connect failed: {e}"))?;

    let allow =
        Arc::new(AllowList::parse(&profile.allow_cidrs).map_err(|e| format!("allow_cidrs: {e}"))?);
    if allow.is_empty() {
        eprintln!("warning: allow_cidrs is empty; all proxy CONNECT targets will be denied");
    }
    let session = Arc::new(session);

    let socks_addr: SocketAddr = profile
        .socks5_listen
        .parse()
        .map_err(|_| "profile socks5_listen is not an IP:port".to_string())?;
    let http_addr: SocketAddr = profile
        .http_connect_listen
        .parse()
        .map_err(|_| "profile http_connect_listen is not an IP:port".to_string())?;

    let socks_listener = TcpListener::bind(socks_addr)
        .await
        .map_err(|e| format!("bind SOCKS5 {}: {e}", socks_addr))?;
    let http_listener = match TcpListener::bind(http_addr).await {
        Ok(l) => l,
        Err(e) => {
            let _ = session.close().await;
            return Err(format!("bind HTTP CONNECT {}: {e}", http_addr));
        }
    };

    let connect_timeout = Duration::from_millis(profile.connect_timeout_ms);
    let deps_socks = FrontDeps::new(Arc::clone(&session), Arc::clone(&allow), connect_timeout);
    let deps_http = FrontDeps::new(Arc::clone(&session), Arc::clone(&allow), connect_timeout);
    let (shutdown_tx, _) = watch::channel(false);

    let mut socks_task = tokio::spawn(serve_socks5(
        socks_listener,
        deps_socks,
        shutdown_tx.subscribe(),
    ));
    let mut http_task = tokio::spawn(serve_http_connect(
        http_listener,
        deps_http,
        shutdown_tx.subscribe(),
    ));

    // If the SSTP server disappears (or the session otherwise closes), stop
    // serving instead of keeping loopback listeners alive with a dead session.
    // Polling is bounded and deliberately simple for this PoC; the datapath
    // itself is the source of truth for readiness/closure.
    let watchdog_session = Arc::clone(&session);
    let watchdog_shutdown = shutdown_tx.clone();
    tokio::spawn(async move {
        let mut saw_ready = false;
        loop {
            if watchdog_session.is_usable() {
                saw_ready = true;
            } else if saw_ready {
                let _ = watchdog_shutdown.send(true);
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });

    println!(
        "READY socks5={} http={} server={} allow_cidrs={}",
        socks_addr,
        http_addr,
        server,
        profile.allow_cidrs.len()
    );

    let wait_signal = async {
        let _ = tokio::signal::ctrl_c().await;
        #[cfg(unix)]
        {
            use tokio::signal::unix::SignalKind;
            if let Ok(mut term) = tokio::signal::unix::signal(SignalKind::terminate()) {
                let _ = term.recv().await;
            }
        }
    };

    tokio::select! {
        _ = wait_signal => {}
        r = &mut socks_task => {
            if let Ok(Err(e)) = r {
                eprintln!("SOCKS5 front stopped: {e}");
            }
        }
        r = &mut http_task => {
            if let Ok(Err(e)) = r {
                eprintln!("HTTP CONNECT front stopped: {e}");
            }
        }
    }

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        let _ = (&mut socks_task).await;
        let _ = (&mut http_task).await;
    })
    .await;
    let _ = session.close().await;
    Ok(())
}
