//! C1 isolated research PoC CLI.
//!
//! Increment 1 is self-test only: it exercises protocol/crypto/state/config
//! checks without opening a network connection. A real SSTP client and SOCKS5/
//! HTTP CONNECT relay are later increments; this binary must not imply
//! otherwise.

use std::process::ExitCode;

use sstp_client::self_test::run_self_test;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str);
    match cmd {
        None | Some("--help") | Some("-h") => {
            println!(
                "sstp-client C1 isolated research PoC (self-test only)

Usage:
  sstp-client self-test
  sstp-client --version
  sstp-client --help

This increment performs local protocol/crypto/state checks only. It does not
connect to a VPN server and does not implement a proxy relay.
"
            );
            ExitCode::SUCCESS
        }
        Some("--version") | Some("-V") => {
            println!("sstp-client 0.1.0 (C1 research increment 1, self-test only)");
            ExitCode::SUCCESS
        }
        Some("self-test") if args.len() == 1 => match run_self_test() {
            Ok(()) => {
                println!("PASS: C1 increment 1 self-test");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("unknown argument(s); use --help");
            ExitCode::FAILURE
        }
    }
}
