//! E1 server side: minimal control protocol over the inner TLS stream.
//!
//! Request:  `0x01 || len_u16_be || addr_bytes || port_u16_be`
//!   where addr is an IP literal or a DNS name (UTF-8).
//! Response: `0x01` = connected (raw relay follows),
//!           `0x02` = denied by egress policy,
//!           `0x03` = resolve/connect failed.
//! After a success byte the stream is a raw bidirectional relay with
//! half-close propagation via `tokio::io::copy_bidirectional`.

use std::collections::HashSet;
use std::fmt::Debug;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

pub const CONTROL_CONNECT: u8 = 0x01;
pub const CONTROL_UDP: u8 = 0x02;
/// Maximum UDP payload carried per frame (datagrams larger than this
/// are dropped, never fragmented or silently truncated).
pub const MAX_UDP_PAYLOAD: usize = 2048;
pub const MAX_UDP_FLOWS: usize = 128;
pub const UDP_FLOW_IDLE: Duration = Duration::from_secs(60);
pub const STATUS_OK: u8 = 0x01;
pub const STATUS_DENIED: u8 = 0x02;
pub const STATUS_FAILED: u8 = 0x03;

/// Egress policy: deny non-global destinations by default; explicitly
/// allowlisted CIDRs (e.g. a private LAN) may override for private ranges.
/// `deny_cidrs` take precedence over every allow, including `allow_public`.
/// Explicit allow-list state for ACL composition.
///
/// Distinguishes three states that a bare `Vec<cidr>` conflated:
/// * `Unset`        — no explicit allow list: this layer imposes no allow
///   restriction (the other layer / `allow_public` governs).
/// * `Explicit(v)`  — an explicit allow set. `v` may be EMPTY, which means the
///   layers explicitly allow NOTHING in common (an intersection produced no
///   target). This must NOT be treated as `Unset` and must NOT be re-expanded
///   by a lower per-user ACL: an upper explicit constraint cannot be widened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowList {
    Unset,
    Explicit(Vec<(Ipv4Addr, u8)>),
}

impl AllowList {
    /// Map an input list (config/CLI) where empty == unset.
    pub fn from_input(v: Vec<(Ipv4Addr, u8)>) -> Self {
        if v.is_empty() {
            AllowList::Unset
        } else {
            AllowList::Explicit(v)
        }
    }
    /// The CIDRs, empty for `Unset`.
    pub fn cidrs(&self) -> &[(Ipv4Addr, u8)] {
        match self {
            AllowList::Unset => &[],
            AllowList::Explicit(v) => v,
        }
    }
    /// Compose two layers: `Unset` = no restriction (other wins);
    /// `Explicit ∩ Explicit` = intersection (possibly `Explicit(empty)` when
    /// disjoint — an explicit "no common allow", NOT `Unset`).
    pub fn intersect(a: &AllowList, b: &AllowList) -> AllowList {
        match (a, b) {
            (AllowList::Unset, x) | (x, AllowList::Unset) => x.clone(),
            (AllowList::Explicit(va), AllowList::Explicit(vb)) => {
                AllowList::Explicit(dedup_cidrs(&intersect_cidr_lists(va, vb)))
            }
        }
    }
    /// Per-user restriction on the base allow: `Unset` base → user is the
    /// effective allow (or `Unset`); `Explicit` base → intersect with user,
    /// never expanding; `Explicit(empty)` base stays `Explicit(empty)` (a lower
    /// user ACL cannot re-expand an upper explicit "nothing allowed").
    pub fn restrict(base: &AllowList, user: &AllowList) -> AllowList {
        match (base, user) {
            (AllowList::Unset, u) => u.clone(),
            (AllowList::Explicit(_), AllowList::Unset) => base.clone(),
            (AllowList::Explicit(bv), AllowList::Explicit(uv)) => {
                AllowList::Explicit(dedup_cidrs(&intersect_cidr_lists(bv, uv)))
            }
        }
    }
}

/// Loopback/link-local/multicast/unspecified/broadcast are always denied.
#[derive(Debug, Clone)]
pub struct EgressPolicy {
    pub allow: AllowList,                // (network, prefix_len) set, or Unset
    pub deny_cidrs: Vec<(Ipv4Addr, u8)>, // (network, prefix_len)
    pub allow_public: bool,
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            // No --allow-cidr: no explicit allow (Unset), not an explicit empty.
            allow: AllowList::Unset,
            deny_cidrs: Vec::new(),
            // Preserve the historical default: global unicast is allowed.
            allow_public: true,
        }
    }
}

impl EgressPolicy {
    pub fn is_allowed(&self, ip: IpAddr) -> bool {
        let v4 = match ip {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => return false, // E1 is IPv4-only
        };
        // Hard-deny ranges that must never be reachable via egress,
        // even if allowlisted. Loopback is denied unless an operator
        // explicitly allowlists it by CIDR below (default: denied).
        if v4.is_link_local() || v4.is_multicast() || v4.is_unspecified() || v4.is_broadcast() {
            return false;
        }
        let bits = u32::from(v4);
        // deny_cidrs take precedence over any allow (including allow_public).
        if self
            .deny_cidrs
            .iter()
            .any(|(net, prefix)| cidr_match(bits, *net, *prefix))
        {
            return false;
        }
        if self
            .allow
            .cidrs()
            .iter()
            .any(|(net, prefix)| cidr_match(bits, *net, *prefix))
        {
            return true;
        }
        // Default (when enabled): only globally routable unicast (IANA
        // special-purpose ranges excluded explicitly; std `is_global` is
        // unstable).
        self.allow_public && is_global_unicast(v4)
    }

    /// Compose two allow layers. An empty allow list means "no explicit
    /// restriction" (not deny-all), preserving defaults. Explicit allow lists
    /// are intersected; deny CIDRs are unioned and win. `allow_public` is
    /// ANDed, so both layers must permit global unicast.
    pub fn intersect_layers(base: &EgressPolicy, restrict: &EgressPolicy) -> EgressPolicy {
        let deny_cidrs = dedup_cidrs(
            &base
                .deny_cidrs
                .iter()
                .chain(restrict.deny_cidrs.iter())
                .copied()
                .collect::<Vec<_>>(),
        );
        Self {
            // Unset (no restriction) composes to the other layer; two Explicit
            // layers intersect to Explicit (possibly Explicit(empty) when
            // disjoint — an explicit "no common allow", NOT Unset).
            allow: AllowList::intersect(&base.allow, &restrict.allow),
            deny_cidrs,
            allow_public: base.allow_public && restrict.allow_public,
        }
    }

    /// Per-user allow is a restriction on the base allow, not an addition:
    /// empty user allow = no restriction (base as-is); non-empty intersects the
    /// base explicit allow (no expansion). `allow_public` is preserved and deny
    /// always wins.
    ///
    /// State distinction (P0): `Unset` base (no explicit allow) → the user's
    /// allow is the effective allow (or `Unset`); `Explicit` base → intersect
    /// with the user (no expansion); `Explicit(empty)` base (upper layers
    /// explicitly allow nothing in common) STAYS `Explicit(empty)` — a lower
    /// user ACL must NOT re-expand an upper explicit constraint. This fixes the
    /// collapse where an empty Vec shared "unset" and "explicit empty", letting
    /// a lower ACL re-expand a permission the upper layers had excluded.
    pub fn restrict_by_user(base: &EgressPolicy, user_allow: &[(Ipv4Addr, u8)]) -> EgressPolicy {
        let user = if user_allow.is_empty() {
            AllowList::Unset
        } else {
            AllowList::Explicit(user_allow.to_vec())
        };
        Self {
            allow: AllowList::restrict(&base.allow, &user),
            deny_cidrs: base.deny_cidrs.clone(),
            allow_public: base.allow_public,
        }
    }
}

fn cidr_match(bits: u32, net: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    bits & mask == u32::from(net) & mask
}

fn cidr_prefix_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

/// Intersection of two CIDR blocks, if non-empty.
fn cidr_intersection(a: (Ipv4Addr, u8), b: (Ipv4Addr, u8)) -> Option<(Ipv4Addr, u8)> {
    let (na, pa) = a;
    let (nb, pb) = b;
    if pa == pb {
        return if na == nb { Some(a) } else { None };
    }
    if pa < pb {
        // a is wider; the intersection is b only when b is inside a.
        return if (u32::from(nb) & cidr_prefix_mask(pa)) == u32::from(na) {
            Some(b)
        } else {
            None
        };
    }
    // a is narrower; the intersection is a only when a is inside b.
    if (u32::from(na) & cidr_prefix_mask(pb)) == u32::from(nb) {
        Some(a)
    } else {
        None
    }
}

fn intersect_cidr_lists(a: &[(Ipv4Addr, u8)], b: &[(Ipv4Addr, u8)]) -> Vec<(Ipv4Addr, u8)> {
    let mut out = Vec::new();
    for &x in a {
        for &y in b {
            if let Some(z) = cidr_intersection(x, y) {
                if !out.contains(&z) {
                    out.push(z);
                }
            }
        }
    }
    out
}

fn dedup_cidrs(list: &[(Ipv4Addr, u8)]) -> Vec<(Ipv4Addr, u8)> {
    let mut out = Vec::new();
    for c in list {
        if !out.contains(c) {
            out.push(*c);
        }
    }
    out
}

/// The virtual gateway (the server's own IP) and the local TCP/UDP ports it
/// exposes. A destination equal to `server_ip` on an allowed port is relayed
/// to 127.0.0.1:<port> on the server instead of being treated as an external
/// destination. Disabled when no ports are configured.
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub server_ip: Ipv4Addr,
    pub tcp_ports: HashSet<u16>,
    pub udp_ports: HashSet<u16>,
    pub enabled: bool,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            server_ip: Ipv4Addr::UNSPECIFIED,
            tcp_ports: HashSet::new(),
            udp_ports: HashSet::new(),
            enabled: false,
        }
    }
}

impl GatewayConfig {
    pub fn new(server_ip: Ipv4Addr, tcp_ports: Vec<u16>, udp_ports: Vec<u16>) -> Self {
        let enabled = !tcp_ports.is_empty() || !udp_ports.is_empty();
        Self {
            server_ip,
            tcp_ports: tcp_ports.into_iter().collect(),
            udp_ports: udp_ports.into_iter().collect(),
            enabled,
        }
    }
}

fn denied_error() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "gateway denied by policy")
}

