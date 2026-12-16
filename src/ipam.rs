//! Shared IPv4 address plan/ownership (P3).
//!
//! This is the common IPAM for SSTP/WSTP/future U3/U4: fixed/dynamic
//! allocation, server/broker/gateway reservations, per-user single session,
//! per-IP ownership with generations, release/reuse, and flow-generation
//! checks. The current SSTP data path still uses `session::SessionRegistry`/
//! `IpAllocator` unchanged (SSTP compatible); this module provides the shared
//! model and validation. Wiring it into the live registry/router is the next
//! integration step; it does not change current data-path behavior yet.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::Mutex;

#[derive(Debug, Clone)]
pub struct IpamConfig {
    pub subnet: Ipv4Addr,
    pub prefix: u8,
    pub server_ip: Ipv4Addr,
    pub broker_ip: Option<Ipv4Addr>,
    pub pool_start: Ipv4Addr,
    pub pool_end: Ipv4Addr,
    pub reserved_extra: Vec<Ipv4Addr>,
    pub max_sessions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    pub ip: Ipv4Addr,
    pub user: String,
    pub generation: u64,
    pub fixed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub sessions: Vec<Allocation>,
    pub reserved: Vec<Ipv4Addr>,
    pub fixed: Vec<(String, Ipv4Addr)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpamError {
    InvalidConfig(String),
    DuplicateUser,
    IpReserved,
    IpOwned,
    OutsidePool,
    FixedMismatch,
    Exhausted,
    LimitReached,
    NoActiveSession,
    StaleGeneration { current: u64, provided: u64 },
    PeerMismatch,
}

impl std::fmt::Display for IpamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IpamError::InvalidConfig(e) => write!(f, "invalid IPAM config: {e}"),
            IpamError::DuplicateUser => write!(f, "user already has an active session"),
            IpamError::IpReserved => write!(f, "address is reserved"),
            IpamError::IpOwned => write!(f, "address is already owned"),
            IpamError::OutsidePool => write!(f, "address is outside the dynamic pool"),
            IpamError::FixedMismatch => write!(f, "fixed address does not belong to the user"),
            IpamError::Exhausted => write!(f, "dynamic pool exhausted"),
            IpamError::LimitReached => write!(f, "max_sessions reached"),
            IpamError::NoActiveSession => write!(f, "no active session for user"),
            IpamError::StaleGeneration { current, provided } => {
                write!(f, "stale generation {provided} (current {current})")
            }
            IpamError::PeerMismatch => write!(f, "peer IP does not match the session IP"),
        }
    }
}

impl std::error::Error for IpamError {}

struct Inner {
    cfg: IpamConfig,
    /// Fixed address -> owning user. Fixed addresses are excluded from dynamic
    /// allocation and only assignable to their owner with `fixed = true`.
    fixed: BTreeMap<Ipv4Addr, String>,
    sessions: BTreeMap<String, Allocation>,
    ip_generation: BTreeMap<Ipv4Addr, u64>,
    next_generation: u64,
    reserved: BTreeSet<u32>,
}

fn in_subnet(ip: Ipv4Addr, cfg: &IpamConfig) -> bool {
    let mask = if cfg.prefix == 0 {
        0
    } else {
        u32::MAX << (32 - cfg.prefix)
    };
    u32::from(ip) & mask == u32::from(cfg.subnet) & mask
}

fn in_pool(ip: Ipv4Addr, cfg: &IpamConfig) -> bool {
    u32::from(ip) >= u32::from(cfg.pool_start) && u32::from(ip) <= u32::from(cfg.pool_end)
}

/// Shared IP address manager. All mutations are serialized by a short-lived
/// mutex; no `.await` is held while the lock is retained.
pub struct Ipam {
    inner: Mutex<Inner>,
}

