# U3 unit21 — owned active TCP endpoint lifecycle (SessionRegistry/IPAM)

Review 8144381246 (report=8144338849, unit20) asked for the managed
internal component to be based on the existing `session::Reservation`/IPAM:
derive sid/IP/owner/generation from one live reservation, register only with
a legitimate gate tied to that exact reservation, own the `Reservation` and
`Registration`, define the normal release order and the registration-failure
RAII, narrow the public arbitrary arguments, and verify it with a local
in-memory fixture using two ordinary reservations (32 KiB round trip, full
bytes, EOF, both normal releases, IP reuse with a new generation, per-task
join/termination results). This document is the evidence for that unit; it is
not a real WSTP/SSTP/PPP/VXLAN/load pass.

Branch `fix/r41-abnormal-close-reconnect`.

## 1. Implementation

- `src/tcp_bridge.rs`
  - `TcpRouterBridge` now owns one `Reservation` and one `Registration`
    (plus the two tasks and the stack). `spawn(router, reservation, gate,
    mtu, max_flows, idle_timeout)` derives sid, IP, owner and IPAM generation
    from the reservation; the old public arbitrary
    `sid/ip/owner/gate/client_ip/subnet/gateway/epoch` arguments are gone
    (this component is new/unreleased, so the public API is narrowed rather
    than kept as an alternate door).
  - Before registering, it requires `gate.tied_to_reservation(&reservation)`:
    same session id, same generation and the same alive-flag allocation
    (`Arc::ptr_eq`). A gate from another reservation, or a gate with no
    reservation identity, is rejected before any stack/registration exists.
  - The IPAM generation is used as the `TcpStack` epoch, so a flow set from a
    previous incarnation of the same IP cannot be mixed with a new one.
  - `shutdown` is graceful and ordered: close the shared gate -> release the
    registration (the router drops the inbound sender, so the input task sees
    channel close) -> join the input task -> stop the stack and wait for its
    runner to exit cleanly (dropping the stack output sender) -> join the
    output task -> drop the reservation (IP/session-id release last). No task
    is aborted in the normal path; a task missing the bounded grace is aborted
    and reported as `TaskOutcome::TimedOutAborted`, never as normal.
  - `Drop` is the panic/early path: close the gate, unregister, stop/join
    tasks (abort only when they do not finish), abort the stack, and drop the
    reservation last. It does not claim normal completion.
  - Still internal-only: stack output goes through `Router::route_ipv4` and
    only `Route::Internal` is treated as delivered. `GatewayLocal`,
    `Vxlan` and `External` are dropped with no fallback and no false success.
- `src/session.rs`
  - `SessionGate` carries the reservation id/generation and the same
    alive-flag allocation; `tied_to_reservation` enforces the exact-binding
    check used by the bridge.
  - `for_reservation` builds the legitimate gate for a reservation from PPP
    conditions supplied by the caller (the fixture passes all true; the real
    WSTP path will pass its real conditions). It is not a test-only `ready_for_test`
    and does not invent authentication/Crypto Binding/LCP/IPCP state.
- `src/router.rs`
  - `subnet_cidr()` derives the smoltcp CIDR from the existing address plan
    (network/prefix) so the active stack does not duplicate the subnet/gateway
    configuration. No existing forwarding/gate/MRU/ACL behavior changed.

## 2. Fixture (in-crate unit tests)

`unit21_active_endpoint_lifecycle_owned_reservation`:

- A `u1` = 10.100.0.100 gen1 (active `TcpRouterBridge`), B `u2` =
  10.100.0.101 gen1 (passive netstack echo peer). Both are ordinary
  reservations from the same `SessionRegistry`/IPAM; gates are built with
  `SessionGate::for_reservation` (fixture-only ready conditions).
- B's passive peer owns its reservation, registration, input/output tasks, the
  accept task and the echo task handles. The external netstack runner is
  recorded separately (this fixture has no graceful API for it).
- A→B: 32 KiB in 1 KiB chunks, full byte match, half-close EOF. Negative
  controls: 10.100.0.200 (unassigned in-subnet) and 8.8.8.8:53 (external)
  must fail (no false success).
- A normal release: report `all_clean` (input/output normal, stack clean),
  `router.entry(A)` None, old flow generation rejected.
- IP reuse: C `u3` gets A's IP with a new generation; the old generation is
  rejected and C's new generation is current. C→B roundtrip succeeds, then C
  is released cleanly (tasks normal, stack clean, registration/IPAM released).
- B normal release: input/output/accept and both echo tasks are
  `NormalExited` and joined individually; the external runner result is
  recorded (`Exited`/`Panicked`/`TimedOutAborted`) and is not claimed as a
  product task normal completion. B's registration and IPAM are released and
  observed after release (`router.entry(B)` None, `deliver_if_current` old
  generation Err).
- `unit21_rejects_gate_for_other_reservation`: A reservation with B's gate is
  rejected before registration; A's IPAM is released; B is untouched.
