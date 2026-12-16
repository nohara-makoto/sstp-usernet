//! Client-only dispatch for the separate `wstp-client` binary.
//!
//! This module is compiled only when the `client-bin` feature is enabled.
//! The server/integrated build does not include it, keeping the
//! client-only distribution free of the `serve` path and its code.

use super::{admin_cmd, arg, connect, http_connect_cmd, pubkey_cmd, socks5_cmd, AdminOp};
use crate::keys::generate_identity;

/// Dispatch for `wstp-client`. `serve` is rejected before any server
/// code path runs.
pub async fn run_client(args: Vec<String>) {
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    if cmd == "serve" {
        eprintln!("wstp-client: this build is client-only; 'serve' is not available");
        std::process::exit(2);
    }
    match cmd {
        "genkey" => {
            let out = arg(&args, "--out").expect("--out PREFIX");
            let id = generate_identity().expect("genkey");
            crate::keys::verify_pair(&id).expect("generated pair correspondence");
            // Never overwrite: create_new + restrictive modes from creation.
            if let Err(e) = super::write_new(&format!("{out}.pkcs8.der"), &id.pkcs8_der, 0o600) {
                eprintln!("genkey: {e}");
                std::process::exit(1);
            }
            if let Err(e) = super::write_new(&format!("{out}.spki.der"), &id.spki_der, 0o644) {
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
            eprintln!("usage: wstp-client genkey --out PREFIX | connect --url URL --transport ws|polling --key PREFIX --peer-spki FILE [--outer-ca PEM] [--path PATH] | socks5 --listen 127.0.0.1:1080 --url URL --transport ws|polling --key PREFIX --peer-spki FILE [--outer-ca PEM] [--path PATH] | http-connect --listen 127.0.0.1:1081 --url URL --transport ws|polling --key PREFIX --peer-spki FILE [--outer-ca PEM] [--path PATH] | pubkey --key PREFIX | admin-add-user|--admin-revoke|--admin-disable|--admin-enable|--admin-list");
            std::process::exit(2);
        }
    }
}
