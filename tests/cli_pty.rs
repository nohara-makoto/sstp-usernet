//! Phase 7a-3b: CLI / init / check-config quality assurance (T19/T20/T22/T23/T24/T25).
//!
//! Drives the REAL built binary under a PTY (via `script`) with dummy credentials
//! in temp dirs only. Never touches real secrets, config, certs, or the network.
//! If `script` is unavailable the PTY tests are skipped (recorded as BLOCKED).

#![forbid(unsafe_code)]

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_sstp-usernet")
}

fn have_script() -> bool {
    Command::new("sh")
        .args(["-c", "command -v script >/dev/null 2>&1"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Run `bin` with `args` under a PTY, feeding `lines` (each gets a newline) with
/// a small delay so hidden prompts disable echo before input arrives. Returns
/// (combined PTY output, exit code).
fn run_pty(args: &[&str], lines: &[&str]) -> (String, i32) {
    let cmd = format!("{} {}", bin(), args.join(" "));
    let mut child = Command::new("timeout")
        .args(["20", "script", "-qec", &cmd, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script");
    {
        let mut si = child.stdin.take().unwrap();
        // Let the program start and disable echo before the first input arrives
        // (otherwise the PTY line discipline echoes it).
        std::thread::sleep(Duration::from_millis(500));
        for l in lines {
            let _ = si.write_all(l.as_bytes());
            let _ = si.write_all(b"\n");
            let _ = si.flush();
            std::thread::sleep(Duration::from_millis(250));
        }
        // Signal EOF to any pending canonical read (Ctrl-D), then close.
        let _ = si.write_all(&[0x04]);
        let _ = si.flush();
        std::thread::sleep(Duration::from_millis(120));
    }
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// Run the binary with no PTY (stdin = null). Returns (stdout, exit code).
fn run_no_tty(args: &[&str]) -> (String, i32) {
    // `setsid` detaches from the controlling terminal so /dev/tty is
    // unavailable (a real "no TTY" condition); stdin is /dev/null.
    let out = Command::new("setsid")
        .arg(bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn tmpdir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let id = N.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("sstp-cli-{tag}-{}-{}", std::process::id(), id));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Extract the nt_hash hex string from a TOML fragment.
fn extract_nt_hash(toml: &str) -> String {
    for l in toml.lines() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("nt_hash") {
            if let Some(q) = rest.split('"').nth(1) {
                return q.to_string();
            }
        }
    }
    panic!("no nt_hash in output: {toml}");
}

// ------------------------------ hash-password ------------------------------

#[test]
fn hash_password_pty_happy() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let (out, code) = run_pty(
        &["hash-password", "--user", "alice"],
        &["clientPass", "clientPass"],
    );
    assert_eq!(code, 0, "exit 0, output: {out}");
    assert!(out.contains("[users.alice]"), "TOML fragment: {out}");
    let hash = extract_nt_hash(&out);
    assert_eq!(hash.len(), 32, "32 hex digits: {hash}");
    // The password must NOT be echoed anywhere in the PTY output.
    assert!(
        !out.contains("clientPass"),
        "password leaked to terminal: {out}"
    );
    // The generated NT hash must work in the real auth verification.
    let nt = sstp_usernet::auth::nt_password_hash("clientPass");
    let parsed: [u8; 16] = hex::decode(&hash).unwrap().try_into().unwrap();
    assert_eq!(parsed, nt, "nt_hash matches MD4(UTF-16LE(password))");
    let auth_challenge = [0x42u8; 16];
    let ch = sstp_usernet::mschapv2::challenge_hash(&[0x11; 16], &auth_challenge, "alice");
    let resp = sstp_usernet::mschapv2::challenge_response(&ch, &parsed);
    assert!(
        sstp_usernet::mschapv2::verify_nt_response(&parsed, &ch, &resp),
        "generated NT hash verifies a real MS-CHAPv2 response"
    );
}

#[test]
fn hash_password_rejects_bad_inputs() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    // Mismatch then EOF: must fail, no TOML.
    let (out, code) = run_pty(
        &["hash-password", "--user", "alice"],
        &["clientPass", "other", ""],
    );
    assert_ne!(code, 0, "mismatch must fail: {out}");
    assert!(!out.contains("nt_hash"), "no TOML on failure: {out}");

    // Invalid username: exit 2, no TOML.
    let (out, code) = run_pty(
        &["hash-password", "--user", "bad name"],
        &["clientPass", "clientPass"],
    );
    assert_eq!(code, 2, "invalid username exit 2: {out}");
    assert!(!out.contains("nt_hash"));

    // No TTY: rpassword fails, non-zero, no TOML.
    let (out, code) = run_no_tty(&["hash-password", "--user", "alice"]);
    assert_ne!(code, 0, "no TTY must fail");
    assert!(!out.contains("nt_hash"), "no TOML without TTY: {out}");
}

#[test]
fn hash_password_too_long_rejected() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let long = "x".repeat(300);
    let (out, code) = run_pty(&["hash-password", "--user", "alice"], &[&long, &long]);
    assert_ne!(code, 0, "too-long password must fail: {out}");
    assert!(!out.contains("nt_hash"));
}

#[test]
fn hash_password_argon2id_pty() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let (out, code) = run_pty(
        &[
            "hash-password",
            "--user",
            "alice",
            "--auth-mode",
            "pap_argon2id",
        ],
        &["clientPass", "clientPass"],
    );
    assert_eq!(code, 0, "exit 0, output: {out}");
    assert!(!out.contains("clientPass"), "password leaked: {out}");
    assert!(
        !out.contains("nt_hash"),
        "PAP mode must not emit nt_hash: {out}"
    );
    // Extract the PHC string between quotes.
    let start = out.find("\"$argon2id$").expect("PHC string in output");
    let rest = &out[start + 1..];
    let end = rest.find('"').expect("closing quote");
    let phc = &rest[..end];
    assert!(
        sstp_usernet::auth::validate_argon2id_phc(phc).is_ok(),
        "generated PHC must pass profile validation: {phc}"
    );
    assert!(sstp_usernet::auth::verify_password_argon2id(
        b"clientPass",
        phc
    ));
    assert!(!sstp_usernet::auth::verify_password_argon2id(
        b"wrongPass",
        phc
    ));
    // The fragment must load as a users.toml entry.
    let users: sstp_usernet::users::UsersFile =
        toml::from_str(&out[out.find("[users.alice]").unwrap_or(0)..]).unwrap_or_default();
    assert!(users.users.contains_key("alice"), "fragment parses: {out}");
}

#[test]
fn hash_password_rejects_nonlocal_modes() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    for mode in ["pap_saslauthd", "pap_debug_plaintext", "bogus"] {
        let (out, code) = run_pty(
            &["hash-password", "--user", "alice", "--auth-mode", mode],
            &["clientPass", "clientPass"],
        );
        assert_eq!(code, 2, "mode {mode} must exit 2: {out}");
        assert!(
            !out.contains("password_hash"),
            "no TOML for mode {mode}: {out}"
        );
        assert!(!out.contains("nt_hash"), "no TOML for mode {mode}: {out}");
    }
}

#[test]
fn init_argon2id_pty() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let parent = tmpdir("initargon");
    let out_dir = parent.join("config");
    let lines = init_lines("alice", "clientPass");
    let (out, code) = run_pty(
        &[
            "init",
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--auth-mode",
            "pap_argon2id",
        ],
        &lines,
    );
    assert_eq!(code, 0, "init --auth-mode pap_argon2id exit 0: {out}");
    assert!(!out.contains("clientPass"), "password leaked: {out}");
    let cfg_text = std::fs::read_to_string(out_dir.join("config.toml")).unwrap();
    assert!(
        cfg_text.contains("mode = \"pap_argon2id\""),
        "generated config must select pap_argon2id: {cfg_text}"
    );
    let users_text = std::fs::read_to_string(out_dir.join("users.toml")).unwrap();
    assert!(
        users_text.contains("password_hash"),
        "users.toml: {users_text}"
    );
    assert!(
        !users_text.contains("nt_hash"),
        "no nt_hash in PAP mode: {users_text}"
    );
    assert_eq!(mode(&out_dir.join("users.toml")), 0o600, "users mode");
    let (out, code) = run_no_tty(&[
        "check-config",
        "--config",
        out_dir.join("config.toml").to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "check-config OK: {out}");
    let _ = std::fs::remove_dir_all(&parent);
}

// --------------------------------- init ----------------------------------

const INIT_DEFAULTS: &[&str] = &[
    "", // listen
    "", // server name
    "", // cert mode (test)
    "", // client-to-client (yes)
    "", // external (yes)
    "", // cidrs (none)
    "", // icmp (auto)
];

/// Full default init input: 7 defaults + user + password + confirm + final yes.
fn init_lines<'a>(user: &'a str, pass: &'a str) -> Vec<&'a str> {
    let mut v: Vec<&str> = INIT_DEFAULTS.to_vec();
    v.push(user);
    v.push(pass);
    v.push(pass);
    v.push(""); // final "Create new configuration? [yes]"
    v
}

#[test]
fn init_defaults_pty() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let parent = tmpdir("init");
    let out_dir = parent.join("config");
    let lines = init_lines("alice", "clientPass");
    let (out, code) = run_pty(&["init", "--output-dir", out_dir.to_str().unwrap()], &lines);
    assert_eq!(code, 0, "init exit 0: {out}");
    assert!(out_dir.join("config.toml").exists(), "config.toml");
    assert!(out_dir.join("users.toml").exists(), "users.toml");
    assert!(out_dir.join("fullchain.pem").exists(), "fullchain.pem");
    assert!(out_dir.join("privkey.pem").exists(), "privkey.pem");
    assert!(out_dir.join("test-ca.crt").exists(), "test-ca.crt");
    assert!(!out.contains("clientPass"), "password leaked: {out}");

    // Permissions: dir 0700, secrets 0600, public cert 0644.
    assert_eq!(mode(&out_dir), 0o700, "dir mode");
    assert_eq!(mode(&out_dir.join("users.toml")), 0o600, "users mode");
    assert_eq!(mode(&out_dir.join("privkey.pem")), 0o600, "key mode");
    assert_eq!(mode(&out_dir.join("config.toml")), 0o600, "config mode");
    assert_eq!(mode(&out_dir.join("fullchain.pem")), 0o644, "cert mode");

    // check-config accepts the generated set (no sockets).
    let (out, code) = run_no_tty(&[
        "check-config",
        "--config",
        out_dir.join("config.toml").to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "check-config OK: {out}");

    // The generated users.toml nt_hash verifies a real auth response.
    let users = std::fs::read_to_string(out_dir.join("users.toml")).unwrap();
    let hash = extract_nt_hash(&users);
    let parsed: [u8; 16] = hex::decode(&hash).unwrap().try_into().unwrap();
    let nt = sstp_usernet::auth::nt_password_hash("clientPass");
    assert_eq!(parsed, nt, "init-generated nt_hash matches");

    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn init_rejects_existing_and_no_tty() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    // Existing directory: rejected, no files changed.
    let parent = tmpdir("initexist");
    let out_dir = parent.join("config");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::write(out_dir.join("keep.txt"), "keep").unwrap();
    let lines = init_lines("alice", "clientPass");
    let (out, code) = run_pty(&["init", "--output-dir", out_dir.to_str().unwrap()], &lines);
    assert_ne!(code, 0, "existing dir must fail: {out}");
    assert!(out_dir.join("keep.txt").exists(), "existing file untouched");
    assert!(!out_dir.join("config.toml").exists(), "no config written");

    // No TTY: fails, no config.
    let out_dir2 = parent.join("config2");
    let (out, code) = run_no_tty(&["init", "--output-dir", out_dir2.to_str().unwrap()]);
    assert_ne!(code, 0, "no TTY init must fail: {out}");
    assert!(!out_dir2.exists(), "no dir created without TTY");

    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn init_existing_mode_copies_pair() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    // Prepare an existing PEM pair (test CA + server cert via a prior init).
    let parent = tmpdir("initexisting");
    let src = parent.join("src");
    let lines = init_lines("alice", "clientPass");
    let (_, code) = run_pty(&["init", "--output-dir", src.to_str().unwrap()], &lines);
    assert_eq!(code, 0, "seed init");
    let src_cert = src.join("fullchain.pem");
    let src_key = src.join("privkey.pem");
    let src_cert_before = std::fs::read(&src_cert).unwrap();
    let src_key_before = std::fs::read(&src_key).unwrap();

    // existing mode: cert/key paths, then defaults, user, passwords.
    let out_dir = parent.join("existing");
    let mut ex: Vec<&str> = vec![
        "", // listen
        "", // server name
        "existing",
        src_cert.to_str().unwrap(),
        src_key.to_str().unwrap(),
        "", // c2c
        "", // external
        "", // cidrs
        "", // icmp
        "bob",
        "bobPass",
        "bobPass",
        "", // final yes
    ];
    let (out, code) = run_pty(&["init", "--output-dir", out_dir.to_str().unwrap()], &ex);
    assert_eq!(code, 0, "existing init: {out}");
    assert!(out_dir.join("fullchain.pem").exists());
    assert!(out_dir.join("privkey.pem").exists());
    assert!(
        !out_dir.join("test-ca.crt").exists(),
        "no test CA in existing mode"
    );
    // Source files unchanged.
    assert_eq!(std::fs::read(&src_cert).unwrap(), src_cert_before);
    assert_eq!(std::fs::read(&src_key).unwrap(), src_key_before);
    // Copied key has minimal permissions.
    assert_eq!(mode(&out_dir.join("privkey.pem")), 0o600);
    ex.clear();
    let _ = std::fs::remove_dir_all(&parent);
}

// ------------------------------ TLS verify (T24) ------------------------------

#[tokio::test]
async fn tls_test_mode_chain_and_handshake() {
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let parent = tmpdir("tlsgen");
    let out_dir = parent.join("config");
    let lines = init_lines("alice", "clientPass");
    let (_, code) = run_pty(&["init", "--output-dir", out_dir.to_str().unwrap()], &lines);
    assert_eq!(code, 0, "init");

    let ca_der = std::fs::read(out_dir.join("test-ca.crt")).unwrap();
    let cert_pem = std::fs::read_to_string(out_dir.join("fullchain.pem")).unwrap();
    let key_pem = std::fs::read_to_string(out_dir.join("privkey.pem")).unwrap();
    // CA private key is not written (only the public CA cert + server key).
    assert!(!out_dir.join("ca-key.pem").exists());
    assert!(!out_dir.join("test-ca-key.pem").exists());

    // Leaf: SAN localhost, ServerAuth EKU, validity, key match.
    let certs: Vec<CertificateDer<'static>> =
        <CertificateDer as rustls::pki_types::pem::PemObject>::pem_slice_iter(cert_pem.as_bytes())
            .collect::<Result<_, _>>()
            .unwrap();
    let leaf = certs[0].as_ref().to_vec();
    let (_, cert) = x509_parser::parse_x509_certificate(&leaf).unwrap();
    assert!(cert.validity().is_valid());
    assert!(
        cert.extended_key_usage()
            .unwrap()
            .unwrap()
            .value
            .server_auth
    );
    let san = cert.subject_alternative_name().unwrap().unwrap();
    assert!(san.value.general_names.iter().any(|gn| matches!(
        gn,
        x509_parser::extensions::GeneralName::DNSName(n) if n.eq_ignore_ascii_case("localhost")
    )));
    let key =
        <rustls::pki_types::PrivateKeyDer as rustls::pki_types::pem::PemObject>::from_pem_slice(
            key_pem.as_bytes(),
        )
        .unwrap();

    // Build a server acceptor from the generated pair.
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap();
    let acceptor = TlsAcceptor::from(std::sync::Arc::new(cfg));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            let acc = acceptor.clone();
            tokio::spawn(async move {
                let _ = acc.accept(tcp).await;
            });
        }
    });

    // Trusting the generated CA: handshake succeeds.
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca_der.clone())).unwrap();
    let ccfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let r = TlsConnector::from(std::sync::Arc::new(ccfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await;
    assert!(
        r.is_ok(),
        "trusting generated CA must succeed: {:?}",
        r.err()
    );

    // Untrusted (empty root store): handshake fails.
    let empty = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(RootCertStore::empty())
    .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let r2 = TlsConnector::from(std::sync::Arc::new(empty))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await;
    assert!(r2.is_err(), "untrusted CA must fail");

    // Name mismatch: SAN is localhost, connect as wrong.example -> fail.
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca_der)).unwrap();
    let ccfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
    .expect("compatible TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let r3 = TlsConnector::from(std::sync::Arc::new(ccfg))
        .connect(ServerName::try_from("wrong.example").unwrap(), tcp)
        .await;
    assert!(r3.is_err(), "name mismatch must fail");

    let _ = std::fs::remove_dir_all(&parent);
}

