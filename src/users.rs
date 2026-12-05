//! `users.toml` loading and validation (AGENTS.md §7.2).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::auth::{parse_nt_hash, validate_username};
use crate::config::ResolvedConfig;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub nt_hash: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub ip: Option<String>,
}

/// Debug that never exposes the NT hash (password-equivalent material).
impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User")
            .field("nt_hash", &"<redacted>")
            .field("enabled", &self.enabled)
            .field("ip", &self.ip)
            .finish()
    }
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct UsersFile {
    #[serde(default)]
    pub users: BTreeMap<String, User>,
}

impl UsersFile {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read users {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|_| format!("invalid users {}: parse error", path.display()))
    }

    /// Validate names, hashes, and fixed-IP consistency against the config.
    pub fn validate(&self, cfg: &ResolvedConfig) -> Result<(), String> {
        let mut used_ips: BTreeMap<Ipv4Addr, String> = BTreeMap::new();
        for (name, user) in &self.users {
            validate_username(name).map_err(|e| format!("user '{name}': {e}"))?;
            parse_nt_hash(&user.nt_hash).map_err(|e| format!("user '{name}': {e}"))?;
            if let Some(ip) = &user.ip {
                let addr: Ipv4Addr = ip
                    .parse()
                    .map_err(|_| format!("user '{name}': invalid fixed ip '{ip}'"))?;
                if addr == cfg.server_ip {
                    return Err(format!("user '{name}': fixed ip equals server_ip"));
                }
                if !same_subnet(addr, cfg.subnet, cfg.subnet_prefix) {
                    return Err(format!("user '{name}': fixed ip not in subnet"));
                }
                // Reject network/broadcast/unspecified/loopback/link-local/multicast
                // using the SAME unicast-host rule as the dynamic pool (AGENTS
                // §6.1): a fixed VPN address must be a unicast host.
                if !crate::config::is_unicast_host(addr) {
                    return Err(format!("user '{name}': fixed ip is not a unicast host"));
                }
                // Also reject the subnet network/broadcast addresses (not covered
                // by is_unicast_host for ordinary subnets).
                let mask = if cfg.subnet_prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - cfg.subnet_prefix)
                };
                let network = u32::from(cfg.subnet) & mask;
                let broadcast = network | !mask;
                let a = u32::from(addr);
                if a == network || a == broadcast {
                    return Err(format!("user '{name}': fixed ip is network/broadcast"));
                }
                // A fixed IP inside the dynamic pool is allowed here; the dynamic
                // allocator must exclude fixed IPs (AGENTS.md §6.1). Not a config error.
                if let Some(prev) = used_ips.get(&addr) {
                    return Err(format!(
                        "user '{name}': duplicate fixed ip {addr} (also used by '{prev}')"
                    ));
                }
                used_ips.insert(addr, name.clone());
            }
        }
        Ok(())
    }
}

fn same_subnet(ip: Ipv4Addr, subnet: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(subnet) & mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolvedConfig;
    use std::path::PathBuf;

    fn cfg() -> ResolvedConfig {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("sstp-users-cfg-{}-{}", std::process::id(), id));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
        std::fs::write(
            &p,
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
"#,
        )
        .unwrap();
        ResolvedConfig::load(&p).unwrap()
    }

    fn users(body: &str) -> UsersFile {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn valid_users() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
enabled = true
ip = "10.100.0.10"
"#,
        );
        assert!(u.validate(&cfg()).is_ok());
    }

    #[test]
    fn bad_hash_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "nothex"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn duplicate_ip_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.10"
[users.bob]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.10"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn invalid_username_rejected() {
        let u = users(
            r#"
[users."bad name"]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn unknown_field_rejected() {
        let u = toml::from_str::<UsersFile>(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
extra = 1
"#,
        );
        assert!(u.is_err());
    }

    #[test]
    fn pathbuf_typecheck() {
        let _ = PathBuf::new();
    }

    #[test]
    fn fixed_ip_in_pool_allowed() {
        // Fixed IPs in the pool are allowed; the allocator excludes them.
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.150"
"#,
        );
        assert!(u.validate(&cfg()).is_ok());
    }

    #[test]
    fn toml_error_does_not_leak_secret() {
        let dir = std::env::temp_dir().join(format!("sstp-users-secret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("users.toml");
        // Malformed TOML containing a secret-looking hash.
        std::fs::write(
            &p,
            "[users.alice]\nnt_hash = \"44ebba8d5312b8d611474411f56989ae\"\nbad = \n",
        )
        .unwrap();
        let err = UsersFile::load(&p).unwrap_err();
        assert!(!err.contains("44ebba8d"), "error leaked secret: {err}");
    }

    #[test]
    fn fixed_ip_network_rejected() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.0"
"#,
        );
        assert!(u.validate(&cfg()).is_err());
    }

    #[test]
    fn debug_redacts_nt_hash() {
        let u = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        let dbg = format!("{:?}", u);
        assert!(!dbg.contains("44ebba8d"));
        assert!(dbg.contains("redacted"));
    }
}
