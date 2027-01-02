//! Configuration schema, defaults, loading, and validation (AGENTS.md §7.1).
//!
//! Unknown keys, out-of-range values, duplicates, and unreadable files are hard
//! errors. Relative paths are resolved against the config file's directory.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: Server,
    #[serde(default)]
    pub tls: Tls,
    #[serde(default)]
    pub auth: Auth,
    #[serde(default)]
    pub network: Network,
    #[serde(default)]
    pub egress: Egress,
    #[serde(default)]
    pub limits: Limits,
    /// Optional WSTP Maintenance Sidecar (absent = disabled, the
    /// default for every pre-existing SSTP config).
    #[serde(default)]
    pub wstp: Option<WstpCfg>,
    /// Experimental/internal memory-only L2 lifecycle table (AGENTS.md
    /// §15.3; docs/V0_2_0_U4_INTERNAL_L2.md). Absent = disabled
    /// (`None`). It describes in-memory VNI/segment/port-role entries only:
    /// no VTEP, NIC, TUN, socket, router, or NAT. A present-but-invalid
    /// table is a config error (fail closed, no fallback). `[network.vxlan]`
    /// is the L3 uplink and never fills this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_lifecycle: Option<L2LifecycleCfg>,
    /// Real UDP/VXLAN underlay for one explicit `[l2_lifecycle]` port
    /// (review 8289251789 C). Absent or `enabled = false` = disabled and no
    /// socket. When enabled it requires the L2 lifecycle and names one
    /// existing VXLAN-role port; it never implies an L2 lifecycle and is not
    /// converted from `[network.vxlan]` (the separate L3 uplink).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_vxlan: Option<L2VxlanCfg>,
    /// Real wiring of one explicit Ethernet L2 port into the existing Router
    /// (review 8305215872 B–D). Absent or `enabled = false` = disabled
    /// (default). Requires `[l2_lifecycle]` and validates the port/prefix
    /// plan; no TUN/VTEP/new privileges are implied beyond the port's existing
    /// underlay. Skipped from TOML output while disabled, so generated and
    /// existing configs keep their exact shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub l2_vpn: Option<L2VpnCfg>,
    /// Experimental/internal SOCKS5 CONNECT entry (AGENTS.md §15.3 LOC-01).
    /// Absent or `enabled = false` = no listener/socket/runtime change
    /// (default). Static validation only; `serve` does not wire this entry
    /// until a separate local issuance/authorization contract exists.
    /// Skipped from TOML output while disabled, so generated/existing configs
    /// keep their exact shape.
    #[serde(default, skip_serializing_if = "is_disabled_local_entry")]
    pub local_entry: LocalEntryCfg,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Set false for a WSTP-only server (no SSTP listener/TLS/PPP).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_max_clients")]
    pub max_clients: usize,
    /// Maximum concurrent unauthenticated (pre-auth) connections. 1..=4096.
    #[serde(default = "default_max_unauth")]
    pub max_unauthenticated: usize,
}

fn default_max_unauth() -> usize {
    32
}

fn default_listen() -> String {
    "127.0.0.1:8443".into()
}

fn default_max_clients() -> usize {
    16
}

fn is_true(b: &bool) -> bool {
    *b
}

/// `[wstp]` section: Maintenance Sidecar (experimental/wstp crate).
/// Absent section or enabled=false => no WSTP listener/tasks at all.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WstpCfg {
    #[serde(default)]
    pub enabled: bool,
    /// Bind address for the Engine.IO listener (default 127.0.0.1:18081).
    #[serde(default)]
    pub listen: Option<String>,
    /// Engine.IO HTTP path (default /engine.io).
    #[serde(default)]
    pub path: Option<String>,
    /// "ws" | "polling" | "both" (default both).
    #[serde(default)]
    pub transport: Option<String>,
    /// Server key pair file prefix: "<prefix>.pkcs8.der" + "<prefix>.spki.der".
    pub key_prefix: String,
    /// Users file (default: auth.users_file, the shared users.toml).
    #[serde(default)]
    pub users_file: Option<String>,
    #[serde(default = "default_wstp_reload")]
    pub reload_sec: u64,
    #[serde(default = "default_wstp_max_sessions")]
    pub max_sessions: usize,
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
    /// Optional outer TLS (wss/https termination by this process).
    #[serde(default)]
    pub outer_tls_cert: Option<String>,
    #[serde(default)]
    pub outer_tls_key: Option<String>,
}

fn default_wstp_reload() -> u64 {
    5
}
fn default_wstp_max_sessions() -> usize {
    64
}

/// Resolved [wstp] configuration.
#[derive(Debug, Clone)]
pub struct ResolvedWstp {
    pub outer_tls: Option<(PathBuf, PathBuf)>,
    pub listen: SocketAddr,
    pub path: Option<String>,
    pub transport: String,
    pub key_prefix: PathBuf,
    pub users_file: PathBuf,
    pub reload_sec: u64,
    pub max_sessions: usize,
    pub allow_cidrs: Vec<(Ipv4Addr, u8)>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    #[serde(default)]
    pub cert_file: String,
    #[serde(default)]
    pub key_file: String,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default = "default_reload_interval")]
    pub reload_interval_sec: u64,
}

fn default_reload_interval() -> u64 {
    30
}

impl Default for Tls {
    fn default() -> Self {
        Self {
            cert_file: String::new(),
            key_file: String::new(),
            server_name: None,
            reload_interval_sec: default_reload_interval(),
        }
    }
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            mode: AuthMode::default(),
            users_file: "users.toml".into(),
            max_parallel_hashes: default_max_parallel_hashes(),
            saslauthd: None,
            max_attempts: default_max_attempts(),
            lockout_sec: default_lockout_sec(),
            global_max_attempts: default_global_max_attempts(),
            max_tracked_users: default_max_tracked_users(),
        }
    }
}

impl Default for Network {
    fn default() -> Self {
        Self {
            subnet: "10.100.0.0/24".into(),
            server_ip: "10.100.0.1".into(),
            pool_start: "10.100.0.100".into(),
            pool_end: "10.100.0.199".into(),
            dns: Vec::new(),
            mru: default_mru(),
            client_to_client: true,
            external_access: true,
            nat: Nat::default(),
            gateway: Gateway::default(),
            vxlan: None,
        }
    }
}

/// Whole-listener PPP authentication mode (AGENTS.md §15.1). Selected only by
/// explicit server configuration; never changed by peer input or negotiation.
/// Absent in old configs means the legacy `mschapv2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum AuthMode {
    #[serde(rename = "mschapv2")]
    #[default]
    Mschapv2,
    #[serde(rename = "pap_argon2id")]
    PapArgon2id,
    #[serde(rename = "pap_saslauthd")]
    PapSaslauthd,
    /// Super Crazy mode (AGENDA §10.2.6): dummy passwords in
    /// plaintext for manual PAP testing only. Debug builds only,
    /// loopback only, plus the explicit startup flag (serve.rs).
    #[serde(rename = "pap_debug_plaintext")]
    PapDebugPlaintext,
}

impl AuthMode {
    /// The LCP Authentication-Protocol option value for this mode
    /// (PAP has no algorithm subfield, MS-CHAPv2 carries algorithm 0x81).
    pub fn lcp_auth_protocol(self) -> &'static [u8] {
        match self {
            AuthMode::Mschapv2 => &[0xC2, 0x23, 0x81],
            _ => &[0xC0, 0x23],
        }
    }

    pub fn is_pap(self) -> bool {
        !matches!(self, AuthMode::Mschapv2)
    }
}

fn default_auth_mode() -> AuthMode {
    AuthMode::Mschapv2
}
fn default_max_parallel_hashes() -> usize {
    2
}

/// `[auth.saslauthd]` subsection (only valid with mode = "pap_saslauthd").
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SaslauthdConfig {
    pub socket_path: String,
    pub service: String,
    #[serde(default)]
    pub realm: String,
    /// UID the saslauthd broker process must run as (checked via peer
    /// credentials before any credential is sent; see saslauthd module).
    pub expected_peer_uid: u32,
    #[serde(default = "default_sasl_timeout")]
    pub timeout_sec: u64,
    #[serde(default = "default_sasl_inflight")]
    pub max_inflight: usize,
    #[serde(default)]
    pub admission: SaslAdmission,
}

fn default_sasl_timeout() -> u64 {
    5
}
fn default_sasl_inflight() -> usize {
    4
}

/// Who may attempt saslauthd-backed PAP (AGENTS.md §15.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum SaslAdmission {
    /// Only users present (and enabled) in users.toml are delegated; the
    /// local file carries no credential material for them.
    #[serde(rename = "local_allowlist")]
    #[default]
    LocalAllowlist,
    /// Backend success also authorizes users with no local entry (dynamic
    /// IP allocation); local disabled/fixed-IP/one-session limits still apply.
    #[serde(rename = "backend_authorized")]
    BackendAuthorized,
}

/// Resolved saslauthd settings (absolute socket path).
#[derive(Debug, Clone)]
pub struct ResolvedSaslauthd {
    pub socket_path: PathBuf,
    pub service: String,
    pub realm: String,
    pub expected_peer_uid: u32,
    pub timeout_sec: u64,
    pub max_inflight: usize,
    pub admission: SaslAdmission,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    #[serde(default = "default_auth_mode")]
    pub mode: AuthMode,
    pub users_file: String,
    /// Concurrent Argon2id verifications (pap_argon2id only). 1..=4.
    #[serde(default = "default_max_parallel_hashes")]
    pub max_parallel_hashes: usize,
    #[serde(default)]
    pub saslauthd: Option<SaslauthdConfig>,
    /// Per-user MS-CHAPv2 failures before a temporary lockout. 1..=100.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// Lockout duration (seconds) after exceeding max_attempts. 1..=86400.
    #[serde(default = "default_lockout_sec")]
    pub lockout_sec: u64,
    /// Global failures within lockout_sec before new attempts are rejected.
    #[serde(default = "default_global_max_attempts")]
    pub global_max_attempts: u32,
    /// Cap on tracked usernames (known + unknown) so the table cannot grow
    /// without bound. 1..=100000.
    #[serde(default = "default_max_tracked_users")]
    pub max_tracked_users: usize,
}

fn default_max_attempts() -> u32 {
    5
}
fn default_lockout_sec() -> u64 {
    300
}
fn default_global_max_attempts() -> u32 {
    1000
}
fn default_max_tracked_users() -> usize {
    1024
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub subnet: String,
    pub server_ip: String,
    pub pool_start: String,
    pub pool_end: String,
    #[serde(default)]
    pub dns: Vec<String>,
    #[serde(default = "default_mru")]
    pub mru: usize,
    #[serde(default = "default_true")]
    pub client_to_client: bool,
    #[serde(default = "default_true")]
    pub external_access: bool,
    #[serde(default)]
    pub nat: Nat,
    #[serde(default)]
    pub gateway: Gateway,
    /// Optional userspace VXLAN uplink (AGENTS.md §15.3). Absent = disabled;
    /// `enabled = false` also creates no socket.
    #[serde(default)]
    pub vxlan: Option<VxlanConfig>,
}

/// `[network.vxlan]` raw config (single fixed VTEP / fixed VNI).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VxlanConfig {
    #[serde(default)]
    pub enabled: bool,
    pub bind: String,
    pub peer: String,
    pub vni: u32,
    pub link_cidr: String,
    pub local_ip: String,
    pub local_mac: String,
    pub gateway_ip: String,
    pub gateway_mac: String,
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default = "default_underlay_mtu")]
    pub underlay_mtu: usize,
    /// Explicit new-inbound allowances (default empty = deny all new flows).
    #[serde(default)]
    pub ingress_allow: Vec<VxlanIngressRule>,
}

/// One `[network.vxlan.ingress_allow]` rule (AGENTS.md §15.3.1).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VxlanIngressRule {
    pub source_cidr: String,
    pub destination_cidr: String,
    /// "tcp" | "udp" | "icmp_echo"
    pub protocol: String,
    #[serde(default)]
    pub destination_ports: Vec<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressProto {
    Tcp,
    Udp,
    IcmpEcho,
}

#[derive(Debug, Clone)]
pub struct ResolvedIngressRule {
    pub source: (Ipv4Addr, u8),
    pub destination: (Ipv4Addr, u8),
    pub protocol: IngressProto,
    pub ports: Vec<u16>,
}

fn default_underlay_mtu() -> usize {
    1500
}

/// Resolved VXLAN uplink settings (validated; present only when enabled).
#[derive(Debug, Clone)]
pub struct ResolvedVxlan {
    pub bind: SocketAddr,
    pub peer: SocketAddr,
    pub vni: u32,
    pub link_cidr: (Ipv4Addr, u8),
    pub local_ip: Ipv4Addr,
    pub local_mac: [u8; 6],
    pub gateway_ip: Ipv4Addr,
    pub gateway_mac: [u8; 6],
    pub routes: Vec<(Ipv4Addr, u8)>,
    pub underlay_mtu: usize,
    pub ingress_allow: Vec<ResolvedIngressRule>,
}