// ------------------------------ check-config (T20) ------------------------------

#[test]
fn check_config_rejects_bad_users() {
    let parent = tmpdir("cfg");
    // Seed a valid set.
    let dir = parent.join("config");
    let mut lines: Vec<&str> = INIT_DEFAULTS.to_vec();
    lines.push("alice");
    lines.push("clientPass");
    lines.push("clientPass");
    // Use the library directly (no PTY needed) to build a valid set.
    let info = sstp_usernet::init::generate(&sstp_usernet::init::InitOptions {
        output_dir: dir.clone(),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: sstp_usernet::init::CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    })
    .unwrap();
    lines.clear();
    let cfg_path = info.config_path.clone();
    let users_path = info.users_path.clone();

    // Valid: check-config exit 0.
    let (out, code) = run_no_tty(&["check-config", "--config", cfg_path.to_str().unwrap()]);
    assert_eq!(code, 0, "valid config: {out}");

    // Duplicate IP: two users with the same fixed IP -> reject.
    let dup = "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nenabled = true\nip = \"10.100.0.10\"\n\n[users.bob]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nenabled = true\nip = \"10.100.0.10\"\n";
    std::fs::write(&users_path, dup).unwrap();
    let (out, code) = run_no_tty(&["check-config", "--config", cfg_path.to_str().unwrap()]);
    assert_ne!(code, 0, "duplicate IP must be rejected: {out}");

    // Invalid nt_hash: non-hex -> reject, no secret in output.
    let bad = "[users.alice]\nnt_hash = \"nothex\"\nenabled = true\n";
    std::fs::write(&users_path, bad).unwrap();
    let (out, code) = run_no_tty(&["check-config", "--config", cfg_path.to_str().unwrap()]);
    assert_ne!(code, 0, "invalid nt_hash must be rejected: {out}");
    assert!(!out.contains("nothex"), "no secret in output");

    let _ = std::fs::remove_dir_all(&parent);
}

