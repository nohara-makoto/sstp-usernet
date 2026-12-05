//! TLS certificate loading, verification, generation, and hot reload
//! (AGENTS.md §5.1.1).
//!
//! A single background task polls the configured PEM files, compares the
//! SHA-256 of the full cert and key file contents, and — only for a fully
//! valid, matching pair — builds a new immutable `TlsGeneration` from an
//! in-memory snapshot and swaps it in atomically. Existing connections keep
//! their generation; failed reloads keep the previous good generation.
//! Secrets are never logged.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};

const MAX_CERT_BYTES: u64 = 1024 * 1024; // 1 MiB
const MAX_KEY_BYTES: u64 = 64 * 1024; // 64 KiB

/// An immutable TLS configuration generation bound to one certificate chain.
pub struct TlsGeneration {
    pub config: Arc<ServerConfig>,
    pub leaf_der: Vec<u8>,
    pub fingerprint_sha256: [u8; 32],
    /// Hash of the full cert+key snapshot that produced this generation.
    pub content_sha256: [u8; 32],
    pub generation: u64,
    pub not_before: Option<std::time::SystemTime>,
    pub not_after: Option<std::time::SystemTime>,
    /// True if the leaf was within its validity window at build time.
    pub valid_now: bool,
}

impl TlsGeneration {
    /// Whether this generation's certificate is valid at `now` (per-connection).
    pub fn is_valid_at(&self, now: std::time::SystemTime) -> bool {
        let before_ok = self.not_before.map(|nb| now >= nb).unwrap_or(true);
        let after_ok = self.not_after.map(|na| now <= na).unwrap_or(true);
        before_ok && after_ok
    }
}

/// Holds the current generation; readers never block on I/O.
pub struct TlsStore {
    inner: RwLock<Arc<TlsGeneration>>,
    reload_lock: Mutex<()>,
    stop: Arc<AtomicBool>,
}

