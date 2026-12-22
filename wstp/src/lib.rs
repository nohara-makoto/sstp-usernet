#![forbid(unsafe_code)]
//! WSTP experimental E0: inner TLS 1.3 Raw Public Key (RFC 7250) mutual
//! authentication over an ordered byte-stream adapter, evaluated over
//! Engine.IO v4 (WebSocket and HTTP long polling) transports.
//!
//! This crate is independent of the SSTP product: it does not share its
//! configuration, authentication, or crypto-binding paths.

pub mod adapter;
pub mod cli;
pub mod engine_server;
pub mod http_connect;
pub mod keys;
pub mod relay;
#[cfg(feature = "r39-layer-metrics")]
pub mod r39_metrics;
pub mod rpk;
pub mod server;
pub mod socks5;
pub mod users;

#[cfg(feature = "engineio-client")]
pub mod engine_client;

#[cfg(feature = "y2-bounded-receive")]
pub mod y2_buffer;

#[cfg(feature = "credits")]
pub mod credit;

#[cfg(feature = "relay-credits")]
pub mod relay_credit;

#[cfg(feature = "yamux-poc")]
pub mod yamux_poc;

#[cfg(feature = "adapter-split")]
pub mod adapter_split;