/// Whether the gateway IP is explicitly allowed and the loopback relay target
/// is not explicitly denied. Mirrors the SSTP side's explicit-deny gateway
/// check: implicit special-address bans do not apply to the local gateway
/// exception, but an explicit deny of the gateway IP or 127.0.0.1 wins.
fn gateway_allowed(policy: &EgressPolicy, ip: Ipv4Addr) -> bool {
    if !policy.is_allowed(IpAddr::V4(ip)) {
        return false;
    }
    !policy
        .deny_cidrs
        .iter()
        .any(|(net, prefix)| cidr_match(u32::from(Ipv4Addr::LOCALHOST), *net, *prefix))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayVerdict {
    Local,
    Denied,
    External,
}

fn classify_gateway(
    ip: Ipv4Addr,
    port: u16,
    allowed_ports: &HashSet<u16>,
    policy: &EgressPolicy,
    gateway: &GatewayConfig,
) -> GatewayVerdict {
    if !gateway.enabled || ip != gateway.server_ip {
        return GatewayVerdict::External;
    }
    if allowed_ports.contains(&port) && gateway_allowed(policy, ip) {
        GatewayVerdict::Local
    } else {
        // The destination is the gateway but is not an allowed local service.
        // Callers must NOT fall back to an external connect.
        GatewayVerdict::Denied
    }
}

/// DNS partition result. A gateway candidate is preferred; a denied gateway
/// forbids fallback to any external candidate (anti-rebinding / no fallback).
#[derive(Debug, Default)]
pub struct DnsPlan {
    pub gateway_candidate: Option<SocketAddr>,
    pub gateway_denied: bool,
    pub external_allowed: Vec<SocketAddr>,
}

pub fn plan_dns_candidates(
    candidates: &[SocketAddr],
    port: u16,
    policy: &EgressPolicy,
    gateway: Option<&GatewayConfig>,
) -> DnsPlan {
    let mut plan = DnsPlan::default();
    for cand in candidates {
        if let Some(gw) = gateway.filter(|g| g.enabled) {
            if let IpAddr::V4(v4) = cand.ip() {
                if v4 == gw.server_ip {
                    match classify_gateway(v4, port, &gw.tcp_ports, policy, gw) {
                        GatewayVerdict::Local => plan.gateway_candidate = Some(*cand),
                        GatewayVerdict::Denied => plan.gateway_denied = true,
                        GatewayVerdict::External => {}
                    }
                    continue;
                }
            }
        }
        if policy.is_allowed(cand.ip()) {
            plan.external_allowed.push(*cand);
        }
    }
    plan
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectChoice {
    LocalGateway,
    External,
    Denied,
}

pub fn choose_connect(plan: &DnsPlan) -> ConnectChoice {
    if plan.gateway_denied {
        // Never fall back to an external address when the gateway is denied.
        return ConnectChoice::Denied;
    }
    if plan.gateway_candidate.is_some() {
        return ConnectChoice::LocalGateway;
    }
    if plan.external_allowed.is_empty() {
        return ConnectChoice::Denied;
    }
    ConnectChoice::External
}

async fn connect_loopback(port: u16, deadline: tokio::time::Instant) -> io::Result<TcpStream> {
    match tokio::time::timeout_at(deadline, TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(io::Error::new(
            e.kind(),
            format!("gateway local connect: {e}"),
        )),
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "gateway local connect timeout",
        )),
    }
}

async fn connect_literal(
    ip: IpAddr,
    port: u16,
    policy: &EgressPolicy,
    gateway: Option<&GatewayConfig>,
    deadline: tokio::time::Instant,
) -> io::Result<TcpStream> {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(_) => return Err(denied_error()),
    };
    if let Some(gw) = gateway.filter(|g| g.enabled) {
        if v4 == gw.server_ip {
            return match classify_gateway(v4, port, &gw.tcp_ports, policy, gw) {
                GatewayVerdict::Local => connect_loopback(port, deadline).await,
                GatewayVerdict::Denied => Err(denied_error()),
                GatewayVerdict::External => unreachable!("gateway IP classified"),
            };
        }
    }
    if !policy.is_allowed(ip) {
        return Err(denied_error());
    }
    match tokio::time::timeout_at(deadline, TcpStream::connect((ip, port))).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(io::Error::new(e.kind(), format!("connect failed: {e}"))),
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "connect timeout")),
    }
}

/// True if `v4` is a globally routable unicast address (not any
/// IANA special-purpose range).
pub fn is_global_unicast(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    !(o[0] == 0
        || o[0] == 10
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64/10
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0/24 (incl. NAT64 etc.)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // documentation
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 6to4 relay (deprecated)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (18..=19).contains(&o[1])) // benchmarking 198.18/15
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // documentation
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // documentation
        || o[0] >= 224) // multicast + reserved + broadcast
}

pub fn encode_connect(addr: &str, port: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 2 + addr.len() + 2);
    out.push(CONTROL_CONNECT);
    out.extend_from_slice(&(addr.len() as u16).to_be_bytes());
    out.extend_from_slice(addr.as_bytes());
    out.extend_from_slice(&port.to_be_bytes());
    out
}

pub async fn read_opcode<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<u8> {
    let mut b = [0u8; 1];
    stream.read_exact(&mut b).await?;
    Ok(b[0])
}

/// Read one CONNECT request from `stream`.
pub async fn read_connect<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_addr_len: usize,
) -> io::Result<(String, u16)> {
    let opcode = read_opcode(stream).await?;
    read_connect_rest(stream, opcode, max_addr_len).await
}

/// CONNECT request body after the opcode byte.
pub async fn read_connect_rest<S: AsyncRead + Unpin>(
    stream: &mut S,
    opcode: u8,
    max_addr_len: usize,
) -> io::Result<(String, u16)> {
    if opcode != CONTROL_CONNECT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad control opcode",
        ));
    }
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await?;
    let head = [opcode, head[0], head[1]];
    let len = u16::from_be_bytes([head[1], head[2]]) as usize;
    if len == 0 || len > max_addr_len {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad addr len"));
    }
    let mut addr_buf = vec![0u8; len];
    stream.read_exact(&mut addr_buf).await?;
    let mut port_buf = [0u8; 2];
    stream.read_exact(&mut port_buf).await?;
    let addr = String::from_utf8(addr_buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "addr not utf8"))?;
    Ok((addr, u16::from_be_bytes(port_buf)))
}

/// Resolve and connect with policy re-check on the resolved address
/// (anti-rebinding: the address actually connected to is the checked one).
/// Without a gateway this preserves the historical behavior.
pub async fn connect_egress(
    addr: &str,
    port: u16,
    policy: &EgressPolicy,
    timeout: Duration,
) -> io::Result<TcpStream> {
    connect_egress_with_gateway(addr, port, policy, None, timeout).await
}

/// Connect with an optional virtual gateway. A destination equal to the
/// gateway on an allowed port is relayed to 127.0.0.1:<port>; a denied
/// gateway returns PermissionDenied and never falls back to an external
/// address (including when DNS also returns external candidates).
pub async fn connect_egress_with_gateway(
    addr: &str,
    port: u16,
    policy: &EgressPolicy,
    gateway: Option<&GatewayConfig>,
    timeout: Duration,
) -> io::Result<TcpStream> {
    // One total deadline covers DNS resolution plus every candidate
    // connect attempt (not per-candidate multiplication).
    let deadline = tokio::time::Instant::now() + timeout;
    if let Ok(ip) = addr.parse::<IpAddr>() {
        return connect_literal(ip, port, policy, gateway, deadline).await;
    }
    let candidates: Vec<SocketAddr> =
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host((addr, port))).await {
            Ok(r) => r?.collect(),
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "dns resolution timeout",
                ));
            }
        };
    let plan = plan_dns_candidates(&candidates, port, policy, gateway);
    match choose_connect(&plan) {
        ConnectChoice::Denied => Err(denied_error()),
        ConnectChoice::LocalGateway => connect_loopback(port, deadline).await,
        ConnectChoice::External => {
            let mut last_err: Option<io::Error> = None;
            for cand in &plan.external_allowed {
                match tokio::time::timeout_at(deadline, TcpStream::connect(cand)).await {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(e)) => {
                        last_err = Some(io::Error::new(e.kind(), format!("connect failed: {e}")));
                    }
                    Err(_) => {
                        last_err = Some(io::Error::new(io::ErrorKind::TimedOut, "connect timeout"));
                        break;
                    }
                }
            }
            Err(last_err
                .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address")))
        }
    }
}

/// Object-safe stream trait for resolver results (R4): combines the
/// AsyncRead/AsyncWrite boundaries with Send without requiring OS TcpStream.
pub trait RelayStream: AsyncRead + AsyncWrite + Send + Debug {}
impl<T> RelayStream for T where T: AsyncRead + AsyncWrite + Send + Debug + 'static {}

/// Boxed generic bidirectional stream returned by an internal resolver.
/// Keeps the resolver trait independent of OS `TcpStream`: internal
/// transports (in-process/router/TUN/UDS/mocks) can implement the same
/// AsyncRead+AsyncWrite boundary. TCP/UDP flow/session semantics stay with
/// the caller/relay.
pub type BoxedStream = Pin<Box<dyn RelayStream>>;

/// Context passed to an internal resolver (R2/R3/R5): authenticated
/// principal, WSTP session id, authz generation (user snapshot/revocation
/// generation), DNS name and port, the already-approved effective egress
/// policy, an explicit binding to the managed VPN reservation, absolute
/// deadline, and cooperative cancel. The resolver must not serve a
/// stale/revoked principal/session, must verify the policy/binding, and must
/// not fall back to external on Err.
#[derive(Debug, Clone)]
pub struct ResolverContext {
    pub addr: String,
    pub port: u16,
    pub principal: String,
    pub session_id: u64,
    pub authz_generation: u64,
    /// Already-approved effective egress policy for this connection. The
    /// internal resolver must reuse this exact policy; it must not construct
    /// or widen one.
    pub policy: EgressPolicy,
    /// Explicit per-connection association with the managed VPN reservation
    /// that owns the internal endpoint. The WSTP CONNECT sid is kept separate
    /// from the IPAM reservation id/generation; see [`SessionBinding`].
    pub binding: SessionBinding,
    pub deadline: Instant,
    pub cancel: Arc<AtomicBool>,
}

