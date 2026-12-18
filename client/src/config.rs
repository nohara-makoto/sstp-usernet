//! C1 profile configuration and validation.
//!
//! Deliberately has no `password`/NT-hash field. Credentials are referenced by
//! `credential_ref` (OS keychain/DPAPI/libsecret or an explicit TTY prompt in a
//! later increment) and are never stored in this config or logged. Unknown
//! fields are rejected so a plaintext password cannot be smuggled in under a
//! new key.

use std::net::{Ipv4Addr, SocketAddr};

use serde::Deserialize;

/// One C1 research profile. This increment is single-profile/single-process and
/// single-session; the fields are the minimum needed for a future client.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// `IP:port` of the owned test SSTP server (IPv4 in this increment).
    pub server: String,
    pub username: String,
    /// Reference to a credential store/TTY prompt, not a secret.
    pub credential_ref: String,
    /// Loopback-only SOCKS5 CONNECT listener.
    pub socks5_listen: String,
    /// Loopback-only HTTP CONNECT listener (TCP in this increment).
    pub http_connect_listen: String,
    pub max_flows: u32,
    pub connect_timeout_ms: u64,
    /// TLS name passed as SNI and verified against the server certificate.
    #[serde(default = "default_server_name")]
    pub server_name: String,
    /// PEM CA certificate used as the trust anchor (relative to the profile
    /// directory when relative).
    #[serde(default = "default_ca_file")]
    pub ca_file: String,
    /// Virtual IPv4 subnet (CIDR) used by the client stack.
    #[serde(default = "default_subnet")]
    pub vpn_subnet: String,
    /// Virtual server/gateway address inside `vpn_subnet`.
    #[serde(default = "default_gateway")]
    pub gateway_ip: String,
    #[serde(default = "default_mtu")]
    pub mtu: u16,
    #[serde(default = "default_idle_ms")]
    pub idle_timeout_ms: u64,
    /// Explicit egress authorization (IPv4 CIDRs). Empty means deny all:
    /// every CONNECT target must be listed by the operator.
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
}

fn default_server_name() -> String {
    "localhost".into()
}
fn default_ca_file() -> String {
    "ca.pem".into()
}
fn default_subnet() -> String {
    "10.100.0.0/24".into()
}
fn default_gateway() -> String {
    "10.100.0.1".into()
}
fn default_mtu() -> u16 {
    1400
}
fn default_idle_ms() -> u64 {
    300_000
}

impl Profile {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty() || self.name.chars().count() > 64 {
            return Err("name must be 1..=64 characters".into());
        }
        if self.name.chars().any(|c| c.is_control()) {
            return Err("name must not contain control characters".into());
        }
        let server: SocketAddr = self
            .server
            .parse()
            .map_err(|_| "server must be an IPv4 IP:port".to_string())?;
        if !server.ip().is_ipv4() {
            return Err("server must be IPv4 (v0.1 server scope)".into());
        }
        sstp_usernet::auth::validate_username(&self.username)
            .map_err(|e| format!("username: {e}"))?;
        if self.credential_ref.is_empty()
            || self.credential_ref.chars().count() > 256
            || self.credential_ref.chars().any(|c| c.is_control())
        {
            return Err(
                "credential_ref must be 1..=256 characters without control characters".into(),
            );
        }
        let socks5: SocketAddr = self
            .socks5_listen
            .parse()
            .map_err(|_| "socks5_listen must be an IP:port".to_string())?;
        let http: SocketAddr = self
            .http_connect_listen
            .parse()
            .map_err(|_| "http_connect_listen must be an IP:port".to_string())?;
        if !socks5.ip().is_loopback() || !http.ip().is_loopback() {
            return Err("proxy listeners must be loopback-only".into());
        }
        if socks5.port() == http.port() {
            return Err("SOCKS5 and HTTP CONNECT listeners must use distinct ports".into());
        }
        if !(1..=1024).contains(&self.max_flows) {
            return Err("max_flows must be 1..=1024".into());
        }
        if !(1..=60_000).contains(&self.connect_timeout_ms) {
            return Err("connect_timeout_ms must be 1..=60000".into());
        }
        if self.server_name.is_empty()
            || self.server_name.len() > 253
            || self
                .server_name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("server_name must be a non-empty DNS name without whitespace".into());
        }
        if self.ca_file.is_empty() || self.ca_file.len() > 1024 {
            return Err("ca_file must be a non-empty path".into());
        }
        let (net, prefix) = parse_ipv4_cidr(&self.vpn_subnet)
            .ok_or_else(|| "vpn_subnet must be an IPv4 CIDR".to_string())?;
        let gateway = parse_ipv4(&self.gateway_ip)
            .ok_or_else(|| "gateway_ip must be an IPv4 address".to_string())?;
        if !ipv4_in_net(gateway, net, prefix) {
            return Err("gateway_ip must be inside vpn_subnet".into());
        }
        if !(576..=1500).contains(&self.mtu) {
            return Err("mtu must be 576..=1500".into());
        }
        if !(1..=86_400_000).contains(&self.idle_timeout_ms) {
            return Err("idle_timeout_ms must be 1..=86400000".into());
        }
        for cidr in &self.allow_cidrs {
            if parse_ipv4_cidr(cidr).is_none() {
                return Err(format!("allow_cidrs entry is not an IPv4 CIDR: {cidr}"));
            }
        }
        Ok(())
    }
}