/// `[l2_vxlan]` — real UDP/VXLAN underlay for explicit `[l2_lifecycle]`
/// VXLAN-role ports (review 8289251789 C, extended by 8298218292 C).
///
/// This is the only place a UDP socket is created for the in-memory L2 core:
/// each enabled entry gets one ordinary UDP socket bound to its own `bind`
/// and addressed to its own `peer` with an explicit destination port (4789
/// by convention; the source port is the bound local port and is not assumed
/// fixed). `underlay_mtu` is the IPv4 MTU of the underlay (default 1500);
/// the adapter enforces inner Ethernet <= underlay_mtu - 36 (1464-octet
/// Ethernet frame at 1500) and inner IPv4 <= underlay_mtu - 50 (1450-octet
/// inner IP at 1500), and caps `underlay_mtu` at 16420 so the inner Ethernet
/// stays within the Core 16384-octet frame cap. `peer` must be a unicast IPv4
/// address with a non-zero port; `bind` must be IPv4 (wildcard or a specific
/// unicast address, not multicast/broadcast) with a non-zero port. The peer
/// IP is a routing/scope check, not cryptographic authentication; the underlay
/// must be trusted/managed. No dynamic VTEP discovery, no L3/VNI sharing with
/// the L3 uplink, and no TUN/NIC/raw socket. Absent or `enabled = false` is
/// disabled (no socket).
///
/// Two input forms are accepted and mutually exclusive: the legacy single
/// `bind/peer/vni/port` (one entry, table-wide `underlay_mtu`) and the bounded
/// `[[l2_vxlan.ports]]` list (review 8298218292 C), whose optional per-entry
/// `underlay_mtu` overrides the table default. Every entry needs its own
/// `[l2_lifecycle]` VNI/port with role `vxlans`; duplicate binds, overlapping
/// binds on one UDP port (including against the L3 uplink) and more than
/// [`L2_VXLAN_MAX_PORTS`] entries are config errors. One connector owns one
/// port; shared-socket multi-peer/VNI demux is a separate design task.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2VxlanCfg {
    #[serde(default)]
    pub enabled: bool,
    /// Multi-port form (review 8298218292 C); empty = the legacy single form.
    #[serde(default)]
    pub ports: Vec<L2VxlanPortCfg>,
    #[serde(default)]
    pub bind: Option<String>,
    #[serde(default)]
    pub peer: Option<String>,
    #[serde(default)]
    pub vni: Option<u32>,
    #[serde(default)]
    pub port: Option<u32>,
    #[serde(default = "default_underlay_mtu")]
    pub underlay_mtu: usize,
}

/// One explicit UDP/VXLAN underlay port (review 8298218292 C).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2VxlanPortCfg {
    pub bind: String,
    pub peer: String,
    pub vni: u32,
    pub port: u32,
    /// Optional per-port MTU; absent uses `[l2_vxlan] underlay_mtu`.
    #[serde(default)]
    pub underlay_mtu: Option<usize>,
}

/// `[l2_vpn]` — real wiring of one explicit Ethernet L2 port into the existing
/// L3 Router (review 8305215872 B–D). Absent or `enabled = false` = disabled
/// and no port/task/route/socket.
///
/// The named port must be an existing `ethernet` port of `[l2_lifecycle]`; the
/// routed prefix must be disjoint from the link segment and the VPN subnet and
/// must not be /0. This does not imply a VTEP/TUN/raw socket: the port's
/// existing configured underlay carries frames, and the Router/NAT/ACL remain
/// the single policy point. A present-but-invalid table is a config error
/// (fail closed, no fallback).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2VpnCfg {
    #[serde(default)]
    pub enabled: bool,
    pub vni: u32,
    pub port: u32,
    pub link_mac: String,
    pub router_ip: String,
    pub router_mac: String,
    /// Router address in the VPN subnet; it never sources egress.
    pub router_vpn_ip: String,
    /// Link segment (on-link) network address and prefix.
    pub subnet: String,
    pub prefix: u8,
    /// Routed prefix reachable behind `gateway_ip`.
    pub remote_prefix: String,
    /// On-link next hop for `remote_prefix`; its MAC is learned by ARP.
    pub gateway_ip: String,
    #[serde(default = "default_l2_vpn_neighbors")]
    pub max_neighbors: usize,
    #[serde(default = "default_l2_vpn_neighbor_ttl")]
    pub neighbor_ttl_sec: u64,
    #[serde(default = "default_l2_vpn_pending_arp")]
    pub max_pending_arp: usize,
    #[serde(default = "default_l2_vpn_arp_ttl")]
    pub arp_ttl_sec: u64,
}

fn default_l2_vpn_neighbors() -> usize {
    16
}

fn default_l2_vpn_neighbor_ttl() -> u64 {
    300
}

fn default_l2_vpn_pending_arp() -> usize {
    8
}

fn default_l2_vpn_arp_ttl() -> u64 {
    30
}

/// Resolved `[l2_vpn]` table: the adapter config (link segment, VPN subnet,
/// routed prefix, gateway, ARP bounds) plus the explicit port identity.
#[derive(Debug, Clone)]
pub struct ResolvedL2Vpn {
    pub adapter: crate::l2_adapter::AdapterConfig,
    pub remote_prefix: (Ipv4Addr, u8),
    pub vni: u32,
    pub port: u32,
}

fn parse_mac_strict(s: &str, what: &str) -> Result<[u8; 6], String> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return Err(format!(
            "{what}: expected 6 hex octets separated by ':', got '{s}'"
        ));
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        mac[i] = u8::from_str_radix(p, 16)
            .map_err(|_| format!("{what}: invalid octet '{p}' in '{s}'"))?;
    }
    if mac == [0u8; 6] {
        return Err(format!("{what}: MAC '{s}' is all-zero"));
    }
    if mac[0] & 0x01 != 0 {
        return Err(format!("{what}: MAC '{s}' is multicast"));
    }
    Ok(mac)
}

fn cidr_mask(prefix: u8) -> Option<u32> {
    if prefix > 32 {
        return None;
    }
    Some(if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    })
}

fn cidr_contains(net: Ipv4Addr, prefix: u8, other: Ipv4Addr, other_prefix: u8) -> Option<bool> {
    let a = cidr_mask(prefix)?;
    let b = cidr_mask(other_prefix)?;
    Some((u32::from(net) & a) == (u32::from(other) & b))
}

fn cidrs_overlap(a_net: Ipv4Addr, a_prefix: u8, b_net: Ipv4Addr, b_prefix: u8) -> bool {
    cidr_contains(a_net, a_prefix, b_net, b_prefix).unwrap_or(false)
}

fn resolve_l2_vpn(
    raw: &Config,
    vpn_net: Ipv4Addr,
    vpn_prefix: u8,
) -> Result<Option<ResolvedL2Vpn>, String> {
    let Some(cfg) = &raw.l2_vpn else {
        return Ok(None);
    };
    if !cfg.enabled {
        return Ok(None);
    }
    let links = raw
        .l2_lifecycle
        .as_ref()
        .ok_or("l2_vpn requires an explicit [l2_lifecycle] table")?;
    let link = links
        .links
        .iter()
        .find(|l| l.vni == cfg.vni)
        .ok_or_else(|| {
            format!(
                "l2_vpn: vni {} is not present in [l2_lifecycle] links",
                cfg.vni
            )
        })?;
    if !link
        .ports
        .iter()
        .any(|p| p.port == cfg.port && p.role == L2PortRole::Ethernet)
    {
        return Err(format!(
            "l2_vpn: vni {} port {} is not an ethernet port of the L2 lifecycle",
            cfg.vni, cfg.port
        ));
    }
    let link_net: Ipv4Addr = cfg
        .subnet
        .parse()
        .map_err(|_| format!("l2_vpn.subnet '{}' is not an IPv4 address", cfg.subnet))?;
    if cfg.prefix > 32 {
        return Err("l2_vpn.prefix must be 0..=32".into());
    }
    // remote_prefix is a network address + prefix: parse it once as CIDR so
    // the routed prefix is explicit and non-overlapping.
    let (remote_net, remote_prefix) = parse_l2_cidr(&cfg.remote_prefix, "l2_vpn.remote_prefix")?;
    let gateway_ip: Ipv4Addr = cfg.gateway_ip.parse().map_err(|_| {
        format!(
            "l2_vpn.gateway_ip '{}' is not an IPv4 address",
            cfg.gateway_ip
        )
    })?;
    let router_ip: Ipv4Addr = cfg.router_ip.parse().map_err(|_| {
        format!(
            "l2_vpn.router_ip '{}' is not an IPv4 address",
            cfg.router_ip
        )
    })?;
    let router_vpn_ip: Ipv4Addr = cfg.router_vpn_ip.parse().map_err(|_| {
        format!(
            "l2_vpn.router_vpn_ip '{}' is not an IPv4 address",
            cfg.router_vpn_ip
        )
    })?;
    let link_mac = parse_mac_strict(&cfg.link_mac, "l2_vpn.link_mac")?;
    let router_mac = parse_mac_strict(&cfg.router_mac, "l2_vpn.router_mac")?;
    if link_mac == router_mac {
        return Err("l2_vpn: link_mac and router_mac must differ".into());
    }
    if router_ip == gateway_ip {
        return Err("l2_vpn: gateway_ip must differ from router_ip".into());
    }
    let gateway_mask = cidr_mask(cfg.prefix).ok_or("l2_vpn.prefix out of range")?;
    if (u32::from(gateway_ip) & gateway_mask) != (u32::from(link_net) & gateway_mask) {
        return Err("l2_vpn.gateway_ip must be inside l2_vpn.subnet/prefix".into());
    }
    if cidrs_overlap(link_net, cfg.prefix, remote_net, remote_prefix)
        || cidrs_overlap(vpn_net, vpn_prefix, remote_net, remote_prefix)
    {
        return Err(
            "l2_vpn.remote_prefix must be disjoint from the link segment and the VPN subnet".into(),
        );
    }
    if remote_prefix == 0 {
        return Err("l2_vpn.remote_prefix must not be 0.0.0.0/0".into());
    }
    if cidr_contains(vpn_net, vpn_prefix, router_vpn_ip, 32).unwrap_or(false) {
        // ok: inside the VPN subnet
    } else {
        return Err("l2_vpn.router_vpn_ip must be inside the VPN subnet".into());
    }
    if cfg.max_neighbors == 0 || cfg.max_pending_arp == 0 {
        return Err("l2_vpn max_neighbors/max_pending_arp must be >= 1".into());
    }
    if cfg.neighbor_ttl_sec == 0 || cfg.arp_ttl_sec == 0 {
        return Err("l2_vpn neighbor/arp TTLs must be > 0".into());
    }
    Ok(Some(ResolvedL2Vpn {
        adapter: crate::l2_adapter::AdapterConfig {
            link_mac,
            router_ip,
            router_vpn_ip,
            router_mac,
            subnet: link_net,
            prefix: cfg.prefix,
            vpn_subnet: vpn_net,
            vpn_prefix,
            remote_prefix: Some((remote_net, remote_prefix)),
            gateway_ip,
            max_neighbors: cfg.max_neighbors,
            neighbor_ttl: cfg.neighbor_ttl_sec,
            max_pending_arp: cfg.max_pending_arp,
            arp_ttl: cfg.arp_ttl_sec,
        },
        remote_prefix: (remote_net, remote_prefix),
        vni: cfg.vni,
        port: cfg.port,
    }))
}

/// Parse "a.b.c.d/len" into (network, prefix); the host bits of the network
/// are rejected so the configured routed prefix is explicit.
fn parse_l2_cidr(s: &str, what: &str) -> Result<(Ipv4Addr, u8), String> {
    let (addr, prefix) = s
        .split_once('/')
        .ok_or_else(|| format!("{what} must be CIDR notation (e.g. 10.20.0.0/16), got '{s}'"))?;
    let ip: Ipv4Addr = addr
        .parse()
        .map_err(|_| format!("{what}: invalid IPv4 address '{addr}'"))?;
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| format!("{what}: invalid prefix '{prefix}'"))?;
    let mask = cidr_mask(prefix).ok_or_else(|| format!("{what}: prefix out of range"))?;
    if u32::from(ip) & mask != u32::from(ip) {
        return Err(format!("{what}: host bits set in '{s}'"));
    }
    Ok((ip, prefix))
}

/// Maximum number of explicit L2 VXLAN underlay ports. Bounded so a config
/// cannot spawn unbounded sockets/tasks.
pub const L2_VXLAN_MAX_PORTS: usize = 16;

/// Validated real UDP/VXLAN underlays (present only when enabled; one per
/// explicit port).
#[derive(Debug, Clone)]
pub struct ResolvedL2Vxlan {
    pub bind: SocketAddr,
    pub peer: SocketAddr,
    pub vni: u32,
    pub port: u32,
    pub underlay_mtu: usize,
}

/// `[l2_lifecycle]` — experimental/internal, memory-only L2 lifecycle table
/// (AGENTS.md §15.3; docs/V0_2_0_U4_INTERNAL_L2.md).
///
/// It declares VNI/segment/port entries plus the fixed role of each port, and
/// nothing else. No VTEP, NIC, TUN, socket, router, or NAT is implied; the
/// table is resolved into the existing `L2LifecycleSpec` and handed to
/// `serve::run_on_managed` through `ResolvedConfig`. Absent = disabled.
/// `[network.vxlan]` is the separate L3 uplink and is not converted into this.
/// A real UDP underlay for one port, if enabled, is the separate `[l2_vxlan]`
/// table and is validated against this table's explicit VNI/port/role.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2LifecycleCfg {
    #[serde(default)]
    pub links: Vec<L2LinkCfg>,
}

/// One explicit L2 link: a VNI, its L2 segment, and the link's ports.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2LinkCfg {
    pub vni: u32,
    pub segment: u32,
    #[serde(default)]
    pub ports: Vec<L2PortCfg>,
}