/// Explicit association between an authenticated WSTP connection and the
/// managed VPN reservation that owns the internal endpoint.
///
/// The WSTP CONNECT id (`wstp_session_id`) is intentionally separate from the
/// IPAM reservation id/generation (`reservation_id`,
/// `reservation_generation`): one is a connection-scoped identifier, the
/// other is the immutable reservation handle. `owner`/`ip` are the reservation
/// owner/address captured at endpoint spawn; the live `Reservation` fields are
/// mutable, so this snapshot is the authority for resolver binding. The
/// binding is per connection: two connections sharing a bridge must each
/// carry their own record rather than sharing one inferred identity.
#[derive(Debug, Clone)]
pub struct SessionBinding {
    /// WSTP CONNECT session id this binding was issued for.
    pub wstp_session_id: u64,
    /// Authenticated WSTP principal/username.
    pub principal: String,
    /// User snapshot/revocation authz generation at connection time.
    pub authz_generation: u64,
    /// IPAM reservation id (immutable handle).
    pub reservation_id: u64,
    /// IPAM reservation generation.
    pub reservation_generation: u64,
    /// Reservation owner captured at endpoint spawn.
    pub owner: String,
    /// Reservation IP captured at endpoint spawn.
    pub ip: Ipv4Addr,
}

impl SessionBinding {
    /// Fail-closed placeholder for callers that have not obtained a real
    /// reservation binding. A resolver rejects it; the external path does not
    /// use it. The real WSTP server must construct this from the authenticated
    /// session and the live reservation before enabling `internal_resolver`.
    pub fn unbound() -> Self {
        Self {
            wstp_session_id: 0,
            principal: String::new(),
            authz_generation: 0,
            reservation_id: 0,
            reservation_generation: 0,
            owner: String::new(),
            ip: Ipv4Addr::UNSPECIFIED,
        }
    }
}

/// Future returned by [`InternalResolver`]. `Ok(Some(stream))` = internal
/// served; `Ok(None)` = not internal (normal gateway/external); `Err` = fail
/// closed with no external fallback.
pub type ResolveFuture = Pin<Box<dyn Future<Output = io::Result<Option<BoxedStream>>> + Send>>;

/// Resolution hook for destinations that may be owned by another VPN endpoint
/// or a permitted VXLAN leg (U2/U3/U4). The embedding provides this when the
/// internal path is available; `None` preserves the gateway/external behavior.
pub trait InternalResolver: Send + Sync {
    fn resolve(&self, ctx: ResolverContext) -> ResolveFuture;
}

/// Connect with an optional internal resolver. The resolver is consulted
/// before DNS/egress with the authenticated/session context. `Ok(Some)` =
/// internal served; `Ok(None)` = normal gateway/external; `Err`/pre-cancelled
/// or expired deadline = no external fallback. The deadline/cancel are shared
/// with the resolver; the external path keeps its own timeout.
pub async fn connect_egress_with_internal(
    ctx: ResolverContext,
    policy: &EgressPolicy,
    gateway: Option<&GatewayConfig>,
    internal: Option<&dyn InternalResolver>,
    timeout: Duration,
) -> io::Result<BoxedStream> {
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "resolver context cancelled",
        ));
    }
    if Instant::now() >= ctx.deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "resolver context deadline exceeded",
        ));
    }
    if let Some(resolver) = internal {
        match resolver.resolve(ctx.clone()).await {
            Ok(Some(stream)) => {
                if ctx.cancel.load(Ordering::SeqCst) {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "cancelled during internal resolve",
                    ));
                }
                return Ok(stream);
            }
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    let upstream =
        connect_egress_with_gateway(&ctx.addr, ctx.port, policy, gateway, timeout).await?;
    if ctx.cancel.load(Ordering::SeqCst) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "cancelled during external connect",
        ));
    }
    Ok(Box::pin(upstream))
}

// ---------------------------------------------------------------------------
// Relay backpressure / idle design (R39 timeout correction).
//
// WSTP is a generic TCP relay.  A direction that has no application data for
// a long time is not an error: SSH idle, long result waits, slow downloads and
// one-way streams all look like this.  The old per-direction read idle timer
// aborted the whole session (and could abort the healthy reverse direction)
// in that case.  The product default is therefore no application-idle timer
// at all (None); optional timers are both-directions progress based.
// ---------------------------------------------------------------------------

const EOF_FLUSH_SHUTDOWN: Duration = Duration::from_secs(30);

/// Per-direction application progress for the optional both-directions idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayDir {
    Fwd,
    Bwd,
}

/// Shared monotonic progress tracker.  `tick` is called only after a positive
/// application read or a successful forwarded write/flush.  Engine.IO
/// Ping/Pong, TCP ACKs, Yamux control frames and timer wakeups never tick.
pub struct IdleTracker {
    fwd: Mutex<Instant>,
    bwd: Mutex<Instant>,
    notify: Notify,
}

impl IdleTracker {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            fwd: Mutex::new(now),
            bwd: Mutex::new(now),
            notify: Notify::new(),
        }
    }

    pub fn tick(&self, dir: RelayDir) {
        let slot = match dir {
            RelayDir::Fwd => &self.fwd,
            RelayDir::Bwd => &self.bwd,
        };
        if let Ok(mut g) = slot.lock() {
            *g = Instant::now();
        }
        self.notify.notify_one();
    }

    pub fn snapshot(&self) -> (Instant, Instant) {
        let lock = |m: &Mutex<Instant>| m.lock().map(|g| *g).unwrap_or_else(|e| *e.into_inner());
        (lock(&self.fwd), lock(&self.bwd))
    }
}

/// Relay limits.  Both are disabled by default: a connection must not be
/// cut merely because application data is not flowing.  Explicit limits are
/// progress-based (see IdleTracker), not per-direction absolute timers.
#[derive(Clone, Copy, Debug, Default)]
pub struct RelayLimits {
    /// Abort only when BOTH directions have no application progress for this
    /// duration.  `None` = disabled (true infinite, not a large duration).
    pub idle: Option<Duration>,
    /// Abort one direction when writes make no positive progress for this
    /// duration.  `None` = disabled.  Normal TCP backpressure / Yamux window
    /// wait is not an error by default.
    pub write_stall: Option<Duration>,
    /// Bounded flush during data transfer.  `None` (default) = disabled:
    /// normal backpressure must not be cut by a flush deadline.  Shutdown
    /// after EOF remains separately bounded (`EOF_FLUSH_SHUTDOWN`).
    pub flush_stall: Option<Duration>,
}

impl RelayLimits {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn with_limits(
        idle: Option<Duration>,
        write_stall: Option<Duration>,
        flush_stall: Option<Duration>,
    ) -> Self {
        Self {
            idle,
            write_stall,
            flush_stall,
        }
    }

    pub fn idle_after(idle: Duration) -> Self {
        Self {
            idle: Some(idle),
            write_stall: None,
            flush_stall: None,
        }
    }
}

/// Wait until both directions have been silent for `idle`, or until a
/// progress notification arrives.  Returns an error when the both-idle
/// deadline passes.  Monotonic clock only.
async fn idle_wait(tracker: &IdleTracker, idle: Duration) -> io::Result<()> {
    loop {
        let (f, b) = tracker.snapshot();
        // Shared progress: the session is idle only when BOTH directions have
        // been silent.  Using min() would disconnect a session whose reverse
        // direction is idle while the forward direction still carries data.
        let both_idle_until = match f.max(b).checked_add(idle) {
            Some(t) => t,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay both-directions idle timeout",
                ))
            }
        };
        let now = Instant::now();
        if now >= both_idle_until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "relay both-directions idle timeout",
            ));
        }
        let wait = both_idle_until - now;
        match tokio::time::timeout(wait, tracker.notify.notified()).await {
            Ok(_) => continue,
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay both-directions idle timeout",
                ))
            }
        }
    }
}

/// Write the whole buffer, resetting the stall deadline on every positive
/// write.  A zero-progress write after `stall` (when enabled) is an error;
/// normal partial writes/backpressure are not.
async fn write_all_progress<W>(
    w: &mut W,
    buf: &[u8],
    stall: Option<Duration>,
    progress: Option<&IdleTracker>,
    dir: RelayDir,
) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut off = 0;
    let mut last = Instant::now();
    while off < buf.len() {
        let n = match stall {
            Some(d) => {
                let wait = d.saturating_sub(last.elapsed());
                match tokio::time::timeout(wait, w.write(&buf[off..])).await {
                    Ok(r) => r?,
                    Err(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "relay write stall (no positive progress)",
                        ))
                    }
                }
            }
            None => w.write(&buf[off..]).await?,
        };
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "relay write zero progress",
            ));
        }
        off += n;
        last = Instant::now();
        if let Some(t) = progress {
            t.tick(dir);
        }
    }
    Ok(())
}

impl Default for IdleTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-direction copy configuration.  Bundled so the copy loop stays within
/// clippy's argument limit and the EOF/half-close policy stays visible at the
/// call site.  `progress` is shared with the opposite direction through the
/// `IdleTracker` when a both-directions idle limit is configured.
struct DirectionCfg<'a> {
    write_stall: Option<Duration>,
    flush_stall: Option<Duration>,
    progress: Option<&'a IdleTracker>,
    dir: RelayDir,
    shutdown_on_eof: bool,
    eof_bound: Duration,
}

impl<'a> DirectionCfg<'a> {
    fn new(
        limits: RelayLimits,
        progress: Option<&'a IdleTracker>,
        dir: RelayDir,
        shutdown_on_eof: bool,
    ) -> Self {
        Self {
            write_stall: limits.write_stall,
            flush_stall: limits.flush_stall,
            progress,
            dir,
            shutdown_on_eof,
            eof_bound: EOF_FLUSH_SHUTDOWN,
        }
    }
}

async fn copy_direction_impl<R, W>(r: &mut R, w: &mut W, cfg: &DirectionCfg<'_>) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = [0u8; 8192];
    #[cfg(feature = "r39-layer-metrics")]
    let d: u8 = match cfg.dir {
        RelayDir::Fwd => 0,
        RelayDir::Bwd => 1,
    };
    loop {
        // No per-direction read idle timer: a silent peer is not an error.
        let n = r.read(&mut buf).await?;
        #[cfg(feature = "r39-layer-metrics")]
        if n == 0 {
            crate::r39_metrics::relay_eof(d);
        } else {
            crate::r39_metrics::relay_read(d, n as u64);
        }
        if n == 0 {
            if cfg.shutdown_on_eof {
                // EOF cleanup keeps a bounded flush/shutdown timeout, but it
                // is an EOF/half-close bound, not an application-idle timer.
                timeout(cfg.eof_bound, w.flush()).await.map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "relay flush timeout on EOF (stalled peer)",
                    )
                })??;
                timeout(cfg.eof_bound, w.shutdown()).await.map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "relay shutdown timeout on EOF (stalled peer)",
                    )
                })??;
            }
            return Ok(());
        }
        if let Some(t) = cfg.progress {
            t.tick(cfg.dir);
        }
        write_all_progress(w, &buf[..n], cfg.write_stall, cfg.progress, cfg.dir).await?;
        #[cfg(feature = "r39-layer-metrics")]
        crate::r39_metrics::relay_written(d, n as u64);
        match cfg.flush_stall {
            Some(d) => timeout(d, w.flush()).await.map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "relay flush timeout (stalled peer)",
                )
            })??,
            None => w.flush().await?,
        }
        #[cfg(feature = "r39-layer-metrics")]
        crate::r39_metrics::relay_flush(d, true);
        if let Some(t) = cfg.progress {
            t.tick(cfg.dir);
        }
    }
}

