//! Session network-ready gate (AGENTS.md §5.4) plus IP allocation and a
//! session registry (AGENTS.md §6.1).
//!
//! The gate can only be made "ready" from a live [`Reservation`]; the
//! reservation owns an alive flag that the gate checks, so dropping the
//! reservation (any exit path) immediately revokes forwarding. Reservations
//! are RAII and release the IP/session id on drop.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::ResolvedConfig;
use crate::ipam::{Allocation, Ipam, IpamConfig, IpamError};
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
    /// Identity of the reservation this gate was built for, when it was built
    /// through `for_reservation`/`with_reservation_identity`. The managed
    /// active-TCP endpoint refuses to register a gate that is not tied to the
    /// exact reservation it is given (same id, generation and alive flag), so
    /// an arbitrary sid/IP cannot be paired with another session's gate.
    reservation_id: Option<u64>,
    reservation_generation: Option<u64>,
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

    /// Bind this gate to one specific live reservation (id, generation and the
    /// same alive-flag allocation). The managed active-TCP endpoint refuses to
    /// register a gate that is not tied to the reservation it is given.
    pub(crate) fn with_reservation_identity(mut self, id: u64, generation: u64) -> Self {
        self.reservation_id = Some(id);
        self.reservation_generation = Some(generation);
        self
    }

    /// True only when this gate was built for exactly this reservation: same
    /// session id, same generation and the same alive-flag allocation. The
    /// managed endpoint calls this before registering, so a gate cannot be
    /// swapped between reservations.
    pub(crate) fn tied_to_reservation(&self, reservation: &Reservation) -> bool {
        let identity = reservation.identity();
        self.reservation_id == Some(identity.session_id())
            && self.reservation_generation == Some(identity.generation())
            && self
                .reservation_alive
                .as_ref()
                .is_some_and(|alive| Arc::ptr_eq(alive, &identity.alive_flag()))
    }

    /// Build a legitimate session gate for `reservation` from PPP conditions
    /// supplied by the caller. This helper is used by in-crate fixtures/tests
    /// only (for example the active-TCP bridge fixture). The real SSTP path
    /// builds its gate after authentication/Crypto Binding/LCP/IPCP from the
    /// live reservation and binds the reservation identity directly; it does
    /// not call this helper with booleans.
    ///
    /// The gate is bound to the reservation, so it cannot be paired with a
    /// different sid/IP.
    #[allow(dead_code)]
    pub(crate) fn for_reservation(
        reservation: &Reservation,
        authenticated: bool,
        crypto_binding_verified: bool,
        lcp_opened: bool,
        ipcp_opened: bool,
    ) -> Self {
        let mut gate = SessionGate::new()
            .with_unique_ip_reserved(reservation.alive_flag())
            .with_reservation_identity(reservation.session_id(), reservation.generation());
        if authenticated {
            gate = gate.with_authenticated();
        }
        if crypto_binding_verified {
            gate = gate.with_crypto_binding_verified();
        }
        if lcp_opened {
            gate = gate.with_lcp_opened();
        }
        if ipcp_opened {
            gate = gate.with_ipcp_opened();
        }
        gate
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

/// Shared IPAM-backed allocator (P3). Fixed/dynamic allocation, reservations,
/// generations and release/reuse live in `crate::ipam`; this wrapper keeps the
/// SSTP call sites on the existing `IpAllocator` name and validates the full
/// address plan (subnet/server/pool/fixed/reserved) at startup.
pub struct IpAllocator {
    ipam: Arc<Ipam>,
}

impl IpAllocator {
    pub fn new(cfg: &ResolvedConfig, users: &UsersFile) -> Result<Self, String> {
        let fixed: Vec<(String, Ipv4Addr)> = users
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
        let ipam = Ipam::new(ipam_cfg, &fixed).map_err(|e| format!("IPAM validation: {e}"))?;
        Ok(Self {
            ipam: Arc::new(ipam),
        })
    }

    /// Shared IPAM handle. Sessions and flow checks use this same allocation
    /// state (fixed/dynamic reservations, generations, release/reuse).
    pub fn ipam(&self) -> Arc<Ipam> {
        Arc::clone(&self.ipam)
    }

    /// Allocate for `user`; `fixed = true` requires the user's own fixed address
    /// as `preferred`, dynamic allocation excludes fixed/reserved/owned addresses.
    pub fn allocate(
        &self,
        user: &str,
        preferred: Option<Ipv4Addr>,
        fixed: bool,
    ) -> Result<Allocation, IpamError> {
        self.ipam.allocate(user, preferred, fixed)
    }
}

/// Immutable identity of a live reservation, captured once at issuance.
///
/// The owner/IP/generation come from the shared IPAM allocation and the same
/// value is stored in the registry's live map, so the registry and IPAM are the
/// single authority for ownership, address, generation and lifetime. The
/// [`Reservation`] exposes this identity read-only and has no mutable public
/// field that can rewrite it after issuance. `alive` is shared with the
/// reservation and cleared by `Drop`/release.
#[derive(Debug, Clone)]
pub struct ReservationIdentity {
    session_id: u64,
    generation: u64,
    owner: String,
    ip: Ipv4Addr,
    alive: Arc<AtomicBool>,
}

impl ReservationIdentity {
    pub fn session_id(&self) -> u64 {
        self.session_id
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn ip(&self) -> Ipv4Addr {
        self.ip
    }
    pub(crate) fn alive_flag(&self) -> Arc<AtomicBool> {
        self.alive.clone()
    }
}

impl PartialEq for ReservationIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.generation == other.generation
            && self.owner == other.owner
            && self.ip == other.ip
            && Arc::ptr_eq(&self.alive, &other.alive)
    }
}
impl Eq for ReservationIdentity {}