impl TlsStore {
    /// Load and validate the initial pair, or fail (no generation is created).
    pub fn load(
        cert_path: &Path,
        key_path: &Path,
        server_name: Option<&str>,
    ) -> Result<Self, String> {
        let cert_bytes = read_bounded(cert_path, MAX_CERT_BYTES)?;
        let key_bytes = read_bounded(key_path, MAX_KEY_BYTES)?;
        let gen = build_generation(&cert_bytes, &key_bytes, 0, server_name)?;
        tracing::info!(
            generation = gen.generation,
            fingerprint = %hex::encode(gen.fingerprint_sha256),
            not_after = ?gen.not_after,
            "TLS certificate loaded"
        );
        Ok(Self {
            inner: RwLock::new(Arc::new(gen)),
            reload_lock: Mutex::new(()),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Current generation (brief blocking read; never panics on contention).
    pub fn current(&self) -> Arc<TlsGeneration> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Re-read both files into a single snapshot; on a valid new pair, swap and
    /// return true. On any error, keep the current generation and return Err.
    /// Concurrent reloads are serialized.
    pub async fn reload(
        &self,
        cert_path: &Path,
        key_path: &Path,
        server_name: Option<&str>,
    ) -> Result<bool, String> {
        let _guard = self.reload_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Snapshot both files once (bounded) to avoid TOCTOU between reads.
        let cert_bytes = read_bounded(cert_path, MAX_CERT_BYTES)?;
        let key_bytes = read_bounded(key_path, MAX_KEY_BYTES)?;
        let new_gen = build_generation(
            &cert_bytes,
            &key_bytes,
            self.current().generation + 1,
            server_name,
        )?;
        let changed = new_gen.content_sha256 != self.current().content_sha256;
        if changed {
            *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new_gen);
        }
        Ok(changed)
    }

    /// Signal the reloader to stop (called on shutdown).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn build_generation(
    cert_bytes: &[u8],
    key_bytes: &[u8],
    generation: u64,
    server_name: Option<&str>,
) -> Result<TlsGeneration, String> {
    let certs = parse_certs(cert_bytes)?;
    if certs.is_empty() {
        return Err("no certificates found in cert file".into());
    }
    let leaf_der = certs[0].as_ref().to_vec();
    let fingerprint_sha256 = sha256(&leaf_der);
    let mut content = Sha256::new();
    content.update(cert_bytes);
    content.update(key_bytes);
    let content_sha256 = {
        let d = content.finalize();
        let mut o = [0u8; 32];
        o.copy_from_slice(&d);
        o
    };
    let (not_before, not_after, valid_now) = verify_cert(&leaf_der, server_name)?;
    if !valid_now {
        return Err("certificate is expired or not yet valid".into());
    }
    let key = parse_key(key_bytes)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("certificate/key do not match or are invalid: {e}"))?;
    // Disable session resumption (no cross-generation resumption) and 0-RTT.
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.max_early_data_size = 0;
    Ok(TlsGeneration {
        config: Arc::new(config),
        leaf_der,
        fingerprint_sha256,
        content_sha256,
        generation,
        not_before,
        not_after,
        valid_now,
    })
}

/// Verify validity window, SAN (if a name is configured), and ServerAuth EKU.
/// Returns (not_before, not_after, valid_now).
fn verify_cert(
    leaf: &[u8],
    server_name: Option<&str>,
) -> Result<
    (
        Option<std::time::SystemTime>,
        Option<std::time::SystemTime>,
        bool,
    ),
    String,
> {
    let (_, cert) = x509_parser::parse_x509_certificate(leaf)
        .map_err(|e| format!("cannot parse leaf certificate: {e}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let nb = cert.validity().not_before.timestamp();
    let na = cert.validity().not_after.timestamp();
    let valid_now = now >= nb && now <= na;
    // Server Authentication EKU must be present.
    match cert.extended_key_usage() {
        Ok(Some(eku)) if eku.value.server_auth => {}
        _ => return Err("certificate lacks Server Authentication EKU".into()),
    }
    // SAN must match the configured DNS name.
    if let Some(name) = server_name {
        match cert.subject_alternative_name() {
            Ok(Some(san)) => {
                let ok = san.value.general_names.iter().any(|gn| match gn {
                    x509_parser::extensions::GeneralName::DNSName(n) => {
                        n.eq_ignore_ascii_case(name)
                    }
                    _ => false,
                });
                if !ok {
                    return Err(format!("certificate SAN does not match '{name}'"));
                }
            }
            _ => return Err("certificate has no subject alternative name".into()),
        }
    }
    let not_before =
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(nb.max(0) as u64));
    let not_after =
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(na.max(0) as u64));
    Ok((not_before, not_after, valid_now))
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

/// Read a file with a hard size limit applied BEFORE reading the body.
pub fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let f =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let meta = f
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if meta.len() > max {
        return Err(format!(
            "{} exceeds size limit ({max} bytes)",
            path.display()
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(max + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if buf.len() as u64 > max {
        return Err(format!(
            "{} exceeds size limit ({max} bytes)",
            path.display()
        ));
    }
    Ok(buf)
}

fn parse_certs(bytes: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
    let mut reader = std::io::BufReader::new(bytes);
    let mut out = Vec::new();
    for c in rustls_pemfile::certs(&mut reader) {
        let c = c.map_err(|e| format!("invalid PEM certificate: {e}"))?;
        out.push(c);
    }
    Ok(out)
}

fn parse_key(bytes: &[u8]) -> Result<PrivateKeyDer<'static>, String> {
    let mut reader = std::io::BufReader::new(bytes);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| format!("invalid PEM private key: {e}"))?
        .ok_or_else(|| "no private key found".to_string())
}

/// Spawn the periodic reloader. The task ends when `shutdown()` is called.
pub fn spawn_reloader(
    store: Arc<TlsStore>,
    cert_path: PathBuf,
    key_path: PathBuf,
    server_name: Option<String>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Track what was actually loaded/applied, not a separate re-read.
        let mut last = store.current().content_sha256;
        let mut failures: u64 = 0;
        loop {
            tokio::time::sleep(interval).await;
            if store.stop.load(Ordering::SeqCst) {
                break;
            }
            let cert = read_bounded(&cert_path, MAX_CERT_BYTES).ok();
            let key = read_bounded(&key_path, MAX_KEY_BYTES).ok();
            let (cert, key) = match (cert, key) {
                (Some(c), Some(k)) => (c, k),
                _ => continue,
            };
            let mut h = Sha256::new();
            h.update(&cert);
            h.update(&key);
            let content = {
                let d = h.finalize();
                let mut o = [0u8; 32];
                o.copy_from_slice(&d);
                o
            };
            if content == last {
                continue;
            }
            match store
                .reload(&cert_path, &key_path, server_name.as_deref())
                .await
            {
                Ok(_) => {
                    let recovered = failures > 0;
                    failures = 0;
                    // Update from the generation actually applied.
                    last = store.current().content_sha256;
                    let g = store.current();
                    tracing::info!(
                        generation = g.generation,
                        fingerprint = %hex::encode(g.fingerprint_sha256),
                        not_after = ?g.not_after,
                        recovered = recovered,
                        "TLS certificate reloaded"
                    );
                }
                Err(e) => {
                    failures += 1;
                    if failures <= 3 || failures.is_multiple_of(100) {
                        tracing::warn!("TLS reload failed ({failures}): {e}");
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gen_cert(name: &str) -> (Vec<u8>, String, String) {
        use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let cert = params.self_signed(&key).unwrap();
        (cert.der().to_vec(), cert.pem(), key.serialize_pem())
    }

    fn write_pair(dir: &Path, cert_pem: &str, key: &str) -> (PathBuf, PathBuf) {
        let cert_path = dir.join("fullchain.pem");
        let key_path = dir.join("privkey.pem");
        std::fs::write(&cert_path, cert_pem).unwrap();
        std::fs::write(&key_path, key).unwrap();
        (cert_path, key_path)
    }

    #[tokio::test]
    async fn load_and_reload_generation() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (a_der, a_pem, a_key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &a_pem, &a_key);
        let store = TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap();
        assert_eq!(store.current().generation, 0);
        assert_eq!(store.current().leaf_der, a_der);
        assert!(store.current().valid_now);

        let (b_der, b_pem, b_key) = gen_cert("localhost");
        let _ = write_pair(&dir, &b_pem, &b_key);
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .unwrap());
        assert_eq!(store.current().generation, 1);
        assert_eq!(store.current().leaf_der, b_der);

        // Corrupt key: reload fails, generation 1 (cert B) is kept.
        std::fs::write(&key_path, "not a key").unwrap();
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .is_err());
        assert_eq!(store.current().generation, 1);
        assert_eq!(store.current().leaf_der, b_der);
    }

    #[tokio::test]
    async fn server_name_mismatch_rejected() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_der, pem, key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &pem, &key);
        assert!(TlsStore::load(&cert_path, &key_path, Some("other.example")).is_err());
        assert!(TlsStore::load(&cert_path, &key_path, Some("localhost")).is_ok());
    }

    #[test]
    fn no_valid_pair_fails_initial_load() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("c.pem");
        let key_path = dir.join("k.pem");
        std::fs::write(&cert_path, "garbage").unwrap();
        std::fs::write(&key_path, "garbage").unwrap();
        assert!(TlsStore::load(&cert_path, &key_path, None).is_err());
    }

    #[test]
    fn read_bounded_rejects_large() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big.bin");
        std::fs::write(&p, vec![0u8; 100]).unwrap();
        assert!(read_bounded(&p, 10).is_err());
        assert_eq!(read_bounded(&p, 1000).unwrap().len(), 100);
    }

