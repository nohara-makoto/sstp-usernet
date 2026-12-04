//! External destination ACL (AGENTS.md §6.2/§6.3/§7.1).
//!
//! Decides whether an external (non-virtual) IPv4 destination may be relayed.
//! Loopback, link-local, unspecified, broadcast, multicast, the virtual
//! subnet and the server IP are always denied. Private/CGNAT are denied unless
//! explicitly allowed. deny_cidrs takes precedence over allow_public/allow_cidrs.

#![forbid(unsafe_code)]

use std::net::Ipv4Addr;

use crate::config::ResolvedConfig;

pub struct Acl {
    allow_public: bool,
    allow_cidrs: Vec<(u32, u32)>, // (network, mask)
    deny_cidrs: Vec<(u32, u32)>,
    virtual_subnet: (u32, u32),
    server_ip: Ipv4Addr,
}

impl Acl {
    pub fn new(cfg: &ResolvedConfig) -> Result<Self, String> {
        let allow = &cfg.raw.egress.allow_cidrs;
        let deny = &cfg.raw.egress.deny_cidrs;
        let allow_cidrs: Vec<(u32, u32)> = allow
            .iter()
            .map(|c| {
                let (a, p) = crate::config::parse_cidr(c)?;
                let m = mask_for(p);
                Ok((mask(u32::from(a), p), m))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let deny_cidrs: Vec<(u32, u32)> = deny
            .iter()
            .map(|c| {
                let (a, p) = crate::config::parse_cidr(c)?;
                let m = mask_for(p);
                Ok((mask(u32::from(a), p), m))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let (subnet, prefix) = crate::config::parse_subnet(&cfg.raw.network.subnet)?;
        Ok(Self {
            allow_public: cfg.raw.egress.allow_public,
            allow_cidrs,
            deny_cidrs,
            virtual_subnet: (mask(u32::from(subnet), prefix), mask_for(prefix)),
            server_ip: cfg.server_ip,
        })
    }

    /// Whether `dst` may be relayed externally.
    pub fn is_external_allowed(&self, dst: Ipv4Addr) -> bool {
        let d = u32::from(dst);
        // Always-denied special destinations.
        if dst.is_loopback()
            || dst.is_link_local()
            || dst.is_unspecified()
            || dst.is_broadcast()
            || dst.is_multicast()
        {
            return false;
        }
        if dst == self.server_ip {
            return false;
        }
        // Virtual subnet is internal, never external.
        if in_net(d, self.virtual_subnet.0, self.virtual_subnet.1) {
            return false;
        }
        // deny_cidrs take precedence.
        if self.deny_cidrs.iter().any(|(n, m)| in_net(d, *n, *m)) {
            return false;
        }
        // Explicit allow_cidrs.
        if self.allow_cidrs.iter().any(|(n, m)| in_net(d, *n, *m)) {
            return true;
        }
        // allow_public: only global (non-private, non-CGNAT) unicast.
        if self.allow_public && is_global_unicast(dst) {
            return true;
        }
        false
    }
}

fn mask_for(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

fn mask(addr: u32, prefix: u8) -> u32 {
    addr & mask_for(prefix)
}

fn in_net(addr: u32, network: u32, m: u32) -> bool {
    addr & m == network & m
}

fn is_global_unicast(ip: Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || is_cgnat(ip))
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acl(allow_public: bool, allow: &[&str], deny: &[&str]) -> Acl {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-acl-{}-{}", std::process::id(), id));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        let allow_toml = allow
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(",");
        let deny_toml = deny
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(",");
        std::fs::write(
            &p,
            format!(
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
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
[egress]
allow_public = {allow_public}
allow_cidrs = [{allow_toml}]
deny_cidrs = [{deny_toml}]
"#
            ),
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        Acl::new(&cfg).unwrap()
    }

    #[test]
    fn public_allowed_by_default() {
        let a = acl(true, &[], &[]);
        assert!(a.is_external_allowed(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn loopback_linklocal_multicast_denied() {
        let a = acl(true, &[], &[]);
        assert!(!a.is_external_allowed(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(169, 254, 1, 1)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(224, 0, 0, 1)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(255, 255, 255, 255)));
    }

    #[test]
    fn private_and_cgnat_denied_unless_allowed() {
        let a = acl(false, &[], &[]);
        assert!(!a.is_external_allowed(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(100, 64, 0, 1)));
        let b = acl(false, &["192.168.1.0/24"], &[]);
        assert!(b.is_external_allowed(Ipv4Addr::new(192, 168, 1, 5)));
    }

    #[test]
    fn deny_overrides_allow() {
        let a = acl(true, &["8.8.8.0/24"], &["8.8.8.8/32"]);
        assert!(!a.is_external_allowed(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(a.is_external_allowed(Ipv4Addr::new(8, 8, 8, 9)));
    }

    #[test]
    fn virtual_subnet_denied() {
        let a = acl(true, &[], &[]);
        assert!(!a.is_external_allowed(Ipv4Addr::new(10, 100, 0, 50)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(10, 100, 0, 1)));
    }
}