/// One port of an L2 link and its fixed role.
///
/// `macs` are the administrator-explicit initial terminal MACs (multiple
/// allowed, in order). The first is registered with `register_port` and the
/// rest with `add_terminal` when the runtime owner is built; absent/empty
/// means the port is not registered and not delivered (existing behavior)
/// unless `attach` is set. These static registrations are distinct from
/// dynamic FDB learning; MACs are never inferred or auto-registered from
/// ingress.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct L2PortCfg {
    pub port: u32,
    pub role: L2PortRole,
    #[serde(default)]
    pub macs: Vec<String>,
    /// Explicitly attach this port without a static terminal, so a VXLAN
    /// peer can learn dynamically and stay authorized. False (default)
    /// preserves the old behavior: a port with no `macs` is not attached.
    #[serde(default)]
    pub attach: bool,
}

/// Fixed port role of an internal L2 link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum L2PortRole {
    /// Ordinary local Ethernet port (plain Ethernet frames).
    Ethernet,
    /// Fixed managed VXLAN underlay port (RFC 7348 encapsulated frames).
    Vxlans,
}

impl L2PortRole {
    fn to_port_role(self) -> crate::vxlan_link::PortRole {
        match self {
            L2PortRole::Ethernet => crate::vxlan_link::PortRole::Ethernet,
            L2PortRole::Vxlans => crate::vxlan_link::PortRole::Vxlans,
        }
    }
}

/// Build the explicit internal L2 lifecycle spec from `[l2_lifecycle]`, or
/// `None` when the section is absent. Every VNI/segment/port entry is
/// explicit; duplicate/conflicting tables and out-of-range values are config
/// errors (fail closed, never a silent fallback to the L3 uplink).
fn resolve_l2_lifecycle(
    raw: &Config,
) -> Result<Option<crate::l2_lifecycle::L2LifecycleSpec>, String> {
    let Some(cfg) = &raw.l2_lifecycle else {
        return Ok(None);
    };
    let mut links: Vec<crate::vxlan_link::VniLinkSpec> = Vec::with_capacity(cfg.links.len());
    let mut roles: BTreeMap<u32, BTreeMap<u32, crate::vxlan_link::PortRole>> = BTreeMap::new();
    let mut terminals: BTreeMap<(u32, u32), Vec<[u8; 6]>> = BTreeMap::new();
    // Explicit attachments without static terminals (learning-only authorized
    // ports), distinct from the terminal entries above.
    let mut attachments: BTreeSet<(u32, u32)> = BTreeSet::new();
    for link in &cfg.links {
        if link.vni == 0 || link.vni > 0x00FF_FFFF {
            return Err(format!(
                "l2_lifecycle vni {} must be 1..=16777215 (RFC 7348 24-bit VNI)",
                link.vni
            ));
        }
        if link.segment == 0 {
            return Err(format!(
                "l2_lifecycle vni {} segment must be non-zero",
                link.vni
            ));
        }
        if link.ports.is_empty() {
            return Err(format!("l2_lifecycle vni {} declares no ports", link.vni));
        }
        let mut per_port: BTreeMap<u32, crate::vxlan_link::PortRole> = BTreeMap::new();
        for port in &link.ports {
            if port.port == 0 {
                return Err(format!(
                    "l2_lifecycle vni {} port must be non-zero",
                    link.vni
                ));
            }
            if per_port
                .insert(port.port, port.role.to_port_role())
                .is_some()
            {
                return Err(format!(
                    "l2_lifecycle vni {} repeats port {}",
                    link.vni, port.port
                ));
            }
            if !port.macs.is_empty() {
                let mut parsed = Vec::with_capacity(port.macs.len());
                for (index, mac) in port.macs.iter().enumerate() {
                    let field = format!(
                        "l2_lifecycle vni {} port {} macs[{}]",
                        link.vni, port.port, index
                    );
                    parsed.push(parse_mac(mac, &field)?);
                }
                terminals.insert((link.vni, port.port), parsed);
            }
            if port.attach {
                attachments.insert((link.vni, port.port));
            }
        }
        links.push(crate::vxlan_link::VniLinkSpec {
            vni: link.vni,
            segment: link.segment,
            link_ports: per_port.keys().copied().collect(),
        });
        roles.insert(link.vni, per_port);
    }
    // The bridge validates duplicate VNIs/segments/ports, the two-or-more
    // port rule, PORT_CAP and the exact role coverage; surface its error as
    // a config error without building an owner.
    let spec = crate::l2_lifecycle::L2LifecycleSpec::new_with_terminals_and_attachments(
        links,
        roles,
        terminals,
        attachments,
    )
    .map_err(|e| format!("l2_lifecycle: {e}"))?;
    Ok(Some(spec))
}

/// True when two fixed UDP sockets cannot coexist on this host: same port and
/// overlapping addresses (either wildcard), or identical address/port.
fn udp_bind_overlaps(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port() && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
}

/// Validate and resolve every optional real UDP/VXLAN underlay port (review
/// 8298218292 C; single-port form from 8289251789 C).
///
/// Requires `[l2_lifecycle]`, an existing 24-bit VNI, and ports whose fixed
/// role is Vxlans. The legacy single `bind/peer/vni/port` form is accepted as
/// one entry; the bounded `[[l2_vxlan.ports]]` form is authoritative when
/// present and must not be mixed with the single fields. Every peer must be a
/// unicast IPv4 address with a non-zero port; bind must be IPv4 (wildcard or a
/// specific unicast address, not multicast/broadcast) with a non-zero port.
/// Duplicate binds, a repeated (VNI, logical port), L2-L2 wildcard/specific
/// overlap on one UDP port, and an overlap with the L3 uplink are config
/// errors rather than ambiguous shared sockets. An
/// enabled `[l2_vxlan]` never creates an L2 lifecycle and never borrows
/// `[network.vxlan]`; absent or disabled is `None` (no socket).
fn resolve_l2_vxlan(raw: &Config) -> Result<Option<Vec<ResolvedL2Vxlan>>, String> {
    let Some(cfg) = &raw.l2_vxlan else {
        return Ok(None);
    };
    if !cfg.enabled {
        return Ok(None);
    }
    let lifecycle = raw
        .l2_lifecycle
        .as_ref()
        .ok_or("l2_vxlan enabled requires an explicit [l2_lifecycle] table")?;

    let entries: Vec<L2VxlanPortCfg> = if cfg.ports.is_empty() {
        match (&cfg.bind, &cfg.peer, cfg.vni, cfg.port) {
            (Some(bind), Some(peer), Some(vni), Some(port)) => vec![L2VxlanPortCfg {
                bind: bind.clone(),
                peer: peer.clone(),
                vni,
                port,
                underlay_mtu: None,
            }],
            _ => {
                return Err(
                    "l2_vxlan requires either explicit [l2_vxlan.ports] or bind/peer/vni/port"
                        .into(),
                )
            }
        }
    } else if cfg.bind.is_some() || cfg.peer.is_some() || cfg.vni.is_some() || cfg.port.is_some() {
        return Err(
            "l2_vxlan: specify either [l2_vxlan.ports] or single bind/peer/vni/port, not both"
                .into(),
        );
    } else {
        cfg.ports.clone()
    };

    if entries.is_empty() {
        return Err("l2_vxlan enabled has no ports".into());
    }
    if entries.len() > L2_VXLAN_MAX_PORTS {
        return Err(format!(
            "l2_vxlan supports at most {L2_VXLAN_MAX_PORTS} ports (got {})",
            entries.len()
        ));
    }

    let l3_bind = match raw.network.vxlan.as_ref().filter(|v| v.enabled) {
        Some(v) => Some(
            v.bind
                .parse::<SocketAddr>()
                .map_err(|_| format!("network.vxlan.bind invalid socket address '{}'", v.bind))?,
        ),
        None => None,
    };

    let mut out: Vec<ResolvedL2Vxlan> = Vec::with_capacity(entries.len());
    // One UDP socket per port: a repeated (VNI, logical port), a repeated
    // bind address, and an L2-L2 wildcard/specific overlap on the same UDP
    // port are config errors rather than ambiguous shared sockets (review
    // 8299732821 B; shared-socket demux is explicitly not implemented).
    let mut seen: Vec<(u32, u32, SocketAddr)> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let link = lifecycle
            .links
            .iter()
            .find(|link| link.vni == entry.vni)
            .ok_or_else(|| {
                format!(
                    "l2_vxlan vni {} is not present in [l2_lifecycle] links",
                    entry.vni
                )
            })?;
        let port = link
            .ports
            .iter()
            .find(|port| port.port == entry.port)
            .ok_or_else(|| {
                format!(
                    "l2_vxlan port {} is not present in [l2_lifecycle] vni {}",
                    entry.port, entry.vni
                )
            })?;
        if port.role != L2PortRole::Vxlans {
            return Err(format!(
                "l2_vxlan port {} in vni {} has role {:?}, expected 'vxlans'",
                entry.port, entry.vni, port.role
            ));
        }
        if entry.vni == 0 || entry.vni > 0x00FF_FFFF {
            return Err(format!(
                "l2_vxlan vni {} must be 1..=16777215 (RFC 7348 24-bit VNI)",
                entry.vni
            ));
        }
        let bind: SocketAddr = entry
            .bind
            .parse()
            .map_err(|_| format!("l2_vxlan.bind invalid socket address '{}'", entry.bind))?;
        let peer: SocketAddr = entry
            .peer
            .parse()
            .map_err(|_| format!("l2_vxlan.peer invalid socket address '{}'", entry.peer))?;
        if !bind.ip().is_ipv4() {
            return Err("l2_vxlan.bind must be an IPv4 address".into());
        }
        if let IpAddr::V4(b4) = bind.ip() {
            if b4.is_multicast() || b4.is_broadcast() {
                return Err("l2_vxlan.bind must be a unicast or unspecified IPv4 address".into());
            }
        }
        // Restore the legacy fixed-peer rule (review 8298218292 B): only a
        // unicast IPv4 peer is accepted. Unspecified/multicast/broadcast IPv4
        // and IPv6 are rejected before any socket is created.
        let peer_ok = matches!(peer.ip(), IpAddr::V4(p4) if !p4.is_unspecified() && !p4.is_multicast() && !p4.is_broadcast());
        if !peer_ok {
            return Err("l2_vxlan.peer must be a unicast IPv4 address".into());
        }
        if peer.port() == 0 {
            return Err("l2_vxlan.peer port must be non-zero".into());
        }
        if bind.port() == 0 {
            return Err("l2_vxlan.bind port must be non-zero (explicit fixed port)".into());
        }
        let underlay_mtu = entry.underlay_mtu.unwrap_or(cfg.underlay_mtu);
        if !(576..=16420).contains(&underlay_mtu) {
            return Err(format!(
                "l2_vxlan.underlay_mtu must be 576..=16420 (inner Ethernet <= Core 16384 frame cap), got {underlay_mtu}"
            ));
        }
        // One UDP socket per port: a repeated (VNI, logical port), a repeated
        // bind address, and an L2-L2 wildcard/specific overlap on the same UDP
        // port are config errors rather than ambiguous shared sockets (review
        // 8299732821 B; shared-socket demux is explicitly not implemented).
        if seen
            .iter()
            .any(|(vni, port, _)| *vni == entry.vni && *port == entry.port)
        {
            return Err(format!(
                "l2_vxlan vni {} port {} is used more than once; one connector per lifecycle port",
                entry.vni, entry.port
            ));
        }
        if let Some((_, _, _prev)) = seen.iter().find(|(_, _, b)| *b == bind) {
            return Err(format!(
                "l2_vxlan bind {bind} is used by more than one port (one socket per port; shared-socket demux is not implemented)"
            ));
        }
        if let Some((_, _, prev)) = seen.iter().find(|(_, _, b)| udp_bind_overlaps(*b, bind)) {
            return Err(format!(
                "l2_vxlan bind {bind} overlaps earlier bind {prev} on the same UDP port (wildcard/specific overlap); one socket per port"
            ));
        }
        seen.push((entry.vni, entry.port, bind));
        out.push(ResolvedL2Vxlan {
            bind,
            peer,
            vni: entry.vni,
            port: entry.port,
            underlay_mtu,
        });
    }
    if let Some(l3) = l3_bind {
        for r in &out {
            if udp_bind_overlaps(r.bind, l3) {
                return Err(
                    "l2_vxlan bind conflicts with [network.vxlan] bind (same UDP port and overlapping address; use a separate underlay address/port)"
                        .into(),
                );
            }
        }
    }
    Ok(Some(out))
}

fn default_mru() -> usize {
    1400
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Nat {
    #[serde(default = "default_icmp_echo")]
    pub icmp_echo: String,
}

fn default_icmp_echo() -> String {
    "auto".into()
}

/// Local services reachable via the virtual gateway (network.server_ip).
/// Empty by default: no gateway TCP/UDP relay.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    #[serde(default)]
    pub tcp_ports: Vec<u16>,
    #[serde(default)]
    pub udp_ports: Vec<u16>,
}

