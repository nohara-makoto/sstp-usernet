#![forbid(unsafe_code)]

//! C1 isolated research PoC: standard SSTP client profile/protocol/crypto
//! self-test.
//!
//! This is the first compiling increment, not a connected client. It provides:
//! - profile configuration validation (no plaintext password/hash fields),
//! - a fail-closed session state machine whose IP gate is Ready only after
//!   LCP, MS-CHAPv2, Crypto Binding and IPCP/IP reservation,
//! - a proxy readiness gate that never fakes success before Ready and does
//!   not implement the relay in this increment,
//! - self-tests for RFC 2759 / MS-SSTP vectors, SSTP/PPP framing, the state
//!   gate, config validation and proxy readiness.
//!
//! The server library is currently used as a path dependency for already-tested
//! protocol/crypto primitives (temporary research coupling). The
//! server/integrated package never depends on this client. The next increment
//! will extract a shared `common` crate and remove the reverse dependency.
//!
//! No network connection, TUN, OS route/DNS changes, or real customer/production
//! use is implemented or claimed here.

pub mod cli;
pub mod config;
pub mod datapath;
pub mod policy;
pub mod proxy;
pub mod self_test;
pub mod session;
pub mod tcp_buffer;
pub mod tcp_stack;
pub mod wire;

pub use crate::tcp_buffer::Flow;
pub use config::{load_profile, Profile};
pub use proxy::{ensure_proxy_ready, ProxyError, ProxyFront};
pub use session::{CloseOnDrop, Phase, Session};
pub use wire::{connect, CbCorruption, WireConfig, WireError, WireSession};
