# U3 unit 20 — shared active TCP to the existing IPv4 Router (internal path)

Review 8143760817 (report=8143715814) asked for a minimal implementation that
connects the shared active `TcpStack` to the existing virtual IPv4 `Router`
through the managed session-owner/registered-gate/RAII `Registration` path,
internal only, without a new accept point, socket, policy, default, authorization
or IPAM, and without presenting a non-internal route as internal success. It
explicitly does not wire the real WSTP `InternalResolver`/`ResolverContext`.

Branch `fix/r41-abnormal-close-reconnect`. This document is the evidence for
that unit; it is not a real WSTP/SSTP/PPP/VXLAN/load pass.

## 1. Implementation

- New `src/tcp_bridge.rs`: `TcpRouterBridge` owns one `TcpStack`, one
  `Router::register` endpoint and two bounded tasks.
  - Stack output (raw IPv4, bounded mpsc) → `Router::route_ipv4(sid, packet)`.
    `Route::Internal` means the router already delivered it (peer or local
    echo); `Route::Dropped` was dropped by the router. `GatewayLocal`,
    `Vxlan` and `External` are **not** handled: no NAT/GW/VXLAN fallback and
    no claim of success.
  - Router inbound PPP frames → `ppp::split_ipv4` → the stack's input channel.
  - Registration uses the existing `Registration` RAII guard, so the endpoint
    is removed on `shutdown()`/drop; `shutdown()` releases the registration
    first, then stops/joins the tasks and shuts the stack down with a 2 s
    bounded grace.
- `EntryKind::TcpActive` added as descriptive registration metadata (no
  routing/ownership/access decision consults `kind`; existing checks unchanged).
- `src/lib.rs` exports the module.
- No new listener/socket, policy, ACL, default, authentication, capability,
  host setting or external path. The real SSTP `run_session` still uses its
  existing PPP/netstack path; this component is not wired there yet.

## 2. Fixture (unit test, in-crate so the ready test gate is available)

`tcp_bridge::tests::internal_tcp_roundtrip_via_router`:

- A: shared `TcpStack` at 10.100.0.10/24, gateway 10.100.0.1, registered as
  sid 1 through `TcpRouterBridge` with `SessionGate::ready_for_test()`.
- B: existing passive `netstack-smoltcp` at 10.100.0.11, registered as sid 2;
  input PPP frames are split to IPv4 and injected; output IPv4 is classified
  by the router. Accepted TCP connections are echoed in memory (no host TCP
  peer, no 127.0.0.1 detour).
- A connects to B:12345, writes a 32 KiB payload in 1 KiB chunks (TCP
  segmentation across the router), reads the full echo with a
  `read_exact`-style loop and compares all bytes.
- Half-close: `flow.shutdown()` then a clean EOF read (not a reset/error).
- Negative controls: A connects to 10.100.0.200:12345 (in subnet, unassigned)
  and 8.8.8.8:53 (external) with a 2 s timeout; both must fail. The bridge
  drops non-internal routes instead of treating them as success, so no
  connection is reported that did not traverse an internal delivery.
- Teardown: `bridge.shutdown().await` must be clean and `router.entry(1)` must
  become `None` while B (`entry(2)`) remains registered.

## 3. Measurements (actual commands, host debug, toolchain 1.100.1)

| Command | Result |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib internal_tcp_roundtrip_via_router` (3 runs) | 3/3 PASS, 4.30–4.31s each |
| `cargo test --locked -p sstp-usernet --lib` | 264 passed; 0 failed; 2 ignored (11.96s) |
| `cargo test --locked -p sstp-usernet --test tcp_active_shared` (corrected fixture) | 1/1 PASS (0.20s) |
| `cargo test --locked -p sstp-usernet --test router_integration` | 1/1 PASS (0.72s) |
| `cargo test --locked -p sstp-usernet --test gateway_relay` | 9/9 PASS (2.20s) |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0, no warnings |
| `cargo clippy --locked -p sstp-usernet --test tcp_active_shared --no-deps -- -D warnings` | exit 0, no warnings |
| `cargo fmt --all -- --check` | clean |

Corrected previous fixture `tests/tcp_active_shared.rs`: the echo read is now a
loop to the full 18 bytes (not a single read), `flow.shutdown()` result is
asserted, and all helpers plus the passive runner are aborted and joined
(no detached handles). It remains the OS-peer/unit19 fixture; the new in-crate
fixture is the internal-path evidence and supersedes it for that path.

Execution counts: the new unit test 3 runs (same test), full lib 1 run, the
corrected old fixture 1 run, router_integration 1 run, gateway_relay 1 run.
No full workspace/triple rerun/musl rebuild/load/abnormal/fuzz.

## 4. Non-claims / remaining

- Not the real WSTP `InternalResolver`/`ResolverContext` wiring; `serve.rs`
  still passes `internal_resolver: None`. The next step requires mapping an
  authenticated principal/session/authz generation to the existing session
  ownership and shared IPAM generation without treating same-name WSTP/SSTP
  identities as the same owner.
- Not the production SSTP PPP path: `run_session` still delivers through the
  existing PPP/netstack path; the bridge is a shared component, not a replacement.
- External ICMP, real NAT/GW/VXLAN, load/RSS/FD, abnormal/fuzz, musl rebuild
  and static inspection are not covered by this unit. The existing standing
  NOT PASS items (Yamux isolation, client-initiated clean EOF, no-Yamux
  64 MiB SHA mismatch, fuzz_smoke E0433, Soak INTERRUPTED) are unchanged.
- `EntryKind::TcpActive` is metadata only; it does not alter routing, gates,
  MRU/TTL/checksum or ACL behavior.