impl Default for Nat {
    fn default() -> Self {
        Self {
            icmp_echo: default_icmp_echo(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Egress {
    #[serde(default = "default_true")]
    pub allow_public: bool,
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
    #[serde(default)]
    pub deny_cidrs: Vec<String>,
}

impl Default for Egress {
    fn default() -> Self {
        Self {
            allow_public: true,
            allow_cidrs: Vec::new(),
            deny_cidrs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_128")]
    pub max_tcp_per_client: usize,
    #[serde(default = "default_128")]
    pub max_udp_per_client: usize,
    #[serde(default = "default_16")]
    pub max_icmp_pending_per_client: usize,
    #[serde(default = "default_5")]
    pub icmp_echo_timeout_sec: u64,
    #[serde(default = "default_10")]
    pub icmp_echo_rate_per_client: u64,
    #[serde(default = "default_60")]
    pub udp_idle_timeout_sec: u64,
    #[serde(default = "default_10")]
    pub connect_timeout_sec: u64,
    #[serde(default = "default_30")]
    pub handshake_timeout_sec: u64,
    /// SSTP keepalive: send an Echo Request after this many seconds of
    /// inactivity (MS-SSTP Hello Timer). 0 disables server-initiated echo.
    #[serde(default = "default_60")]
    pub sstp_hello_interval_sec: u64,
    /// Close the session if no SSTP packet arrives within this many seconds
    /// after an Echo Request was sent. Per MS-SSTP §3.1.2.3 the far end must
    /// answer within "the next timer interval" (the Hello interval, SHOULD be
    /// 60s), so the default matches `sstp_hello_interval_sec`.
    #[serde(default = "default_60")]
    pub sstp_echo_timeout_sec: u64,
    /// PPP Restart timer interval (RFC 1661 §4.6): retransmit an unanswered
    /// Configure-Request after this many seconds. 1..=60.
    #[serde(default = "default_restart_interval")]
    pub lcp_restart_interval_sec: u64,
    /// Max-Configure (RFC 1661 §4.6): retransmissions of an unanswered
    /// Configure-Request before the negotiation is abandoned. 1..=20.
    #[serde(default = "default_max_configure")]
    pub max_configure_retries: u8,
}

fn default_128() -> usize {
    128
}
fn default_16() -> usize {
    16
}
fn default_5() -> u64 {
    5
}
fn default_10() -> u64 {
    10
}
fn default_60() -> u64 {
    60
}
fn default_30() -> u64 {
    30
}
fn default_restart_interval() -> u64 {
    3
}
fn default_max_configure() -> u8 {
    10
}

fn default_local_entry_bind() -> String {
    "127.0.0.1:8444".into()
}

fn default_local_entry_max_flows() -> usize {
    64
}

fn is_disabled_local_entry(c: &LocalEntryCfg) -> bool {
    !c.enabled
}

/// `[local_entry]` raw configuration (LOC-01). Disabled by default; a
/// present-but-invalid table is a config error (fail closed, no fallback).
/// The bind is the prospective listener address (validation only: this build
/// does not open it). `allow` entries are explicit internal IPv4:port
/// destinations in the VPN subnet, never host loopback and never a wildcard.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalEntryCfg {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_local_entry_bind")]
    pub bind: String,
    /// Local principal name (ASCII user-name rules). This string is not an
    /// authorization by itself; see the issuance design note.
    #[serde(default)]
    pub principal: String,
    #[serde(default = "default_local_entry_max_flows")]
    pub max_flows: usize,
    #[serde(default)]
    pub allow: Vec<LocalEntryAllow>,
}

impl Default for LocalEntryCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_local_entry_bind(),
            principal: String::new(),
            max_flows: default_local_entry_max_flows(),
            allow: Vec::new(),
        }
    }
}

/// One explicit internal destination for the prospective local entry.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalEntryAllow {
    pub ip: Ipv4Addr,
    pub port: u16,
}

/// Resolved `[local_entry]` (present only when enabled and valid).
#[derive(Debug, Clone)]
pub struct ResolvedLocalEntry {
    pub bind: SocketAddr,
    pub principal: String,
    pub max_flows: usize,
    pub allow: Vec<(Ipv4Addr, u16)>,
}

fn validate_local_principal(principal: &str, field: &str) -> Result<(), String> {
    let bytes = principal.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(format!("{field} must be 1..=64 bytes"));
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(format!("{field} must start with an ASCII letter or digit"));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
    {
        return Err(format!(
            "{field} may contain only ASCII letters, digits, '_' and '-'"
        ));
    }
    Ok(())
}

fn is_internal_host(ip: Ipv4Addr, network: Ipv4Addr, prefix: u8) -> bool {
    let (lo, hi) = cidr_range(network, prefix);
    let v = u32::from(ip);
    if !(lo..=hi).contains(&v) {
        return false;
    }
    // Exclude network/broadcast for classic prefixes; /31 and /32 have no
    // broadcast address.
    if prefix < 31 && (v == lo || v == hi) {
        return false;
    }
    true
}

fn resolve_local_entry(
    raw: &Config,
    subnet: Ipv4Addr,
    subnet_prefix: u8,
    server_ip: Ipv4Addr,
) -> Result<Option<ResolvedLocalEntry>, String> {
    let c = &raw.local_entry;
    let bind: SocketAddr = c
        .bind
        .parse()
        .map_err(|_| format!("local_entry.bind invalid socket address '{}'", c.bind))?;
    let IpAddr::V4(bind_ip) = bind.ip() else {
        return Err("local_entry.bind must be an IPv4 loopback address".into());
    };
    if !bind_ip.is_loopback() {
        return Err("local_entry.bind must be 127.0.0.1 (IPv4 loopback)".into());
    }
    if bind.port() < 1024 {
        return Err("local_entry.bind port must be non-privileged 1024..=65535".into());
    }
    if c.max_flows == 0 || c.max_flows > 1024 {
        return Err("local_entry.max_flows must be 1..=1024".into());
    }
    if !c.principal.is_empty() {
        validate_local_principal(&c.principal, "local_entry.principal")?;
    }
    if c.enabled && c.principal.is_empty() {
        return Err("local_entry.principal is required when local_entry.enabled = true".into());
    }

    let mut allow = Vec::with_capacity(c.allow.len());
    for (index, entry) in c.allow.iter().enumerate() {
        let field = format!("local_entry.allow[{index}]");
        if entry.port == 0 {
            return Err(format!("{field}.port must be 1..=65535"));
        }
        if !is_internal_host(entry.ip, subnet, subnet_prefix) {
            return Err(format!(
                "{field}.ip {} is not a host address inside the VPN subnet {subnet}/{subnet_prefix}",
                entry.ip
            ));
        }
        if entry.ip == server_ip {
            return Err(format!(
                "{field}.ip must not be the virtual server IP {server_ip}"
            ));
        }
        for denied in &raw.egress.deny_cidrs {
            let (net, prefix) = parse_cidr_str(denied, "egress.deny_cidrs")?;
            if in_cidr(entry.ip, (net, prefix)) {
                return Err(format!(
                    "{field}.ip {} is denied by egress.deny_cidrs ({denied})",
                    entry.ip
                ));
            }
        }
        allow.push((entry.ip, entry.port));
    }
    if c.enabled && allow.is_empty() {
        return Err(
            "local_entry.allow must contain at least one explicit internal IPv4:port when enabled"
                .into(),
        );
    }
    Ok(if c.enabled {
        Some(ResolvedLocalEntry {
            bind,
            principal: c.principal.clone(),
            max_flows: c.max_flows,
            allow,
        })
    } else {
        None
    })
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tcp_per_client: 128,
            max_udp_per_client: 128,
            max_icmp_pending_per_client: 16,
            icmp_echo_timeout_sec: 5,
            icmp_echo_rate_per_client: 10,
            udp_idle_timeout_sec: 60,
            connect_timeout_sec: 10,
            handshake_timeout_sec: 30,
            sstp_hello_interval_sec: 60,
            sstp_echo_timeout_sec: 60,
            lcp_restart_interval_sec: 3,
            max_configure_retries: 10,
        }
    }
}

/// A fully resolved configuration with absolute paths and parsed addresses.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub raw: Config,
    pub base_dir: PathBuf,
    pub listen: SocketAddr,
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    pub users_file: PathBuf,
    pub subnet: Ipv4Addr,
    pub subnet_prefix: u8,
    pub server_ip: Ipv4Addr,
    pub pool_start: Ipv4Addr,
    pub pool_end: Ipv4Addr,
    /// Resolved at server start (not by `check-config`): whether the external
    /// ICMP Echo relay is available (non-privileged Ping Socket probe).
    pub icmp_echo_enabled: bool,
    /// Local TCP/UDP ports reachable via the virtual gateway (network.server_ip).
    pub gateway_tcp_ports: Vec<u16>,
    pub gateway_udp_ports: Vec<u16>,
    /// Whole-listener authentication mode (AGENTS.md §15.1).
    pub auth_mode: AuthMode,
    pub max_parallel_hashes: usize,
    /// Present only in pap_saslauthd mode.
    pub saslauthd: Option<ResolvedSaslauthd>,
    /// Present only when network.vxlan is enabled (Phase 10).
    pub vxlan: Option<ResolvedVxlan>,
    /// Real UDP/VXLAN underlay for explicit `[l2_lifecycle]` ports, when
    /// `[l2_vxlan] enabled = true`; None when absent/disabled. One entry per
    /// explicit port (review 8298218292 C); the legacy single form resolves to
    /// a one-element vec. Each entry has its own socket/task and lease, and
    /// the entries are validated against the explicit lifecycle VNI/port/role.
    pub l2_vxlan: Option<Vec<ResolvedL2Vxlan>>,
    /// Resolved `[l2_vpn]` wiring when enabled; None when absent/disabled.
    pub l2_vpn: Option<ResolvedL2Vpn>,
    /// Resolved [local_entry] when enabled; None when absent/disabled.
    /// Static configuration only: no listener/socket is opened by `serve`
    /// until a separate issuance/authorization contract is wired.
    pub local_entry: Option<ResolvedLocalEntry>,
    /// Internal explicit L2 lifecycle managed spec (unit 16/23): built from
    /// the experimental `[l2_lifecycle]` TOML table, or `None` when absent
    /// (default disabled). `[network.vxlan]` (L3) never sets it. Internal/test
    /// entries only; no VTEP/NIC/TUN/socket/router/NAT.
    pub(crate) l2_lifecycle_spec: Option<crate::l2_lifecycle::L2LifecycleSpec>,
    /// `[server] enabled` (false = WSTP-only server).
    pub server_enabled: bool,
    /// Present only when [wstp] is enabled.
    pub wstp: Option<ResolvedWstp>,
    /// Super Crazy mode acknowledgement (CLI flag; see serve.rs).
    /// Set only from the command line, never from config files.
    pub super_crazy: bool,
}

impl ResolvedConfig {
    /// The resolved explicit L2 lifecycle spec, if enabled.
    ///
    /// `check-config` builds and closes the same owner path as `serve`
    /// (memory-only, no socket) so explicit MAC ownership/cap failures are
    /// reported before startup; `serve` clones it for the runtime.
    pub fn l2_lifecycle_spec(&self) -> Option<&crate::l2_lifecycle::L2LifecycleSpec> {
        self.l2_lifecycle_spec.as_ref()
    }
}

fn resolve_wstp(raw: &Config, base_dir: &Path) -> Result<Option<ResolvedWstp>, String> {
    let Some(w) = &raw.wstp else {
        return Ok(None);
    };
    if !w.enabled {
        return Ok(None);
    }
    if !cfg!(feature = "wstp") {
        return Err("wstp section requires the `wstp` cargo feature".into());
    }
    let listen_str = w.listen.as_deref().unwrap_or("127.0.0.1:18081");
    let listen: SocketAddr = listen_str
        .parse()
        .map_err(|_| format!("wstp.listen invalid address '{listen_str}'"))?;
    let transport = w.transport.as_deref().unwrap_or("both");
    match transport {
        "ws" | "websocket" | "polling" | "both" => {}
        other => {
            return Err(format!(
                "wstp.transport unknown '{other}' (ws|polling|both)"
            ))
        }
    }
    if let Some(p) = &w.path {
        validate_wstp_path(p)?;
    }
    if w.key_prefix.is_empty() {
        return Err("wstp.key_prefix is required when wstp is enabled".into());
    }
    let key_prefix = resolve_path(base_dir, &w.key_prefix);
    let users_file = match &w.users_file {
        Some(f) => resolve_path(base_dir, f),
        None => resolve_path(base_dir, &raw.auth.users_file),
    };
    if w.reload_sec < 1 || w.reload_sec > 3600 {
        return Err("wstp.reload_sec must be 1..=3600".into());
    }
    if w.max_sessions < 1 || w.max_sessions > 4096 {
        return Err("wstp.max_sessions must be 1..=4096".into());
    }
    let mut allow_cidrs = Vec::new();
    for c in &w.allow_cidrs {
        allow_cidrs.push(parse_cidr_str(c, "wstp.allow_cidrs")?);
    }
    let outer_tls = match (&w.outer_tls_cert, &w.outer_tls_key) {
        (Some(c), Some(k)) => Some((resolve_path(base_dir, c), resolve_path(base_dir, k))),
        (None, None) => None,
        _ => {
            return Err("wstp.outer_tls_cert and wstp.outer_tls_key must be given together".into())
        }
    };
    Ok(Some(ResolvedWstp {
        outer_tls,
        listen,
        path: w.path.clone().map(|p| p.trim_end_matches('/').to_string()),
        transport: transport.to_string(),
        key_prefix,
        users_file,
        reload_sec: w.reload_sec,
        max_sessions: w.max_sessions,
        allow_cidrs,
    }))
}

fn validate_wstp_path(path: &str) -> Result<(), String> {
    if path.len() < 2 || !path.starts_with('/') {
        return Err(format!(
            "wstp.path must start with '/' and not be '/': {path:?}"
        ));
    }
    if path.contains(['?', '#', '\\']) || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("wstp.path contains forbidden characters: {path:?}"));
    }
    let trimmed = path.trim_end_matches('/');
    for seg in trimmed.strip_prefix('/').unwrap_or(trimmed).split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("wstp.path contains invalid segment: {path:?}"));
        }
    }
    Ok(())
}

