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
        // 1. Always-denied special destinations (never overridable by allow_cidrs).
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
        // Hard IANA special-purpose ranges (TEST-NET, benchmarking, reserved,
        // 0.0.0.0/8, 192.0.0.0/24, 6to4 relay): never relayed, even if an
        // allow_cidr would otherwise match.
        if in_any_octet_range(dst, NEVER_RELAY_RANGES) {
            return false;
        }
        // 2. deny_cidrs take precedence over any allow.
        if self.deny_cidrs.iter().any(|(n, m)| in_net(d, *n, *m)) {
            return false;
        }
        // 3. Explicit allow_cidrs (this is how private/CGNAT LANs are enabled).
        if self.allow_cidrs.iter().any(|(n, m)| in_net(d, *n, *m)) {
            return true;
        }
        // 4. allow_public: only genuine global unicast (excludes private/CGNAT).
        if self.allow_public && is_global_unicast(dst) {
            return true;
        }
        false
    }

    /// Whether an explicitly configured `deny_cidr` blocks the virtual-gateway
    /// relay. Only the EXPLICIT deny list is consulted: the implicit special-
    /// address bans (loopback etc.) do NOT apply to the limited gateway
    /// exception. Both the pre-conversion virtual gateway IP and the post-
    /// conversion 127.0.0.1 are checked, so an explicit deny of either wins.
    pub fn is_gateway_denied(&self, server_ip: Ipv4Addr) -> bool {
        let targets = [u32::from(server_ip), u32::from(Ipv4Addr::LOCALHOST)];
        targets
            .iter()
            .any(|t| self.deny_cidrs.iter().any(|(n, m)| in_net(*t, *n, *m)))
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

/// IANA IPv4 Special-Purpose ranges that are **never** relayed, even when an
/// explicit `allow_cidr` matches. Loopback/link-local/unspecified/broadcast/
/// multicast are handled separately above; private-use and CGNAT are excluded
/// here because they may be enabled explicitly. The corresponding `std`
/// predicates (`is_documentation`, `is_benchmarking`, `is_reserved`) are still
/// unstable, so the ranges are listed explicitly.
const NEVER_RELAY_RANGES: &[([u8; 4], u8)] = &[
    ([0, 0, 0, 0], 8),       // "this host on this network" (RFC 791)
    ([192, 0, 0, 0], 24),    // IETF protocol assignments (RFC 6890)
    ([192, 0, 2, 0], 24),    // TEST-NET-1 (RFC 5737)
    ([192, 88, 99, 0], 24),  // 6to4 relay anycast, deprecated (RFC 3068)
    ([198, 18, 0, 0], 15),   // benchmarking (RFC 2544)
    ([198, 51, 100, 0], 24), // TEST-NET-2 (RFC 5737)
    ([203, 0, 113, 0], 24),  // TEST-NET-3 (RFC 5737)
    ([240, 0, 0, 0], 4),     // reserved, incl. 255.255.255.255 (RFC 1112)
];

/// Private-use (RFC 1918) and shared/CGNAT (RFC 6598) ranges. These are denied
/// by default but may be enabled with an explicit `allow_cidr`.
const PRIVATE_RANGES: &[([u8; 4], u8)] = &[
    ([10, 0, 0, 0], 8),     // private-use (RFC 1918)
    ([172, 16, 0, 0], 12),  // private-use (RFC 1918)
    ([192, 168, 0, 0], 16), // private-use (RFC 1918)
    ([100, 64, 0, 0], 10),  // shared address space / CGNAT (RFC 6598)
];

/// Whether `ip` falls inside `network/prefix` (octets / prefix length).
fn in_octet_range(ip: Ipv4Addr, network: [u8; 4], prefix: u8) -> bool {
    let m = mask_for(prefix);
    (u32::from(ip) & m) == (u32::from(Ipv4Addr::from(network)) & m)
}

fn in_any_octet_range(ip: Ipv4Addr, ranges: &[([u8; 4], u8)]) -> bool {
    ranges
        .iter()
        .any(|(net, prefix)| in_octet_range(ip, *net, *prefix))
}

/// Genuine global unicast: not private-use and not shared/CGNAT. The hard
/// special-purpose ranges are denied earlier via [`NEVER_RELAY_RANGES`].
fn is_global_unicast(ip: Ipv4Addr) -> bool {
    !in_any_octet_range(ip, PRIVATE_RANGES)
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

    #[test]
    fn iana_special_purpose_denied() {
        // With allow_public=true, every IANA special-purpose range must still be
        // denied (they are not global unicast).
        let a = acl(true, &[], &[]);
        let denied = [
            Ipv4Addr::new(0, 0, 0, 1),         // 0.0.0.0/8
            Ipv4Addr::new(10, 1, 2, 3),        // 10.0.0.0/8
            Ipv4Addr::new(100, 64, 0, 1),      // 100.64.0.0/10 (CGNAT)
            Ipv4Addr::new(127, 0, 0, 1),       // 127.0.0.0/8
            Ipv4Addr::new(169, 254, 1, 1),     // 169.254.0.0/16
            Ipv4Addr::new(172, 16, 0, 1),      // 172.16.0.0/12
            Ipv4Addr::new(192, 0, 0, 1),       // 192.0.0.0/24
            Ipv4Addr::new(192, 0, 2, 1),       // TEST-NET-1
            Ipv4Addr::new(192, 88, 99, 1),     // 6to4 relay anycast
            Ipv4Addr::new(192, 168, 1, 1),     // 192.168.0.0/16
            Ipv4Addr::new(198, 18, 0, 1),      // benchmarking 198.18.0.0/15
            Ipv4Addr::new(198, 19, 255, 1),    // benchmarking upper bound
            Ipv4Addr::new(198, 51, 100, 1),    // TEST-NET-2
            Ipv4Addr::new(203, 0, 113, 1),     // TEST-NET-3
            Ipv4Addr::new(224, 0, 0, 1),       // multicast 224.0.0.0/4
            Ipv4Addr::new(240, 0, 0, 1),       // reserved 240.0.0.0/4
            Ipv4Addr::new(255, 255, 255, 255), // limited broadcast
        ];
        for ip in denied {
            assert!(
                !a.is_external_allowed(ip),
                "{ip} must be denied as non-global"
            );
        }
        // A genuine global unicast address is allowed.
        assert!(a.is_external_allowed(Ipv4Addr::new(8, 8, 8, 8)));
        assert!(a.is_external_allowed(Ipv4Addr::new(1, 1, 1, 1)));
    }

    #[test]
    fn special_purpose_still_denied_even_if_allow_cidr_matches() {
        // deny_cidrs is not required: special-purpose ranges are always denied,
        // even if a broad allow_cidr would otherwise match.
        let a = acl(true, &["0.0.0.0/0"], &[]);
        assert!(!a.is_external_allowed(Ipv4Addr::new(192, 0, 2, 1)));
        assert!(!a.is_external_allowed(Ipv4Addr::new(240, 0, 0, 1)));
    }
}