impl Ipam {
    pub fn new(cfg: IpamConfig, fixed: &[(String, Ipv4Addr)]) -> Result<Self, IpamError> {
        if cfg.prefix > 32 {
            return Err(IpamError::InvalidConfig("prefix > 32".into()));
        }
        if cfg.pool_start > cfg.pool_end {
            return Err(IpamError::InvalidConfig("pool_start > pool_end".into()));
        }
        if !in_subnet(cfg.pool_start, &cfg) || !in_subnet(cfg.pool_end, &cfg) {
            return Err(IpamError::InvalidConfig("pool outside subnet".into()));
        }
        if cfg.max_sessions == 0 {
            return Err(IpamError::InvalidConfig("max_sessions == 0".into()));
        }
        if !in_subnet(cfg.server_ip, &cfg) {
            return Err(IpamError::InvalidConfig("server_ip outside subnet".into()));
        }
        if let Some(broker) = cfg.broker_ip {
            if !in_subnet(broker, &cfg) {
                return Err(IpamError::InvalidConfig("broker_ip outside subnet".into()));
            }
        }
        for r in &cfg.reserved_extra {
            if !in_subnet(*r, &cfg) {
                return Err(IpamError::InvalidConfig(
                    "reserved_extra outside subnet".into(),
                ));
            }
        }

        let mut reserved = BTreeSet::new();
        reserved.insert(u32::from(cfg.server_ip));
        if let Some(broker) = cfg.broker_ip {
            reserved.insert(u32::from(broker));
        }
        for r in &cfg.reserved_extra {
            reserved.insert(u32::from(*r));
        }

        let mut fixed_map = BTreeMap::new();
        for (user, ip) in fixed {
            if !in_subnet(*ip, &cfg) {
                return Err(IpamError::InvalidConfig(
                    "fixed address outside subnet".into(),
                ));
            }
            if reserved.contains(&u32::from(*ip)) {
                return Err(IpamError::InvalidConfig(
                    "fixed address overlaps reserved".into(),
                ));
            }
            if fixed_map.insert(*ip, user.clone()).is_some() {
                return Err(IpamError::InvalidConfig("duplicate fixed address".into()));
            }
        }

        Ok(Self {
            inner: Mutex::new(Inner {
                cfg,
                fixed: fixed_map,
                sessions: BTreeMap::new(),
                ip_generation: BTreeMap::new(),
                next_generation: 1,
                reserved,
            }),
        })
    }

    /// Allocate an address. `fixed = true` requires the user's own fixed address
    /// as `preferred`; dynamic allocation excludes fixed/reserved addresses and
    /// may use a preferred free pool address.
    pub fn allocate(
        &self,
        user: &str,
        preferred: Option<Ipv4Addr>,
        fixed: bool,
    ) -> Result<Allocation, IpamError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.sessions.contains_key(user) {
            return Err(IpamError::DuplicateUser);
        }
        if g.sessions.len() >= g.cfg.max_sessions {
            return Err(IpamError::LimitReached);
        }

        let (ip, is_fixed) = if fixed {
            let want = preferred.ok_or(IpamError::FixedMismatch)?;
            let owner = g.fixed.get(&want).ok_or(IpamError::FixedMismatch)?;
            if owner != user {
                return Err(IpamError::FixedMismatch);
            }
            if g.reserved.contains(&u32::from(want)) {
                return Err(IpamError::IpReserved);
            }
            if g.ip_generation.contains_key(&want) {
                return Err(IpamError::IpOwned);
            }
            (want, true)
        } else {
            let ip = match preferred {
                Some(p) => {
                    if g.reserved.contains(&u32::from(p)) {
                        return Err(IpamError::IpReserved);
                    }
                    if g.fixed.contains_key(&p) {
                        return Err(IpamError::FixedMismatch);
                    }
                    if g.ip_generation.contains_key(&p) {
                        return Err(IpamError::IpOwned);
                    }
                    if !in_pool(p, &g.cfg) {
                        return Err(IpamError::OutsidePool);
                    }
                    p
                }
                None => {
                    let mut cur: u32 = u32::from(g.cfg.pool_start);
                    let end = u32::from(g.cfg.pool_end);
                    let mut found = None;
                    while cur <= end {
                        let ip = Ipv4Addr::from(cur);
                        if !g.reserved.contains(&cur)
                            && !g.fixed.contains_key(&ip)
                            && !g.ip_generation.contains_key(&ip)
                        {
                            found = Some(ip);
                            break;
                        }
                        cur = cur.checked_add(1).ok_or(IpamError::Exhausted)?;
                    }
                    found.ok_or(IpamError::Exhausted)?
                }
            };
            (ip, false)
        };

