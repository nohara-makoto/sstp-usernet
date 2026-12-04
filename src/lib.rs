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

/// Phase 1 independent PoC: user-mode NAT without TUN/TAP.
pub mod poc_phase1;
