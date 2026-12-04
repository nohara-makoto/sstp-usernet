//! TLS certificate loading, verification, generation, and hot reload
//! (AGENTS.md §5.1.1).
//!
//! A single background task polls the configured PEM files, compares their
//! SHA-256 content hashes, and — only for a fully valid, matching pair — builds
//! a new immutable `TlsGeneration` and swaps it in atomically behind an
//! `RwLock<Arc<..>>`. Existing connections keep their generation; failed reloads
//! keep the previous good generation. Secrets are never logged.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

/// An immutable TLS configuration generation bound to one certificate.
pub struct TlsGeneration {
    pub config: Arc<ServerConfig>,
    pub leaf_der: Vec<u8>,
    pub fingerprint_sha256: [u8; 32],
    pub generation: u64,
}

/// Holds the current generation; readers never block on I/O.
pub struct TlsStore {
    inner: RwLock<Arc<TlsGeneration>>,
}

impl TlsStore {
    /// Load and validate the initial pair, or fail (no generation is created).
    pub fn load(
        cert_path: &Path,
        key_path: &Path,
        _server_name: Option<&str>,
    ) -> Result<Self, String> {
        let gen = build_generation(cert_path, key_path, 0)?;
        Ok(Self {
            inner: RwLock::new(Arc::new(gen)),
        })
    }

    pub fn current(&self) -> Arc<TlsGeneration> {
        // try_read avoids awaiting; the lock is only held briefly by writers.
        self.inner.try_read().expect("tls store read lock").clone()
    }

    /// Re-read both files; on a valid new pair, swap and return true. On any
    /// error, keep the current generation and return Err.
    pub async fn reload(
        &self,
        cert_path: &Path,
        key_path: &Path,
        _server_name: Option<&str>,
    ) -> Result<bool, String> {
        let new_gen = build_generation(cert_path, key_path, self.current().generation + 1)?;
        let changed = new_gen.fingerprint_sha256 != self.current().fingerprint_sha256;
        if changed {
            let mut w = self.inner.write().await;
            *w = Arc::new(new_gen);
        }
        Ok(changed)
    }
}

fn build_generation(
    cert_path: &Path,
    key_path: &Path,
    generation: u64,
) -> Result<TlsGeneration, String> {
    let certs = load_certs(cert_path)?;
    if certs.is_empty() {
        return Err("no certificates found in cert file".into());
    }
    let leaf_der = certs[0].as_ref().to_vec();
    let fingerprint_sha256 = sha256(&leaf_der);
    let key = load_key(key_path)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("certificate/key do not match or are invalid: {e}"))?;
    Ok(TlsGeneration {
        config: Arc::new(config),
        leaf_der,
        fingerprint_sha256,
        generation,
    })
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

/// SHA-256 of a file's contents (bounded read).
pub fn file_fingerprint(path: &Path, max: u64) -> std::io::Result<[u8; 32]> {
    let data = std::fs::read(path)?;
    if data.len() as u64 > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file too large",
        ));
    }
    Ok(sha256(&data))
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("cannot open cert {}: {e}", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    let mut out = Vec::new();
    for c in rustls_pemfile::certs(&mut reader) {
        let c = c.map_err(|e| format!("invalid PEM in cert {}: {e}", path.display()))?;
        out.push(c);
    }
    Ok(out)
}

fn load_key(path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("cannot open key {}: {e}", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| format!("invalid PEM in key {}: {e}", path.display()))?
        .ok_or_else(|| format!("no private key found in {}", path.display()))
}