fn parse_cidr_str(s: &str, field: &str) -> Result<(Ipv4Addr, u8), String> {
    let (net_s, prefix_s) = s
        .split_once('/')
        .ok_or_else(|| format!("{field}: bad CIDR '{s}'"))?;
    let net: Ipv4Addr = net_s
        .parse()
        .map_err(|_| format!("{field}: bad CIDR address '{s}'"))?;
    let prefix: u8 = prefix_s
        .parse()
        .map_err(|_| format!("{field}: bad CIDR prefix '{s}'"))?;
    if prefix > 32 {
        return Err(format!("{field}: CIDR prefix > 32: '{s}'"));
    }
    let mask: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    if u32::from(net) & !mask != 0 {
        return Err(format!("{field}: CIDR '{s}' is not a network address"));
    }
    Ok((net, prefix))
}

fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let path = PathBuf::from(p);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

impl ResolvedConfig {
    /// Load, parse, and validate a config file. Does not open TLS/users files.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
        let raw: Config =
            toml::from_str(&text).map_err(|e| format!("invalid config {}: {e}", path.display()))?;
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::from_raw(raw, base_dir)
    }

    fn from_raw(raw: Config, base_dir: PathBuf) -> Result<Self, String> {
        let gateway_tcp_ports = raw.network.gateway.tcp_ports.clone();
        let gateway_udp_ports = raw.network.gateway.udp_ports.clone();
        let listen: SocketAddr = raw
            .server
            .listen
            .parse()
            .map_err(|_| format!("invalid listen address '{}'", raw.server.listen))?;
        if raw.server.max_clients == 0 || raw.server.max_clients > 65535 {
            return Err("server.max_clients must be 1..=65535".into());
        }
        if raw.server.max_unauthenticated < 1 || raw.server.max_unauthenticated > 4096 {
            return Err("server.max_unauthenticated must be 1..=4096".into());
        }
        if raw.auth.max_attempts < 1 || raw.auth.max_attempts > 100 {
            return Err("auth.max_attempts must be 1..=100".into());
        }
        if raw.auth.lockout_sec < 1 || raw.auth.lockout_sec > 86400 {
            return Err("auth.lockout_sec must be 1..=86400".into());
        }
        if raw.auth.global_max_attempts < 1 {
            return Err("auth.global_max_attempts must be > 0".into());
        }
        if raw.auth.max_tracked_users < 1 || raw.auth.max_tracked_users > 100000 {
            return Err("auth.max_tracked_users must be 1..=100000".into());
        }
        if raw.auth.max_parallel_hashes < 1 || raw.auth.max_parallel_hashes > 4 {
            return Err("auth.max_parallel_hashes must be 1..=4".into());
        }
        // Plaintext debug mode exists only in a dedicated debug build with
        // the insecure-debug-pap feature (AGENTS.md §15.1.3). Every other
        // build refuses the mode at load time.
        if raw.auth.mode == AuthMode::PapDebugPlaintext
            && !cfg!(all(feature = "insecure-debug-pap", debug_assertions))
        {
            return Err(
                "auth.mode pap_debug_plaintext requires a debug build with the \
                 insecure-debug-pap feature"
                    .into(),
            );
        }
        #[cfg(not(unix))]
        if raw.auth.mode == AuthMode::PapSaslauthd {
            return Err("auth.mode pap_saslauthd is not supported on Windows".into());
        }
        let saslauthd = if raw.auth.mode == AuthMode::PapSaslauthd {
            let s = raw
                .auth
                .saslauthd
                .as_ref()
                .ok_or("auth.saslauthd section is required for pap_saslauthd mode")?;
            let socket_path = PathBuf::from(&s.socket_path);
            if !socket_path.is_absolute() {
                return Err("auth.saslauthd.socket_path must be an absolute path".into());
            }
            if s.service.is_empty() || s.service.len() > 255 || s.service.contains('\0') {
                return Err("auth.saslauthd.service must be non-empty, <=255 bytes, no NUL".into());
            }
            if s.realm.len() > 255 || s.realm.contains('\0') {
                return Err("auth.saslauthd.realm must be <=255 bytes, no NUL".into());
            }
            if s.timeout_sec < 1 || s.timeout_sec > 30 {
                return Err("auth.saslauthd.timeout_sec must be 1..=30".into());
            }
            if s.max_inflight < 1 || s.max_inflight > 16 {
                return Err("auth.saslauthd.max_inflight must be 1..=16".into());
            }
            Some(ResolvedSaslauthd {
                socket_path,
                service: s.service.clone(),
                realm: s.realm.clone(),
                expected_peer_uid: s.expected_peer_uid,
                timeout_sec: s.timeout_sec,
                max_inflight: s.max_inflight,
                admission: s.admission,
            })
        } else if raw.auth.saslauthd.is_some() {
            return Err("auth.saslauthd section is only valid with mode pap_saslauthd".into());
        } else {
            None
        };
        // Plaintext debug mode additionally requires a loopback listener
        // (AGENTS.md §15.1.3): dummy credentials must never be reachable
        // from another host. Enforced here and again at listener handoff.
        if raw.auth.mode == AuthMode::PapDebugPlaintext && !listen.ip().is_loopback() {
            return Err("auth.mode pap_debug_plaintext requires a loopback listen address".into());
        }
        if raw.tls.reload_interval_sec < 1 || raw.tls.reload_interval_sec > 3600 {
            return Err("tls.reload_interval_sec must be 1..=3600".into());
        }
        let cert_file = base_dir.join(&raw.tls.cert_file);
        let key_file = base_dir.join(&raw.tls.key_file);
        let users_file = base_dir.join(&raw.auth.users_file);

        let (subnet, subnet_prefix) = parse_subnet(&raw.network.subnet)?;
        let server_ip = parse_ipv4(&raw.network.server_ip, "network.server_ip")?;
        let pool_start = parse_ipv4(&raw.network.pool_start, "network.pool_start")?;
        let pool_end = parse_ipv4(&raw.network.pool_end, "network.pool_end")?;
        validate_pool(subnet, subnet_prefix, server_ip, pool_start, pool_end)?;

        // VXLAN uplink validation (AGENTS.md §15.3). Only when the section
        // is present; resolved only when enabled.
        let vxlan = match &raw.network.vxlan {
            None => None,
            Some(v) => {
                if v.enabled && !raw.network.external_access {
                    return Err("network.vxlan requires network.external_access = true".into());
                }
                let resolved =
                    resolve_vxlan(v, subnet, subnet_prefix, server_ip, pool_start, pool_end)?;
                if v.enabled {
                    Some(resolved)
                } else {
                    None
                }
            }
        };

        // Experimental/internal memory-only L2 lifecycle (§15.3): explicit
        // table only; absent stays disabled. Never derived from the L3 uplink.
        let l2_lifecycle_spec = resolve_l2_lifecycle(&raw)?;
        let l2_vxlan = resolve_l2_vxlan(&raw)?;
        let l2_vpn = resolve_l2_vpn(&raw, subnet, subnet_prefix)?;
        let local_entry = resolve_local_entry(&raw, subnet, subnet_prefix, server_ip)?;

        if raw.network.mru < 576 || raw.network.mru > 4095 {
            return Err("network.mru must be 576..=4095 (SSTP 12-bit length limit)".into());
        }
        for d in &raw.network.dns {
            // IPv4-only design (v0.1).
            d.parse::<Ipv4Addr>()
                .map_err(|_| format!("invalid IPv4 DNS address '{d}'"))?;
        }
        match raw.network.nat.icmp_echo.as_str() {
            "auto" | "enabled" | "disabled" => {}
            other => {
                return Err(format!(
                    "network.nat.icmp_echo must be auto/enabled/disabled, got '{other}'"
                ))
            }
        }
        // Gateway-local relay reuses the usernet engine, which only runs when
        // external_access is enabled. A non-empty gateway port list with
        // external_access=false would silently never relay: fail closed.
        if !raw.network.external_access
            && (!raw.network.gateway.tcp_ports.is_empty()
                || !raw.network.gateway.udp_ports.is_empty())
        {
            return Err("network.gateway ports require network.external_access = true".into());
        }
        // Port 0 is not a valid relay target.
        if raw.network.gateway.tcp_ports.contains(&0) || raw.network.gateway.udp_ports.contains(&0)
        {
            return Err("network.gateway ports must be 1..=65535".into());
        }
        // Egress CIDRs must parse (IPv4 only in v0.1).
        for c in raw
            .egress
            .allow_cidrs
            .iter()
            .chain(raw.egress.deny_cidrs.iter())
        {
            parse_cidr(c)?;
        }
        if raw.limits.max_tcp_per_client == 0
            || raw.limits.max_tcp_per_client > 65535
            || raw.limits.max_udp_per_client == 0
            || raw.limits.max_udp_per_client > 65535
            || raw.limits.max_icmp_pending_per_client == 0
        {
            return Err("limits max_tcp/max_udp must be 1..=65535, max_icmp > 0".into());
        }
        // Time settings: finite upper bounds so Instant/Duration arithmetic
        // cannot overflow (no panic on huge values).
        const MAX_SECS: u64 = 86400;
        if raw.limits.udp_idle_timeout_sec < 1 || raw.limits.udp_idle_timeout_sec > MAX_SECS {
            return Err("limits.udp_idle_timeout_sec must be 1..=86400".into());
        }
        if raw.limits.connect_timeout_sec < 1 || raw.limits.connect_timeout_sec > MAX_SECS {
            return Err("limits.connect_timeout_sec must be 1..=86400".into());
        }
        if raw.limits.handshake_timeout_sec < 1 || raw.limits.handshake_timeout_sec > MAX_SECS {
            return Err("limits.handshake_timeout_sec must be 1..=86400".into());
        }
        if raw.limits.sstp_hello_interval_sec > MAX_SECS
            || raw.limits.sstp_echo_timeout_sec < 1
            || raw.limits.sstp_echo_timeout_sec > MAX_SECS
        {
            return Err(
                "limits sstp_hello_interval_sec 0..=86400, sstp_echo_timeout_sec 1..=86400".into(),
            );
        }
        if raw.limits.max_icmp_pending_per_client > 1024 {
            return Err("limits.max_icmp_pending_per_client must be <= 1024".into());
        }
        if raw.limits.icmp_echo_rate_per_client < 1 || raw.limits.icmp_echo_rate_per_client > 1000 {
            return Err("limits.icmp_echo_rate_per_client must be 1..=1000".into());
        }
        if raw.limits.icmp_echo_timeout_sec < 1 || raw.limits.icmp_echo_timeout_sec > 60 {
            return Err("limits.icmp_echo_timeout_sec must be 1..=60".into());
        }
        if raw.limits.lcp_restart_interval_sec < 1 || raw.limits.lcp_restart_interval_sec > 60 {
            return Err("limits.lcp_restart_interval_sec must be 1..=60".into());
        }
        if raw.limits.max_configure_retries < 1 || raw.limits.max_configure_retries > 20 {
            return Err("limits.max_configure_retries must be 1..=20".into());
        }

        let auth_mode = raw.auth.mode;
        let max_parallel_hashes = raw.auth.max_parallel_hashes;
        let server_enabled = raw.server.enabled;
        let wstp = resolve_wstp(&raw, &base_dir)?;
        if !server_enabled && wstp.is_none() {
            return Err("nothing to serve: [server] enabled=false and [wstp] disabled".into());
        }
        Ok(Self {
            raw,
            base_dir,
            listen,
            cert_file,
            key_file,
            users_file,
            subnet,
            subnet_prefix,
            server_ip,
            pool_start,
            pool_end,
            icmp_echo_enabled: false,
            gateway_tcp_ports,
            gateway_udp_ports,
            auth_mode,
            max_parallel_hashes,
            saslauthd,
            vxlan,
            l2_vxlan,
            l2_vpn,
            local_entry,
            server_enabled,
            wstp,
            super_crazy: false,
            l2_lifecycle_spec,
        })
    }
}

fn parse_ipv4(s: &str, field: &str) -> Result<Ipv4Addr, String> {
    s.parse::<Ipv4Addr>()
        .map_err(|_| format!("{field}: invalid IPv4 address '{s}'"))
}

fn parse_mac(s: &str, field: &str) -> Result<[u8; 6], String> {
    let mut out = [0u8; 6];
    let mut parts = s.split(':');
    for slot in out.iter_mut() {
        let p = parts
            .next()
            .ok_or_else(|| format!("{field}: invalid MAC '{s}'"))?;
        if p.len() != 2 {
            return Err(format!("{field}: invalid MAC '{s}'"));
        }
        *slot = u8::from_str_radix(p, 16).map_err(|_| format!("{field}: invalid MAC '{s}'"))?;
    }
    if parts.next().is_some() {
        return Err(format!("{field}: invalid MAC '{s}'"));
    }
    if out[0] & 0x01 != 0 {
        return Err(format!("{field}: MAC must be unicast"));
    }
    if out.iter().all(|b| *b == 0) {
        return Err(format!("{field}: MAC must not be all-zero"));
    }
    Ok(out)
}

fn cidr_range(net: Ipv4Addr, prefix: u8) -> (u32, u32) {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let lo = u32::from(net) & mask;
    (lo, lo | !mask)
}

fn cidr_overlaps(a: (Ipv4Addr, u8), b: (Ipv4Addr, u8)) -> bool {
    let (alo, ahi) = cidr_range(a.0, a.1);
    let (blo, bhi) = cidr_range(b.0, b.1);
    alo <= bhi && blo <= ahi
}

