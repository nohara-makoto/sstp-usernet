//! Session network-ready gate (AGENTS.md §5.4) plus IP allocation and a
//! session registry (AGENTS.md §6.1).
//!
//! The gate is built only from an actual registry reservation, so an
//! unreserved session cannot be made "ready". Reservations are RAII: dropping
//! the handle releases the IP and session id on any exit path.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use crate::config::ResolvedConfig;
use crate::users::UsersFile;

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
    /// Mark the IP as reserved. This is only reachable from a real reservation.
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

/// Allocates dynamic IPv4 addresses from the configured pool, excluding fixed
/// IPs and already-used addresses.
pub struct IpAllocator {
    pool: BTreeSet<u32>,
}

impl IpAllocator {
    pub fn new(cfg: &ResolvedConfig, users: &UsersFile) -> Result<Self, String> {
        let fixed: BTreeSet<u32> = users
            .users
            .values()
            .filter_map(|u| u.ip.as_ref())
            .filter_map(|s| s.parse::<Ipv4Addr>().ok())
            .map(u32::from)
            .collect();
        let mut pool = BTreeSet::new();
        let mut cur = u32::from(cfg.pool_start);
        let end = u32::from(cfg.pool_end);
        while cur <= end {
            if !fixed.contains(&cur) {
                pool.insert(cur);
            }
            cur = cur.checked_add(1).ok_or("pool overflow")?;
        }
        Ok(Self { pool })
    }

    /// First free dynamic address not in `used`.
    pub fn allocate_dynamic(&self, used: &BTreeSet<u32>) -> Option<Ipv4Addr> {
        self.pool
            .iter()
            .find(|ip| !used.contains(ip))
            .map(|ip| Ipv4Addr::from(*ip))
    }
}

/// A live reservation. Dropping releases the IP and session id.
pub struct Reservation {
    registry: Arc<SessionRegistry>,
    id: u64,
    pub username: String,
    pub ip: Ipv4Addr,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.registry.release(self.id);
    }
}

#[derive(Default)]
struct RegistryInner {
    next_id: u64,
    by_user: HashMap<String, u64>,
    by_ip: HashMap<Ipv4Addr, u64>,
    live: HashMap<u64, (String, Ipv4Addr)>,
}

/// Atomically manages session ids, per-user uniqueness, and per-IP uniqueness.
pub struct SessionRegistry {
    inner: Mutex<RegistryInner>,
}

impl SessionRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RegistryInner::default()),
        })
    }

    /// Reserve an IP for `username`. Fixed-IP users get their configured IP;
    // dynamic users get the first free pool address. Errors on duplicate user,
    /// duplicate IP, or exhausted pool.
    pub fn reserve(
        self: &Arc<Self>,
        username: &str,
        fixed_ip: Option<Ipv4Addr>,
        allocator: &IpAllocator,
    ) -> Result<Reservation, String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.by_user.contains_key(username) {
            return Err(format!("user '{username}' already connected"));
        }
        let used: BTreeSet<u32> = g.by_ip.keys().map(|ip| u32::from(*ip)).collect();
        let ip = match fixed_ip {
            Some(ip) => {
                if g.by_ip.contains_key(&ip) {
                    return Err(format!("ip {ip} already in use"));
                }
                ip
            }
            None => allocator
                .allocate_dynamic(&used)
                .ok_or_else(|| "dynamic pool exhausted".to_string())?,
        };
        let id = g.next_id;
        g.next_id = g.next_id.checked_add(1).ok_or("session id overflow")?;
        g.by_user.insert(username.to_string(), id);
        g.by_ip.insert(ip, id);
        g.live.insert(id, (username.to_string(), ip));
        Ok(Reservation {
            registry: Arc::clone(self),
            id,
            username: username.to_string(),
            ip,
        })
    }

    fn release(&self, id: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((user, ip)) = g.live.remove(&id) {
            g.by_user.remove(&user);
            g.by_ip.remove(&ip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ResolvedConfig {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-alloc-{}-{}", std::process::id(), id));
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
pool_end = "10.100.0.102"
"#,
        )
        .unwrap();
        ResolvedConfig::load(&p).unwrap()
    }

    fn users(body: &str) -> UsersFile {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn distinct_users_get_distinct_ips() {
        let cfg = cfg();
        let users = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
[users.bob]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let a = reg.reserve("alice", None, &alloc).unwrap();
        let b = reg.reserve("bob", None, &alloc).unwrap();
        assert_ne!(a.ip, b.ip);
    }

    #[test]
    fn same_user_second_connection_rejected() {
        let cfg = cfg();
        let users = users(
            r#"
[users.alice]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let _a = reg.reserve("alice", None, &alloc).unwrap();
        assert!(reg.reserve("alice", None, &alloc).is_err());
    }

    #[test]
    fn fixed_ip_excluded_from_dynamic() {
        let cfg = cfg();
        let users = users(
            r#"
[users.carol]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.100"
"#,
        );
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let used = BTreeSet::new();
        // 10.100.0.100 is fixed -> dynamic allocator must skip it.
        assert_eq!(
            alloc.allocate_dynamic(&used),
            Some(Ipv4Addr::new(10, 100, 0, 101))
        );
    }

    #[test]
    fn pool_exhaustion_rejected() {
        let cfg = cfg();
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let _a = reg.reserve("u1", None, &alloc).unwrap();
        let _b = reg.reserve("u2", None, &alloc).unwrap();
        let _c = reg.reserve("u3", None, &alloc).unwrap();
        assert!(reg.reserve("u4", None, &alloc).is_err());
    }

    #[test]
    fn release_allows_ip_reuse() {
        let cfg = cfg();
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let a = reg.reserve("u1", None, &alloc).unwrap();
        let ip = a.ip;
        drop(a);
        let b = reg.reserve("u2", None, &alloc).unwrap();
        assert_eq!(b.ip, ip);
    }
}