        let generation = g.next_generation;
        g.next_generation = g
            .next_generation
            .checked_add(1)
            .ok_or(IpamError::Exhausted)?;
        let allocation = Allocation {
            ip,
            user: user.to_string(),
            generation,
            fixed: is_fixed,
        };
        g.sessions.insert(user.to_string(), allocation.clone());
        g.ip_generation.insert(ip, generation);
        Ok(allocation)
    }

    /// Release a session and free its IP for a future generation.
    pub fn release(&self, user: &str) -> Result<Allocation, IpamError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let allocation = g.sessions.remove(user).ok_or(IpamError::NoActiveSession)?;
        g.ip_generation.remove(&allocation.ip);
        Ok(allocation)
    }

    pub fn generation(&self, user: &str) -> Option<u64> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.sessions.get(user).map(|a| a.generation)
    }

    pub fn is_reserved(&self, ip: Ipv4Addr) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.reserved.contains(&u32::from(ip))
    }

    /// Check that a flow still belongs to the current session generation and
    /// (optionally) peer address. Used by U3/U4 ingress/egress dispatch; the
    /// SSTP router keeps its sid/IP ownership checks.
    pub fn deliver_if_current(
        &self,
        user: &str,
        flow_generation: u64,
        peer_ip: Option<Ipv4Addr>,
    ) -> Result<(), IpamError> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let allocation = g.sessions.get(user).ok_or(IpamError::NoActiveSession)?;
        if allocation.generation != flow_generation {
            return Err(IpamError::StaleGeneration {
                current: allocation.generation,
                provided: flow_generation,
            });
        }
        if let Some(peer) = peer_ip {
            if peer != allocation.ip {
                return Err(IpamError::PeerMismatch);
            }
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Snapshot {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Snapshot {
            sessions: g.sessions.values().cloned().collect(),
            reserved: g.reserved.iter().map(|u| Ipv4Addr::from(*u)).collect(),
            fixed: g
                .fixed
                .iter()
                .map(|(ip, user)| (user.clone(), *ip))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn cfg(pool_start: &str, pool_end: &str, max_sessions: usize) -> IpamConfig {
        IpamConfig {
            subnet: Ipv4Addr::new(10, 100, 0, 0),
            prefix: 24,
            server_ip: Ipv4Addr::new(10, 100, 0, 1),
            broker_ip: Some(Ipv4Addr::new(10, 100, 0, 2)),
            pool_start: pool_start.parse().unwrap(),
            pool_end: pool_end.parse().unwrap(),
            reserved_extra: Vec::new(),
            max_sessions,
        }
    }

    fn ipam(pool_start: &str, pool_end: &str, max_sessions: usize, fixed: &[(&str, &str)]) -> Ipam {
        let fixed: Vec<(String, Ipv4Addr)> = fixed
            .iter()
            .map(|(u, ip)| (u.to_string(), ip.parse().unwrap()))
            .collect();
        Ipam::new(cfg(pool_start, pool_end, max_sessions), &fixed).unwrap()
    }

    #[test]
    fn fixed_and_dynamic_allocation_excludes_fixed() {
        let ipam = ipam(
            "10.100.0.100",
            "10.100.0.199",
            16,
            &[("alice", "10.100.0.101")],
        );
        let a = ipam
            .allocate("alice", Some("10.100.0.101".parse().unwrap()), true)
            .unwrap();
        assert!(a.fixed);
        assert_eq!(a.ip, "10.100.0.101".parse::<Ipv4Addr>().unwrap());

        let b = ipam.allocate("bob", None, false).unwrap();
        assert_eq!(b.ip, "10.100.0.100".parse::<Ipv4Addr>().unwrap());
        assert_ne!(b.ip, "10.100.0.101".parse::<Ipv4Addr>().unwrap());

        // Dynamic allocation must not take a fixed address.
        assert!(matches!(
            ipam.allocate("carol", Some("10.100.0.101".parse().unwrap()), false),
            Err(IpamError::FixedMismatch)
        ));
        // Fixed allocation must be owned by the requesting user.
        assert!(matches!(
            ipam.allocate("carol", Some("10.100.0.101".parse().unwrap()), true),
            Err(IpamError::FixedMismatch)
        ));
    }

    #[test]
    fn duplicate_active_user_rejected() {
        let ipam = ipam("10.100.0.100", "10.100.0.199", 16, &[]);
        ipam.allocate("alice", None, false).unwrap();
        assert!(matches!(
            ipam.allocate("alice", None, false),
            Err(IpamError::DuplicateUser)
        ));
    }

    #[test]
    fn reuse_has_new_generation_and_old_flow_rejected() {
        let ipam = ipam("10.100.0.100", "10.100.0.199", 16, &[]);
        let a = ipam.allocate("alice", None, false).unwrap();
        let old_gen = a.generation;
        ipam.release("alice").unwrap();

        let b = ipam.allocate("alice", None, false).unwrap();
        assert_eq!(b.ip, a.ip, "IP may be reused");
        assert_ne!(b.generation, old_gen, "reuse must get a new generation");

        assert!(matches!(
            ipam.deliver_if_current("alice", old_gen, Some(a.ip)),
            Err(IpamError::StaleGeneration { .. })
        ));
        assert!(ipam
            .deliver_if_current("alice", b.generation, Some(b.ip))
            .is_ok());
        assert!(matches!(
            ipam.deliver_if_current("alice", b.generation, Some("10.100.0.102".parse().unwrap())),
            Err(IpamError::PeerMismatch)
        ));
    }

    #[test]
    fn server_and_broker_are_reserved() {
        let ipam = ipam("10.100.0.1", "10.100.0.199", 16, &[]);
        assert!(ipam.is_reserved("10.100.0.1".parse().unwrap()));
        assert!(ipam.is_reserved("10.100.0.2".parse().unwrap()));
        assert!(matches!(
            ipam.allocate("alice", Some("10.100.0.1".parse().unwrap()), false),
            Err(IpamError::IpReserved)
        ));
        assert!(matches!(
            ipam.allocate("alice", Some("10.100.0.2".parse().unwrap()), false),
            Err(IpamError::IpReserved)
        ));
        assert!(matches!(
            ipam.allocate("alice", Some("10.100.0.1".parse().unwrap()), true),
            Err(IpamError::FixedMismatch)
        ));

        let d = ipam.allocate("dave", None, false).unwrap();
        assert_ne!(d.ip, "10.100.0.1".parse::<Ipv4Addr>().unwrap());
        assert_ne!(d.ip, "10.100.0.2".parse::<Ipv4Addr>().unwrap());
    }

    #[test]
    fn pool_exhaustion() {
        let ipam = ipam("10.100.0.100", "10.100.0.101", 10, &[]);
        ipam.allocate("a", None, false).unwrap();
        ipam.allocate("b", None, false).unwrap();
        assert!(matches!(
            ipam.allocate("c", None, false),
            Err(IpamError::Exhausted)
        ));
    }

    #[test]
    fn max_sessions_limit() {
        let ipam = ipam("10.100.0.100", "10.100.0.199", 2, &[]);
        ipam.allocate("a", None, false).unwrap();
        ipam.allocate("b", None, false).unwrap();
        assert!(matches!(
            ipam.allocate("c", None, false),
            Err(IpamError::LimitReached)
        ));
    }

    #[test]
    fn release_frees_ip_for_new_generation() {
        let ipam = ipam("10.100.0.100", "10.100.0.199", 16, &[]);
        let a = ipam.allocate("alice", None, false).unwrap();
        ipam.release("alice").unwrap();
        let b = ipam.allocate("bob", None, false).unwrap();
        assert_eq!(b.ip, a.ip);
        assert_ne!(b.generation, a.generation);
    }

    #[test]
    fn reserved_extra_excludes_dynamic_and_rejects_fixed_collision() {
        let mut c = cfg("10.100.0.100", "10.100.0.199", 16);
        c.reserved_extra = vec!["10.100.0.150".parse().unwrap()];
        let ipam = Ipam::new(c, &[]).unwrap();
        // reserved_extra is reserved: dynamic preferred on it is rejected
        assert!(matches!(
            ipam.allocate("alice", Some("10.100.0.150".parse().unwrap()), false),
            Err(IpamError::IpReserved)
        ));
        // a normal dynamic allocation is not the reserved extra
        let d = ipam.allocate("bob", None, false).unwrap();
        assert_ne!(d.ip, "10.100.0.150".parse::<Ipv4Addr>().unwrap());
        // a fixed address equal to reserved_extra is rejected at construction
        let mut c2 = cfg("10.100.0.100", "10.100.0.199", 16);
        c2.reserved_extra = vec!["10.100.0.150".parse().unwrap()];
        assert!(Ipam::new(
            c2,
            &[("carol".to_string(), "10.100.0.150".parse().unwrap())]
        )
        .is_err());
    }

    #[test]
    fn invalid_configs_rejected() {
        let bad_pool = cfg("10.100.0.200", "10.100.0.100", 8);
        assert!(Ipam::new(bad_pool, &[]).is_err());

        let mut bad_server = cfg("10.100.0.100", "10.100.0.199", 8);
        bad_server.server_ip = Ipv4Addr::new(10, 100, 1, 1);
        assert!(Ipam::new(bad_server, &[]).is_err());

        let mut bad_broker = cfg("10.100.0.100", "10.100.0.199", 8);
        bad_broker.broker_ip = Some(Ipv4Addr::new(10, 100, 1, 2));
        assert!(Ipam::new(bad_broker, &[]).is_err());

        let duplicate_fixed = vec![
            ("alice".to_string(), "10.100.0.101".parse().unwrap()),
            ("bob".to_string(), "10.100.0.101".parse().unwrap()),
        ];
        assert!(Ipam::new(cfg("10.100.0.100", "10.100.0.199", 8), &duplicate_fixed).is_err());

        let reserved_fixed = vec![("alice".to_string(), "10.100.0.1".parse().unwrap())];
        assert!(Ipam::new(cfg("10.100.0.100", "10.100.0.199", 8), &reserved_fixed).is_err());

        let outside_fixed = vec![("alice".to_string(), "10.100.1.10".parse().unwrap())];
        assert!(Ipam::new(cfg("10.100.0.100", "10.100.0.199", 8), &outside_fixed).is_err());
    }

    #[test]
    fn concurrent_allocations_are_distinct_and_per_user_single() {
        let pool = Arc::new(ipam("10.100.0.100", "10.100.0.199", 64, &[]));
        let mut handles = Vec::new();
        for i in 0..8 {
            let ipam = pool.clone();
            handles.push(thread::spawn(move || {
                ipam.allocate(&format!("u{i}"), None, false).map(|a| a.ip)
            }));
        }
        let mut ips = Vec::new();
        for h in handles {
            ips.push(h.join().unwrap().unwrap());
        }
        let unique: BTreeSet<Ipv4Addr> = ips.iter().copied().collect();
        assert_eq!(unique.len(), 8);

        let same_user = Arc::new(ipam("10.100.0.100", "10.100.0.199", 8, &[]));
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let ipam = same_user.clone();
            let barrier = barrier.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                ipam.allocate("race", None, false).map(|a| a.ip)
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let oks = results.iter().filter(|r| r.is_ok()).count();
        let duplicates = results
            .iter()
            .filter(|r| matches!(r, Err(IpamError::DuplicateUser)))
            .count();
        assert_eq!(oks, 1);
        assert_eq!(duplicates, 1);
    }
}
