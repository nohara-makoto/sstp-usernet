# U3 unit22 — address-plan prefix, reservation-bound SSTP gate, WSTP CONNECT resolver lifetime

Review 8145141188 (report=8145104817, unit21) asked for three minimal fixes
and local regressions. This document is the evidence for that unit; it is not
a real WSTP/SSTP/PPP/VXLAN/load pass.

Branch `fix/r41-abnormal-close-reconnect`.

## 1. Implementation

- `src/router.rs`
  - `Router::subnet_cidr()` computed the prefix with `mask.trailing_zeros()`
    directly. That value is `32 - prefix`, so /24 reported /8 and /32 reported
    /0. It now uses `32 - mask.trailing_zeros()` (the mask==0 case yields 0).
  - Added `subnet_cidr_prefix_matches_subnet_prefix` covering /0, /8, /16,
    /24, /30 and /32 with the matching network address.
- `src/session.rs`
  - `SessionGate::for_reservation` comment corrected: it is an in-crate
    fixture/test helper. The real SSTP path does not call it with PPP
    booleans.
  - Recorded that `Reservation`'s public `username`/`ip` are mutable and that
    ownership decisions must use the immutable handle (id/generation/alive
    flag); this is an open ownership-contract gap, no API-breaking change.
- `src/serve.rs`
  - Added `gate_for_reservation()` and used it in `ppp_negotiate` after auth,
    Crypto Binding, LCP and IPCP, binding the live reservation id/generation
    and the same alive flag. The existing ready conditions and gate API are
    unchanged.
  - Added `real_session_gate_is_bound_to_live_reservation`: two reservations,
    each gate tied to its own reservation and not the other; a fully ready
    gate without identity is not tied.
- `wstp/src/server.rs`
  - Factored the real users-mode CONNECT/UDP path into
    `users_connect_relay`, with a per-CONNECT `ResolverCancelGuard` that sets
    the CONNECT's cancel flag on normal/early exit. Revocation keeps its
    explicit `term_rx` handling. Each CONNECT has its own flag/guard.
  - Tests: normal CONNECT end cancels the resolver's held context; two
    CONNECTs are independent (second starts with its own flag false while the
    first is already true); `internal_resolver = None` still uses the external
    path and relays normally.

## 2. Measurements (actual commands, host debug, toolchain 1.100.1)

| Command | Result |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib tcp_bridge::tests` | 4/4 PASS |
| `cargo test --locked -p sstp-usernet --lib` | 269 passed; 0 failed; 2 ignored |
| `cargo test --locked -p sstp-usernet --test ppp_auth` | 1/1 PASS (`full_ppp_auth_to_ipcp`) |
| `cargo test --locked -p sstp-usernet --test ppp_neg` | 5/5 PASS |
| `cargo test --locked -p sstp-usernet --test tcp_active_shared` | 1/1 PASS |
| `cargo test --locked -p sstp-usernet --test router_integration` | 1/1 PASS |
| `cargo test --locked -p wstp-experimental --lib server::tests` | 3/3 PASS |
| `cargo test --locked -p wstp-experimental --lib` | 35 passed; 0 failed; 0 ignored |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |

Execution counts: new/changed unit tests once each, full suites as shown,
PPP regressions once each. No full workspace/test-triple repeat, no musl
rebuild, no load/RSS/FD, no abnormal/fuzz.

## 3. Non-claims / remaining

- Not a real WSTP `InternalResolver` production wiring: the integrated path
  still defaults to `internal_resolver: None`; the new helper and guard are
  exercised with local fixtures and the None external path. Real resolver
  ownership across RPK/authz/IPAM generations remains the next unit's design.
- Not a real SSTP/PPP external path, NAT/GW/VXLAN, external target, real
  NIC/TUN/VTEP, load/RSS/FD/threads, abnormal/fuzz, or musl rebuild/static
  inspection. The musl binary was not rebuilt.
- Reservation `username`/`ip` remain publicly mutable (ownership-contract gap
  recorded above); no API-breaking change made.
- Existing standing NOT PASS items (client-initiated clean EOF, Yamux
  isolation, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, Soak
  INTERRUPTED, etc.) are unchanged.
- Local isolated environment only; formal GO/master merge/tag/release is
  separate approval.