fn in_cidr(ip: Ipv4Addr, cidr: (Ipv4Addr, u8)) -> bool {
    let (lo, hi) = cidr_range(cidr.0, cidr.1);
    let v = u32::from(ip);
    (lo..=hi).contains(&v)
}

/// Validate + resolve `[network.vxlan]` (AGENTS.md §15.3): fixed peer/VNI,
/// unprivileged bind port, distinct link hosts, unicast MACs, explicit
/// routes that never overlap the VPN subnet or the overlay link, and no
/// default route.
fn resolve_vxlan(
    v: &VxlanConfig,
    subnet: Ipv4Addr,
    subnet_prefix: u8,
    server_ip: Ipv4Addr,
    pool_start: Ipv4Addr,
    pool_end: Ipv4Addr,
) -> Result<ResolvedVxlan, String> {
    let bind: SocketAddr = v
        .bind
        .parse()
        .map_err(|_| format!("network.vxlan.bind: invalid socket address '{}'", v.bind))?;
    let peer: SocketAddr = v
        .peer
        .parse()
        .map_err(|_| format!("network.vxlan.peer: invalid socket address '{}'", v.peer))?;
    if !bind.is_ipv4() || !peer.is_ipv4() {
        return Err("network.vxlan addresses must be IPv4".into());
    }
    if bind.port() < 1024 {
        return Err("network.vxlan.bind port must be unprivileged (>=1024)".into());
    }
    if peer.port() == 0 {
        return Err("network.vxlan.peer port must be non-zero".into());
    }
    if v.vni == 0 || v.vni > 0xFF_FFFF {
        return Err("network.vxlan.vni must be 1..=16777215".into());
    }
    let link = parse_subnet(&v.link_cidr).map_err(|e| format!("network.vxlan.link_cidr: {e}"))?;
    if cidr_overlaps(link, (subnet, subnet_prefix)) {
        return Err("network.vxlan.link_cidr overlaps the VPN subnet".into());
    }
    let local_ip = parse_ipv4(&v.local_ip, "network.vxlan.local_ip")?;
    let gateway_ip = parse_ipv4(&v.gateway_ip, "network.vxlan.gateway_ip")?;
    if local_ip == gateway_ip {
        return Err("network.vxlan local_ip and gateway_ip must differ".into());
    }
    for (name, ip) in [("local_ip", local_ip), ("gateway_ip", gateway_ip)] {
        if !in_cidr(ip, link) {
            return Err(format!("network.vxlan.{name} is not inside link_cidr"));
        }
        if !is_unicast_host(ip) || ip == server_ip || ip == subnet {
            return Err(format!("network.vxlan.{name} is not a usable unicast host"));
        }
        if ip == pool_start || ip == pool_end {
            return Err(format!("network.vxlan.{name} collides with the VPN pool"));
        }
    }
    let local_mac = parse_mac(&v.local_mac, "network.vxlan.local_mac")?;
    let gateway_mac = parse_mac(&v.gateway_mac, "network.vxlan.gateway_mac")?;
    if local_mac == gateway_mac {
        return Err("network.vxlan MACs must differ".into());
    }
    if !(576..=9000).contains(&v.underlay_mtu) {
        return Err("network.vxlan.underlay_mtu must be 576..=9000".into());
    }
    let mut routes = Vec::new();
    for r in &v.routes {
        let route = parse_subnet(r).map_err(|e| format!("network.vxlan route '{r}': {e}"))?;
        if route.1 == 0 {
            return Err("network.vxlan routes must not include 0.0.0.0/0".into());
        }
        if cidr_overlaps(route, (subnet, subnet_prefix)) {
            return Err(format!("network.vxlan route '{r}' overlaps the VPN subnet"));
        }
        if cidr_overlaps(route, link) {
            return Err(format!("network.vxlan route '{r}' overlaps link_cidr"));
        }
        if routes.iter().any(|prev| cidr_overlaps(route, *prev)) {
            return Err(format!(
                "network.vxlan route '{r}' overlaps an earlier route"
            ));
        }
        routes.push(route);
    }
    let mut ingress_allow = Vec::new();
    for r in &v.ingress_allow {
        let source = parse_subnet(&r.source_cidr)
            .map_err(|e| format!("network.vxlan.ingress_allow source_cidr: {e}"))?;
        let destination = parse_subnet(&r.destination_cidr)
            .map_err(|e| format!("network.vxlan.ingress_allow destination_cidr: {e}"))?;
        // Destination must lie inside the VPN subnet (subset check).
        let (dlo, dhi) = cidr_range(destination.0, destination.1);
        let (slo, shi) = cidr_range(subnet, subnet_prefix);
        if dlo < slo || dhi > shi {
            return Err(
                "network.vxlan.ingress_allow destination_cidr must be within the VPN subnet".into(),
            );
        }
        let protocol = match r.protocol.as_str() {
            "tcp" => IngressProto::Tcp,
            "udp" => IngressProto::Udp,
            "icmp_echo" => IngressProto::IcmpEcho,
            other => {
                return Err(format!(
                    "network.vxlan.ingress_allow protocol must be tcp/udp/icmp_echo, got '{other}'"
                ))
            }
        };
        if protocol == IngressProto::IcmpEcho && !r.destination_ports.is_empty() {
            return Err(
                "network.vxlan.ingress_allow destination_ports is not valid for icmp_echo".into(),
            );
        }
        if r.destination_ports.contains(&0) {
            return Err("network.vxlan.ingress_allow ports must be 1..=65535".into());
        }
        // Ingress sources must be reachable via a configured VXLAN route
        // (consistency between ingress_allow and the return route set).
        let (slo2, shi2) = cidr_range(source.0, source.1);
        let covered = routes.iter().any(|route| {
            let (lo, hi) = cidr_range(route.0, route.1);
            slo2 >= lo && shi2 <= hi
        });
        if !covered {
            return Err(
                "network.vxlan.ingress_allow source_cidr must be within a vxlan route".into(),
            );
        }
        ingress_allow.push(ResolvedIngressRule {
            source,
            destination,
            protocol,
            ports: r.destination_ports.clone(),
        });
    }
    Ok(ResolvedVxlan {
        bind,
        peer,
        vni: v.vni,
        link_cidr: link,
        local_ip,
        local_mac,
        gateway_ip,
        gateway_mac,
        routes,
        underlay_mtu: v.underlay_mtu,
        ingress_allow,
    })
}

fn validate_pool(
    subnet: Ipv4Addr,
    prefix: u8,
    server_ip: Ipv4Addr,
    start: Ipv4Addr,
    end: Ipv4Addr,
) -> Result<(), String> {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let network = u32::from(subnet) & mask;
    let broadcast = network | !mask;
    let server = u32::from(server_ip);
    let s = u32::from(start);
    let e = u32::from(end);

    if s > e {
        return Err("network.pool_start must be <= pool_end".into());
    }
    // server_ip must be a unicast host address within the subnet, not the
    // network or broadcast address, and not inside the dynamic pool.
    if !same_subnet(server_ip, subnet, prefix) {
        return Err("server_ip must be within subnet".into());
    }
    if server == network || server == broadcast {
        return Err("server_ip must not be the network or broadcast address".into());
    }
    if server >= s && server <= e {
        return Err("server_ip must not fall within the dynamic pool range".into());
    }
    if !same_subnet(start, subnet, prefix) || !same_subnet(end, subnet, prefix) {
        return Err("pool must be within subnet".into());
    }
    if s == network || s == broadcast || e == network || e == broadcast {
        return Err("pool must not include the network or broadcast address".into());
    }
    // Reject unspecified / multicast / loopback virtual addresses (RFC 1812
    // §4.3.2.3/§4.3.2.8): a VPN tunnel address must be a unicast host.
    if !is_unicast_host(server_ip) {
        return Err("server_ip must be a unicast host address".into());
    }
    if !is_unicast_host(start) || !is_unicast_host(end) {
        return Err("pool must be unicast host addresses".into());
    }
    // The pool range must not INTERSECT any forbidden range (not just its ends):
    // unspecified, loopback, link-local, multicast, broadcast.
    if range_has_forbidden(s, e) {
        return Err("pool intersects a forbidden address range".into());
    }
    Ok(())
}

/// A unicast host address: not unspecified, not loopback, not link-local,
/// not multicast, not broadcast.
pub(crate) fn is_unicast_host(ip: Ipv4Addr) -> bool {
    let u = u32::from(ip);
    !(u == 0
        || u == u32::MAX
        || (ip.octets()[0] == 127)
        || (ip.octets()[0] == 169 && ip.octets()[1] == 254)
        || (ip.octets()[0] & 0xf0) == 0xe0)
}

/// Whether the inclusive range [start, end] intersects a forbidden range.
fn range_has_forbidden(start: u32, end: u32) -> bool {
    // 0.0.0.0 (unspecified) is the minimum address.
    if start == 0 {
        return true;
    }
    // 127.0.0.0/8 loopback
    if start <= 0x7FFF_FFFF && end >= 0x7F00_0000 {
        return true;
    }
    // 169.254.0.0/16 link-local
    if start <= 0xA9FE_FFFF && end >= 0xA9FE_0000 {
        return true;
    }
    // 224.0.0.0/4 multicast
    if start <= 0xEFFF_FFFF && end >= 0xE000_0000 {
        return true;
    }
    // 255.255.255.255 broadcast
    if end == u32::MAX {
        return true;
    }
    false
}

fn same_subnet(ip: Ipv4Addr, subnet: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    u32::from(ip) & mask == u32::from(subnet) & mask
}

/// Parse a CIDR string like `10.0.0.0/8` into (network, prefix).
pub fn parse_cidr(s: &str) -> Result<(Ipv4Addr, u8), String> {
    let (addr, prefix) = s
        .split_once('/')
        .ok_or_else(|| format!("invalid CIDR '{s}' (expected addr/prefix)"))?;
    let addr = parse_ipv4(addr, "CIDR address")?;
    let prefix: u8 = prefix
        .parse()
        .map_err(|_| format!("invalid CIDR prefix in '{s}'"))?;
    if prefix > 32 {
        return Err(format!("CIDR prefix > 32 in '{s}'"));
    }
    Ok((addr, prefix))
}

