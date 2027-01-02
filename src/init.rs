//! Interactive initial setup (`init`, AGENTS.md §7.6).
//!
//! Generates a complete config set (config.toml, users.toml, TLS files) in a
//! NEW directory with restrictive permissions, never overwriting anything. The
//! only required input is one username + password; everything else has a
//! default. `test` mode creates a dedicated CA + server cert (CA key is not
//! written to disk); `existing` mode copies a pre-existing PEM pair.

use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};

use crate::config::{AuthMode, Config, ResolvedConfig};
use crate::users::UsersFile;

#[derive(Debug, Clone)]
pub enum CertMode {
    Test,
    Existing { cert: PathBuf, key: PathBuf },
}

#[derive(Debug, Clone)]
pub struct InitOptions {
    pub output_dir: PathBuf,
    pub listen: String,
    pub server_name: String,
    pub cert_mode: CertMode,
    pub client_to_client: bool,
    pub external_access: bool,
    pub allow_cidrs: Vec<String>,
    pub icmp_echo: String,
    pub username: String,
    pub password: String,
}

/// Non-secret summary of what was generated.
#[derive(Debug)]
pub struct GeneratedInfo {
    pub output_dir: PathBuf,
    pub config_path: PathBuf,
    pub users_path: PathBuf,
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub test_ca_path: Option<PathBuf>,
    pub test_ca_fingerprint: Option<String>,
}

/// Generate the configuration set. Fails if the output dir already exists.
/// On any error, files created by this call are removed.
pub fn generate(opts: &InitOptions) -> Result<GeneratedInfo, String> {
    generate_with_auth(opts, AuthMode::Mschapv2)
}

/// Like [`generate`], with an explicit authentication mode (AGENTS.md §15.1).
/// Only local credential modes can be generated here; saslauthd delegation
/// and the plaintext debug mode never create credentials via `init`.
pub fn generate_with_auth(opts: &InitOptions, mode: AuthMode) -> Result<GeneratedInfo, String> {
    // Validate inputs up front (before touching the filesystem).
    crate::auth::validate_username(&opts.username)?;
    match mode {
        AuthMode::Mschapv2 => crate::auth::validate_password(&opts.password)?,
        AuthMode::PapArgon2id => crate::auth::validate_pap_password(opts.password.as_bytes())?,
        _ => return Err("init cannot generate credentials for this auth mode".into()),
    }
    if opts.output_dir.exists() {
        return Err(format!(
            "output directory already exists: {}",
            opts.output_dir.display()
        ));
    }

    // Build the config + users documents in memory first.
    let config = build_config(opts, mode);
    let config_toml = toml::to_string(&config).map_err(|e| format!("config encode: {e}"))?;
    let users = build_users(opts, mode)?;
    let users_toml = toml::to_string(&users).map_err(|e| format!("users encode: {e}"))?;

    // Prepare TLS material in memory (test) or read source (existing).
    let (cert_pem, key_pem, test_ca_der) = build_tls(opts)?;

    // Create the directory with 0700 (Unix; Windows uses the default ACL).
    // If creation fails (already exists, symlink, permission, race), do NOT
    // delete anything — the directory is not ours.
    let mut dir_builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir_builder.mode(0o700);
    }
    if let Err(e) = dir_builder.create(&opts.output_dir) {
        return Err(format!("create dir: {e}"));
    }
    // We created the directory. Define the exact files we will create so a
    // failure can remove ONLY those (never foreign files).
    let out = &opts.output_dir;
    let config_path = out.join("config.toml");
    let users_path = out.join("users.toml");
    let cert_path = out.join("fullchain.pem");
    let key_path = out.join("privkey.pem");
    let test_ca_path = if test_ca_der.is_some() {
        Some(out.join("test-ca.crt"))
    } else {
        None
    };

    let res = (|| -> Result<GeneratedInfo, String> {
        write_new(&users_path, users_toml.as_bytes(), 0o600)?;
        write_new(&key_path, key_pem.as_bytes(), 0o600)?;
        write_new(&cert_path, cert_pem.as_bytes(), 0o644)?;
        if let (Some(p), Some(der)) = (&test_ca_path, &test_ca_der) {
            write_new(p, der, 0o644)?;
        }
        // config.toml is written last.
        write_new(&config_path, config_toml.as_bytes(), 0o600)?;

        // Local validation (same as check-config).
        let resolved = ResolvedConfig::load(&config_path)?;
        let users_file = UsersFile::load(&resolved.users_file)?;
        users_file.validate(&resolved)?;
        let _ = crate::tls::TlsStore::load(
            &resolved.cert_file,
            &resolved.key_file,
            resolved.raw.tls.server_name.as_deref(),
        )?;

        let test_ca_fingerprint = test_ca_der
            .as_ref()
            .map(|der| hex::encode(fingerprint(der)));
        Ok(GeneratedInfo {
            output_dir: out.clone(),
            config_path: config_path.clone(),
            users_path: users_path.clone(),
            cert_path: cert_path.clone(),
            key_path: key_path.clone(),
            test_ca_path: test_ca_path.clone(),
            test_ca_fingerprint,
        })
    })();

    if res.is_err() {
        // Remove ONLY the files this call created, then the directory only if
        // it is empty (remove_dir fails if a foreign file is present, leaving
        // it untouched).
        for p in [&users_path, &key_path, &cert_path, &config_path] {
            let _ = std::fs::remove_file(p);
        }
        if let Some(p) = &test_ca_path {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_dir(&opts.output_dir);
    }
    res
}

