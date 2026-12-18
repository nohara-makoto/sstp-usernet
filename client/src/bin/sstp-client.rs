//! C1 research PoC client binary.
//!
//! Commands:
//!   sstp-client self-test
//!   sstp-client run --profile <path>   (C1.4 SOCKS5/HTTP CONNECT fronts)
//!   sstp-client --version / --help

use std::path::PathBuf;
use std::process::ExitCode;

use sstp_client::cli::run_profile;
use sstp_client::self_test::run_self_test;

fn print_help() {
    println!(
        "sstp-client C1 isolated research PoC (SSTP client + C1.3 TCP relay + C1.4 fronts)

Usage:
  sstp-client self-test
  sstp-client run --profile <path>
  sstp-client --version
  sstp-client --help

`run` loads a profile, authenticates one SSTP session, and serves both
loopback SOCKS5 CONNECT and HTTP CONNECT listeners on that shared session.
Destinations must be explicitly listed in the profile's allow_cidrs (empty =
deny all). The PoC supports credential_ref = \"tty\" or \"file:<path>\"
(0600 recommended; production should use a credential store). This is a
research PoC, not a production VPN/proxy product.
"
    );
}

fn print_run_help() {
    println!(
        "run --profile <path>

Connects one SSTP session from the profile and serves the loopback SOCKS5
CONNECT and HTTP CONNECT fronts concurrently. The profile must contain
server_name, ca_file, vpn_subnet, gateway_ip, allow_cidrs, and a supported
credential_ref (tty or file:<path>)."
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("--version") | Some("-V") => {
            println!("sstp-client 0.1.0 (C1 research PoC: C1.2 wire, C1.3 TCP relay, C1.4 fronts)");
            ExitCode::SUCCESS
        }
        Some("self-test") if args.len() == 1 => match run_self_test() {
            Ok(()) => {
                println!("PASS: C1 self-test (protocol/crypto/state/config/gates)");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                ExitCode::FAILURE
            }
        },
        Some("run") => {
            let mut profile: Option<PathBuf> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--profile" => {
                        i += 1;
                        profile = args.get(i).map(PathBuf::from);
                    }
                    "--profile=" => {
                        eprintln!("--profile requires a path");
                        return ExitCode::FAILURE;
                    }
                    rest if rest.starts_with("--profile=") => {
                        profile = Some(PathBuf::from(&rest["--profile=".len()..]));
                    }
                    "-h" | "--help" => {
                        print_run_help();
                        return ExitCode::SUCCESS;
                    }
                    other => {
                        eprintln!("unknown argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            let Some(path) = profile else {
                eprintln!("run requires --profile PATH");
                return ExitCode::FAILURE;
            };
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("runtime: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(run_profile(&path)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("run: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("unknown argument(s); use --help");
            ExitCode::FAILURE
        }
    }
}