/// Parse the subnet string (e.g. `10.100.0.0/24`) into (network, prefix).
pub fn parse_subnet(s: &str) -> Result<(Ipv4Addr, u8), String> {
    parse_cidr(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sstp-cfg-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.toml");
        std::fs::write(&p, body).unwrap();
        p
    }

    const GOOD: &str = r#"
[server]
listen = "127.0.0.1:8443"
max_clients = 16

[tls]
cert_file = "fullchain.pem"
key_file = "privkey.pem"
server_name = "localhost"
reload_interval_sec = 30

[auth]
users_file = "users.toml"

[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
dns = ["1.1.1.1", "8.8.8.8"]
mru = 1400
client_to_client = true
external_access = true

[network.nat]
icmp_echo = "auto"

[egress]
allow_public = true
allow_cidrs = []
deny_cidrs = []

[limits]
max_tcp_per_client = 128
"#;

    #[test]
    fn good_config_resolves() {
        let p = write_tmp("good", GOOD);
        let r = ResolvedConfig::load(&p).unwrap();
        assert_eq!(r.listen.to_string(), "127.0.0.1:8443");
        assert_eq!(r.pool_start, Ipv4Addr::new(10, 100, 0, 100));
    }

    #[test]
    fn local_entry_disabled_by_default_and_valid_enabled() {
        // Absent section => disabled; the old config resolves unchanged.
        let r = ResolvedConfig::load(&write_tmp("le-default", GOOD)).unwrap();
        assert!(r.local_entry.is_none());

        let enabled = GOOD.replace(
            "[limits]",
            "[local_entry]\nenabled = true\nbind = \"127.0.0.1:8444\"\nprincipal = \"local-user\"\nmax_flows = 8\n[[local_entry.allow]]\nip = \"10.100.0.20\"\nport = 12345\n\n[limits]",
        );
        let r = ResolvedConfig::load(&write_tmp("le-enabled", &enabled)).unwrap();
        let le = r.local_entry.expect("resolved local entry");
        assert_eq!(le.bind.to_string(), "127.0.0.1:8444");
        assert_eq!(le.principal, "local-user");
        assert_eq!(le.max_flows, 8);
        assert_eq!(le.allow, vec!((Ipv4Addr::new(10, 100, 0, 20), 12345)));
    }

    #[test]
    fn local_entry_invalid_rejected() {
        let le = |bind: &str, principal: &str, max_flows: &str, allow: &str| {
            format!(
                "[local_entry]\nenabled = true\nbind = \"{bind}\"\nprincipal = \"{principal}\"\nmax_flows = {max_flows}\n{allow}\n\n[limits]"
            )
        };
        let one_allow = "[[local_entry.allow]]\nip = \"10.100.0.20\"\nport = 12345\n";
        let cases: Vec<(&str, String)> = vec![
            (
                "wildcard bind",
                le("0.0.0.0:8444", "local-user", "8", one_allow),
            ),
            (
                "privileged bind port",
                le("127.0.0.1:80", "local-user", "8", one_allow),
            ),
            (
                "ephemeral bind port",
                le("127.0.0.1:0", "local-user", "8", one_allow),
            ),
            ("missing allow", le("127.0.0.1:8444", "local-user", "8", "")),
            (
                "external allow",
                le(
                    "127.0.0.1:8444",
                    "local-user",
                    "8",
                    "[[local_entry.allow]]\nip = \"8.8.8.8\"\nport = 53\n",
                ),
            ),
            (
                "broadcast allow",
                le(
                    "127.0.0.1:8444",
                    "local-user",
                    "8",
                    "[[local_entry.allow]]\nip = \"10.100.0.255\"\nport = 12345\n",
                ),
            ),
            (
                "server ip allow",
                le(
                    "127.0.0.1:8444",
                    "local-user",
                    "8",
                    "[[local_entry.allow]]\nip = \"10.100.0.1\"\nport = 12345\n",
                ),
            ),
            (
                "bad principal",
                le("127.0.0.1:8444", "-bad", "8", one_allow),
            ),
            (
                "zero max_flows",
                le("127.0.0.1:8444", "local-user", "0", one_allow),
            ),
            (
                "huge max_flows",
                le("127.0.0.1:8444", "local-user", "1025", one_allow),
            ),
        ];
        for (name, body) in cases {
            let body = GOOD.replace("[limits]", &body);
            assert!(
                ResolvedConfig::load(&write_tmp("le-bad", &body)).is_err(),
                "{name} should be rejected"
            );
        }
        // Deny precedence: an otherwise valid allow covered by egress.deny_cidrs.
        let denied = GOOD.replace(
            "[limits]",
            "[local_entry]\nenabled = true\nbind = \"127.0.0.1:8444\"\nprincipal = \"local-user\"\nmax_flows = 8\n[[local_entry.allow]]\nip = \"10.100.0.20\"\nport = 12345\n\n[egress]\nallow_public = true\nallow_cidrs = []\ndeny_cidrs = [\"10.100.0.20/32\"]\n\n[limits]",
        );
        assert!(
            ResolvedConfig::load(&write_tmp("le-denied", &denied)).is_err(),
            "denied allow should be rejected"
        );
    }

    #[test]
    fn gateway_ports_need_external_access() {
        // Valid: gateway ports with external_access = true.
        let ok = GOOD.replace(
            "[network.nat]\nicmp_echo = \"auto\"",
            "[network.gateway]\ntcp_ports = [3389]\nudp_ports = []\n\n[network.nat]\nicmp_echo = \"auto\"",
        );
        assert!(ResolvedConfig::load(&write_tmp("gw-ok", &ok)).is_ok());
        // Invalid: gateway ports but external_access = false (would never relay).
        let bad = ok.replace("external_access = true", "external_access = false");
        assert!(ResolvedConfig::load(&write_tmp("gw-bad", &bad)).is_err());
        // Invalid: port 0 is not a relay target.
        let zero = GOOD.replace(
            "[network.nat]\nicmp_echo = \"auto\"",
            "[network.gateway]\ntcp_ports = [0]\nudp_ports = []\n\n[network.nat]\nicmp_echo = \"auto\"",
        );
        assert!(ResolvedConfig::load(&write_tmp("gw-zero", &zero)).is_err());
    }

    #[test]
    fn unknown_key_rejected() {
        let body = GOOD.replace("max_clients = 16", "max_clients = 16\nbogus = 1");
        let p = write_tmp("unknown", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn bad_reload_interval_rejected() {
        let body = GOOD.replace("reload_interval_sec = 30", "reload_interval_sec = 0");
        let p = write_tmp("reload", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn bad_icmp_mode_rejected() {
        let body = GOOD.replace("icmp_echo = \"auto\"", "icmp_echo = \"yes\"");
        let p = write_tmp("icmp", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn pool_order_rejected() {
        let body = GOOD.replace(
            "pool_start = \"10.100.0.100\"",
            "pool_start = \"10.100.0.200\"",
        );
        let p = write_tmp("pool", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn server_ip_in_pool_rejected() {
        let body = GOOD.replace("server_ip = \"10.100.0.1\"", "server_ip = \"10.100.0.150\"");
        let p = write_tmp("srvpool", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn dns_must_be_ipv4() {
        let body = GOOD.replace(
            "dns = [\"1.1.1.1\", \"8.8.8.8\"]",
            "dns = [\"2606:4700:4700::1111\"]",
        );
        let p = write_tmp("dns6", &body);
        assert!(ResolvedConfig::load(&p).is_err());
    }

    #[test]
    fn auth_mode_defaults_and_validation() {
        // Absent mode = legacy mschapv2 (full backward compatibility).
        let p = write_tmp("authdef", GOOD);
        let cfg = ResolvedConfig::load(&p).unwrap();
        assert_eq!(cfg.auth_mode, AuthMode::Mschapv2);
        assert_eq!(cfg.max_parallel_hashes, 2);

        let pap = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_argon2id\"\nmax_parallel_hashes = 2",
        );
        let cfg = ResolvedConfig::load(&write_tmp("authpap", &pap)).unwrap();
        assert_eq!(cfg.auth_mode, AuthMode::PapArgon2id);

        // Unknown mode value.
        let bad = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap\"",
        );
        assert!(ResolvedConfig::load(&write_tmp("authbad", &bad)).is_err());

        // Out-of-range parallel hashes rejected before any KDF work.
        let bad2 = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_argon2id\"\nmax_parallel_hashes = 9",
        );
        assert!(ResolvedConfig::load(&write_tmp("authpar", &bad2)).is_err());

        // Debug plaintext mode is refused in normal builds (feature +
        // debug_assertions gate; this test binary has debug_assertions but
        // not the feature, so it must fail closed).
        let dbg = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_debug_plaintext\"",
        );
        assert!(ResolvedConfig::load(&write_tmp("authdbg", &dbg)).is_err());

        // saslauthd section only with its mode, and vice versa.
        let sasl_no_sec = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_saslauthd\"",
        );
        assert!(ResolvedConfig::load(&write_tmp("authsasl0", &sasl_no_sec)).is_err());
        let sasl_wrong_mode = format!(
            "{}\n[auth.saslauthd]\nsocket_path = \"/run/saslauthd/mux\"\nservice = \"sstp\"\nexpected_peer_uid = 1234\n",
            GOOD
        );
        assert!(ResolvedConfig::load(&write_tmp("authsasl1", &sasl_wrong_mode)).is_err());
        let sasl_ok = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_saslauthd\"",
        );
        let sasl_ok = format!(
            "{sasl_ok}\n[auth.saslauthd]\nsocket_path = \"/run/saslauthd/mux\"\nservice = \"sstp\"\nrealm = \"\"\nexpected_peer_uid = 1234\ntimeout_sec = 5\nmax_inflight = 4\n"
        );
        let cfg = ResolvedConfig::load(&write_tmp("authsasl2", &sasl_ok)).unwrap();
        assert_eq!(cfg.auth_mode, AuthMode::PapSaslauthd);
        assert!(cfg.saslauthd.is_some());
        // Relative socket path rejected.
        let sasl_rel = sasl_ok.replace("/run/saslauthd/mux", "relative/mux");
        assert!(ResolvedConfig::load(&write_tmp("authsasl3", &sasl_rel)).is_err());
    }

    #[cfg(feature = "insecure-debug-pap")]
    #[test]
    fn debug_plaintext_requires_loopback() {
        // Only compiled into the gated debug build (feature +
        // debug_assertions both required for acceptance at all).
        if !cfg!(debug_assertions) {
            return;
        }
        let ok = GOOD.replace(
            "users_file = \"users.toml\"",
            "users_file = \"users.toml\"\nmode = \"pap_debug_plaintext\"",
        );
        assert_eq!(
            ResolvedConfig::load(&write_tmp("dbgloop", &ok))
                .unwrap()
                .auth_mode,
            AuthMode::PapDebugPlaintext
        );
        let bad = ok.replace("127.0.0.1:8443", "0.0.0.0:8443");
        assert!(ResolvedConfig::load(&write_tmp("dbgbind", &bad)).is_err());
    }

    #[test]
    fn vxlan_config_validation() {
        let vx = format!(
            "{}\n[network.vxlan]\nenabled = true\nbind = \"0.0.0.0:4789\"\npeer = \"192.0.2.20:4789\"\nvni = 100\nlink_cidr = \"172.31.255.0/30\"\nlocal_ip = \"172.31.255.1\"\nlocal_mac = \"02:00:00:00:00:01\"\ngateway_ip = \"172.31.255.2\"\ngateway_mac = \"02:00:00:00:00:02\"\nroutes = [\"10.20.0.0/16\"]\nunderlay_mtu = 1500\n",
            GOOD
        );
        let cfg = ResolvedConfig::load(&write_tmp("vxok", &vx)).unwrap();
        let r = cfg.vxlan.as_ref().expect("vxlan resolved");
        assert_eq!(r.vni, 100);
        assert_eq!(r.routes.len(), 1);

        // Enabled VXLAN with external_access=false is refused at load.
        let no_ext = vx.replace("external_access = true", "external_access = false");
        assert!(ResolvedConfig::load(&write_tmp("vxnoext", &no_ext)).is_err());
        // Disabled section resolves to None (no socket).
        let off = vx.replace("enabled = true", "enabled = false");
        assert!(ResolvedConfig::load(&write_tmp("vxoff", &off))
            .unwrap()
            .vxlan
            .is_none());

        // Route overlapping the VPN subnet rejected.
        let bad_route = vx.replace("10.20.0.0/16", "10.100.0.0/24");
        assert!(ResolvedConfig::load(&write_tmp("vxroute", &bad_route)).is_err());
        // Default route rejected.
        let bad_def = vx.replace("10.20.0.0/16", "0.0.0.0/0");
        assert!(ResolvedConfig::load(&write_tmp("vxdef", &bad_def)).is_err());
        // Privileged bind port rejected.
        let bad_port = vx.replace("0.0.0.0:4789", "0.0.0.0:443");
        assert!(ResolvedConfig::load(&write_tmp("vxport", &bad_port)).is_err());
        // Identical MACs rejected.
        let bad_mac = vx.replace("02:00:00:00:00:02", "02:00:00:00:00:01");
        assert!(ResolvedConfig::load(&write_tmp("vxmac", &bad_mac)).is_err());
    }

    #[test]
    fn server_ip_network_or_broadcast_rejected() {
        let net = GOOD.replace("server_ip = \"10.100.0.1\"", "server_ip = \"10.100.0.0\"");
        assert!(ResolvedConfig::load(&write_tmp("net", &net)).is_err());
        let bcast = GOOD.replace("server_ip = \"10.100.0.1\"", "server_ip = \"10.100.0.255\"");
        assert!(ResolvedConfig::load(&write_tmp("bcast", &bcast)).is_err());
    }

    const L2_LIFECYCLE: &str = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "vxlans"
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"
macs = ["02:00:00:00:00:02"]
[[l2_lifecycle.links.ports]]
port = 3
role = "ethernet"
macs = ["02:00:00:00:00:03"]
"#;

    const L2_VXLAN: &str = r#"
[l2_vxlan]
enabled = true
bind = "127.0.0.1:4789"
peer = "127.0.0.1:4789"
vni = 100
port = 1
underlay_mtu = 1500
"#;

    #[test]
    fn l2_vxlan_enabled_resolves_against_explicit_lifecycle() {
        let cfg = format!("{GOOD}{L2_LIFECYCLE}{L2_VXLAN}");
        let r = ResolvedConfig::load(&write_tmp("l2vxok", &cfg)).unwrap();
        let l2 = r
            .l2_vxlan
            .as_ref()
            .expect("l2 vxlan resolved")
            .first()
            .expect("l2 vxlan has one entry");
        assert_eq!(l2.vni, 100);
        assert_eq!(l2.port, 1);
        assert_eq!(l2.underlay_mtu, 1500);
        assert_eq!(l2.peer.to_string(), "127.0.0.1:4789");
        assert!(r.l2_lifecycle_spec().is_some());
    }

    #[test]
    fn l2_vxlan_multi_port_resolves_and_keeps_single_form() {
        let lifecycle = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "vxlans"
attach = true
[[l2_lifecycle.links.ports]]
port = 2
role = "vxlans"
attach = true
"#;
        let multi = r#"
[l2_vxlan]
enabled = true
underlay_mtu = 1500
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14790"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.1:14790"
peer = "127.0.0.1:14789"
vni = 100
port = 2
underlay_mtu = 1400
"#;
        let r = ResolvedConfig::load(&write_tmp(
            "l2vxmulti",
            &format!("{GOOD}{lifecycle}{multi}"),
        ))
        .expect("multi-port config resolves");
        let ports = r.l2_vxlan.as_ref().expect("l2 vxlan resolved");
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].bind.to_string(), "127.0.0.1:14789");
        assert_eq!(ports[0].peer.to_string(), "127.0.0.1:14790");
        assert_eq!(ports[0].vni, 100);
        assert_eq!(ports[0].port, 1);
        assert_eq!(ports[0].underlay_mtu, 1500);
        assert_eq!(ports[1].bind.to_string(), "127.0.0.1:14790");
        assert_eq!(ports[1].peer.to_string(), "127.0.0.1:14789");
        assert_eq!(ports[1].port, 2);
        assert_eq!(ports[1].underlay_mtu, 1400);
    }

    #[test]
    fn l2_vxlan_multi_port_rejects_duplicate_overlap_and_mixed_forms() {
        let lifecycle = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "vxlans"
attach = true
[[l2_lifecycle.links.ports]]
port = 2
role = "vxlans"
attach = true
"#;
        // Same bind address on two ports: one socket per port, no demux.
        let dup_bind = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14790"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14791"
vni = 100
port = 2
"#;
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxdupbind",
            &format!("{GOOD}{lifecycle}{dup_bind}")
        ))
        .is_err());

        // Wildcard/specific overlap on one UDP port is rejected even with
        // different peers and valid lifecycle ports (both vni 100, ports 1/2).
        let overlap = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "0.0.0.0:14789"
peer = "127.0.0.1:14791"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14792"
vni = 100
port = 2
"#;
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxoverlap",
            &format!("{GOOD}{lifecycle}{overlap}"),
        ))
        .expect_err("L2-L2 wildcard/specific overlap must be rejected");
        assert!(
            err.contains("overlaps earlier bind"),
            "unexpected overlap error: {err}"
        );

        // Mixed list and single fields is ambiguous: reject.
        let mixed = r#"