async fn copy_direction<R, W>(
    r: R,
    w: W,
    limits: RelayLimits,
    progress: Arc<IdleTracker>,
    dir: RelayDir,
    shutdown_on_eof: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (mut r, mut w) = (r, w);
    let cfg = DirectionCfg::new(limits, Some(&progress), dir, shutdown_on_eof);
    copy_direction_impl(&mut r, &mut w, &cfg).await
}

/// Spawn one direction with the R39 P3 metrics connection id scoped into the
/// task, so per-session stream/relay counters are not mixed across sessions.
/// The `_conn` argument is unused when the metrics feature is off.
#[cfg(feature = "r39-layer-metrics")]
fn spawn_direction<R, W>(
    r: R,
    w: W,
    limits: RelayLimits,
    progress: Arc<IdleTracker>,
    dir: RelayDir,
    shutdown_on_eof: bool,
    conn: u64,
) -> tokio::task::JoinHandle<io::Result<()>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(crate::r39_metrics::CONN.scope(
        conn,
        copy_direction(r, w, limits, progress, dir, shutdown_on_eof),
    ))
}

#[cfg(not(feature = "r39-layer-metrics"))]
fn spawn_direction<R, W>(
    r: R,
    w: W,
    limits: RelayLimits,
    progress: Arc<IdleTracker>,
    dir: RelayDir,
    shutdown_on_eof: bool,
    _conn: u64,
) -> tokio::task::JoinHandle<io::Result<()>>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(copy_direction(r, w, limits, progress, dir, shutdown_on_eof))
}

/// Compatibility wrapper for low-level unit tests: reads/writes are
/// unbounded; only the EOF flush/shutdown is bounded.  Product paths take
/// `RelayLimits` instead, so this is test-only and allowed to be unused.
#[allow(dead_code)]
async fn copy_idle<R, W>(r: &mut R, w: &mut W, idle: Duration) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut cfg = DirectionCfg::new(RelayLimits::disabled(), None, RelayDir::Fwd, true);
    // Low-level compatibility path: only the EOF flush/shutdown is bounded.
    cfg.eof_bound = idle;
    copy_direction_impl(r, w, &cfg).await
}

/// Wait for both direction futures.  The futures are owned and pinned by the
/// caller, so returning from this function drops them: an error, an explicit
/// session cancellation or a dropped parent future cancels both directions
/// with no detached tasks.
async fn wait_both_futures<F1, F2>(
    mut fwd: Pin<Box<F1>>,
    mut bwd: Pin<Box<F2>>,
    tracker: &IdleTracker,
    idle: Option<Duration>,
    token: Option<&CancellationToken>,
) -> io::Result<()>
where
    F1: Future<Output = io::Result<()>>,
    F2: Future<Output = io::Result<()>>,
{
    let mut fwd_done = false;
    let mut bwd_done = false;
    loop {
        if fwd_done && bwd_done {
            break;
        }
        tokio::select! {
            res = fwd.as_mut(), if !fwd_done => match res {
                Ok(()) => fwd_done = true,
                Err(e) => return Err(e),
            },
            res = bwd.as_mut(), if !bwd_done => match res {
                Ok(()) => bwd_done = true,
                Err(e) => return Err(e),
            },
            res = idle_arm(tracker, idle), if idle.is_some() => return res,
            res = token_arm(token), if token.is_some() => return res,
        }
    }
    Ok(())
}

async fn idle_arm(tracker: &IdleTracker, idle: Option<Duration>) -> io::Result<()> {
    match idle {
        Some(id) => idle_wait(tracker, id).await,
        None => std::future::pending::<io::Result<()>>().await,
    }
}

async fn token_arm(token: Option<&CancellationToken>) -> io::Result<()> {
    match token {
        Some(t) => {
            t.cancelled().await;
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "session cancelled",
            ))
        }
        None => std::future::pending::<io::Result<()>>().await,
    }
}

#[allow(dead_code)]
async fn copy_direction_task<R, W>(
    r: R,
    w: W,
    limits: RelayLimits,
    progress: Arc<IdleTracker>,
    dir: RelayDir,
    shutdown_on_eof: bool,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (mut r, mut w) = (r, w);
    let cfg = DirectionCfg::new(limits, Some(&progress), dir, shutdown_on_eof);
    copy_direction_impl(&mut r, &mut w, &cfg).await
}

/// Compatibility wrapper for low-level unit tests: reads/writes are
/// unbounded; only the EOF flush/shutdown is bounded.  Product paths take
/// `RelayLimits` instead, so this is test-only and allowed to be unused.
#[allow(dead_code)]
async fn copy_idle_legacy<R, W>(r: &mut R, w: &mut W, idle: Duration) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut cfg = DirectionCfg::new(RelayLimits::disabled(), None, RelayDir::Fwd, true);
    // Low-level compatibility path: only the EOF flush/shutdown is bounded.
    cfg.eof_bound = idle;
    copy_direction_impl(r, w, &cfg).await
}

/// Abort and reap a direction that is still running.  A handle that already
/// completed must not be polled again (`JoinHandle` panics on a second poll),
/// so completed directions are skipped via their `done` flag.
async fn reap(h: tokio::task::JoinHandle<io::Result<()>>, done: &mut bool) {
    if *done {
        return;
    }
    if h.is_finished() {
        // Completed but not yet observed: this is its first poll.
        let _ = h.await;
    } else {
        h.abort();
        let _ = h.await;
    }
    *done = true;
}

async fn wait_both(
    mut fwd: tokio::task::JoinHandle<io::Result<()>>,
    mut bwd: tokio::task::JoinHandle<io::Result<()>>,
    tracker: &IdleTracker,
    idle: Option<Duration>,
) -> io::Result<()> {
    let mut fwd_done = false;
    let mut bwd_done = false;
    loop {
        if fwd_done && bwd_done {
            break;
        }
        tokio::select! {
            res = &mut fwd, if !fwd_done => {
                match res {
                    Ok(Ok(())) => {
                        fwd_done = true;
                    }
                    Ok(Err(e)) => {
                        // Only the opposite direction is reaped here; `fwd`
                        // has already completed and must not be polled again.
                        reap(bwd, &mut bwd_done).await;
                        return Err(e);
                    }
                    Err(j) => {
                        reap(bwd, &mut bwd_done).await;
                        return Err(io::Error::other(j));
                    }
                }
            }
            res = &mut bwd, if !bwd_done => {
                match res {
                    Ok(Ok(())) => {
                        bwd_done = true;
                    }
                    Ok(Err(e)) => {
                        reap(fwd, &mut fwd_done).await;
                        return Err(e);
                    }
                    Err(j) => {
                        reap(fwd, &mut fwd_done).await;
                        return Err(io::Error::other(j));
                    }
                }
            }
            res = async {
                match idle {
                    Some(id) => idle_wait(tracker, id).await,
                    None => std::future::pending::<io::Result<()>>().await,
                }
            } => {
                reap(fwd, &mut fwd_done).await;
                reap(bwd, &mut bwd_done).await;
                return res;
            }
        }
    }
    // Any error or task panic above returns immediately after reaping the
    // opposite task, so reaching here means both directions completed Ok.
    Ok(())
}

struct RelayAbortGuard {
    fwd: Option<tokio::task::AbortHandle>,
    bwd: Option<tokio::task::AbortHandle>,
}

impl RelayAbortGuard {
    fn new(fwd: tokio::task::AbortHandle, bwd: tokio::task::AbortHandle) -> Self {
        Self {
            fwd: Some(fwd),
            bwd: Some(bwd),
        }
    }

    fn abort_all(&mut self) {
        if let Some(h) = self.fwd.take() {
            h.abort();
        }
        if let Some(h) = self.bwd.take() {
            h.abort();
        }
    }
}

impl Drop for RelayAbortGuard {
    fn drop(&mut self) {
        self.abort_all();
    }
}

async fn wait_both_token(
    mut fwd: tokio::task::JoinHandle<io::Result<()>>,
    mut bwd: tokio::task::JoinHandle<io::Result<()>>,
    tracker: &IdleTracker,
    idle: Option<Duration>,
    token: Option<&CancellationToken>,
) -> io::Result<()> {
    let mut fwd_done = false;
    let mut bwd_done = false;
    loop {
        if fwd_done && bwd_done {
            break;
        }
        tokio::select! {
            res = &mut fwd, if !fwd_done => match res {
                Ok(Ok(())) => fwd_done = true,
                Ok(Err(e)) => { reap(bwd, &mut bwd_done).await; return Err(e); }
                Err(j) => { reap(bwd, &mut bwd_done).await; return Err(io::Error::other(j)); }
            },
            res = &mut bwd, if !bwd_done => match res {
                Ok(Ok(())) => bwd_done = true,
                Ok(Err(e)) => { reap(fwd, &mut fwd_done).await; return Err(e); }
                Err(j) => { reap(fwd, &mut fwd_done).await; return Err(io::Error::other(j)); }
            },
            res = async {
                match idle {
                    Some(id) => idle_wait(tracker, id).await,
                    None => std::future::pending::<io::Result<()>>().await,
                }
            } => { reap(fwd, &mut fwd_done).await; reap(bwd, &mut bwd_done).await; return res; }
            res = async {
                match token {
                    Some(t) => { t.cancelled().await; Err(io::Error::new(io::ErrorKind::Interrupted, "session cancelled")) }
                    None => std::future::pending::<io::Result<()>>().await,
                }
            } => { reap(fwd, &mut fwd_done).await; reap(bwd, &mut bwd_done).await; return res; }
        }
    }
    Ok(())
}

async fn run_relay_with<A, B>(
    a: A,
    b: B,
    limits: RelayLimits,
    token: Option<CancellationToken>,
    fwd_shutdown_on_eof: bool,
    bwd_shutdown_on_eof: bool,
) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let tracker = Arc::new(IdleTracker::new());
    let fwd = copy_direction(
        ar,
        bw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Fwd,
        fwd_shutdown_on_eof,
    );
    let bwd = copy_direction(
        br,
        aw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Bwd,
        bwd_shutdown_on_eof,
    );
    wait_both_futures(
        Box::pin(fwd),
        Box::pin(bwd),
        &tracker,
        limits.idle,
        token.as_ref(),
    )
    .await
}