- `unit21_registration_failure_releases_reservation`: a duplicate sid/IP
  registration makes the bridge fail; its stack is aborted and its reservation
  (IPAM) is released; the test-owned dummy endpoint is removed.
- `unit21_drop_releases_endpoint_and_reservation`: dropping the endpoint
  unregisters it and releases the reservation/IPAM.

## 3. Measurements (actual commands, host debug, toolchain 1.100.1)

| Command | Result |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib tcp_bridge::tests` ×3 consecutive | each run 4/4 PASS (4 passed; 0 failed; 265 filtered out; 6.61–6.62s; exit 0) |
| `cargo test --locked -p sstp-usernet --lib` (full lib regression) | 267 passed; 0 failed; 2 ignored (12.01s; exit 0). Net +3 vs the previous 264: the old unit20 single test was replaced by the four unit21 tests |
| `cargo test --locked -p sstp-usernet --test tcp_active_shared` | 1/1 PASS (0.20s; exit 0) |
| `cargo test --locked -p sstp-usernet --test router_integration` | 1/1 PASS (0.71s; exit 0) |
| `cargo test --locked -p sstp-usernet --test gateway_relay` | 9/9 PASS (3.36s; exit 0) |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `cargo clippy --locked -p sstp-usernet --test tcp_active_shared --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/session.rs src/router.rs src/tcp_bridge.rs` | clean |

Execution counts: new unit21 tests 3 runs (the 4-test suite), full lib 1,
tcp_active_shared 1, router_integration 1, gateway_relay 1, clippy/fmt as
above. No full workspace, no triple repeat, no musl rebuild, no load/RSS/FD,
no abnormal/fuzz, no real NIC/TUN/VTEP/NAT/SSTP/PPP/WSTP pass.

## 4. Non-claims / remaining

- Not the real WSTP `InternalResolver`/`ResolverContext` wiring;
  `serve.rs` still passes `internal_resolver: None`.
- Not the production SSTP PPP path: `run_session` is unchanged; this is a
  shared internal component, not wired into SSTP.
- The passive netstack runner is fixture infrastructure with no graceful API
  in this fixture; its result is recorded explicitly and is not presented as
  a product task normal completion. The active bridge's tasks/stack are product
  tasks and are clean in the test.
- No external target access, real NIC/TUN/VTEP, NAT/GW/VXLAN path, load/RSS/
  FD/threads, abnormal/fuzz, musl rebuild/static inspection. The musl binary
  was not rebuilt for this unit.
- `EntryKind::TcpActive` remains descriptive metadata only; no routing, gate,
  MRU/TTL/checksum or ACL behavior changes.
- Standing NOT PASS items (client-initiated clean EOF, Yamux isolation,
  no-Yamux 64 MiB SHA mismatch, fuzz_smoke E0433, Soak INTERRUPTED, etc.) are
  unchanged.
- `for_reservation` is the fixture/real-WSTP seam; the bridge validates a
  supplied gate and does not construct one from arbitrary booleans.

## 5. Next real WSTP connection points (identification only, not implemented)

- WSTP uses RPK reauthentication, the socks5-e1 permission, `SessionGuard`/
  `term_rx`; SSTP has a separate `SessionRegistry`/`SessionGate` and PPP
  conditions. Same-name WSTP/SSTP identities are not the same owner.
- `authz_generation` (WSTP authorization generation) and the IPAM generation
  (reservation generation) are different; mapping them requires an explicit
  identity/permission model, not a name match.
- The bridge already uses the existing `Router::route_ipv4` (gate, explicit
  permission, client_to_client, destination, MRU/TTL/checksum) and the
  existing `Registration` RAII. The next unit must feed the WSTP
  principal/session/authz into the reservation/gate construction and keep the
  router as the data path; it must not forge the SSTP gate or expand default
  access.
- Not satisfiable per the current spec: there is no mapping from the WSTP
  principal/session/authz generation to the existing session ownership/IPAM
  generation; `InternalResolver` is `None`; the WSTP socks5-e1 permission and
  `SessionGuard`/`term_rx` are separate from the SSTP gate; the bridge is
  internal-only (no External/GatewayLocal/Vxlan).
- Concrete path for the next unit: after RPK reauth and socks5-e1 permission,
  obtain the WSTP session/principal and create/lookup its own reservation (or
  an explicit mapping) through the existing `SessionRegistry`/IPAM, build a
  gate tied to that reservation with the WSTP conditions (not the SSTP gate),
  and spawn `TcpRouterBridge`; keep `Router::route_ipv4`/`Registration` as the
  data path. U4 real wiring is a separate task.

## 6. Execution counts / limitations

New unit21 tests: 3 consecutive full-suite runs (4/4 each). Full lib: 1 run
(267/0/2). Integration fixtures: 1 run each. Clippy/rustfmt: as above. No
full workspace/triple/musl rebuild/load/abnormal/fuzz; those remain unmeasured
and are not claimed as PASS.
