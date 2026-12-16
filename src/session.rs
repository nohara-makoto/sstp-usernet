//! Session network-ready gate (AGENTS.md §5.4) plus IP allocation and a
//! session registry (AGENTS.md §6.1).
//!
//! The gate can only be made "ready" from a live [`Reservation`]; the
//! reservation owns an alive flag that the gate checks, so dropping the
//! reservation (any exit path) immediately revokes forwarding. Reservations
//! are RAII and release the IP/session id on drop.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::ResolvedConfig;
use crate::ipam::{Ipam, IpamConfig};
use crate::users::UsersFile;

/// Tracks the independent conditions that must all hold before data flows.
///
/// The `closing` flag is shared across all clones (via `Arc<AtomicBool>`), so
/// calling [`SessionGate::close`] on one clone immediately makes every existing
/// clone report `network_ready() == false`. This lets the server signal a
/// session to stop forwarding without needing exclusive ownership of the gate.
#[derive(Debug, Clone, Default)]
pub struct SessionGate {
    authenticated: bool,
    crypto_binding_verified: bool,
    lcp_opened: bool,
    ipcp_opened: bool,
    unique_ip_reserved: bool,
    closing: Arc<AtomicBool>,
    reservation_alive: Option<Arc<AtomicBool>>,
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
    /// Only reachable crate-internally from a real reservation.
    pub(crate) fn with_unique_ip_reserved(mut self, alive: Arc<AtomicBool>) -> Self {
        self.unique_ip_reserved = true;
        self.reservation_alive = Some(alive);
        self
    }
    /// Share the session's closing flag (set by the server on shutdown). The
    /// same flag is observed by every clone of this gate.
    pub(crate) fn with_closing(mut self, closing: Arc<AtomicBool>) -> Self {
        self.closing = closing;
        self
    }
    /// Mark this session as closing. Shared across clones.
    pub fn close(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    /// A gate with every condition satisfied, for tests that need a ready gate
    /// without a real reservation (the alive flag is held by the gate itself).
    #[cfg(test)]
    pub(crate) fn ready_for_test() -> Self {
        let alive = Arc::new(AtomicBool::new(true));
        SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved(alive)
    }

    /// The single source of truth for whether the data path may be used.
    pub fn network_ready(&self) -> bool {
        let reserved_ok = self
            .reservation_alive
            .as_ref()
            .map(|a| a.load(Ordering::SeqCst))
            .unwrap_or(false);
        self.authenticated
            && self.crypto_binding_verified
            && self.lcp_opened
            && self.ipcp_opened
            && self.unique_ip_reserved
            && reserved_ok
            && !self.closing.load(Ordering::SeqCst)
    }
}

/// Allocates dynamic IPv4 addresses from [start, end], excluding fixed IPs and
/// already-used addresses. Does not expand the whole pool into memory.
pub struct IpAllocator {
    start: u32,
    end: u32,
    fixed: BTreeSet<u32>,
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
        let start = u32::from(cfg.pool_start);
        let end = u32::from(cfg.pool_end);
        if start > end {
            return Err("pool_start > pool_end".into());
        }
        // Shared IPAM validation (P3): the same address plan (subnet/server/
        // pool/fixed/reserved) must be consistent. The live SSTP allocation
        // still uses IpAllocator/SessionRegistry; this rejects clear plan
        // errors at startup/check-config without changing valid behavior.
        let ipam_fixed: Vec<(String, Ipv4Addr)> = users
            .users
            .iter()
            .filter_map(|(name, u)| {
                u.ip.as_ref()
                    .and_then(|s| s.parse::<Ipv4Addr>().ok())
                    .map(|ip| (name.clone(), ip))
            })
            .collect();
        let ipam_cfg = IpamConfig {
            subnet: cfg.subnet,
            prefix: cfg.subnet_prefix,
            server_ip: cfg.server_ip,
            broker_ip: None,
            pool_start: cfg.pool_start,
            pool_end: cfg.pool_end,
            reserved_extra: Vec::new(),
            max_sessions: cfg.raw.server.max_clients,
        };
        Ipam::new(ipam_cfg, &ipam_fixed).map_err(|e| format!("IPAM validation: {e}"))?;
        Ok(Self { start, end, fixed })
    }

    /// First free dynamic address not fixed and not in `used`.
    pub fn allocate_dynamic(&self, used: &BTreeSet<u32>) -> Option<Ipv4Addr> {
        let mut cur = self.start;
        loop {
            if cur > self.end {
                return None;
            }
            if !self.fixed.contains(&cur) && !used.contains(&cur) {
                return Some(Ipv4Addr::from(cur));
            }
            cur = cur.checked_add(1)?;
        }
    }
}

/// A live reservation. Dropping releases the IP and session id and revokes the
/// gate's forwarding permission.
pub struct Reservation {
    registry: Arc<SessionRegistry>,
    id: u64,
    alive: Arc<AtomicBool>,
    pub username: String,
    pub ip: Ipv4Addr,
}