/// Bidirectional relay.  With default `RelayLimits::disabled()` there is no
/// application-idle timer; each direction runs independently and clean EOF
/// half-closes keep the reverse direction open.  An explicit `idle` is a
/// both-directions, progress-based supervisor (never a per-direction read
/// timeout); `write_stall` is an optional positive-write-progress guard.
pub async fn relay_bidirectional<A, B>(
    a: A,
    b: B,
    limits: RelayLimits,
    metrics_conn: u64,
) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let tracker = Arc::new(IdleTracker::new());
    let fwd = spawn_direction(
        ar,
        bw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Fwd,
        true,
        metrics_conn,
    );
    let bwd = spawn_direction(
        br,
        aw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Bwd,
        true,
        metrics_conn,
    );
    let _guard = RelayAbortGuard::new(fwd.abort_handle(), bwd.abort_handle());
    wait_both(fwd, bwd, &tracker, limits.idle).await
}
/// Same as [`relay_bidirectional`] but cancels both directions when `token`
/// fires.  The token is fired by the session owner (heartbeat timeout,
/// transport error, explicit close, parent cancellation, ...), never by the
/// relay itself.
pub async fn relay_bidirectional_with_token<A, B>(
    a: A,
    b: B,
    limits: RelayLimits,
    token: CancellationToken,
) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    run_relay_with(a, b, limits, Some(token), true, true).await
}
/// Half-close variant: the first stream's read EOF does not terminate the
/// transport stream; the reverse direction stays open.  Same idle/write-stall
/// semantics and defaults as [`relay_bidirectional`].
pub async fn relay_bidirectional_half_close<A, B>(
    a: A,
    b: B,
    limits: RelayLimits,
    metrics_conn: u64,
) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let tracker = Arc::new(IdleTracker::new());
    let fwd = spawn_direction(
        ar,
        bw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Fwd,
        false,
        metrics_conn,
    );
    let bwd = spawn_direction(
        br,
        aw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Bwd,
        true,
        metrics_conn,
    );
    let _guard = RelayAbortGuard::new(fwd.abort_handle(), bwd.abort_handle());
    wait_both(fwd, bwd, &tracker, limits.idle).await
}
/// Half-close variant with session cancellation.  A normal application EOF
/// keeps the reverse direction open; only `token` tears both directions down.
pub async fn relay_bidirectional_half_close_with_token<A, B>(
    a: A,
    b: B,
    limits: RelayLimits,
    token: CancellationToken,
) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let tracker = Arc::new(IdleTracker::new());
    let fwd = tokio::spawn(copy_direction(
        ar,
        bw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Fwd,
        false,
    ));
    let bwd = tokio::spawn(copy_direction(
        br,
        aw,
        limits,
        Arc::clone(&tracker),
        RelayDir::Bwd,
        true,
    ));
    let _guard = RelayAbortGuard::new(fwd.abort_handle(), bwd.abort_handle());
    wait_both_token(fwd, bwd, &tracker, limits.idle, Some(&token)).await
}
/// Handle one inner-TLS stream with a disabled gateway (backward-compatible
/// entry point for tests/tools that do not configure the virtual gateway).
pub async fn handle_stream<S>(tls: S, policy: EgressPolicy, timeout: Duration, limits: RelayLimits)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_stream_with_gateway(
        tls,
        policy,
        GatewayConfig::default(),
        timeout,
        limits,
        tokio_util::sync::CancellationToken::new(),
    )
    .await
}

#[allow(dead_code)] // `Yamux` is constructed only under the `yamux-poc` feature
enum RelayKind {
    Raw,
    Yamux,
}

