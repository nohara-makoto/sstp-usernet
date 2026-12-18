//! C1 proxy readiness gate.
//!
//! SOCKS5 CONNECT and HTTP CONNECT are targets for later increments. This
//! increment only proves that no proxy operation can succeed before the
//! session is Ready, and that Ready alone does not fake a relay: the actual
//! TCP/UDP relay is not implemented here and returns `UnsupportedIncrement`.

use crate::session::{Phase, Session};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyError {
    /// The session is not Ready; refusing is fail-closed.
    NotReady,
    /// Ready, but this C1 increment does not implement the relay.
    UnsupportedIncrement,
}

/// Both local fronts are loopback-only per profile; this function is the shared
/// readiness gate before any front/listener work.
pub fn ensure_proxy_ready(session: &Session) -> Result<(), ProxyError> {
    if session.phase() != Phase::Ready {
        return Err(ProxyError::NotReady);
    }
    // Deliberately not Ok: the relay is a later increment. No fake success.
    Err(ProxyError::UnsupportedIncrement)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyFront {
    Socks5Connect,
    HttpConnect,
}

impl ProxyFront {
    pub fn name(self) -> &'static str {
        match self {
            ProxyFront::Socks5Connect => "socks5-connect",
            ProxyFront::HttpConnect => "http-connect",
        }
    }

    pub fn connect(self, session: &Session) -> Result<(), ProxyError> {
        ensure_proxy_ready(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    fn ready() -> Session {
        let mut s = Session::new();
        s.lcp_opened().unwrap();
        s.authentication_started().unwrap();
        s.authentication_succeeded().unwrap();
        s.crypto_binding_verified().unwrap();
        s.ipcp_opened().unwrap();
        s
    }

    #[test]
    fn refuses_before_ready() {
        let s = Session::new();
        assert_eq!(ensure_proxy_ready(&s), Err(ProxyError::NotReady));
        assert_eq!(
            ProxyFront::Socks5Connect.connect(&s),
            Err(ProxyError::NotReady)
        );
        assert_eq!(
            ProxyFront::HttpConnect.connect(&s),
            Err(ProxyError::NotReady)
        );
    }

    #[test]
    fn ready_does_not_fake_a_relay() {
        let s = ready();
        assert_eq!(
            ensure_proxy_ready(&s),
            Err(ProxyError::UnsupportedIncrement)
        );
        assert_eq!(
            ProxyFront::Socks5Connect.connect(&s),
            Err(ProxyError::UnsupportedIncrement)
        );
        assert_eq!(
            ProxyFront::HttpConnect.connect(&s),
            Err(ProxyError::UnsupportedIncrement)
        );
    }

    #[test]
    fn closed_is_not_ready() {
        let mut s = ready();
        s.close().unwrap();
        s.finish_close().unwrap();
        assert_eq!(ensure_proxy_ready(&s), Err(ProxyError::NotReady));
    }
}