    fn gen_cert_window(
        name: &str,
        not_before: (i32, u8, u8),
        not_after: (i32, u8, u8),
    ) -> (String, String) {
        use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.not_before = rcgen::date_time_ymd(not_before.0, not_before.1, not_before.2);
        params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
        let cert = params.self_signed(&key).unwrap();
        (cert.pem(), key.serialize_pem())
    }

    #[tokio::test]
    async fn expired_and_not_yet_valid_rejected() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-exp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Expired (not_after in the past).
        let (pem, key) = gen_cert_window("localhost", (2010, 1, 1), (2011, 1, 1));
        let (cert_path, key_path) = write_pair(&dir, &pem, &key);
        assert!(TlsStore::load(&cert_path, &key_path, Some("localhost")).is_err());

        // Not yet valid (not_before in the future).
        let (pem2, key2) = gen_cert_window("localhost", (2999, 1, 1), (3000, 1, 1));
        let (cert_path2, key_path2) = write_pair(&dir, &pem2, &key2);
        assert!(TlsStore::load(&cert_path2, &key_path2, Some("localhost")).is_err());
    }

    #[tokio::test]
    async fn reload_keeps_old_on_expired_candidate() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-relexp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (a_der, a_pem, a_key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &a_pem, &a_key);
        let store = TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap();
        let gen0 = store.current().generation;

        // Replace with an expired cert: reload fails, generation kept.
        let (exp_pem, exp_key) = gen_cert_window("localhost", (2010, 1, 1), (2011, 1, 1));
        let _ = write_pair(&dir, &exp_pem, &exp_key);
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .is_err());
        assert_eq!(store.current().generation, gen0);
        assert_eq!(store.current().leaf_der, a_der);

        // Replace with a valid cert: reload succeeds.
        let (_c_der, c_pem, c_key) = gen_cert("localhost");
        let _ = write_pair(&dir, &c_pem, &c_key);
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .unwrap());
        assert_eq!(store.current().generation, gen0 + 1);
    }

    /// Unchanged files across many monitor cycles must NOT regenerate the
    /// TLS config or increase the generation.
    #[tokio::test]
    async fn no_change_cycles_no_regeneration() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-nochange-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_der, pem, key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &pem, &key);
        let store = Arc::new(TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap());
        let h = spawn_reloader(
            store.clone(),
            cert_path.clone(),
            key_path.clone(),
            Some("localhost".into()),
            Duration::from_millis(40),
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            store.current().generation,
            0,
            "unchanged files must not regenerate the generation"
        );
        store.shutdown();
        h.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), h).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The monitor task ends when the store is shut down and the handle aborted
    /// (ServerHandle does the abort); it must not linger.
    #[tokio::test]
    async fn reloader_ends_on_shutdown() {
        let dir = std::env::temp_dir().join(format!("sstp-tls-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_der, pem, key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &pem, &key);
        let store = Arc::new(TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap());
        let h = spawn_reloader(
            store.clone(),
            cert_path,
            key_path,
            Some("localhost".into()),
            Duration::from_secs(3600),
        );
        store.shutdown();
        h.abort();
        let _ = tokio::time::timeout(Duration::from_secs(1), h)
            .await
            .expect("reloader task must end on shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reload is content-based: a content change with the SAME mtime is still
    /// detected and applied (mtime/size are not used).
    #[tokio::test]
    async fn same_mtime_content_change_applies() {
        use std::fs::FileTimes;
        let dir = std::env::temp_dir().join(format!("sstp-tls-mtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a_der, a_pem, a_key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &a_pem, &a_key);
        let fixed = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        for p in [&cert_path, &key_path] {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(FileTimes::new().set_modified(fixed)).unwrap();
        }
        let store = TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap();
        assert_eq!(store.current().generation, 0);
        assert_eq!(store.current().leaf_der, a_der);

        // New content (B) with the SAME mtime.
        let (b_der, b_pem, b_key) = gen_cert("localhost");
        std::fs::write(&cert_path, &b_pem).unwrap();
        std::fs::write(&key_path, &b_key).unwrap();
        for p in [&cert_path, &key_path] {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(FileTimes::new().set_modified(fixed)).unwrap();
        }
        assert!(
            store
                .reload(&cert_path, &key_path, Some("localhost"))
                .await
                .unwrap(),
            "same-mtime content change must be detected (content hash)"
        );
        assert_eq!(store.current().generation, 1);
        assert_eq!(store.current().leaf_der, b_der);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