fn parse_ipv4(s: &str) -> Option<Ipv4Addr> {
    s.parse::<Ipv4Addr>().ok()
}

fn parse_ipv4_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (addr, prefix) = s.split_once('/')?;
    let ip = parse_ipv4(addr)?;
    let prefix: u8 = prefix.parse().ok()?;
    if prefix > 32 {
        return None;
    }
    Some((ip, prefix))
}

fn ipv4_in_net(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let ip = u32::from(ip);
    let net = u32::from(net);
    if prefix == 0 {
        return true;
    }
    let mask = if prefix == 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix)
    };
    (ip & mask) == (net & mask)
}

/// Parse and validate a profile from TOML.
pub fn load_profile(toml_str: &str) -> Result<Profile, String> {
    let profile: Profile = toml::from_str(toml_str).map_err(|e| format!("profile TOML: {e}"))?;
    profile.validate()?;
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
name = "lab-a"
server = "127.0.0.1:8443"
username = "alice"
credential_ref = "keychain:lab-a"
socks5_listen = "127.0.0.1:1080"
http_connect_listen = "127.0.0.1:1081"
max_flows = 64
connect_timeout_ms = 10000
"#;

    #[test]
    fn valid_profile_parses_and_validates() {
        let p = load_profile(VALID).expect("valid profile");
        assert_eq!(p.name, "lab-a");
        assert_eq!(p.max_flows, 64);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn unknown_password_field_is_rejected() {
        let with_password = VALID.replace(
            "credential_ref = \"keychain:lab-a\"",
            "credential_ref = \"keychain:lab-a\"\npassword = \"plaintext\"",
        );
        assert!(
            load_profile(&with_password).is_err(),
            "plaintext password must not be accepted"
        );
    }

    #[test]
    fn rejects_non_loopback_listeners() {
        let bad = VALID.replace("127.0.0.1:1080", "0.0.0.0:1080");
        assert!(load_profile(&bad).is_err());
    }

    #[test]
    fn rejects_same_proxy_port() {
        let bad = VALID.replace("127.0.0.1:1081", "127.0.0.1:1080");
        assert!(load_profile(&bad).is_err());
    }

    #[test]
    fn rejects_invalid_username_and_credential_ref() {
        let bad_user = VALID.replace("username = \"alice\"", "username = \"alice.example\"");
        assert!(load_profile(&bad_user).is_err());
        let bad_ref = VALID.replace(
            "credential_ref = \"keychain:lab-a\"",
            "credential_ref = \"\"",
        );
        assert!(load_profile(&bad_ref).is_err());
    }

    #[test]
    fn rejects_resource_bounds() {
        let flows = VALID.replace("max_flows = 64", "max_flows = 0");
        assert!(load_profile(&flows).is_err());
        let timeout = VALID.replace("connect_timeout_ms = 10000", "connect_timeout_ms = 0");
        assert!(load_profile(&timeout).is_err());
    }

    #[test]
    fn rejects_non_ipv4_or_non_addr_server() {
        let hostname = VALID.replace("127.0.0.1:8443", "vpn.example.com:8443");
        assert!(load_profile(&hostname).is_err());
        let v6 = VALID.replace("127.0.0.1:8443", "[::1]:8443");
        assert!(load_profile(&v6).is_err());
    }
}
