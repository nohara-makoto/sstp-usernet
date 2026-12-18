//! Fail-closed C1 session state machine.
//!
//! The data-path gate is exactly the logical AND from AGENTS.md §5.4:
//! authenticated && Crypto Binding verified && LCP opened && IPCP opened &&
//! unique IP reserved && !closing. This increment models the order and gate
//! without a network: `allow_ip` is true only in `Ready`. All transitions are
//! private/ordered; duplicates, out-of-order events and events after Closing/
//! Closed are errors. There is no public constructor for a Ready session.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Init,
    Lcp,
    Authenticating,
    CryptoBinding,
    Ipcp,
    Ready,
    Closing,
    Closed,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Init => "init",
            Phase::Lcp => "lcp",
            Phase::Authenticating => "authenticating",
            Phase::CryptoBinding => "crypto_binding",
            Phase::Ipcp => "ipcp",
            Phase::Ready => "ready",
            Phase::Closing => "closing",
            Phase::Closed => "closed",
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ordered session state. The real client will drive these events from the
/// TLS/SSTP/PPP/MS-CHAPv2/Crypto Binding/IPCP exchange; this skeleton proves
/// the gate and rejects shortcuts. No IP/credential/secret is stored here.
#[derive(Debug, Clone)]
pub struct Session {
    phase: Phase,
}

impl Session {
    pub fn new() -> Self {
        Self { phase: Phase::Init }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// True only when every logical condition is satisfied and the session is
    /// not closing/closed. This is the sole data-path gate.
    pub fn allow_ip(&self) -> bool {
        self.phase == Phase::Ready
    }

    fn transition(&mut self, to: Phase, event: &str) -> Result<(), String> {
        if matches!(self.phase, Phase::Closing | Phase::Closed) {
            return Err(format!("{event} after {} is not allowed", self.phase));
        }
        if self.phase == to {
            return Err(format!("{event} already in {}", self.phase));
        }
        let ok = matches!((self.phase, to), (Phase::Init, Phase::Lcp));
        let ok = ok || matches!((self.phase, to), (Phase::Lcp, Phase::Authenticating));
        let ok = ok
            || matches!(
                (self.phase, to),
                (Phase::Authenticating, Phase::CryptoBinding)
            );
        let ok = ok || matches!((self.phase, to), (Phase::CryptoBinding, Phase::Ipcp));
        let ok = ok || matches!((self.phase, to), (Phase::Ipcp, Phase::Ready));
        if !ok {
            return Err(format!(
                "invalid transition {} -> {} on {event}",
                self.phase, to
            ));
        }
        self.phase = to;
        Ok(())
    }

    pub fn lcp_opened(&mut self) -> Result<(), String> {
        self.transition(Phase::Lcp, "lcp_opened")
    }

    pub fn authentication_started(&mut self) -> Result<(), String> {
        self.transition(Phase::Authenticating, "authentication_started")
    }

    pub fn authentication_succeeded(&mut self) -> Result<(), String> {
        self.transition(Phase::CryptoBinding, "authentication_succeeded")
    }

    pub fn crypto_binding_verified(&mut self) -> Result<(), String> {
        self.transition(Phase::Ipcp, "crypto_binding_verified")
    }

    /// IPCP reached opened and the assigned IPv4 was reserved for this session.
    /// Only after this event is `allow_ip` true.
    pub fn ipcp_opened(&mut self) -> Result<(), String> {
        self.transition(Phase::Ready, "ipcp_opened")
    }

    pub fn close(&mut self) -> Result<(), String> {
        if matches!(self.phase, Phase::Closing | Phase::Closed) {
            return Err(format!("close after {} is not allowed", self.phase));
        }
        self.phase = Phase::Closing;
        Ok(())
    }

    pub fn finish_close(&mut self) -> Result<(), String> {
        if self.phase != Phase::Closing {
            return Err(format!("finish_close requires Closing, got {}", self.phase));
        }
        self.phase = Phase::Closed;
        Ok(())
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn ip_gate_is_closed_until_ready() {
        let mut s = Session::new();
        assert!(!s.allow_ip());
        assert_eq!(s.phase(), Phase::Init);
        s.lcp_opened().unwrap();
        assert!(!s.allow_ip());
        s.authentication_started().unwrap();
        assert!(!s.allow_ip());
        s.authentication_succeeded().unwrap();
        assert!(!s.allow_ip());
        s.crypto_binding_verified().unwrap();
        assert!(!s.allow_ip());
        s.ipcp_opened().unwrap();
        assert!(s.allow_ip());
        assert_eq!(s.phase(), Phase::Ready);
    }

    #[test]
    fn rejects_out_of_order_and_duplicates() {
        let mut s = Session::new();
        assert!(s.authentication_succeeded().is_err());
        assert!(s.crypto_binding_verified().is_err());
        assert!(s.ipcp_opened().is_err());
        s.lcp_opened().unwrap();
        assert!(s.lcp_opened().is_err());
        s.authentication_started().unwrap();
        assert!(s.authentication_started().is_err());
        s.authentication_succeeded().unwrap();
        assert!(s.authentication_succeeded().is_err());
        s.crypto_binding_verified().unwrap();
        assert!(s.crypto_binding_verified().is_err());
        s.ipcp_opened().unwrap();
        assert!(s.ipcp_opened().is_err());
    }

    #[test]
    fn close_gates_ip_and_is_terminal() {
        let mut s = ready();
        assert!(s.allow_ip());
        s.close().unwrap();
        assert!(!s.allow_ip());
        assert_eq!(s.phase(), Phase::Closing);
        assert!(s.close().is_err());
        assert!(s.lcp_opened().is_err());
        s.finish_close().unwrap();
        assert_eq!(s.phase(), Phase::Closed);
        assert!(!s.allow_ip());
        assert!(s.finish_close().is_err());
        assert!(s.ipcp_opened().is_err());
    }

    #[test]
    fn close_from_each_non_terminal_phase() {
        let mut s = Session::new();
        s.close().unwrap();
        assert!(!s.allow_ip());

        let mut s = Session::new();
        s.lcp_opened().unwrap();
        s.close().unwrap();
        assert!(!s.allow_ip());

        let mut s = Session::new();
        s.lcp_opened().unwrap();
        s.authentication_started().unwrap();
        s.authentication_succeeded().unwrap();
        s.close().unwrap();
        assert!(!s.allow_ip());

        let mut s = Session::new();
        s.lcp_opened().unwrap();
        s.authentication_started().unwrap();
        s.authentication_succeeded().unwrap();
        s.crypto_binding_verified().unwrap();
        s.close().unwrap();
        assert!(!s.allow_ip());
    }
}
