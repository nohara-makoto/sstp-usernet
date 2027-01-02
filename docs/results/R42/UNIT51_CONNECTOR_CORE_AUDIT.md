# R42 UNIT51 — connector/Core binding audit and next implementation unit (review 8299732821 C/D)

Status: **audit only for this round** (no new runtime code beyond B). This
records how the existing entry paths connect to the single L2 Core, what is
explicitly not connected, the next small implementation unit, and the real
CLI SIGTERM/SIGKILL observation. No merge/tag/release/publicization, no
PR #1, no permission changes, no external reachability, no new privileges.

Commits (this round, branch `fix/r41-abnormal-close-reconnect`):

- `924068b` config: reject L2-L2 UDP bind overlap / duplicate `(vni, port)`.
- `dca9be8` serve: release L2 sockets/tasks on a later startup failure
  (+ `l2_vxlan.rs` rx_loop current-stop check, integration test).

## 1. Method

Read-only trace of `src/serve.rs`, `src/l2_runtime.rs`, `src/l2_core.rs`,
`src/l2_vxlan.rs`, `src/router.rs`, `src/session.rs`, `src/socks5_internal.rs`,
`wstp/src/server.rs`, cross-checked with the existing fixtures
`tests/l2_vxlan_{multi_port,socket,serve}.rs` and the LOC tests. No new
runtime behavior was introduced by this audit; the only code changes are B.

## 2. Entry-path trace (what reaches the Core, what does not)

| Entry | Startup/wiring path | L2 Core (`l2_core`)? | Notes / evidence |
| --- | --- | --- | --- |
| SSTP | `serve::run_on_managed` → SSTP/HTTP → PPP LCP/IPCP/MS-CHAPv2 → IPv4 → `Router` (`src/router.rs`, built at `serve.rs:951`) → internal PPP peer, external usernet TCP/UDP, external ICMP Ping Socket, or `[network.vxlan]` `VxlanUplink` | **No** | VPN terminals are L3 endpoints (PPP), not Ethernet ports. Existing unit tests (T01–T31 lineage, U0–U5) cover this path. |
| LOC (local SOCKS5) | `socks5_internal` → `TcpRouterBridge` → the same `Router`/session registry as SSTP → same internal/external branches | **No** | Reuses the SSTP router/session path; LOC-01…09 fixtures cover the entry and resource release. |
| WSTP sidecar | `wstp/src/server.rs::serve_users` → separate `UsersRuntime` (own user store/tracker/registry, own gateway/relay) on its own listener | **No** | Separate runtime from the SSTP `Router`/sessions in this build; no `L2Runtime`/`l2_core` wiring found. Whether it reuses an L3 router internally is not established by this audit. |
| L2 lifecycle (`[l2_lifecycle]` + `[l2_vxlan]`) | `L2Runtime::new(owner)` → per-port handles → `run_l2_vxlan` (UDP socket → ingress/egress channels) → `l2_core` driver ↔ ports; ethernet ports are static MAC terminals, vxlan ports are the connectors | **Yes** | `tests/l2_vxlan_multi_port.rs` (2 ports, 2 peers, learned unicast both ways, flood, shutdown rebind), `l2_vxlan_serve.rs`, `l2_vxlan_socket.rs`. |
| `[network.vxlan]` (legacy L3 uplink) | `Router` + `VxlanUplink` (IPv4 packets, no Ethernet/Core) | **No** | Separate config table/code and separate sockets; overlap with `[l2_vxlan]` is a config error. |

Boundary explicitly verified: `l2_vxlan` (L2 underlay, one socket per port,
Core) and `network.vxlan` (L3 uplink, Router + VxlanUplink) are different
paths; config rejects overlapping binds and duplicate `(vni, port)`, and the
old single form remains compatible.

## 3. Connected vs not connected (explicit)

Connected to the single Core:

- explicit `[l2_lifecycle]` ethernet ports (static MAC terminals) and
  `vxlans` ports driven by `[l2_vxlan]` connectors;
- learned unicast/flood between those ports and VNI isolation
  (`tests/l2_vxlan_multi_port.rs`, `l2_vxlan_socket.rs`).

Not connected to the Core in this build:

- VPN sessions (PPP/IP) → they use the L3 Router, not Ethernet ports.
- local SOCKS5 (LOC) → same L3 Router/session path, not the Core.
- WSTP sidecar → its own runtime; no Core wiring found.
- external TCP/UDP relay and ICMP Echo relay → user-mode sockets/Ping
  Socket, not the Core.