/// Handle one inner-TLS stream: read CONNECT/UDP (with timeout), enforce
/// policy/gateway, connect (total deadline), relay with idle timeouts.
async fn handle_stream_with_gateway_kind<S>(
    mut tls: S,
    policy: EgressPolicy,
    gateway: GatewayConfig,
    timeout: Duration,
    limits: RelayLimits,
    kind: RelayKind,
    _token: tokio_util::sync::CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let opcode = match tokio::time::timeout(timeout, read_opcode(&mut tls)).await {
        Ok(Ok(v)) => v,
        _ => return,
    };
    if opcode == CONTROL_UDP {
        if tls.write_all(&[STATUS_OK]).await.is_err() {
            return;
        }
        let _ = tls.flush().await;
        handle_udp_stream_with_gateway(tls, policy, gateway.clone()).await;
        return;
    }
    let (addr, port) =
        match tokio::time::timeout(timeout, read_connect_rest(&mut tls, opcode, 255)).await {
            Ok(Ok(v)) => v,
            _ => return,
        };
    match connect_egress_with_gateway(&addr, port, &policy, Some(&gateway), timeout).await {
        Ok(upstream) => {
            if tls.write_all(&[STATUS_OK]).await.is_err() {
                return;
            }
            let _ = tls.flush().await;
            match kind {
                RelayKind::Raw => {
                    if let Err(e) = relay_bidirectional(tls, upstream, limits, 0).await {
                        eprintln!("wstp-relay: relay ended: {e}");
                    }
                }
                RelayKind::Yamux => {
                    #[cfg(feature = "yamux-poc")]
                    if let Err(e) =
                        crate::yamux_poc::run_session(tls, upstream, true, limits, _token).await
                    {
                        eprintln!("wstp-relay: yamux relay ended: {e}");
                    }
                    #[cfg(not(feature = "yamux-poc"))]
                    eprintln!("wstp-relay: yamux requested without feature");
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let _ = tls.write_all(&[STATUS_DENIED]).await;
            let _ = tls.flush().await;
        }
        Err(_) => {
            let _ = tls.write_all(&[STATUS_FAILED]).await;
            let _ = tls.flush().await;
        }
    }
}

/// Handle one inner-TLS stream using the raw byte relay (default).
pub async fn handle_stream_with_gateway<S>(
    tls: S,
    policy: EgressPolicy,
    gateway: GatewayConfig,
    timeout: Duration,
    limits: RelayLimits,
    token: tokio_util::sync::CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_stream_with_gateway_kind(tls, policy, gateway, timeout, limits, RelayKind::Raw, token)
        .await
}

/// R35 PoC: same CONNECT/dial/policy, but bridge one Yamux stream to upstream.
#[cfg(feature = "yamux-poc")]
pub async fn handle_stream_yamux<S>(
    tls: S,
    policy: EgressPolicy,
    timeout: Duration,
    limits: RelayLimits,
    token: tokio_util::sync::CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_stream_with_gateway_kind(
        tls,
        policy,
        GatewayConfig::default(),
        timeout,
        limits,
        RelayKind::Yamux,
        token,
    )
    .await
}

/// One UDP datagram frame over the inner TLS byte stream:
/// `[flow_id u32][ipv4 4][port u16][len u16][payload]`.
/// Datagram boundaries are preserved by the length prefix; oversized
/// or truncated frames are hard errors (fail-closed).
#[derive(Debug, Clone)]
pub struct UdpFrame {
    pub flow_id: u32,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub payload: Vec<u8>,
}

pub fn encode_udp_frame(flow_id: u32, ip: Ipv4Addr, port: u16, payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() > MAX_UDP_PAYLOAD {
        return None;
    }
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(&flow_id.to_be_bytes());
    out.extend_from_slice(&ip.octets());
    out.extend_from_slice(&port.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Read one frame. Ok(None) = clean EOF at a frame boundary.
pub async fn read_udp_frame<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Option<UdpFrame>> {
    let mut head = [0u8; 12];
    match stream.read_exact(&mut head).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            // Distinguish clean EOF (0 bytes read) from truncation is
            // not possible via read_exact alone; treat any EOF before
            // a complete header as stream end (session is torn down
            // either way; no partial datagram is ever delivered).
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    let flow_id = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let ip = Ipv4Addr::new(head[4], head[5], head[6], head[7]);
    let port = u16::from_be_bytes([head[8], head[9]]);
    let len = u16::from_be_bytes([head[10], head[11]]) as usize;
    if len > MAX_UDP_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "udp frame exceeds max payload",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    Ok(Some(UdpFrame {
        flow_id,
        ip,
        port,
        payload,
    }))
}

/// Server-side UDP session (E5 PoC): demultiplex framed datagrams by
/// flow_id to per-flow connected OS UDP sockets (ACL-checked at flow
/// creation), replies framed back over the same TLS stream.
/// Queueing between recv tasks and the TLS writer is bounded
/// (64 frames); on saturation datagrams are dropped (UDP semantics) but
/// counted and logged at stream end, never buffered unboundedly or retried.
/// All flow sockets/tasks are reclaimed when the TLS stream ends.
pub async fn handle_udp_stream<S>(tls: S, policy: EgressPolicy)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_udp_stream_with_gateway(tls, policy, GatewayConfig::default()).await
}

/// Server-side UDP session with an optional virtual gateway. Gateway flows
/// are connected to 127.0.0.1:<port> and replies are framed with the original
/// gateway destination; denied gateway flows are dropped without an external
/// socket. Non-gateway flows use the normal ACL-checked egress path.
pub async fn handle_udp_stream_with_gateway<S>(tls: S, policy: EgressPolicy, gateway: GatewayConfig)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    use std::collections::HashMap;
    use std::sync::Arc;

    let (mut tls_read, mut tls_write) = tokio::io::split(tls);
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    // W11: count reply-queue full drops so they are observable instead of
    // silent (UDP semantics still allow dropping, but never hide it).
    let dropped_replies = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let writer = tokio::spawn(async move {
        while let Some(frame) = reply_rx.recv().await {
            if tls_write.write_all(&frame).await.is_err() {
                break;
            }
            if tls_write.flush().await.is_err() {
                break;
            }
        }
    });

    struct Flow {
        sock: Arc<tokio::net::UdpSocket>,
        last_seen: tokio::time::Instant,
        task: tokio::task::JoinHandle<()>,
    }
    let mut flows: HashMap<u32, Flow> = HashMap::new();

    loop {
        let frame = match read_udp_frame(&mut tls_read).await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => break,
        };
        let now = tokio::time::Instant::now();
        // Lazy idle purge on the touched path (bounded by flow cap);
        // expired flow tasks are aborted explicitly (dropping a
        // JoinHandle alone would detach, not stop, the recv task).
        let expired: Vec<u32> = flows
            .iter()
            .filter(|(_, v)| now.duration_since(v.last_seen) >= UDP_FLOW_IDLE)
            .map(|(k, _)| *k)
            .collect();
        for id in expired {
            if let Some(f) = flows.remove(&id) {
                f.task.abort();
            }
        }
        let entry = match flows.get_mut(&frame.flow_id) {
            Some(fl) => {
                fl.last_seen = now;
                fl
            }
            None => {
                if flows.len() >= MAX_UDP_FLOWS {
                    continue; // drop datagram, fail-closed at cap
                }
                let gateway_flow = gateway.enabled
                    && frame.ip == gateway.server_ip
                    && gateway.udp_ports.contains(&frame.port);
                if gateway_flow {
                    // The gateway IP is local: explicit port + ACL allow required.
                    // Denied must not fall back to an external socket.
                    if !gateway_allowed(&policy, frame.ip) {
                        continue;
                    }
                } else if !policy.is_allowed(IpAddr::V4(frame.ip)) {
                    continue; // ACL deny: drop silently (UDP semantics)
                }
                let connect_addr = if gateway_flow {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), frame.port)
                } else {
                    SocketAddr::new(IpAddr::V4(frame.ip), frame.port)
                };
                let sock = match tokio::net::UdpSocket::bind("0.0.0.0:0").await {
                    Ok(s) => Arc::new(s),
                    Err(_) => continue,
                };
                if sock.connect(connect_addr).await.is_err() {
                    continue;
                }
                let flow_id = frame.flow_id;
                // Replies are framed with the original destination: for gateway
                // flows this is the virtual gateway IP/port, not the
                // 127.0.0.1 relay address. For normal flows the socket is
                // connected to the same destination, so this equals peer_addr.
                let out_ip = frame.ip;
                let out_port = frame.port;
                let sock_rx = sock.clone();
                let reply_tx2 = reply_tx.clone();
                let dropped_replies = Arc::clone(&dropped_replies);
                let task = tokio::spawn(async move {
                    let mut buf = [0u8; MAX_UDP_PAYLOAD];
                    while let Ok(n) = sock_rx.recv(&mut buf).await {
                        if let Some(enc) = encode_udp_frame(flow_id, out_ip, out_port, &buf[..n]) {
                            // Bounded queue: full => drop reply (UDP semantics)
                            // and count it (W11).
                            if reply_tx2.try_send(enc).is_err() {
                                dropped_replies.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                });
                flows.insert(
                    frame.flow_id,
                    Flow {
                        sock,
                        last_seen: now,
                        task,
                    },
                );
                flows.get_mut(&frame.flow_id).expect("just inserted")
            }
        };
        let _ = entry.sock.send(&frame.payload).await;
    }

    for (_, f) in flows.drain() {
        f.task.abort();
    }
    drop(reply_tx);
    let _ = writer.await;
    let dropped = dropped_replies.load(Ordering::Relaxed);
    if dropped > 0 {
        tracing::debug!(
            target = "wstp-udp",
            dropped_replies = dropped,
            "UDP reply queue full drops (counted, UDP semantics)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    use crate::adapter::PipeStream;

    fn policy(
        allow: &[(Ipv4Addr, u8)],
        deny: &[(Ipv4Addr, u8)],
        allow_public: bool,
    ) -> EgressPolicy {
        EgressPolicy {
            allow: AllowList::from_input(allow.to_vec()),
            deny_cidrs: deny.to_vec(),
            allow_public,
        }
    }

    #[test]
    fn deny_precedes_allow_and_public() {
        let p = policy(
            &[(Ipv4Addr::new(10, 100, 0, 1), 32)],
            &[(Ipv4Addr::new(10, 100, 0, 1), 32)],
            true,
        );
        assert!(!p.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1))));
        assert!(p.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }

    #[test]
    fn allow_public_can_be_disabled() {
        let p = policy(&[], &[], false);
        assert!(!p.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!p.is_allowed(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        let p = policy(&[], &[], true);
        assert!(p.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!p.is_allowed(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    }

    #[test]
    fn base_layers_intersect_with_empty_as_no_restriction() {
        let common = policy(&[(Ipv4Addr::new(10, 0, 0, 0), 8)], &[], true);
        let wstp = policy(&[(Ipv4Addr::new(10, 1, 0, 0), 16)], &[], true);
        let p = EgressPolicy::intersect_layers(&common, &wstp);
        assert!(p.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(!p.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 2, 2, 3))));
        assert!(p.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));

        // Empty WSTP allow = no explicit restriction.
        let p2 = EgressPolicy::intersect_layers(&common, &policy(&[], &[], true));
        assert!(p2.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 9, 9, 9))));
        // Empty common allow = no explicit restriction.
        let p3 = EgressPolicy::intersect_layers(&policy(&[], &[], true), &wstp);
        assert!(p3.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));

        // Deny CIDRs are unioned and win. Use a wide WSTP allow so the
        // intersection is the whole /8 and the deny is the only exclusion.
        let common_deny = policy(
            &[(Ipv4Addr::new(10, 0, 0, 0), 8)],
            &[(Ipv4Addr::new(10, 1, 0, 0), 16)],
            true,
        );
        let wstp_wide = policy(&[(Ipv4Addr::new(10, 0, 0, 0), 8)], &[], true);
        let p4 = EgressPolicy::intersect_layers(&common_deny, &wstp_wide);
        assert!(!p4.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(p4.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 2, 2, 3))));
    }

    #[test]
    fn per_user_allow_restricts_without_expansion() {
        let base = policy(
            &[
                (Ipv4Addr::new(10, 0, 0, 0), 8),
                (Ipv4Addr::new(192, 168, 0, 0), 16),
            ],
            &[(Ipv4Addr::new(10, 1, 0, 0), 16)],
            true,
        );
        let none = EgressPolicy::restrict_by_user(&base, &[]);
        assert!(none.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));

        let restricted = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(10, 0, 0, 0), 8)]);
        assert!(restricted.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 2, 2, 3))));
        assert!(!restricted.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
        assert!(
            !restricted.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))),
            "deny wins"
        );

        // A user allow outside the base does not add coverage.
        let no_expansion =
            EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(172, 16, 0, 0), 12)]);
        assert!(!no_expansion.is_allowed(IpAddr::V4(Ipv4Addr::new(172, 16, 1, 1))));
        assert!(no_expansion.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }

    #[test]
    fn restrict_by_user_base_empty_user_nonempty_uses_user_allow() {
        // Regression: base has NO explicit allow (empty = no restriction, not
        // deny-all), so the user's explicit allow must be the effective allow,
        // NOT collapsed to empty (which discarded the user's explicit CIDR).
        let base = EgressPolicy {
            allow: AllowList::Unset,
            deny_cidrs: Vec::new(),
            allow_public: true,
        };
        let eff = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(192, 168, 110, 0), 24)]);
        assert_eq!(
            eff.allow,
            AllowList::Explicit(vec![(Ipv4Addr::new(192, 168, 110, 0), 24)])
        );
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));
        // allow_public is base-owned (not widened by per-user): global unicast
        // remains governed by the base allow_public (spec line 24).
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        // The Windows CI case: base empty, user allows loopback -> loopback allowed.
        let eff_loop = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(127, 0, 0, 0), 8)]);
        assert!(eff_loop.is_allowed(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        // A CIDR outside the user allow is still denied for the allow_cidrs layer
        // (per-user allow does not add coverage beyond it).
        let eff2 = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(10, 0, 0, 0), 8)]);
        assert!(!eff2.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));
    }

    #[test]
    fn restrict_by_user_base_empty_deny_wins() {
        // F: explicit deny in the base wins even when the base allow is empty
        // and the user explicitly allows the same range (deny precedence).
        let base = EgressPolicy {
            allow: AllowList::Unset,
            deny_cidrs: vec![(Ipv4Addr::new(192, 168, 110, 0), 24)],
            allow_public: true,
        };
        let eff = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(192, 168, 110, 0), 24)]);
        assert!(
            !eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))),
            "deny wins"
        );
        // A different allowed range still works; the denied range stays denied.
        let eff2 = EgressPolicy::restrict_by_user(&base, &[(Ipv4Addr::new(10, 0, 0, 0), 8)]);
        assert!(eff2.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 2, 2, 3))));
        assert!(!eff2.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));
    }

    #[test]
    fn acl_allow_list_state_matrix() {
        // P0: "Unset" (no allow restriction) and "Explicit(empty)" (upper
        // layers explicitly allow nothing in common) are different states.
        // The latter must never be re-expanded by a lower user ACL.
        let a = Ipv4Addr::new(10, 0, 0, 0);
        let b = Ipv4Addr::new(192, 168, 110, 0);
        let user_partial = [(Ipv4Addr::new(10, 1, 0, 0), 16)];
        let user_disjoint = [(Ipv4Addr::new(192, 168, 0, 0), 16)];

        // 1. base Unset + user Unset + allow_public=false: nothing allowed.
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Unset,
                deny_cidrs: Vec::new(),
                allow_public: false,
            },
            &[],
        );
        assert_eq!(eff.allow, AllowList::Unset);
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));

        // 2. base Unset + user Unset + allow_public=true: global unicast only.
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Unset,
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
            &[],
        );
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));

        // 3. base Unset + user Explicit: user allow is the effective allow (R1).
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Unset,
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
            &[(b, 24)],
        );
        assert_eq!(eff.allow, AllowList::Explicit(vec![(b, 24)]));
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));

        // 4. base Explicit + user Unset: base explicit governs.
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Explicit(vec![(a, 8)]),
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
            &[],
        );
        assert_eq!(eff.allow, AllowList::Explicit(vec![(a, 8)]));
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));

        // 5. base Explicit + user Explicit (partial overlap): intersection only.
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Explicit(vec![(a, 8)]),
                deny_cidrs: Vec::new(),
                allow_public: true,
            },
            &user_partial,
        );
        assert_eq!(
            eff.allow,
            AllowList::Explicit(vec![(Ipv4Addr::new(10, 1, 0, 0), 16)])
        );
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 2, 2, 3))));

        // 6. base Explicit + user Explicit (disjoint): Explicit(empty), not
        //    Unset and not the user's set; allow_public=false denies everything.
        let eff = EgressPolicy::restrict_by_user(
            &EgressPolicy {
                allow: AllowList::Explicit(vec![(a, 8)]),
                deny_cidrs: Vec::new(),
                allow_public: false,
            },
            &user_disjoint,
        );
        assert_eq!(eff.allow, AllowList::Explicit(vec![]));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));

        // 7. upper Explicit(empty) (from a prior disjoint intersection) stays
        //    Explicit(empty) when the lower user ACL is non-empty: no expansion.
        let upper_empty = EgressPolicy {
            allow: AllowList::Explicit(vec![]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let eff = EgressPolicy::restrict_by_user(&upper_empty, &user_disjoint);
        assert_eq!(eff.allow, AllowList::Explicit(vec![]));
        assert!(!eff.is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 110, 5))));
        // Even with allow_public=true the allow-list itself is still empty.
        let upper_empty_public = EgressPolicy {
            allow: AllowList::Explicit(vec![]),
            deny_cidrs: Vec::new(),
            allow_public: true,
        };
        let eff = EgressPolicy::restrict_by_user(&upper_empty_public, &user_disjoint);
        assert_eq!(eff.allow, AllowList::Explicit(vec![]));
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));

        // 8. deny overlap with the intersection: deny still wins.
        let base = EgressPolicy {
            allow: AllowList::Explicit(vec![(a, 8)]),
            deny_cidrs: vec![(Ipv4Addr::new(10, 1, 2, 0), 24)],
            allow_public: false,
        };
        let eff = EgressPolicy::restrict_by_user(&base, &user_partial);
        assert_eq!(
            eff.allow,
            AllowList::Explicit(vec![(Ipv4Addr::new(10, 1, 0, 0), 16)])
        );
        assert!(
            !eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))),
            "deny wins"
        );
        assert!(eff.is_allowed(IpAddr::V4(Ipv4Addr::new(10, 1, 3, 3))));

        // intersect_layers produces Explicit(empty) for disjoint explicit
        // layers and keeps the other side when one layer is Unset.
        let common = EgressPolicy {
            allow: AllowList::Explicit(vec![(a, 8)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let wstp = EgressPolicy {
            allow: AllowList::Explicit(vec![(b, 16)]),
            deny_cidrs: Vec::new(),
            allow_public: false,
        };
        let p = EgressPolicy::intersect_layers(&common, &wstp);
        assert_eq!(p.allow, AllowList::Explicit(vec![]));
        let p = EgressPolicy::intersect_layers(&common, &EgressPolicy::default());
        assert_eq!(p.allow, AllowList::Explicit(vec![(a, 8)]));
    }

    #[test]
    fn gateway_requires_port_and_explicit_allow() {
        let gw = GatewayConfig::new(Ipv4Addr::new(10, 100, 0, 1), vec![8080], vec![53]);
        let p = policy(&[(Ipv4Addr::new(10, 100, 0, 1), 32)], &[], false);
        assert_eq!(
            classify_gateway(Ipv4Addr::new(10, 100, 0, 1), 8080, &gw.tcp_ports, &p, &gw),
            GatewayVerdict::Local
        );
        assert_eq!(
            classify_gateway(Ipv4Addr::new(10, 100, 0, 1), 9090, &gw.tcp_ports, &p, &gw),
            GatewayVerdict::Denied
        );
        assert_eq!(
            classify_gateway(Ipv4Addr::new(10, 100, 0, 1), 53, &gw.udp_ports, &p, &gw),
            GatewayVerdict::Local
        );
        assert_eq!(
            classify_gateway(Ipv4Addr::new(10, 100, 0, 1), 5353, &gw.udp_ports, &p, &gw),
            GatewayVerdict::Denied
        );
        assert_eq!(
            classify_gateway(Ipv4Addr::new(8, 8, 8, 8), 8080, &gw.tcp_ports, &p, &gw),
            GatewayVerdict::External
        );
    }

    #[test]
    fn explicit_loopback_deny_wins_for_gateway() {
        let gw = GatewayConfig::new(Ipv4Addr::new(10, 100, 0, 1), vec![8080], vec![]);
        let p = policy(
            &[(Ipv4Addr::new(10, 100, 0, 1), 32)],
            &[(Ipv4Addr::new(127, 0, 0, 1), 32)],
            false,
        );
        assert_eq!(
            classify_gateway(Ipv4Addr::new(10, 100, 0, 1), 8080, &gw.tcp_ports, &p, &gw),
            GatewayVerdict::Denied
        );
    }

    #[test]
    fn dns_gateway_allowed_prefers_local() {
        let gw = GatewayConfig::new(Ipv4Addr::new(10, 100, 0, 1), vec![8080], vec![]);
        let p = policy(&[(Ipv4Addr::new(10, 100, 0, 1), 32)], &[], false);
        let cands = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), 8080),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 8080),
        ];
        let plan = plan_dns_candidates(&cands, 8080, &p, Some(&gw));
        assert_eq!(plan.gateway_candidate, Some(cands[0]));
        assert_eq!(choose_connect(&plan), ConnectChoice::LocalGateway);
    }

    #[test]
    fn dns_gateway_denied_never_falls_back() {
        let gw = GatewayConfig::new(Ipv4Addr::new(10, 100, 0, 1), vec![8080], vec![]);
        // 8.8.8.8 is allowed as external, but the gateway IP is denied.
        let p = policy(&[(Ipv4Addr::new(127, 0, 0, 1), 32)], &[], true);
        let cands = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 100, 0, 1)), 8080),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 8080),
        ];
        let plan = plan_dns_candidates(&cands, 8080, &p, Some(&gw));
        assert!(plan.gateway_denied);
        assert!(plan.external_allowed.contains(&cands[1]));
        assert_eq!(choose_connect(&plan), ConnectChoice::Denied);
    }

    use std::sync::Arc;
    use std::time::Instant;
    use tokio::io::duplex;
    use tokio::net::TcpListener;

    use super::{BoxedStream, ResolverContext};

    struct MockResolver {
        behavior: &'static str,
        stream: Arc<std::sync::Mutex<Option<BoxedStream>>>,
        seen: Arc<std::sync::Mutex<Option<ResolverContext>>>,
    }

    impl InternalResolver for MockResolver {
        fn resolve(&self, ctx: ResolverContext) -> ResolveFuture {
            *self.seen.lock().unwrap() = Some(ctx.clone());
            let behavior = self.behavior;
            let stream = self.stream.clone();
            Box::pin(async move {
                match behavior {
                    "some" => {
                        let s = stream.lock().unwrap().take().expect("mock stream");
                        Ok(Some(s))
                    }
                    "none" => Ok(None),
                    _ => Err(io::Error::other("internal unavailable")),
                }
            })
        }
    }

    fn mock_context(
        addr: &str,
        port: u16,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        deadline: Instant,
    ) -> ResolverContext {
        ResolverContext {
            addr: addr.to_string(),
            port,
            principal: "alice".to_string(),
            session_id: 42,
            authz_generation: 7,
            policy: EgressPolicy::default(),
            binding: SessionBinding::unbound(),
            deadline,
            cancel,
        }
    }

    async fn tcp_echo_addr() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    loop {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if stream.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn internal_resolver_some_prevents_external_path() {
        // Generic stream: the resolver contract does not require OS TcpStream.
        let (mut client_side, server_side) = duplex(64);
        let resolver = MockResolver {
            behavior: "some",
            stream: Arc::new(std::sync::Mutex::new(Some(Box::pin(server_side)))),
            seen: Arc::new(std::sync::Mutex::new(None)),
        };
        // The destination is not allowed externally; only the internal
        // resolver can serve it.
        let policy = policy(&[(Ipv4Addr::new(127, 0, 0, 1), 32)], &[], false);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = mock_context(
            "10.100.0.10",
            8080,
            Arc::clone(&cancel),
            Instant::now() + Duration::from_secs(2),
        );
        let mut s = connect_egress_with_internal(
            ctx,
            &policy,
            None,
            Some(&resolver),
            Duration::from_secs(2),
        )
        .await
        .expect("internal resolver stream");
        s.write_all(b"internal").await.unwrap();
        let mut buf = [0u8; 8];
        client_side.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"internal");

        let seen = resolver.seen.lock().unwrap().clone().expect("seen ctx");
        assert_eq!(seen.principal, "alice");
        assert_eq!(seen.session_id, 42);
        assert_eq!(seen.authz_generation, 7);
        assert_eq!(seen.addr, "10.100.0.10");
        assert_eq!(seen.port, 8080);
        assert!(!seen.cancel.load(std::sync::atomic::Ordering::SeqCst));
        assert!(seen.deadline > Instant::now());
    }

    #[tokio::test]
    async fn internal_resolver_none_falls_through_to_external() {
        let echo = tcp_echo_addr().await;
        let resolver = MockResolver {
            behavior: "none",
            stream: Arc::new(std::sync::Mutex::new(None)),
            seen: Arc::new(std::sync::Mutex::new(None)),
        };
        let policy = policy(&[(Ipv4Addr::new(127, 0, 0, 1), 32)], &[], false);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = mock_context(
            &echo.ip().to_string(),
            echo.port(),
            Arc::clone(&cancel),
            Instant::now() + Duration::from_secs(2),
        );
        let mut s = connect_egress_with_internal(
            ctx,
            &policy,
            None,
            Some(&resolver),
            Duration::from_secs(2),
        )
        .await
        .expect("external path after None");
        s.write_all(b"external").await.unwrap();
        let mut buf = [0u8; 8];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"external");

        let seen = resolver.seen.lock().unwrap().clone().expect("seen ctx");
        assert_eq!(seen.principal, "alice");
        assert_eq!(seen.session_id, 42);
        assert_eq!(seen.authz_generation, 7);
    }

    #[tokio::test]
    async fn internal_resolver_err_does_not_fall_back() {
        let echo = tcp_echo_addr().await;
        let resolver = MockResolver {
            behavior: "err",
            stream: Arc::new(std::sync::Mutex::new(None)),
            seen: Arc::new(std::sync::Mutex::new(None)),
        };
        let policy = policy(&[(Ipv4Addr::new(127, 0, 0, 1), 32)], &[], false);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx = mock_context(
            &echo.ip().to_string(),
            echo.port(),
            cancel,
            Instant::now() + Duration::from_secs(2),
        );
        let err = connect_egress_with_internal(
            ctx,
            &policy,
            None,
            Some(&resolver),
            Duration::from_secs(2),
        )
        .await
        .expect_err("internal error must not fall back to external");
        assert_eq!(err.kind(), io::ErrorKind::Other);
    }

    #[tokio::test]
    async fn relay_bidirectional_one_way_half_close_keeps_reverse_open() {
        let (ab, ba) = PipeStream::pair(16, 1024);
        let (cd, dc) = PipeStream::pair(16, 1024);
        // The peers are split so the test can half-close only their write
        // sides, which is what produces EOF on the relay's read side.
        let (mut ba_read, mut ba_write) = tokio::io::split(ba);
        let (mut dc_read, mut dc_write) = tokio::io::split(dc);

        let relay = tokio::spawn(async move {
            relay_bidirectional(ab, cd, RelayLimits::idle_after(Duration::from_secs(5)), 0).await
        });

        // a -> b: write on the peer, read on the other side of the pair.
        ba_write.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        dc_read.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        // b -> a before the half-close.
        dc_write.write_all(b"pong").await.unwrap();
        let mut buf2 = [0u8; 4];
        ba_read.read_exact(&mut buf2).await.unwrap();
        assert_eq!(&buf2, b"pong");

        // Half-close the a -> b direction after its data was delivered.
        ba_write.shutdown().await.unwrap();

        // The reverse b -> a direction must still work after the forward EOF.
        dc_write.write_all(b"after").await.unwrap();
        let mut buf3 = [0u8; 5];
        ba_read.read_exact(&mut buf3).await.unwrap();
        assert_eq!(&buf3, b"after");

        // Half-close b -> a; both directions should settle cleanly.
        dc_write.shutdown().await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), relay)
            .await
            .expect("relay did not finish")
            .expect("relay task join");
        res.expect("relay should return Ok after clean half-closes");
    }

    #[tokio::test]
    async fn relay_bidirectional_one_way_half_close_keeps_task_pending() {
        // The no-Yamux polling relay path (mode "relay", RelayKind::Raw)
        // uses relay_bidirectional: a clean EOF half-close on one side
        // stops only that direction; the reverse direction stays open
        // and the relay task stays pending until the other side
        // half-closes too. This test separates normal data send/receive
        // from the EOF/resource-release state.
        let (ab, ba) = PipeStream::pair(16, 1024);
        let (cd, dc) = PipeStream::pair(16, 1024);
        // The peers are split so the test can half-close only their write
        // sides, which is what produces EOF on the relay's read side.
        let (mut ba_read, mut ba_write) = tokio::io::split(ba);
        let (mut dc_read, mut dc_write) = tokio::io::split(dc);

        let relay =
            tokio::spawn(
                async move { relay_bidirectional(ab, cd, RelayLimits::disabled(), 0).await },
            );

        // Normal data A -> B.
        ba_write.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        dc_read.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        // Normal data B -> A.
        dc_write.write_all(b"pong").await.unwrap();
        let mut buf2 = [0u8; 4];
        ba_read.read_exact(&mut buf2).await.unwrap();
        assert_eq!(&buf2, b"pong");

        // Half-close the a -> b direction after its data was delivered.
        ba_write.shutdown().await.unwrap();

        // The reverse b -> a direction must still work after the forward EOF.
        dc_write.write_all(b"after").await.unwrap();
        let mut buf3 = [0u8; 5];
        ba_read.read_exact(&mut buf3).await.unwrap();
        assert_eq!(&buf3, b"after");

        // While only the a -> b direction is half-closed, the relay task
        // must stay pending: the reverse direction is still open, so the
        // direction tasks and the relay task have not been released.
        assert!(
            !relay.is_finished(),
            "relay must stay pending while only one side half-closed"
        );

        // Half-close b -> a; both directions settled and the relay task
        // finishes with Ok (clean resource release).
        dc_write.shutdown().await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), relay)
            .await
            .expect("relay did not finish")
            .expect("relay task join");
        res.expect("relay should return Ok after clean half-closes");
    }

    #[tokio::test]
    async fn relay_bidirectional_normal_data_receive_eof_task_join() {
        // Normal data exchange followed by clean half-closes: verify data
        // completeness (both directions), receive-side EOF after all data
        // is consumed, and the relay task joining Ok, all under finite
        // deadlines.
        let (ab, ba) = PipeStream::pair(16, 1024);
        let (cd, dc) = PipeStream::pair(16, 1024);
        // The peers are split so the test can half-close only their write
        // sides, which is what makes the relay observe EOF.
        let (mut ba_read, mut ba_write) = tokio::io::split(ba);
        let (mut dc_read, mut dc_write) = tokio::io::split(dc);

        let relay =
            tokio::spawn(
                async move { relay_bidirectional(ab, cd, RelayLimits::disabled(), 0).await },
            );

        // A -> B: ping.
        ba_write.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        dc_read.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        // B -> A: pong.
        dc_write.write_all(b"pong").await.unwrap();
        let mut buf2 = [0u8; 4];
        ba_read.read_exact(&mut buf2).await.unwrap();
        assert_eq!(&buf2, b"pong");

        // Normal data exchange does not terminate the relay task.
        assert!(
            !relay.is_finished(),
            "relay must stay pending while no EOF has occurred"
        );

        // Half-close both write sides (A EOF, B EOF).
        ba_write.shutdown().await.unwrap();
        dc_write.shutdown().await.unwrap();

        // The receive side of B (dc_read) observes EOF only after the
        // A -> B data was consumed; ba_read likewise after B -> A data.
        let mut eof_buf = [0u8; 1];
        let n = tokio::time::timeout(Duration::from_secs(5), dc_read.read(&mut eof_buf))
            .await
            .expect("dc_read EOF read timed out")
            .expect("dc_read read");
        assert_eq!(
            n, 0,
            "dc_read must observe EOF after consuming all A->B data"
        );
        let n2 = tokio::time::timeout(Duration::from_secs(5), ba_read.read(&mut eof_buf))
            .await
            .expect("ba_read EOF read timed out")
            .expect("ba_read read");
        assert_eq!(
            n2, 0,
            "ba_read must observe EOF after consuming all B->A data"
        );

        // Relay task joins Ok within a finite deadline (clean resource release).
        let res = tokio::time::timeout(Duration::from_secs(5), relay)
            .await
            .expect("relay did not finish")
            .expect("relay task join");
        res.expect("relay should return Ok after clean half-closes");
    }

    #[tokio::test]
    async fn relay_bidirectional_one_way_abnormal_cancels_reverse() {
        use std::pin::Pin;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll};
        use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

        struct FaultyA;
        impl AsyncRead for FaultyA {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "test forward reset",
                )))
            }
        }
        impl AsyncWrite for FaultyA {
            fn poll_write(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        struct DropReader(Arc<AtomicBool>);
        impl Drop for DropReader {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        impl AsyncRead for DropReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                // Block until the reverse task is aborted (test-only).
                Poll::Pending
            }
        }

        struct ReverseB {
            reader: DropReader,
        }
        impl AsyncRead for ReverseB {
            fn poll_read(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Pin::new(&mut self.get_mut().reader).poll_read(cx, buf)
            }
        }
        impl AsyncWrite for ReverseB {
            fn poll_write(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let flag = Arc::new(AtomicBool::new(false));
        let a = FaultyA;
        let b = ReverseB {
            reader: DropReader(Arc::clone(&flag)),
        };
        let start = std::time::Instant::now();
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            relay_bidirectional(a, b, RelayLimits::idle_after(Duration::from_secs(30)), 0),
        )
        .await;
        let elapsed = start.elapsed();
        assert!(res.is_ok(), "relay should return promptly, not hang");
        assert!(
            res.unwrap().is_err(),
            "forward reset must propagate as an error"
        );
        assert!(
            flag.load(Ordering::SeqCst),
            "reverse task must be canceled/aborted on forward error"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "abnormal must not wait for the idle timeout (elapsed {elapsed:?})"
        );
    }

    #[tokio::test]
    async fn internal_resolver_cancel_or_deadline_fails_closed() {
        let echo = tcp_echo_addr().await;
        let policy = policy(&[(Ipv4Addr::new(127, 0, 0, 1), 32)], &[], false);
        // Pre-cancelled: must not call the external path.
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let ctx = mock_context(
            &echo.ip().to_string(),
            echo.port(),
            Arc::clone(&cancel),
            Instant::now() + Duration::from_secs(2),
        );
        let err = connect_egress_with_internal(ctx, &policy, None, None, Duration::from_secs(2))
            .await
            .expect_err("cancelled context must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);

        // Expired deadline: must not fall back to external.
        let cancel2 = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ctx2 = mock_context(
            &echo.ip().to_string(),
            echo.port(),
            cancel2,
            Instant::now() - Duration::from_secs(1),
        );
        let err2 = connect_egress_with_internal(ctx2, &policy, None, None, Duration::from_secs(2))
            .await
            .expect_err("expired deadline must fail closed");
        assert_eq!(err2.kind(), io::ErrorKind::TimedOut);
    }

    struct ZeroReader;

    impl AsyncRead for ZeroReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            buf.clear();
            Poll::Ready(Ok(()))
        }
    }

    struct ScriptWriter {
        flush: Option<std::io::Error>,
        shutdown: Option<std::io::Error>,
        pending_flush: bool,
    }

    fn ready_result(err: Option<std::io::Error>) -> std::io::Result<()> {
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    impl AsyncWrite for ScriptWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(0))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            if this.pending_flush {
                Poll::Pending
            } else {
                Poll::Ready(ready_result(this.flush.take()))
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            let this = self.get_mut();
            Poll::Ready(ready_result(this.shutdown.take()))
        }
    }

    #[tokio::test]
    async fn copy_idle_eof_clean_flush_shutdown_succeeds() {
        let mut r = ZeroReader;
        let mut w = ScriptWriter {
            flush: None,
            shutdown: None,
            pending_flush: false,
        };
        copy_idle(&mut r, &mut w, Duration::from_secs(1))
            .await
            .expect("clean EOF flush/shutdown");
    }

    #[tokio::test]
    async fn copy_idle_eof_flush_error_propagates() {
        let mut r = ZeroReader;
        let mut w = ScriptWriter {
            flush: Some(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "flush fail",
            )),
            shutdown: None,
            pending_flush: false,
        };
        let err = copy_idle(&mut r, &mut w, Duration::from_secs(1))
            .await
            .expect_err("flush error must propagate");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn copy_idle_eof_flush_timeout_propagates() {
        let mut r = ZeroReader;
        let mut w = ScriptWriter {
            flush: None,
            shutdown: None,
            pending_flush: true,
        };
        let err = copy_idle(&mut r, &mut w, Duration::from_millis(20))
            .await
            .expect_err("flush timeout must propagate");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("flush timeout"));
    }

    #[tokio::test]
    async fn copy_idle_eof_shutdown_error_propagates() {
        let mut r = ZeroReader;
        let mut w = ScriptWriter {
            flush: None,
            shutdown: Some(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "shutdown fail",
            )),
            pending_flush: false,
        };
        let err = copy_idle(&mut r, &mut w, Duration::from_secs(1))
            .await
            .expect_err("shutdown error must propagate");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionAborted);
    }
}