/// Spawn the periodic reloader. Returns a handle that ends when the store drops.
pub fn spawn_reloader(
    store: Arc<TlsStore>,
    cert_path: PathBuf,
    key_path: PathBuf,
    server_name: Option<String>,
    interval: Duration,
    max_cert: u64,
    max_key: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_cert = file_fingerprint(&cert_path, max_cert).ok();
        let mut last_key = file_fingerprint(&key_path, max_key).ok();
        let mut failures: u64 = 0;
        loop {
            tokio::time::sleep(interval).await;
            let cert = file_fingerprint(&cert_path, max_cert).ok();
            let key = file_fingerprint(&key_path, max_key).ok();
            if cert == last_cert && key == last_key {
                continue;
            }
            match store
                .reload(&cert_path, &key_path, server_name.as_deref())
                .await
            {
                Ok(true) => {
                    failures = 0;
                    last_cert = cert;
                    last_key = key;
                    tracing::info!(
                        generation = store.current().generation,
                        "TLS certificate reloaded"
                    );
                }
                Ok(false) => {
                    last_cert = cert;
                    last_key = key;
                }
                Err(e) => {
                    failures += 1;
                    if failures <= 3 || failures.is_multiple_of(100) {
                        tracing::warn!("TLS reload failed ({failures}): {e}");
                    }
                    // Do not update last_*; retry next interval.
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gen_cert(name: &str) -> (Vec<u8>, String, String) {
        use rcgen::{CertificateParams, KeyPair};
        let key = KeyPair::generate().unwrap();
        let params = CertificateParams::new(vec![name.to_string()]).unwrap();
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

        // Replace with cert B (same name).
        let (b_der, b_pem, b_key) = gen_cert("localhost");
        let _ = write_pair(&dir, &b_pem, &b_key);
        let changed = store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .unwrap();
        assert!(changed);
        assert_eq!(store.current().generation, 1);
        assert_eq!(store.current().leaf_der, b_der);

        // Corrupt the key: reload must fail and keep generation 1 (cert B).
        std::fs::write(&key_path, "not a key").unwrap();
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .is_err());
        assert_eq!(store.current().generation, 1);
        assert_eq!(store.current().leaf_der, b_der);
    }

    #[tokio::test]
    async fn new_connections_use_reloaded_generation() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
        use tokio_rustls::rustls::ClientConfig;

        #[derive(Clone, Debug)]
        struct Recording(Arc<Mutex<Vec<u8>>>);
        impl ServerCertVerifier for Recording {
            fn verify_server_cert(
                &self,
                end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _server_name: &ServerName<'_>,
                _ocsp: &[u8],
                _now: tokio_rustls::rustls::pki_types::UnixTime,
            ) -> Result<ServerCertVerified, tokio_rustls::rustls::Error> {
                *self.0.lock().unwrap() = end_entity.to_vec();
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _a: &[u8],
                _b: &CertificateDer<'_>,
                _c: &tokio_rustls::rustls::DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(
                &self,
                _a: &[u8],
                _b: &CertificateDer<'_>,
                _c: &tokio_rustls::rustls::DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<tokio_rustls::rustls::SignatureScheme> {
                tokio_rustls::rustls::crypto::aws_lc_rs::default_provider()
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        async fn connect_and_capture(store: &TlsStore, seen: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
            let cfg = {
                let mut c = ClientConfig::builder()
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(Recording(seen.clone())))
                    .with_no_client_auth();
                c.enable_early_data = false;
                c
            };
            let acceptor = tokio_rustls::TlsAcceptor::from(store.current().config.clone());
            let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
            let (client_io, server_io) = tokio::io::duplex(4096);
            let srv = tokio::spawn(async move {
                if let Ok(mut s) = acceptor.accept(server_io).await {
                    let _ = s.write_all(b"x").await;
                    let _ = s.flush().await;
                }
            });
            let mut c = connector
                .connect(ServerName::try_from("localhost").unwrap(), client_io)
                .await
                .unwrap();
            let mut b = [0u8; 1];
            let _ = c.read_exact(&mut b).await;
            let _ = srv.await;
            seen.lock().unwrap().clone()
        }

        let dir = std::env::temp_dir().join(format!("sstp-tls-hs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (a_der, a_pem, a_key) = gen_cert("localhost");
        let (cert_path, key_path) = write_pair(&dir, &a_pem, &a_key);
        let store = TlsStore::load(&cert_path, &key_path, Some("localhost")).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        assert_eq!(connect_and_capture(&store, &seen).await, a_der);

        let (b_der, b_pem, b_key) = gen_cert("localhost");
        let _ = write_pair(&dir, &b_pem, &b_key);
        assert!(store
            .reload(&cert_path, &key_path, Some("localhost"))
            .await
            .unwrap());
        assert_eq!(connect_and_capture(&store, &seen).await, b_der);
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
}
