//! sstp-usernet entry point.
//!
//! v0.1 CLI surface (see AGENTS.md §7.3): `init`, `serve`, `check-config`,
//! `hash-password`, `--version`, `--help`. Only the scaffolding needed for
//! Phase 0 is wired up so far; the remaining subcommands are added in later
//! phases.

#![forbid(unsafe_code)]

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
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
        Some(other) => {
            eprintln!("sstp-usernet: unknown subcommand '{other}'");
            eprintln!("try 'sstp-usernet --help'");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "sstp-usernet {VERSION} - minimal, unprivileged, fully userspace SSTP VPN server

USAGE:
    sstp-usernet <COMMAND> [OPTIONS]

COMMANDS (v0.1 target):
    init [--output-dir PATH]      Interactive initial setup
    serve --config PATH           Start the server
    check-config --config PATH    Validate configuration
    hash-password --user NAME     Generate an NT hash TOML fragment
    --version, -V                 Print version
    --help, -h                    Print this help

DEVELOPMENT:
    phase0-selftest               Verify Phase 0 dependencies link and run
    phase1-poc                    Phase 1 user-mode NAT PoC (UDP/TCP relay, ICMP)"
    );
}
