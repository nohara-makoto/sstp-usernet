//! Cyrus SASL `saslauthd` delegation client (AGENTS.md §15.2, Phase 9).
//!
//! Wire format (Cyrus SASL saslauthd mux protocol, SOCK_STREAM):
//! request  = 4 fields (login, password, service, realm), each encoded as
//!            a u16 big-endian length followed by that many bytes.
//! response = u16 big-endian length followed by that many bytes; the first
//!            whitespace-separated token is `OK` (success) or `NO`
//!            (authentication failure). Anything else is a protocol error.
//!
//! One connection per request, no retries, no success caching, no fallback
//! to any local credential check. The peer UID is verified (via the safe
//! socket2 credentials API on a cloned std socket) before credentials are
//! sent. Credentials never appear in errors or logs.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::Semaphore;

use crate::config::ResolvedSaslauthd;

/// Maximum saslauthd request field length in bytes (each field).
pub const MAX_FIELD_LEN: usize = 255;
/// Maximum saslauthd response payload length in bytes.
pub const MAX_RESPONSE_LEN: usize = 1024;

fn field(out: &mut Vec<u8>, value: &[u8]) -> Result<(), String> {
    if value.len() > MAX_FIELD_LEN || value.contains(&0) {
        return Err("saslauthd field too long or contains NUL".into());
    }
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

/// Build a saslauthd request. `realm` may be empty; the other fields must
/// be non-empty. All fields are at most 255 bytes with no NUL.
pub fn build_request(
    login: &[u8],
    password: &[u8],
    service: &[u8],
    realm: &[u8],
) -> Result<Vec<u8>, String> {
    if login.is_empty() || password.is_empty() || service.is_empty() {
        return Err("saslauthd login/password/service must be non-empty".into());
    }
    let mut out =
        Vec::with_capacity(8 + login.len() + password.len() + service.len() + realm.len());
    field(&mut out, login)?;
    field(&mut out, password)?;
    field(&mut out, service)?;
    field(&mut out, realm)?;
    Ok(out)
}

/// Parse a saslauthd response payload (the bytes after the u16 length).
/// Returns Ok(true) for an exact `OK` token, Ok(false) for `NO`, and Err
/// for anything else. One trailing NUL is tolerated provisionally:
/// upstream termination handling must be confirmed against a real
/// saslauthd of the adopted version (T38/T39) before this is relied on.
pub fn parse_response(payload: &[u8]) -> Result<bool, String> {
    let mut p = payload;
    if p.last() == Some(&0) {
        p = &p[..p.len() - 1];
    }
    if p.is_empty() {
        return Err("empty saslauthd response".into());
    }
    let token = match p.iter().position(|b| *b == b' ') {
        Some(i) => &p[..i],
        None => p,
    };
    match token {
        b"OK" => Ok(true),
        b"NO" => Ok(false),
        _ => Err("unrecognized saslauthd response token".into()),
    }
}

/// Verify the connected peer's UID via Tokio's safe `peer_cred()` API.
/// Called immediately after connect, before any credential bytes are sent.
/// Unix-only: the socket itself is an AF_UNIX datagram/stream endpoint.
#[cfg(unix)]
fn check_peer_uid(stream: &UnixStream, expected: u32) -> Result<(), String> {
    let cred = stream
        .peer_cred()
        .map_err(|_| "saslauthd peer credentials unavailable".to_string())?;
    if cred.uid() != expected {
        return Err("saslauthd peer uid mismatch".into());
    }
    Ok(())
}

/// Admission decision for a PAP attempt in saslauthd mode (A2):
/// a locally registered user is admitted iff enabled (a disabled local
/// account is refused even when the backend would accept it); an
/// unregistered user is admitted only under `backend_authorized` and only
/// with a canonical lowercase external ID.
pub fn admission_allowed(
    admission: crate::config::SaslAdmission,
    local_present: bool,
    local_enabled: bool,
    username: &str,
) -> bool {
    if local_present {
        local_enabled
    } else {
        matches!(admission, crate::config::SaslAdmission::BackendAuthorized)
            && crate::auth::validate_canonical_external_id(username).is_ok()
    }
}

/// Thin blocking-budget client for one saslauthd mux endpoint.
pub struct SaslauthdClient {
    cfg: ResolvedSaslauthd,
    sem: Arc<Semaphore>,
}

impl SaslauthdClient {
    pub fn new(cfg: ResolvedSaslauthd) -> Self {
        let permits = cfg.max_inflight.max(1);
        Self {
            cfg,
            sem: Arc::new(Semaphore::new(permits)),
        }
    }

    /// Authenticate one login/password pair. Fail-closed: permit shortage,
    /// connect errors, peer mismatch, timeouts, oversize/truncated
    /// responses and unknown tokens are all errors, never success.
    /// The unix socket transport is Unix-only; on other platforms the
    /// client exists so the library builds, but every attempt fails closed.
    pub async fn authenticate(&self, login: &str, password: &[u8]) -> Result<bool, String> {
        #[cfg(not(unix))]
        {
            let _ = (login, password);
            return Err("saslauthd authentication is Unix-only (UnixStream socket)".into());
        }
        #[cfg(unix)]
        {
            // No queueing: reject immediately when every slot is busy.
            let _permit = self
                .sem
                .clone()
                .try_acquire_owned()
                .map_err(|_| "saslauthd busy".to_string())?;
            // Zeroizing wrapper: the request buffer (which contains the
            // password) is wiped on drop, including timeout/cancel paths.
            let request = zeroize::Zeroizing::new(build_request(
                login.as_bytes(),
                password,
                self.cfg.service.as_bytes(),
                self.cfg.realm.as_bytes(),
            )?);
            let timeout = Duration::from_secs(self.cfg.timeout_sec.max(1));
            let expected_uid = self.cfg.expected_peer_uid;
            let socket_path = self.cfg.socket_path.clone();
            let op = async move {
                let mut stream = UnixStream::connect(&socket_path)
                    .await
                    .map_err(|e| format!("saslauthd connect failed: {e}"))?;
                check_peer_uid(&stream, expected_uid)?;
                stream
                    .write_all(&request)
                    .await
                    .map_err(|e| format!("saslauthd write failed: {e}"))?;
                let mut len_buf = [0u8; 2];
                stream
                    .read_exact(&mut len_buf)
                    .await
                    .map_err(|e| format!("saslauthd read failed: {e}"))?;
                let resp_len = u16::from_be_bytes(len_buf) as usize;
                if resp_len > MAX_RESPONSE_LEN {
                    return Err("saslauthd response too large".into());
                }
                let mut payload = vec![0u8; resp_len];
                stream
                    .read_exact(&mut payload)
                    .await
                    .map_err(|e| format!("saslauthd read failed: {e}"))?;
                parse_response(&payload)
            };
            return match tokio::time::timeout(timeout, op).await {
                Ok(r) => r,
                Err(_) => Err("saslauthd timeout".into()),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split_fields(req: &[u8]) -> Vec<&[u8]> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < req.len() {
            let n = u16::from_be_bytes([req[i], req[i + 1]]) as usize;
            out.push(&req[i + 2..i + 2 + n]);
            i += 2 + n;
        }
        out
    }

    #[test]
    fn request_encoding_roundtrip() {
        let req = build_request(b"alice", b"secret", b"sstp", b"").unwrap();
        assert_eq!(
            split_fields(&req),
            vec![&b"alice"[..], &b"secret"[..], &b"sstp"[..], &b""[..]]
        );
        // Big-endian lengths: first field len 5.
        assert_eq!(&req[0..2], &[0, 5]);
    }

    #[test]
    fn request_validation() {
        assert!(build_request(b"", b"x", b"sstp", b"").is_err());
        assert!(build_request(b"alice", b"", b"sstp", b"").is_err());
        assert!(build_request(b"alice", b"x", b"", b"").is_err());
        assert!(build_request(b"alice", &[b'x'; 256], b"sstp", b"").is_err());
        assert!(build_request(b"al\0ice", b"x", b"sstp", b"").is_err());
        assert!(build_request(b"alice", b"x", b"sstp", &[b'r'; 255]).is_ok());
    }

    #[test]
    fn admission_rules() {
        use crate::config::SaslAdmission;
        // Disabled local user: never admitted, either mode.
        assert!(!admission_allowed(
            SaslAdmission::LocalAllowlist,
            true,
            false,
            "alice"
        ));
        assert!(!admission_allowed(
            SaslAdmission::BackendAuthorized,
            true,
            false,
            "alice"
        ));
        // Enabled local user: admitted in both modes.
        assert!(admission_allowed(
            SaslAdmission::LocalAllowlist,
            true,
            true,
            "alice"
        ));
        assert!(admission_allowed(
            SaslAdmission::BackendAuthorized,
            true,
            true,
            "alice"
        ));
        // Unregistered canonical ID: only backend_authorized.
        assert!(!admission_allowed(
            SaslAdmission::LocalAllowlist,
            false,
            false,
            "alice"
        ));
        assert!(admission_allowed(
            SaslAdmission::BackendAuthorized,
            false,
            false,
            "alice"
        ));
        // Unregistered non-canonical IDs never admitted.
        assert!(!admission_allowed(
            SaslAdmission::BackendAuthorized,
            false,
            false,
            "Alice"
        ));
        assert!(!admission_allowed(
            SaslAdmission::BackendAuthorized,
            false,
            false,
            "alice@dom"
        ));
        assert!(!admission_allowed(
            SaslAdmission::BackendAuthorized,
            false,
            false,
            "DOM\\alice"
        ));
    }

    #[test]
    fn response_tokens() {
        assert_eq!(parse_response(b"OK"), Ok(true));
        assert_eq!(parse_response(b"OK some message"), Ok(true));
        assert_eq!(parse_response(b"NO"), Ok(false));
        assert_eq!(parse_response(b"NO authentication failed"), Ok(false));
        assert_eq!(parse_response(b"OK\0"), Ok(true));
        assert!(parse_response(b"OKAY").is_err());
        assert!(parse_response(b"OKAY whatever").is_err());
        assert!(parse_response(b"").is_err());
        assert!(parse_response(b"YES").is_err());
        assert!(parse_response(b" OK").is_err());
    }
}