fn write_new(path: &Path, contents: &[u8], mode: u32) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = mode;
    let mut opts = OpenOptions::new();
    opts.write(true);
    opts.create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    f.write_all(contents)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

fn fingerprint(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(data);
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn build_config(opts: &InitOptions, mode: AuthMode) -> Config {
    Config {
        server: crate::config::Server {
            enabled: true,
            listen: opts.listen.clone(),
            max_clients: 16,
            max_unauthenticated: 32,
        },
        tls: crate::config::Tls {
            cert_file: "fullchain.pem".into(),
            key_file: "privkey.pem".into(),
            server_name: Some(opts.server_name.clone()),
            reload_interval_sec: 30,
        },
        auth: crate::config::Auth {
            mode,
            users_file: "users.toml".into(),
            max_parallel_hashes: 2,
            saslauthd: None,
            max_attempts: 5,
            lockout_sec: 300,
            global_max_attempts: 1000,
            max_tracked_users: 1024,
        },
        network: crate::config::Network {
            subnet: "10.100.0.0/24".into(),
            server_ip: "10.100.0.1".into(),
            pool_start: "10.100.0.100".into(),
            pool_end: "10.100.0.199".into(),
            dns: vec!["1.1.1.1".into(), "8.8.8.8".into()],
            mru: 1400,
            client_to_client: opts.client_to_client,
            external_access: opts.external_access,
            nat: crate::config::Nat {
                icmp_echo: opts.icmp_echo.clone(),
            },
            gateway: Default::default(),
            vxlan: None,
        },
        egress: crate::config::Egress {
            allow_public: true,
            allow_cidrs: opts.allow_cidrs.clone(),
            deny_cidrs: Vec::new(),
        },
        limits: crate::config::Limits::default(),
        // Real L2 wiring stays disabled in `init`; the generated config keeps
        // the exact shape of pre-R1 configs (key absent).
        l2_vpn: None,
        wstp: None,
        // Experimental/internal `[l2_lifecycle]` stays disabled in `init`
        // output; the generated config is unchanged apart from the absent key.
        l2_lifecycle: None,
        // Real UDP/VXLAN underlay stays disabled in `init`; the generated
        // config is unchanged apart from the absent key.
        l2_vxlan: None,
        // `[local_entry]` stays disabled (and is skipped when serializing),
        // so `init` output is unchanged.
        local_entry: crate::config::LocalEntryCfg::default(),
    }
}

fn build_users(opts: &InitOptions, mode: AuthMode) -> Result<UsersFile, String> {
    let mut users = UsersFile::default();
    let user = match mode {
        AuthMode::Mschapv2 => {
            let mut nt = crate::auth::nt_password_hash(&opts.password);
            let fragment = crate::auth::format_nt_hash(&nt);
            nt.zeroize();
            crate::users::User {
                nt_hash: Some(fragment),
                password_hash: None,
                password_plaintext: None,
                enabled: true,
                ip: None,
                disabled: false,
                keys: Vec::new(),
                revoked_keys: Vec::new(),
                grants: Vec::new(),
                allow_cidrs: Vec::new(),
                max_sessions: None,
            }
        }
        AuthMode::PapArgon2id => {
            let phc = crate::auth::hash_password_argon2id(opts.password.as_bytes())?;
            crate::users::User {
                nt_hash: None,
                password_hash: Some(phc),
                password_plaintext: None,
                enabled: true,
                ip: None,
                disabled: false,
                keys: Vec::new(),
                revoked_keys: Vec::new(),
                grants: Vec::new(),
                allow_cidrs: Vec::new(),
                max_sessions: None,
            }
        }
        _ => return Err("init cannot generate credentials for this auth mode".into()),
    };
    users.users.insert(opts.username.clone(), user);
    Ok(users)
}

fn build_tls(opts: &InitOptions) -> Result<(String, String, Option<Vec<u8>>), String> {
    match &opts.cert_mode {
        CertMode::Test => {
            // CA (key not persisted).
            let ca_key = KeyPair::generate().map_err(|e| format!("ca key: {e}"))?;
            let mut ca_params = CertificateParams::new(Vec::<String>::new())
                .map_err(|e| format!("ca params: {e}"))?;
            // Distinct Subject DN so the chain is unambiguous to every verifier.
            // With an empty DN, rcgen uses the same default subject for the CA
            // and the leaf, and openssl then treats the leaf as self-signed
            // (verify error 18) even though it is CA-issued. The CA key is not
            // persisted.
            ca_params
                .distinguished_name
                .push(DnType::CommonName, "sstp-usernet test CA");
            // Forbid intermediate CA issuance (pathlen 0) and set an explicit window.
            ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
            ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
            ca_params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            ca_params.not_after = rcgen::date_time_ymd(2035, 1, 1);
            let ca_cert = ca_params
                .self_signed(&ca_key)
                .map_err(|e| format!("ca self-sign: {e}"))?;
            let issuer = Issuer::new(ca_params, ca_key);

            let server_key = KeyPair::generate().map_err(|e| format!("server key: {e}"))?;
            let mut sp = CertificateParams::new(vec![opts.server_name.clone()])
                .map_err(|e| format!("server params: {e}"))?;
            // Server DN must differ from the CA DN (see above).
            sp.distinguished_name
                .push(DnType::CommonName, opts.server_name.clone());
            sp.key_usages = vec![
                KeyUsagePurpose::DigitalSignature,
                KeyUsagePurpose::KeyEncipherment,
            ];
            sp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            sp.not_before = rcgen::date_time_ymd(2020, 1, 1);
            sp.not_after = rcgen::date_time_ymd(2035, 1, 1);
            let server_cert = sp
                .signed_by(&server_key, &issuer)
                .map_err(|e| format!("server sign: {e}"))?;
            Ok((
                server_cert.pem(),
                server_key.serialize_pem(),
                Some(ca_cert.der().to_vec()),
            ))
        }
        CertMode::Existing { cert, key } => {
            let cert_pem = std::fs::read_to_string(cert)
                .map_err(|e| format!("read cert {}: {e}", cert.display()))?;
            let key_pem = std::fs::read_to_string(key)
                .map_err(|e| format!("read key {}: {e}", key.display()))?;
            Ok((cert_pem, key_pem, None))
        }
    }
}

use zeroize::Zeroize;

/// Maximum accepted interactive line length (bytes).
const MAX_LINE: usize = 4096;
/// Maximum retries for a yes/no or enum answer.
const MAX_RETRIES: usize = 3;

/// Read a yes/no answer (Enter accepts `default`). Rejects invalid input with
/// a finite number of retries; EOF is an error.
fn ask_confirm(stdin: &std::io::Stdin, prompt: &str, default: bool) -> Result<bool, String> {
    use std::io::BufRead;
    let def = if default { "yes" } else { "no" };
    for _ in 0..MAX_RETRIES {
        print!("{} [{}]: ", prompt, def);
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let n = stdin
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("unexpected EOF".into());
        }
        if line.len() > MAX_LINE {
            return Err("input line too long".into());
        }
        let t = line.trim().to_ascii_lowercase();
        if t.is_empty() {
            return Ok(default);
        }
        match t.as_str() {
            "yes" | "y" => return Ok(true),
            "no" | "n" => return Ok(false),
            _ => eprintln!("please answer yes or no"),
        }
    }
    Err("too many invalid answers".into())
}