/// A live reservation. Dropping releases the IP and session id and revokes the
/// gate's forwarding permission. The immutable identity is the ownership
/// contract; the registry live map and IPAM remain authoritative.
pub struct Reservation {
    registry: Arc<SessionRegistry>,
    identity: ReservationIdentity,
}

impl Reservation {
    pub fn session_id(&self) -> u64 {
        self.identity.session_id
    }
    /// The authenticated/issued account name. Read-only view of the identity
    /// captured at issuance (not a mutable handle).
    pub fn username(&self) -> &str {
        &self.identity.owner
    }
    /// The virtual IPv4 owned by this reservation at issuance.
    pub fn ip(&self) -> Ipv4Addr {
        self.identity.ip
    }
    /// The IPAM generation captured at issuance. A reused address gets a new
    /// generation; stale flows carrying the old generation must not be delivered.
    pub fn generation(&self) -> u64 {
        self.identity.generation
    }
    /// Immutable identity captured from the registry/IPAM at issuance.
    pub fn identity(&self) -> ReservationIdentity {
        self.identity.clone()
    }
    pub(crate) fn alive_flag(&self) -> Arc<AtomicBool> {
        self.identity.alive_flag()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.identity.alive.store(false, Ordering::SeqCst);
        self.registry.release(self.identity.session_id);
    }
}

#[derive(Default)]
struct RegistryInner {
    next_id: u64,
    live: HashMap<u64, ReservationIdentity>,
}

/// Atomically manages session ids and the live session→IP mapping. IP
/// ownership/fixed/dynamic reservations and generations live in the shared
/// `Ipam` (P3); this registry keeps the id→(user,IP) handle used for teardown.
pub struct SessionRegistry {
    inner: Mutex<RegistryInner>,
    allocator: Arc<IpAllocator>,
}