[l2_vxlan]
enabled = true
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14790"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.1:14790"
peer = "127.0.0.1:14789"
vni = 100
port = 2
"#;
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxmixed",
            &format!("{GOOD}{lifecycle}{mixed}")
        ))
        .is_err());

        // An IPv6 peer in the list form is rejected (valid bracketed syntax,
        // not a parse accident).
        let ipv6_peer = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "[::1]:14790"
vni = 100
port = 1
"#;
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxipv6list",
            &format!("{GOOD}{lifecycle}{ipv6_peer}")
        ))
        .is_err());

        // Per-port MTU out of range is rejected before any socket exists.
        let bad_mtu = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14790"
vni = 100
port = 1
underlay_mtu = 575
"#;
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxbadmtu",
            &format!("{GOOD}{lifecycle}{bad_mtu}")
        ))
        .is_err());
    }

    #[test]
    fn l2_vxlan_rejects_l2_l2_overlap_and_duplicate_logical_port() {
        let lifecycle = r#"
[l2_lifecycle]
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "vxlans"
attach = true
[[l2_lifecycle.links.ports]]
port = 2
role = "vxlans"
attach = true
"#;

        // Specific then wildcard: the overlap check is order-independent.
        let specific_first = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14791"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "0.0.0.0:14789"
peer = "127.0.0.1:14792"
vni = 100
port = 2
"#;
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxrev",
            &format!("{GOOD}{lifecycle}{specific_first}"),
        ))
        .expect_err("specific then wildcard must be rejected");
        assert!(
            err.contains("overlaps earlier bind"),
            "unexpected overlap error: {err}"
        );

        // Same (VNI, logical port) twice with different binds: no address
        // overlap, but one connector per lifecycle port.
        let same_logical_port = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14791"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.2:14789"
peer = "127.0.0.1:14792"
vni = 100
port = 1
"#;
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxsameport",
            &format!("{GOOD}{lifecycle}{same_logical_port}"),
        ))
        .expect_err("duplicate vni/port must be rejected");
        assert!(
            err.contains("used more than once"),
            "unexpected duplicate-port error: {err}"
        );

        // A normal two-bind config with distinct ports/addresses is accepted.
        let ok = r#"
[l2_vxlan]
enabled = true
[[l2_vxlan.ports]]
bind = "127.0.0.1:14789"
peer = "127.0.0.1:14791"
vni = 100
port = 1
[[l2_vxlan.ports]]
bind = "127.0.0.2:14790"
peer = "127.0.0.1:14791"
vni = 100
port = 2
"#;
        let r = ResolvedConfig::load(&write_tmp("l2vxok2", &format!("{GOOD}{lifecycle}{ok}")))
            .expect("distinct binds and ports resolve");
        let ports = r.l2_vxlan.as_ref().expect("resolved");
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[1].bind.to_string(), "127.0.0.2:14790");
    }

    #[test]
    fn l2_vxlan_max_ports_boundary_16_ok_17_rejected() {
        let ports: String = (1..=16)
            .map(|p| {
                format!(
                    "[[l2_lifecycle.links.ports]]\nport = {p}\nrole = \"vxlans\"\nattach = true\n"
                )
            })
            .collect();
        let lifecycle =
            format!("[l2_lifecycle]\n[[l2_lifecycle.links]]\nvni = 100\nsegment = 100\n{ports}");

        let entries = |n: usize| -> String {
            let mut s = String::from("[l2_vxlan]\nenabled = true\nunderlay_mtu = 1500\n");
            for i in 0..n {
                s.push_str(&format!(
                    "[[l2_vxlan.ports]]\nbind = \"127.0.0.1:{}\"\npeer = \"127.0.0.1:{}\"\nvni = 100\nport = {}\n",
                    15000 + i,
                    16000 + i,
                    i + 1
                ));
            }
            s
        };

        let r = ResolvedConfig::load(&write_tmp(
            "l2vx16",
            &format!("{GOOD}{lifecycle}{}", entries(16)),
        ))
        .expect("16 ports accepted");
        assert_eq!(r.l2_vxlan.as_ref().expect("resolved").len(), 16);

        let err = ResolvedConfig::load(&write_tmp(
            "l2vx17",
            &format!("{GOOD}{lifecycle}{}", entries(17)),
        ))
        .expect_err("17 ports rejected");
        assert!(err.contains("at most 16"), "unexpected max error: {err}");
    }

    #[test]
    fn l2_vxlan_requires_lifecycle_and_vxlans_role() {
        // Enabled without [l2_lifecycle] is a hard error, never an implicit
        // lifecycle and never a conversion from the L3 uplink.
        let no_life = format!("{GOOD}{L2_VXLAN}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxnolife", &no_life)).is_err());

        // The named port must be Vxlan-role, not Ethernet.
        let eth_port_1 = L2_LIFECYCLE.replace(
            "port = 1\nrole = \"vxlans\"",
            "port = 1\nrole = \"ethernet\"",
        );
        let wrong_role = format!("{GOOD}{eth_port_1}{L2_VXLAN}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxwrongrole", &wrong_role)).is_err());

        // A VNI absent from [l2_lifecycle] is rejected.
        let bad_vni = L2_VXLAN.replace("vni = 100", "vni = 200");
        let bad_vni_cfg = format!("{GOOD}{L2_LIFECYCLE}{bad_vni}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxbadvni", &bad_vni_cfg)).is_err());
    }

    #[test]
    fn l2_vxlan_disabled_and_invalid_rejected() {
        let off = format!(
            "{GOOD}{L2_LIFECYCLE}{}",
            L2_VXLAN.replace("enabled = true", "enabled = false")
        );
        assert!(ResolvedConfig::load(&write_tmp("l2vxoff", &off))
            .unwrap()
            .l2_vxlan
            .is_none());

        // Peer-only replacement: the bind stays the valid fixed
        // 127.0.0.1:4789 so the rejection is attributable to the peer rule
        // (review 8299732821 B), not to a rewritten bind.
        let ipv6_peer = L2_VXLAN.replace("peer = \"127.0.0.1:4789\"", "peer = \"[::1]:4789\"");
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxip6",
            &format!("{GOOD}{L2_LIFECYCLE}{ipv6_peer}"),
        ))
        .expect_err("IPv6 peer rejected");
        assert!(
            err.contains("peer must be a unicast IPv4"),
            "unexpected IPv6 peer error: {err}"
        );

        let multicast_peer =
            L2_VXLAN.replace("peer = \"127.0.0.1:4789\"", "peer = \"224.0.0.1:4789\"");
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxmcast",
            &format!("{GOOD}{L2_LIFECYCLE}{multicast_peer}"),
        ))
        .expect_err("multicast peer rejected");
        assert!(
            err.contains("peer must be a unicast IPv4"),
            "unexpected multicast peer error: {err}"
        );

        let broadcast_peer = L2_VXLAN.replace(
            "peer = \"127.0.0.1:4789\"",
            "peer = \"255.255.255.255:4789\"",
        );
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxbcast",
            &format!("{GOOD}{L2_LIFECYCLE}{broadcast_peer}"),
        ))
        .expect_err("broadcast peer rejected");
        assert!(
            err.contains("peer must be a unicast IPv4"),
            "unexpected broadcast peer error: {err}"
        );

        let unspecified_peer =
            L2_VXLAN.replace("peer = \"127.0.0.1:4789\"", "peer = \"0.0.0.0:4789\"");
        let err = ResolvedConfig::load(&write_tmp(
            "l2vxunspec",
            &format!("{GOOD}{L2_LIFECYCLE}{unspecified_peer}"),
        ))
        .expect_err("unspecified peer rejected");
        assert!(
            err.contains("peer must be a unicast IPv4"),
            "unexpected unspecified peer error: {err}"
        );

        let low_mtu = L2_VXLAN.replace("underlay_mtu = 1500", "underlay_mtu = 500");
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxmtu",
            &format!("{GOOD}{L2_LIFECYCLE}{low_mtu}")
        ))
        .is_err());

        let bad_bind = L2_VXLAN.replace("bind = \"127.0.0.1:4789\"", "bind = \"nope\"");
        assert!(ResolvedConfig::load(&write_tmp(
            "l2vxbind",
            &format!("{GOOD}{L2_LIFECYCLE}{bad_bind}")
        ))
        .is_err());
    }

    #[test]
    fn l2_vxlan_conflicts_with_l3_bind_vni() {
        let l3 = r#"
[network.vxlan]
enabled = true
bind = "0.0.0.0:4789"
peer = "192.0.2.20:4789"
vni = 100
link_cidr = "172.31.255.0/30"
local_ip = "172.31.255.1"
local_mac = "02:00:00:00:00:01"
gateway_ip = "172.31.255.2"
gateway_mac = "02:00:00:00:00:02"
routes = ["10.20.0.0/16"]
underlay_mtu = 1500
"#;
        let l2 = L2_VXLAN.replace("bind = \"127.0.0.1:4789\"", "bind = \"0.0.0.0:4789\"");
        let cfg = format!("{GOOD}{L2_LIFECYCLE}{l2}{l3}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxl3", &cfg)).is_err());
    }

    #[test]
    fn l2_vxlan_l3_wildcard_overlap_rejects_even_with_different_vni() {
        // The L3 uplink uses a different VNI, but a wildcard bind on the same
        // UDP port still cannot share the socket.
        let l3 = r#"
[network.vxlan]
enabled = true
bind = "0.0.0.0:4789"
peer = "192.0.2.20:4789"
vni = 200
link_cidr = "172.31.255.0/30"
local_ip = "172.31.255.1"
local_mac = "02:00:00:00:00:01"
gateway_ip = "172.31.255.2"
gateway_mac = "02:00:00:00:00:02"
routes = ["10.20.0.0/16"]
underlay_mtu = 1500
"#;
        let l2 = L2_VXLAN.replace("bind = \"127.0.0.1:4789\"", "bind = \"0.0.0.0:4789\"");
        let cfg = format!("{GOOD}{L2_LIFECYCLE}{l2}{l3}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxl3wild", &cfg)).is_err());
    }

    #[test]
    fn l2_vxlan_specific_l3_bind_no_overlap_is_ok() {
        let l3 = r#"
[network.vxlan]
enabled = true
bind = "198.51.100.1:4789"
peer = "192.0.2.20:4789"
vni = 200
link_cidr = "172.31.255.0/30"
local_ip = "172.31.255.1"
local_mac = "02:00:00:00:00:01"
gateway_ip = "172.31.255.2"
gateway_mac = "02:00:00:00:00:02"
routes = ["10.20.0.0/16"]
underlay_mtu = 1500
"#;
        let l2 = L2_VXLAN.replace("bind = \"127.0.0.1:4789\"", "bind = \"192.0.2.1:4789\"");
        let cfg = format!("{GOOD}{L2_LIFECYCLE}{l2}{l3}");
        let r = ResolvedConfig::load(&write_tmp("l2vxl3ok", &cfg))
            .expect("specific non-overlapping binds should resolve");
        assert!(r.l2_vxlan.is_some());
    }

    #[test]
    fn l2_vxlan_rejects_invalid_bind_peer_and_mtu_boundaries() {
        let cases: [(&str, Option<&str>, Option<&str>); 8] = [
            ("bind ipv6", Some("bind = \"[::1]:4789\""), None),
            ("bind multicast", Some("bind = \"224.0.0.1:4789\""), None),
            (
                "bind broadcast",
                Some("bind = \"255.255.255.255:4789\""),
                None,
            ),
            ("bind port zero", Some("bind = \"127.0.0.1:0\""), None),
            ("peer port zero", None, Some("peer = \"127.0.0.1:0\"")),
            ("mtu too low", Some("underlay_mtu = 575"), None),
            ("mtu above core cap", Some("underlay_mtu = 16421"), None),
            ("peer ipv6", None, Some("peer = \"fe80::1:4789\"")),
        ];
        for (name, bind_replacement, peer_replacement) in cases {
            let mut l2 = L2_VXLAN.to_string();
            if let Some(r) = bind_replacement {
                l2 = l2.replace("bind = \"127.0.0.1:4789\"", r);
            }
            if let Some(r) = peer_replacement {
                l2 = l2.replace("peer = \"127.0.0.1:4789\"", r);
            }
            let cfg = format!("{GOOD}{L2_LIFECYCLE}{l2}");
            assert!(
                ResolvedConfig::load(&write_tmp(&format!("l2vxbad_{name}"), &cfg)).is_err(),
                "{name} should be rejected"
            );
        }

        let max_ok = L2_VXLAN.replace("underlay_mtu = 1500", "underlay_mtu = 16420");
        let cfg = format!("{GOOD}{L2_LIFECYCLE}{max_ok}");
        assert!(ResolvedConfig::load(&write_tmp("l2vxmtu_max", &cfg))
            .expect("16420 must be accepted")
            .l2_vxlan
            .is_some());
    }
}