impl Reservation {
    pub fn session_id(&self) -> u64 {
        self.id
    }
    pub(crate) fn alive_flag(&self) -> Arc<AtomicBool> {
        self.alive.clone()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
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

    /// Reserve an IP for `username` (fixed or first free dynamic). Errors on
    /// duplicate user, duplicate IP, or exhausted pool.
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
            alive: Arc::new(AtomicBool::new(true)),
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

    fn cfg(pool_end: &str) -> ResolvedConfig {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-alloc-{}-{}", std::process::id(), id));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("config.toml");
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
pool_end = "{pool_end}"
"#
            ),
        )
        .unwrap();
        ResolvedConfig::load(&p).unwrap()
    }

    fn users(body: &str) -> UsersFile {
        toml::from_str(body).unwrap()
    }

    #[test]
    fn distinct_users_get_distinct_ips() {
        let cfg = cfg("10.100.0.102");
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
        let cfg = cfg("10.100.0.102");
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
        let cfg = cfg("10.100.0.102");
        let users = users(
            r#"
[users.carol]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.100"
"#,
        );
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        assert_eq!(
            alloc.allocate_dynamic(&BTreeSet::new()),
            Some(Ipv4Addr::new(10, 100, 0, 101))
        );
    }

    #[test]
    fn pool_exhaustion_rejected() {
        let cfg = cfg("10.100.0.102");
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
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let a = reg.reserve("u1", None, &alloc).unwrap();
        let ip = a.ip;
        drop(a);
        let b = reg.reserve("u2", None, &alloc).unwrap();
        assert_eq!(b.ip, ip);
    }

    #[test]
    fn gate_requires_live_reservation() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let res = reg.reserve("u1", None, &alloc).unwrap();
        let gate = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved(res.alive_flag());
        assert!(gate.network_ready());
        drop(res); // reservation revoked
        assert!(!gate.network_ready());
    }

    #[test]
    fn gate_close_propagates_to_clones() {
        // R07b2: closing is shared across clones.
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        let reg = SessionRegistry::new();
        let res = reg.reserve("u1", None, &alloc).unwrap();
        let gate = SessionGate::new()
            .with_authenticated()
            .with_crypto_binding_verified()
            .with_lcp_opened()
            .with_ipcp_opened()
            .with_unique_ip_reserved(res.alive_flag());
        let mut clone = gate.clone();
        assert!(gate.network_ready());
        clone.close(); // close via one clone
        assert!(!gate.network_ready(), "close must affect the original");
        assert!(!clone.network_ready());
        drop(res);
    }

    #[test]
    fn concurrent_reserve_no_conflict() {
        use std::sync::Arc as A;
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = A::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new();
        let mut hs = Vec::new();
        for i in 0..3 {
            let reg = reg.clone();
            let alloc = alloc.clone();
            hs.push(std::thread::spawn(move || {
                reg.reserve(&format!("u{i}"), None, &alloc).unwrap()
            }));
        }
        let reservations: Vec<Reservation> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        let ips: BTreeSet<Ipv4Addr> = reservations.iter().map(|r| r.ip).collect();
        assert_eq!(ips.len(), 3); // all distinct, no conflict (reservations alive)
    }

    #[test]
    fn large_pool_does_not_expand() {
        // A /8-sized pool (~16M addresses) must not allocate per-address memory.
        use std::sync::atomic::{AtomicU64, Ordering};
        static M: AtomicU64 = AtomicU64::new(0);
        let id = M.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sstp-bigpool-{}-{}", std::process::id(), id));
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
subnet = "10.0.0.0/8"
server_ip = "10.0.0.1"
pool_start = "10.0.0.100"
pool_end = "10.255.255.254"
"#,
        )
        .unwrap();
        let cfg = ResolvedConfig::load(&p).unwrap();
        let users = users("");
        let alloc = IpAllocator::new(&cfg, &users).unwrap();
        assert_eq!(
            alloc.allocate_dynamic(&BTreeSet::new()),
            Some(Ipv4Addr::new(10, 0, 0, 100))
        );
    }

    #[test]
    fn ipam_validation_rejects_fixed_server_ip() {
        let cfg = cfg("10.100.0.102");
        let users = users(
            r#"
[users.alice]
nt_hash = "00112233445566778899aabbccddeeff"
enabled = true
ip = "10.100.0.1"
"#,
        );
        assert!(IpAllocator::new(&cfg, &users).is_err());
    }

    #[test]
    fn ipam_validation_accepts_valid_plan() {
        let cfg = cfg("10.100.0.102");
        let users = users(
            r#"
[users.alice]
nt_hash = "00112233445566778899aabbccddeeff"
enabled = true
ip = "10.100.0.101"
"#,
        );
        assert!(IpAllocator::new(&cfg, &users).is_ok());
    }
}