impl SessionRegistry {
    pub fn new(allocator: Arc<IpAllocator>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RegistryInner::default()),
            allocator,
        })
    }

    /// Reserve an IP for `username` (fixed or first free dynamic). The shared
    /// IPAM is the single source of ownership/uniqueness/generation. Errors on
    /// duplicate user, duplicate IP, fixed mismatch, or exhausted pool.
    pub fn reserve(
        self: &Arc<Self>,
        username: &str,
        fixed_ip: Option<Ipv4Addr>,
    ) -> Result<Reservation, String> {
        let allocation = self
            .allocator
            .allocate(username, fixed_ip, fixed_ip.is_some())
            .map_err(|e| e.to_string())?;
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Ipam already rejects duplicate users, but install the id mapping under
        // the same short lock so a reservation handle is never inconsistent.
        if g.live.values().any(|id| id.owner() == username) {
            return Err(format!("user '{username}' already connected"));
        }
        let id = g.next_id;
        g.next_id = g.next_id.checked_add(1).ok_or("session id overflow")?;
        // The immutable identity is built once here from the IPAM allocation and
        // stored in the registry live map; it is not a copy of mutable fields.
        let identity = ReservationIdentity {
            session_id: id,
            generation: allocation.generation,
            owner: username.to_string(),
            ip: allocation.ip,
            alive: Arc::new(AtomicBool::new(true)),
        };
        g.live.insert(id, identity.clone());
        Ok(Reservation {
            registry: Arc::clone(self),
            identity,
        })
    }

    fn release(&self, id: u64) {
        let removed = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.live.remove(&id)
        };
        if let Some(identity) = removed {
            if let Err(e) = self.allocator.ipam().release(identity.owner()) {
                // Invariant: a live reservation always has an IPAM session. If
                // this ever fails, the IP is leaked rather than handed out
                // twice; log loudly and keep the session unregistered.
                tracing::error!(user = %identity.owner(), error = %e, "IPAM release failed");
            }
        }
    }

    /// The registry's authoritative live identity for `id`, if still live.
    /// This is the read-only view used to bind components; it must agree with
    /// the IPAM allocation's owner/address/generation for that id.
    pub fn live_identity(&self, id: u64) -> Option<ReservationIdentity> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live
            .get(&id)
            .cloned()
    }

    /// Check that a flow still belongs to the current session generation and
    /// (optionally) peer address. Used by future U3/U4 ingress/egress dispatch;
    /// the SSTP router keys delivery by session id and removes stale entries.
    pub fn deliver_if_current(
        &self,
        user: &str,
        flow_generation: u64,
        peer_ip: Option<Ipv4Addr>,
    ) -> Result<(), IpamError> {
        self.allocator
            .ipam()
            .deliver_if_current(user, flow_generation, peer_ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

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
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let a = reg.reserve("alice", None).unwrap();
        let b = reg.reserve("bob", None).unwrap();
        assert_ne!(a.ip(), b.ip());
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
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let _a = reg.reserve("alice", None).unwrap();
        assert!(reg.reserve("alice", None).is_err());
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
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let carol = alloc
            .allocate(
                "carol",
                Some("10.100.0.100".parse::<Ipv4Addr>().unwrap()),
                true,
            )
            .unwrap();
        assert_eq!(carol.ip, "10.100.0.100".parse::<Ipv4Addr>().unwrap());
        let dave = alloc.allocate("dave", None, false).unwrap();
        assert_eq!(dave.ip, "10.100.0.101".parse::<Ipv4Addr>().unwrap());
    }

    #[test]
    fn pool_exhaustion_rejected() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let _a = reg.reserve("u1", None).unwrap();
        let _b = reg.reserve("u2", None).unwrap();
        let _c = reg.reserve("u3", None).unwrap();
        assert!(reg.reserve("u4", None).is_err());
    }

    #[test]
    fn release_allows_ip_reuse() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let a = reg.reserve("u1", None).unwrap();
        let ip = a.ip();
        drop(a);
        let b = reg.reserve("u2", None).unwrap();
        assert_eq!(b.ip(), ip);
    }

    #[test]
    fn reservation_identity_is_registry_and_ipam_authority() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let a = reg.reserve("u1", None).unwrap();
        let sid = a.session_id();
        let identity = a.identity();
        let live = reg.live_identity(sid).expect("live identity");
        assert_eq!(identity, live, "reservation identity must equal registry");
        assert_eq!(identity.owner(), "u1");
        assert_eq!(identity.ip(), a.ip());
        assert_eq!(identity.generation(), a.generation());
        assert!(identity.alive_flag().load(Ordering::SeqCst));
        assert!(reg
            .deliver_if_current("u1", identity.generation(), Some(identity.ip()))
            .is_ok());
    }

    #[test]
    fn reservation_identity_released_on_drop_and_reissue_new_generation() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let a = reg.reserve("u1", None).unwrap();
        let sid = a.session_id();
        let identity = a.identity();
        let ip = identity.ip();
        let gen = identity.generation();
        drop(a);
        assert!(reg.live_identity(sid).is_none(), "registry must release id");
        assert!(
            !identity.alive_flag().load(Ordering::SeqCst),
            "identity must be dead after release"
        );
        let b = reg.reserve("u2", None).unwrap();
        assert_eq!(b.ip(), ip, "IP reuse allowed");
        assert_ne!(b.generation(), gen, "reuse must get a new generation");
    }

    #[test]
    fn reservation_reuse_has_new_generation_and_old_flow_rejected() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let a = reg.reserve("u1", None).unwrap();
        let old_gen = a.generation();
        let ip = a.ip();
        drop(a);
        let b = reg.reserve("u2", None).unwrap();
        assert_eq!(b.ip(), ip, "IP may be reused");
        assert_ne!(b.generation(), old_gen, "reuse must get a new generation");
        assert!(
            reg.deliver_if_current("u2", old_gen, Some(ip)).is_err(),
            "old flow generation must be rejected"
        );
        assert!(reg
            .deliver_if_current("u2", b.generation(), Some(ip))
            .is_ok());
        assert!(matches!(
            reg.deliver_if_current(
                "u2",
                b.generation(),
                Some("10.100.0.103".parse::<Ipv4Addr>().unwrap())
            ),
            Err(IpamError::PeerMismatch)
        ));
    }

    #[test]
    fn fixed_reservation_via_registry_skips_fixed_in_dynamic() {
        let cfg = cfg("10.100.0.102");
        let users = users(
            r#"
[users.carol]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
ip = "10.100.0.100"
[users.bob]
nt_hash = "44ebba8d5312b8d611474411f56989ae"
"#,
        );
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let carol = reg
            .reserve("carol", Some("10.100.0.100".parse::<Ipv4Addr>().unwrap()))
            .unwrap();
        assert_eq!(carol.ip(), "10.100.0.100".parse::<Ipv4Addr>().unwrap());
        let bob = reg.reserve("bob", None).unwrap();
        assert_eq!(bob.ip(), "10.100.0.101".parse::<Ipv4Addr>().unwrap());
        assert!(
            reg.reserve("bob", Some("10.100.0.100".parse::<Ipv4Addr>().unwrap()))
                .is_err(),
            "fixed address belongs to carol"
        );
    }

    #[test]
    fn gate_requires_live_reservation() {
        let cfg = cfg("10.100.0.102");
        let users = users("");
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let res = reg.reserve("u1", None).unwrap();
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
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let res = reg.reserve("u1", None).unwrap();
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
        let reg = SessionRegistry::new(Arc::clone(&alloc));
        let mut hs = Vec::new();
        for i in 0..3 {
            let reg = reg.clone();
            hs.push(std::thread::spawn(move || {
                reg.reserve(&format!("u{i}"), None).unwrap()
            }));
        }
        let reservations: Vec<Reservation> = hs.into_iter().map(|h| h.join().unwrap()).collect();
        let ips: BTreeSet<Ipv4Addr> = reservations.iter().map(|r| r.ip()).collect();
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
        let alloc = Arc::new(IpAllocator::new(&cfg, &users).unwrap());
        let first = alloc.allocate("u1", None, false).unwrap();
        assert_eq!(first.ip, "10.0.0.100".parse::<Ipv4Addr>().unwrap());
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
