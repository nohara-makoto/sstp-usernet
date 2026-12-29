# R42 unit30 — owned internal Flow -> existing WSTP relay boundary (review 8170674157)

- Review: dot-review:v1 `8170674157` (report `8170636819`, unit29 accepted)
- Code commit: `d0fd22f` (`R42 unit30: hand owned internal Flow to existing WSTP relay`)
- Branch: `fix/r41-abnormal-close-reconnect` (base R40.10 `7fbc7ad`)
- Scope: minimal product-side boundary only. No new TCP stack, relay loop, queue,
  external socket, auth, ACL, gate, default route, permission or config change.

## 1. Change

`src/tcp_bridge.rs` (feature `wstp`, i.e. default build):

- `TcpRouterBridge::connect_internal(&self, peer, timeout) -> io::Result<Flow>`
  opens one normal connection from the endpoint's already-owned stack. The flow
  carries the bridge's reservation/gate/registration ownership; nothing else is
  introduced.
- `relay_owned_flow(flow, peer, limits, metrics_conn)` hands the already-owned
  `Flow` to the existing `wstp_experimental::relay::relay_bidirectional`. It is
  a type/ownership boundary only: `Flow` already implements
  `AsyncRead + AsyncWrite`, and no copy, queue, stack or relay loop is added.
- One lib test `tcp_bridge::tests::unit30_two_connections_same_stack_relayed_
  roundtrip_and_half_close_independent` (cfg `wstp`).

The product default path (`serve`, `internal_resolver: None`) is not rewired;
this helper is not called from production yet. No real WSTP inner-TLS relay
wiring, resolver, auth or ACL change is claimed.

## 2. Test design (local memory fixture, no external I/O)

- A: owned `TcpRouterBridge` for `u1` (reservation + gate tied to that
  reservation), B: existing passive echo peer for `u2`.
- A's stack opens **two separate normal TCP connections** to `B:12345`.
  Asserted: distinct `Flow.id`, same `Flow.epoch` (one stack/epoch).
- Each flow is passed to the existing relay with an independent local memory
  duplex (`tokio::io::duplex`); B echoes on the far side of each flow.
  Round trips are distinguishable per pair.
- After both initial round trips, pair 1 gets a normal half-close/EOF on the
  duplex side; relay 1 terminates. Pair 2 still completes a round trip.
- Both relays then terminate; both endpoints shut down normally; registrations
  and IPAM reservations are released; B observes exactly two echo tasks.

## 3. Commands and measured results (HEAD `d0fd22f`, env.sh, toolchain 1.100.1, host debug)

| Command | Result |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib unit30` x3 | 1 passed / 0 failed / 289 filtered, ~2.72s each (3/3 stable) |
| `cargo test --locked -p sstp-usernet --lib` | 288 passed / 0 failed / 2 ignored (baseline 287 + 1 new) |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0, no warnings |
| `rustfmt --edition 2021 --check src/tcp_bridge.rs` | clean |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0 (cfg gating for the `wstp`-only boundary) |

## 4. Not proven / not done (must not be read as PASS)

- Real WSTP inner-TLS/relay wiring, `internal_resolver` behavior, real user
  authentication, real network/VTEP/NAT/SSTP/PPP, external I/O: not exercised.
  This is a memory-fixture boundary test with a real internal TCP path and the
  existing relay, not a production wiring test.
- No musl/release rebuild, full-workspace run, large repetition, fuzz, soak or
  abnormal-input campaign in this step (out of scope per the review).
- `connect_internal`/`relay_owned_flow` are new public helpers but are not yet
  called by the product default path; that wiring remains a separate task.
- PR #1, merge, tag/release, public exposure, permission changes: untouched.
