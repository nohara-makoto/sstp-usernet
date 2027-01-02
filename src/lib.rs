//! sstp-usernet library crate.
//!
//! All self-authored code forbids `unsafe`. Protocol parsing, authentication,
//! and packet handling treat all external input as untrusted.

#![forbid(unsafe_code)]

/// Phase 0 dependency-link and API self-test.
///
/// This module exercises every first-choice upstream library against real APIs
/// so that a musl static build provably links and runs the code paths we rely
/// on. It is development scaffolding and is invoked by the hidden
/// `phase0-selftest` subcommand and by the `phase0_link` integration test.
pub mod phase0;

/// U4 R3d: faithful OpenBSD if_etherbridge FDB core (connector-independent).
pub mod fdb;

/// Phase 1 independent PoC: user-mode NAT without TUN/TAP.
pub mod poc_phase1;

/// NT password hashing and credential validation (RFC 2759).
pub mod auth;

/// Authentication attempt limiting (AGENTS.md §8.1, R08c-2).
pub mod auth_limit;

/// MS-CHAPv2 NT response and authenticator response (RFC 2759).
pub mod mschapv2;

/// MPPE master/session key derivation from MS-CHAPv2 (RFC 3079 §3).
pub mod mppe;

/// SSTP Crypto Binding Compound MAC (MS-SSTP §3.2.5.2).
pub mod crypto_binding;

/// Configuration schema, loading, and validation (AGENTS.md §7.1).
pub mod config;

/// `users.toml` loading and validation (AGENTS.md §7.2).
pub mod users;

/// TLS certificate loading, generation, and hot reload (AGENTS.md §5.1.1).
pub mod tls;

/// Interactive initial setup (`init`, AGENTS.md §7.6).
pub mod init;

/// Shared IPv4 address plan/ownership (P3).
pub mod ipam;

/// SSTP framing: HTTPS request + control/data packets (MS-SSTP §5.2).
pub mod sstp;

/// PPP framing: LCP, IPCP, CHAP (RFC 1661/1332/2759).
pub mod ppp;

/// Session network-ready gate (AGENTS.md §5.4).
pub mod session;

/// Server accept loop and per-connection state machine (Phase 3).
pub mod serve;

/// Virtual IPv4 router (Phase 4a, AGENTS.md §6.2).
pub mod router;

/// External destination ACL (Phase 4b, AGENTS.md §7.1).
pub mod acl;

#[cfg(feature = "wstp")]
/// U3 unit33: trusted internal SOCKS5 CONNECT entry (post-auth, component only:
/// no listener, no new socket, no external fallback).
pub mod socks5_internal;

#[cfg(feature = "wstp")]
/// U3 unit38: internal UDP ASSOCIATE memory component (existing Router/packet
/// builder; no listener, no OS UDP socket, no external fallback).
pub mod udp_internal;

#[cfg(feature = "wstp")]
/// U4 unit40: shared TCP/UDP internal owner boundary (one
/// reservation/registration, common input demultiplex, TCP stack + UDP
/// associations; in-memory only, no listener/socket/external fallback).
pub mod common_owner;

#[cfg(feature = "wstp")]
/// U3 unit39: multi-association internal UDP owner (one reservation/registration,
/// multiple fixed-destination associations demuxed by client-local UDP port).
pub mod udp_owner;

pub mod tcp_bridge;
pub mod tcp_buffer;
pub mod tcp_stack;
/// Per-session user-mode NAT (Phase 4b, AGENTS.md §6.3).
pub mod usernet;

/// Cyrus SASL saslauthd delegation client (Phase 9, AGENTS.md §15.2).
pub mod saslauthd;

/// Userspace VXLAN codec (Phase 10a, AGENTS.md §15.3).
pub mod vxlan;

/// Product-side VXLAN <-> port-delivery L2 data boundary (Phase 10a,
/// review 8139915064, AGENTS.md §15.3). Non-test, non-socket.
pub mod vxlan_link;

/// Persistent L2 lifecycle owner (Phase 10a, unit 16, review 8141480242).
/// Non-test, non-socket; default disabled, no config -> nothing generated.
pub mod l2_lifecycle;

/// Runtime-owned L2 adapter (unit 24, review 8146796808): the single owner
/// plus bounded per-port device handles and one driver task. Non-test,
/// non-socket; built only for an explicit internal spec, no I/O.
pub mod l2_runtime;

/// Real UDP/VXLAN underlay for one explicit managed L2 port (review
/// 8289251789 C). Non-TUN/non-raw: one ordinary UDP socket per enabled
/// `[l2_vxlan]` entry, fixed peer/VNI/port, validated frames, bounded queues.
pub mod l2_vxlan;

/// In-memory Ethernet L2 port model (v0.2.0 U4 first unit,
/// docs/V0_2_0_USERNET_INTEGRATION.md §2).
pub mod l2;
/// IPv4 ↔ Ethernet adapter core and fixtures for one explicit L2 segment
/// (review 8303019492 C, first unit). Not wired into `serve()` yet: the real
/// Router/session/IPAM boundary and live port handle are the next step.
pub mod l2_adapter;
pub mod l2_core;
pub mod l2_vpn;
pub mod veb_policy;
