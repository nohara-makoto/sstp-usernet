//! TLS 1.3 + RFC 7250 Raw Public Key mutual authentication (upstream rustls).
//!
//! - TLS 1.3 only; TLS <=1.2 signatures rejected by the verifiers.
//! - Both peers present a raw SPKI; the peer must match a pinned SPKI exactly.
//! - Handshake signatures are verified by upstream
//!   `verify_tls13_signature_with_raw_key` (never skipped).
//! - Session resumption disabled on both sides; 0-RTT (early data) disabled.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::client::AlwaysResolvesClientRawPublicKeys;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, SubjectPublicKeyInfoDer};
use rustls::server::danger::ClientCertVerifier;
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::sign::CertifiedKey;
use rustls::DistinguishedName;
use rustls::{ClientConfig, DigitallySignedStruct, Error, ServerConfig, SignatureScheme};
use rustls_pki_types::{ServerName, UnixTime};

use crate::keys::IdentityKey;

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn unknown_issuer() -> Error {
    Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
}

fn tls13_sig(
    msg: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    provider: &CryptoProvider,
) -> Result<HandshakeSignatureValid, Error> {
    let spki = SubjectPublicKeyInfoDer::from(cert.as_ref());
    rustls::crypto::verify_tls13_signature_with_raw_key(
        msg,
        &spki,
        dss,
        &provider.signature_verification_algorithms,
    )
}

#[derive(Debug)]
struct PinnedServerVerifier {
    spki: Vec<u8>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, Error> {
        if end_entity.as_ref() == self.spki.as_slice()
            && intermediates.is_empty()
            && ocsp_response.is_empty()
        {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(unknown_issuer())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerMisbehaved(
            rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls13_sig(message, cert, dss, &self.provider)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        static EMPTY: &[DistinguishedName] = &[];
        Some(EMPTY)
    }
}

#[derive(Debug)]
struct PinnedClientVerifier {
    spkis: Vec<Vec<u8>>,
    users: Option<Arc<crate::users::UserStore>>,
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, Error> {
        let accepted = match &self.users {
            Some(store) => store
                .snapshot()
                .enabled_spkis()
                .iter()
                .any(|k| k.as_slice() == end_entity.as_ref()),
            None => self
                .spkis
                .iter()
                .any(|k| k.as_slice() == end_entity.as_ref()),
        };
        if accepted && intermediates.is_empty() {
            Ok(rustls::server::danger::ClientCertVerified::assertion())
        } else {
            Err(unknown_issuer())
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerMisbehaved(
            rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        tls13_sig(message, cert, dss, &self.provider)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        static EMPTY: &[DistinguishedName] = &[];
        EMPTY
    }
}

fn certified_key(
    identity: &IdentityKey,
    provider: &CryptoProvider,
) -> Result<Arc<CertifiedKey>, String> {
    let key = provider
        .key_provider
        .load_private_key(PrivateKeyDer::Pkcs8(
            rustls_pki_types::PrivatePkcs8KeyDer::from(identity.pkcs8_der.clone()),
        ))
        .map_err(|e| format!("load signing key: {e}"))?;
    Ok(Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(identity.spki_der.clone())],
        key,
    )))
}

/// Server config: TLS 1.3 only, RPK resolver, pinned client SPKI required,
/// no session resumption, no early data.
pub fn server_config(
    identity: &IdentityKey,
    pinned_client_spki: &[u8],
) -> Result<Arc<ServerConfig>, String> {
    server_config_multi(identity, &[pinned_client_spki.to_vec()])
}

/// Like `server_config`, but any of the given client SPKIs is accepted
/// (E2 multi-key users; per-user authorization happens above TLS).
pub fn server_config_multi(
    identity: &IdentityKey,
    pinned_client_spkis: &[Vec<u8>],
) -> Result<Arc<ServerConfig>, String> {
    let prov = provider();
    let verifier: Arc<dyn ClientCertVerifier> = Arc::new(PinnedClientVerifier {
        spkis: pinned_client_spkis.to_vec(),
        users: None,
        provider: prov.clone(),
    });
    let mut config = ServerConfig::builder_with_provider(prov.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("protocol versions: {e}"))?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
            certified_key(identity, &prov)?,
        )));
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

/// Client config: TLS 1.3 only, pinned server SPKI (checked by the custom
/// verifier), own RPK presented, resumption disabled, no early data.
pub fn client_config(
    identity: &IdentityKey,
    pinned_server_spki: &[u8],
) -> Result<Arc<ClientConfig>, String> {
    let prov = provider();
    let verifier: Arc<dyn ServerCertVerifier> = Arc::new(PinnedServerVerifier {
        spki: pinned_server_spki.to_vec(),
        provider: prov.clone(),
    });
    let mut config = ClientConfig::builder_with_provider(prov.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("protocol versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(
            certified_key(identity, &prov)?,
        )));
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

/// Server name used for the (RPK) handshake. Identity is the pinned SPKI;
/// the name only satisfies the rustls API and SNI-less operation.
pub fn server_name() -> ServerName<'static> {
    ServerName::try_from("localhost").expect("static localhost server name")
}

/// Server config whose client-key acceptance follows the live
/// `UserStore` snapshot on every handshake (hot-reloadable users,
/// revocation effective for new connections immediately).
pub fn server_config_users(
    identity: &IdentityKey,
    store: Arc<crate::users::UserStore>,
) -> Result<Arc<ServerConfig>, String> {
    let prov = provider();
    let verifier: Arc<dyn ClientCertVerifier> = Arc::new(PinnedClientVerifier {
        spkis: Vec::new(),
        users: Some(store),
        provider: prov.clone(),
    });
    let mut config = ServerConfig::builder_with_provider(prov.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("protocol versions: {e}"))?
        .with_client_cert_verifier(verifier)
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
            certified_key(identity, &prov)?,
        )));
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}
