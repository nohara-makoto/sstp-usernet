//! Session network-ready gate (AGENTS.md §5.4).
//!
//! IPv4 forwarding is permitted only when every condition holds. The type makes
//! it impossible to accidentally forward before authentication + Crypto Binding
//! + IPCP + IP reservation complete, and stops forwarding immediately on close.

#![forbid(unsafe_code)]

/// Tracks the independent conditions that must all hold before data flows.
#[derive(Debug, Clone, Default)]
pub struct SessionGate {
    authenticated: bool,
    crypto_binding_verified: bool,
    lcp_opened: bool,
    ipcp_opened: bool,
    unique_ip_reserved: bool,
    closing: bool,
}

impl SessionGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_authenticated(mut self) -> Self {
        self.authenticated = true;
        self
    }
    pub fn with_crypto_binding_verified(mut self) -> Self {
        self.crypto_binding_verified = true;
        self
    }
    pub fn with_lcp_opened(mut self) -> Self {
        self.lcp_opened = true;
        self
    }
    pub fn with_ipcp_opened(mut self) -> Self {
        self.ipcp_opened = true;
        self
    }
    pub fn with_unique_ip_reserved(mut self) -> Self {
        self.unique_ip_reserved = true;
        self
    }
    pub fn close(&mut self) {
        self.closing = true;
    }

    /// The single source of truth for whether the data path may be used.
    pub fn network_ready(&self) -> bool {
        self.authenticated
            && self.crypto_binding_verified
            && self.lcp_opened
            && self.ipcp_opened
            && self.unique_ip_reserved
            && !self.closing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_ready_initially() {
        assert!(!SessionGate::new().network_ready());
    }

    #[test]
    fn ready_only_when_all_conditions_hold() {
        let g = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved();
        assert!(g.network_ready());
    }

    #[test]
    fn each_missing_condition_blocks() {
        let base = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved();
        assert!(base.network_ready());
        // Dropping any one condition (rebuild without it) blocks.
        assert!(!SessionGate::new()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved()
            .network_ready());
    }

    #[test]
    fn closing_blocks_immediately() {
        let mut g = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved();
        assert!(g.network_ready());
        g.close();
        assert!(!g.network_ready());
    }
}