- any PPP/SOCKS5/WSTP-to-L2 adapter: **does not exist yet**.

This is the gap the next unit addresses; it is not a regression of the
existing independent normal results (those keep passing: 449 lib tests,
`l2_vxlan_multi_port` 1/1, `l2_vxlan_serve` 2/2, `l2_vxlan_socket` 2/2).

## 4. Next implementation unit (small, one connector, loopback)

Goal: one existing L3 entry path ↔ one L2 ethernet port, bidirectional
IPv4 ↔ Ethernet, explicitly authorized, loopback/test peer only, normal
tests, no new privileges.

Candidate (smallest existing surface): the **local SOCKS5 → internal**
path (LOC) or one PPP session, mapped to a single `ethernet` port whose
other side is a loopback test peer that speaks IPv4 over Ethernet. The
Core already carries frames between ports; the missing piece is an adapter
that (a) exposes one L2 port's ingress/egress to an L3 endpoint and
(b) maintains the minimal neighbour/ARP state for that link.

Proposed scope / dependencies:

- Reuse: `L2Runtime` port handle + ingress/egress channels, `l2_core`
  forwarding, `Router`/ACL/ownership checks, existing session/IPAM, existing
  test frame injection helpers.
- New minimal code: an adapter owning one endpoint↔port binding with
  session/generation identity, frame↔IPv4 conversion (no TCP/IP stack
  reimplementation), neighbour/ARP handling limited to the static link, MTU
  and cleanup/lease release, and a fail-closed rule for unauthenticated/
  misaddressed traffic.
- Deliberately out of scope now: shared-socket demux, dynamic learning
  changes, multicast/broadcast, IPv6, TUN/TAP/raw sockets, new privileges,
  production VTEP, WSTP/LOC full integration.
- Acceptance: one loopback peer ↔ one L2 port, bidirectional TCP/UDP/ICMP
  Echo (where the environment allows), IPv4 source/ownership validation,
  disconnect releases the port/lease and old-session packets do not leak,
  existing suites re-run (lib + l2_vxlan + LOC), clippy/fmt clean.
- Dependency table: existing `l2_runtime`/`l2_core`/`l2_vxlan` (no changes
  expected), `session`/`router`/ACL (reuse), new `adapter` module only if
  the existing port API cannot express the binding; no new dependencies
  expected. If a new dependency or a Core API change is required, stop and
  report before implementing.

## 5. Real CLI shutdown observation (release binary, not a test binary)

- Binary: `/tmp/sstp-release-current` (copy of `builds/target/release/
  sstp-usernet`, built from HEAD `dca9be8`, release profile),
  sha256 `efa815fd1e144dc513b470f9f3986efbcff53587315581cb974241c924396cf7`.
- Config: generated with the library's `init::generate` (temporary dev
  example, not committed): `127.0.0.1:18443`, test CA/leaf, one user
  (`alice`), `external_access = true`, `icmp_echo = auto`. In this
  environment the Ping Socket is available (log: `external ICMP Echo
  enabled (Ping Socket available)`).
- SIGTERM: process exit code **0**; log ends with
  `INFO sstp_usernet::serve: shutdown signal received`; no error lines.
- SIGKILL (comparison): exit code **137** (observed -9); log contains
  **0** occurrences of `shutdown signal received` and no graceful shutdown
  lines — i.e. no teardown, distinguishing the two paths.
- Not measured: teardown with active sessions/loads, FD/RSS/thread
  limits, OCI, slow-shutdown deadlines. The unit fixtures already cover
  normal L2 stop/join/release (`l2_vxlan_multi_port`, `l2_vxlan_serve`).

## 6. Remaining work / status

- Done this round: B (config overlap/duplicate port + startup cleanup with
  regression test), C audit, D README/tracker limits and future-design note,
  SIGTERM/SIGKILL observation.
- Adapter first unit done (core + fixtures only, not wired): `src/l2_adapter.rs`
  with finite ARP/neighbour state (pending-reply-only learning, MAC binding
  conflict drop, TTL/expiry, clean detach generation) and 8 unit fixtures
  (commit `da6f1f8`). This is not a real PPP/L3 Router → port path; the real
  bidirectional loopback/IP→Ethernet→Core→Ethernet→IP path remains next.
  Do not start shared-socket demux, GNS3/UML experiments, or any additional
  backend without a new review.
- Tracker: `docs/V0_2_0_RELEASE_TRACKER.md` U4-R6 updated with B/C results
  and the remaining unit; evidence file: this document.