/// Interactive driver: prompt for each field (Enter accepts the default),
/// read the password twice (hidden), show a non-secret summary with a final
/// yes/no confirmation, then generate. `no`/EOF/interrupt generate nothing.
pub fn run_interactive(
    output_dir: Option<PathBuf>,
    auth_mode: AuthMode,
) -> Result<GeneratedInfo, String> {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    let mut line = String::new();

    macro_rules! ask {
        ($prompt:expr, $default:expr) => {{
            print!("{} [{}]: ", $prompt, $default);
            use std::io::Write;
            let _ = std::io::stdout().flush();
            line.clear();
            let n = stdin
                .lock()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            if n == 0 {
                // EOF (e.g. no TTY): reject instead of looping.
                return Err("unexpected EOF".into());
            }
            if line.len() > MAX_LINE {
                return Err("input line too long".into());
            }
            let t = line.trim();
            if t.is_empty() {
                $default.to_string()
            } else {
                t.to_string()
            }
        }};
    }

    let output_dir = match output_dir {
        Some(d) => d,
        None => PathBuf::from(ask!("Output directory", "./config")),
    };
    let listen = ask!("Listen address", "127.0.0.1:8443");
    let server_name = ask!("VPN server DNS name (certificate name)", "localhost");
    // Certificate mode: only "test" or "existing" are accepted (unknown rejected).
    let cert_mode = {
        let mut mode = None;
        for _ in 0..MAX_RETRIES {
            match ask!("TLS certificate mode (test/existing)", "test").as_str() {
                "test" => {
                    mode = Some(CertMode::Test);
                    break;
                }
                "existing" => {
                    let cert =
                        PathBuf::from(ask!("Existing certificate chain path", "./fullchain.pem"));
                    let key = PathBuf::from(ask!("Existing private key path", "./privkey.pem"));
                    mode = Some(CertMode::Existing { cert, key });
                    break;
                }
                _ => eprintln!("unknown certificate mode (test/existing)"),
            }
        }
        mode.ok_or_else(|| "invalid certificate mode".to_string())?
    };
    let client_to_client = ask_confirm(&stdin, "Allow VPN client-to-client communication", true)?;
    let external_access = ask_confirm(&stdin, "Allow outbound TCP/UDP and optional ping", true)?;
    let allow_cidrs: Vec<String> = ask!("Additional allowed LAN CIDRs (comma separated)", "none")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "none")
        .collect();
    // ICMP mode: only auto/enabled/disabled are accepted (unknown rejected).
    let icmp_echo = {
        let mut v = None;
        for _ in 0..MAX_RETRIES {
            let m = ask!("External ICMP Echo (auto/enabled/disabled)", "auto");
            match m.as_str() {
                "auto" | "enabled" | "disabled" => {
                    v = Some(m);
                    break;
                }
                _ => eprintln!("unknown ICMP mode (auto/enabled/disabled)"),
            }
        }
        v.ok_or_else(|| "invalid ICMP mode".to_string())?
    };

    let username = {
        let mut u = String::new();
        for _ in 0..MAX_RETRIES {
            let t = ask!("First VPN username (required)", "");
            if !t.is_empty() {
                u = t;
                break;
            }
            eprintln!("username is required");
        }
        if u.is_empty() {
            return Err("username is required".into());
        }
        u
    };
    let password = {
        let mut pw = String::new();
        for _ in 0..MAX_RETRIES {
            let p = rpassword::prompt_password("VPN password (required): ")
                .map_err(|e| format!("read password: {e}"))?;
            if p.is_empty() {
                eprintln!("password is required");
                continue;
            }
            let mut q = rpassword::prompt_password("Confirm VPN password (required): ")
                .map_err(|e| format!("read password: {e}"))?;
            if p != q {
                q.zeroize();
                eprintln!("passwords do not match");
                continue;
            }
            q.zeroize();
            pw = p;
            break;
        }
        if pw.is_empty() {
            return Err("password is required".into());
        }
        pw
    };

    // Non-secret summary + final confirmation.
    println!();
    println!("Output directory: {}", output_dir.display());
    println!("Listen: {}", listen);
    println!("Auth mode: {:?}", auth_mode);
    println!("VPN subnet: 10.100.0.0/24");
    match &cert_mode {
        CertMode::Test => {
            println!("TLS mode: test");
            println!("  Warning: test certificates are not publicly trusted.");
        }
        CertMode::Existing { .. } => println!("TLS mode: existing"),
    }
    if !ask_confirm(&stdin, "Create new configuration?", true)? {
        return Err("cancelled".into());
    }

    let mut opts = InitOptions {
        output_dir,
        listen,
        server_name,
        cert_mode,
        client_to_client,
        external_access,
        allow_cidrs,
        icmp_echo,
        username,
        password,
    };
    let res = generate_with_auth(&opts, auth_mode);
    opts.password.zeroize();
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(dir: &Path, mode: CertMode) -> InitOptions {
        InitOptions {
            output_dir: dir.join("config"),
            listen: "127.0.0.1:8443".into(),
            server_name: "localhost".into(),
            cert_mode: mode,
            client_to_client: true,
            external_access: true,
            allow_cidrs: Vec::new(),
            icmp_echo: "auto".into(),
            username: "alice".into(),
            password: "clientPass".into(),
        }
    }

    fn tmp() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("sstp-init-{}-{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_mode_generates_valid_set() {
        let d = tmp();
        let info = generate(&opts(&d, CertMode::Test)).unwrap();
        assert!(info.config_path.exists());
        assert!(info.users_path.exists());
        assert!(info.cert_path.exists());
        assert!(info.key_path.exists());
        assert!(info.test_ca_path.as_ref().unwrap().exists());
        assert!(info.test_ca_fingerprint.is_some());
        // The generated config must pass the same validation as check-config.
        let resolved = ResolvedConfig::load(&info.config_path).unwrap();
        let users = UsersFile::load(&resolved.users_file).unwrap();
        users.validate(&resolved).unwrap();
        #[cfg(unix)]
        {
            // Key file must be 0600.
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&info.key_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn existing_dir_is_rejected() {
        let d = tmp();
        // Pre-create the output dir.
        std::fs::create_dir_all(d.join("config")).unwrap();
        assert!(generate(&opts(&d, CertMode::Test)).is_err());
    }

    #[test]
    fn no_overwrite_of_existing_files() {
        let d = tmp();
        std::fs::create_dir_all(d.join("config")).unwrap();
        std::fs::write(d.join("config/config.toml"), "keep").unwrap();
        assert!(generate(&opts(&d, CertMode::Test)).is_err());
        // The pre-existing file is untouched (we never write into an existing dir).
        assert_eq!(
            std::fs::read_to_string(d.join("config/config.toml")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn existing_mode_copies_pair() {
        let src = tmp();
        let src_info = generate(&opts(&src, CertMode::Test)).unwrap();
        let dst = tmp();
        let mut o = opts(
            &dst,
            CertMode::Existing {
                cert: src_info.cert_path.clone(),
                key: src_info.key_path.clone(),
            },
        );
        o.server_name = "localhost".into();
        let info = generate(&o).unwrap();
        assert!(info.test_ca_path.is_none());
        assert!(info.cert_path.exists());
    }

    #[tokio::test]
    async fn test_cert_verifies_with_normal_client() {
        // T24 evidence: a normal rustls client (full verification, no dangerous
        // verifier) trusts test-ca.crt and validates the server name.
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
        use tokio_rustls::rustls::{ClientConfig, RootCertStore};
        use tokio_rustls::{TlsAcceptor, TlsConnector};

        let d = tmp();
        let info = generate(&opts(&d, CertMode::Test)).unwrap();

        let ca_der = std::fs::read(info.test_ca_path.as_ref().unwrap()).unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(ca_der))
            .expect("test CA is a valid anchor");
        let client_cfg = ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .expect("compatible TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();

        let store =
            crate::tls::TlsStore::load(&info.cert_path, &info.key_path, Some("localhost")).unwrap();
        let acceptor = TlsAcceptor::from(store.current().config.clone());
        let connector = TlsConnector::from(Arc::new(client_cfg));

        let (client_io, server_io) = tokio::io::duplex(4096);
        let srv = tokio::spawn(async move {
            let mut s = acceptor.accept(server_io).await.unwrap();
            s.write_all(b"ok").await.unwrap();
            s.flush().await.unwrap();
        });
        let mut c = connector
            .connect(ServerName::try_from("localhost").unwrap(), client_io)
            .await
            .expect("normal verification succeeds");
        let mut b = [0u8; 2];
        c.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"ok");
        let _ = srv.await;
    }
}