// --------------------------- config boundary (T20) ---------------------------

fn write_cfg(tag: &str, body: &str) -> PathBuf {
    let d = tmpdir(tag);
    let p = d.join("config.toml");
    std::fs::write(&p, body).unwrap();
    p
}

const CFG_BASE: &str = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#;

#[test]
fn config_rejects_bad_virtual_ips() {
    // Unspecified server_ip.
    let p = write_cfg(
        "cfg-unspec",
        &CFG_BASE.replace("server_ip = \"10.100.0.1\"", "server_ip = \"0.0.0.0\""),
    );
    assert!(
        sstp_usernet::config::ResolvedConfig::load(&p).is_err(),
        "unspecified server_ip"
    );
    // Multicast server_ip.
    let p = write_cfg(
        "cfg-mcast",
        &CFG_BASE.replace("server_ip = \"10.100.0.1\"", "server_ip = \"224.0.0.1\""),
    );
    assert!(
        sstp_usernet::config::ResolvedConfig::load(&p).is_err(),
        "multicast server_ip"
    );
    // Multicast pool.
    let p = write_cfg(
        "cfg-mpool",
        &CFG_BASE.replace(
            "pool_start = \"10.100.0.100\"",
            "pool_start = \"224.0.0.100\"",
        ),
    );
    assert!(
        sstp_usernet::config::ResolvedConfig::load(&p).is_err(),
        "multicast pool"
    );
    // Broadcast pool end.
    let p = write_cfg(
        "cfg-bpool",
        &CFG_BASE.replace("pool_end = \"10.100.0.199\"", "pool_end = \"10.100.0.255\""),
    );
    assert!(
        sstp_usernet::config::ResolvedConfig::load(&p).is_err(),
        "broadcast pool end"
    );
    // Valid config still loads.
    let p = write_cfg("cfg-ok", CFG_BASE);
    assert!(
        sstp_usernet::config::ResolvedConfig::load(&p).is_ok(),
        "valid config"
    );
}

fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

// silence unused warnings for helpers used only in some tests
#[allow(dead_code)]
fn _unused(_: Ipv4Addr) {}

// --------------------- init final confirmation & cleanup ---------------------

#[test]
fn init_final_confirm_no_generates_nothing() {
    if !have_script() {
        eprintln!("BLOCKED: script(1) unavailable");
        return;
    }
    let parent = tmpdir("initno");
    let out_dir = parent.join("config");
    let mut lines = init_lines("alice", "clientPass");
    // Replace the final default-yes with an explicit "no".
    let n = lines.len();
    lines[n - 1] = "no";
    let (out, code) = run_pty(&["init", "--output-dir", out_dir.to_str().unwrap()], &lines);
    assert_ne!(code, 0, "final confirm no must not succeed: {out}");
    assert!(!out_dir.exists(), "no directory on final confirm no");
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn generate_cleans_up_on_validation_failure() {
    // Invalid listen -> files are written, then local validation fails; the
    // files created by THIS call (and the dir) must be removed.
    let parent = tmpdir("genclean");
    let out_dir = parent.join("config");
    let res = sstp_usernet::init::generate(&sstp_usernet::init::InitOptions {
        output_dir: out_dir.clone(),
        listen: "not-an-addr".into(),
        server_name: "localhost".into(),
        cert_mode: sstp_usernet::init::CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    });
    assert!(res.is_err(), "invalid listen must fail");
    assert!(
        !out_dir.exists(),
        "created dir must be cleaned up: {:?}",
        out_dir
    );
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn generate_preserves_existing_dir_and_symlink() {
    // Existing dir with a foreign file: rejected, nothing removed.
    let parent = tmpdir("genprotect");
    let out_dir = parent.join("config");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::write(out_dir.join("keep.txt"), "keep").unwrap();
    let res = sstp_usernet::init::generate(&sstp_usernet::init::InitOptions {
        output_dir: out_dir.clone(),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: sstp_usernet::init::CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    });
    assert!(res.is_err(), "existing dir must fail");
    assert!(out_dir.join("keep.txt").exists(), "foreign file untouched");
    assert!(!out_dir.join("config.toml").exists(), "no config written");

    // Symlink to a real dir: rejected, target untouched.
    let target = parent.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "keep").unwrap();
    let link = parent.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let res = sstp_usernet::init::generate(&sstp_usernet::init::InitOptions {
        output_dir: link.clone(),
        listen: "127.0.0.1:0".into(),
        server_name: "localhost".into(),
        cert_mode: sstp_usernet::init::CertMode::Test,
        client_to_client: true,
        external_access: true,
        allow_cidrs: vec![],
        icmp_echo: "auto".into(),
        username: "alice".into(),
        password: "clientPass".into(),
    });
    assert!(res.is_err(), "symlink output must fail");
    assert!(target.join("keep.txt").exists(), "symlink target untouched");
    assert!(
        link.symlink_metadata().unwrap().file_type().is_symlink(),
        "symlink preserved"
    );
    let _ = std::fs::remove_dir_all(&parent);
}

// --------------------------- config boundary (T20) ---------------------------

#[test]
fn config_rejects_pool_intersection() {
    // Endpoints are unicast, but the range crosses 127.0.0.0/8 (loopback).
    let body = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "0.0.0.0/0"
server_ip = "10.0.0.1"
pool_start = "126.255.255.254"
pool_end = "128.0.0.1"
"#;
    let p = write_cfg("cfg-intersect", body);
    let e = sstp_usernet::config::ResolvedConfig::load(&p).unwrap_err();
    assert!(
        e.contains("forbidden"),
        "must be rejected for intersection: {e}"
    );
}

#[test]
fn config_rejects_excessive_limits() {
    // Each invalid value must be rejected for ITS OWN reason (not an earlier check).
    let base = |limits: &str, max_clients: &str| {
        format!(
            r#"
[server]
listen = "127.0.0.1:8443"
max_clients = {max_clients}
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
[limits]
{limits}
"#
        )
    };
    let e = sstp_usernet::config::ResolvedConfig::load(&write_cfg("cfg-mc", &base("", "70000")))
        .unwrap_err();
    assert!(e.contains("max_clients"), "max_clients: {e}");
    let e = sstp_usernet::config::ResolvedConfig::load(&write_cfg(
        "cfg-tcp",
        &base("max_tcp_per_client = 70000", "4"),
    ))
    .unwrap_err();
    assert!(e.contains("max_tcp"), "max_tcp: {e}");
    let e = sstp_usernet::config::ResolvedConfig::load(&write_cfg(
        "cfg-hs",
        &base("handshake_timeout_sec = 999999", "4"),
    ))
    .unwrap_err();
    assert!(e.contains("handshake_timeout_sec"), "handshake: {e}");
    let e = sstp_usernet::config::ResolvedConfig::load(&write_cfg(
        "cfg-udp",
        &base("udp_idle_timeout_sec = 999999", "4"),
    ))
    .unwrap_err();
    assert!(e.contains("udp_idle_timeout_sec"), "udp idle: {e}");
}

#[test]
fn config_rejects_non_unicast_fixed_ip() {
    // Subnet 0.0.0.0/0 with a valid unicast server_ip; the fixed loopback IP is
    // IN-subnet, so the ONLY reason for rejection is the unicast-host rule.
    let dir = tmpdir("cfg-fixed");
    let cfg_p = dir.join("config.toml");
    std::fs::write(
        &cfg_p,
        r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 4
[tls]
cert_file = "c.pem"
key_file = "k.pem"
[auth]
users_file = "users.toml"
[network]
subnet = "0.0.0.0/0"
server_ip = "10.0.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
"#,
    )
    .unwrap();
    let cfg = sstp_usernet::config::ResolvedConfig::load(&cfg_p).unwrap();
    let users_p = dir.join("users.toml");
    std::fs::write(
        &users_p,
        "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nenabled = true\nip = \"127.0.0.1\"\n",
    )
    .unwrap();
    let users = sstp_usernet::users::UsersFile::load(&users_p).unwrap();
    let e = users.validate(&cfg).unwrap_err();
    assert!(
        e.contains("unicast"),
        "fixed loopback must be rejected by unicast rule: {e}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
