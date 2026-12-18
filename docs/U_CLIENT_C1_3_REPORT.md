# U-CLIENT C1.3 Report — Active TCP relay over one SSTP session (2026-12-18)

Status: C1.3 implementation and in-process verification are complete (5
integration tests, large/parallel 10/10 repeats, 36 total tests green). The
independent-process large/parallel matrix has reproduced defects (reset/early
close, intermittent stalls, large-body truncation) and is **not** a full PASS.
This is a research PoC, not a production VPN.

## 1. Scope and design

- The client is the TCP **client** for application flows: a smoltcp 0.14 active
  endpoint opens connections toward the destination and emits IPv4 packets
  through the same authenticated WireSession/TLS stream used by the handshake.
  The server terminates the TCP endpoint (netstack-smoltcp user-mode NAT) and
  relays to the real destination. This is not a TUN/TAP, kernel-forwarding,
  or custom TCP stack; smoltcp provides TCP state/retransmission/windows.
- netstack-smoltcp 0.2.5 exposes only a passive listener, which cannot act as
  the active client side without endpoint role conflicts, so the client uses
  smoltcp directly. The server stays on upstream netstack-smoltcp 0.2.5
  (unmodified). No fork/unsafe/custom stack.
- One `TcpStack` per WireSession/data path. Flow IDs/epochs, per-flow 64 KiB
  rx/tx buffers, bounded app queues (8×8 KiB), backpressure, half-close FIN,
  connect/idle timeouts, max_flows, stale-flow recovery, and teardown on
  session close. Only the authenticated Ready data path creates flows; the
  front authorizes the target first. C1.3 is active connect; U3 remains the
  passive accept path and is not changed.
- Wire session ownership: shared handle/generation, `CloseOnDrop`/async abort
  recovery, `is_usable`, `connect_flow` error mapping; stale flows cannot
  deliver into a new generation.

## 2. Change set (C1.3)

| Path | Change |
|---|---|
| `client/src/tcp_stack.rs` | smoltcp active TCP runtime: connect requests, per-flow sockets/buffers, port/flow IDs, epochs, half-close, idle/connect timeouts, max_flows, stale removal, bounded runner/notify, shutdown/abort. |
| `client/src/tcp_buffer.rs` | Bounded queues with backpressure/wakers, `IpDevice` (bounded rx/tx, MTU), FlowShared flags, FlowRead/FlowWrite/Flow device tokens. |
| `client/src/datapath.rs` | TLS read/write pumps, SSTP/PPP IPv4 and Echo/Disconnect, reaper, close/abort, flow/stack ownership. |
| `client/src/wire.rs` | DataPath connection, `WireSession::connect_flow`/`is_usable`, `close(&self)`, generation/teardown wiring. |
| `client/tests/tcp_relay.rs` | 5 integration tests: basic/2 flows, half-close→EOF, 1 MiB + 8×256 KiB parallel, close/abort→reclaim→reconnect, max_flows=2 third rejection. |
| `client/src/cli.rs`, `client/src/bin/sstp-client.rs` | `run --profile` with the C1.4 fronts (C1.3 data path is the underlying transport); liveness watchdog. |
| `client/qa_suite.sh` | Independent-process basic/matrix/disconnect QA (see C1.4 report/matrix). |

## 3. Verification

- `cargo test --locked` (client): 36 passed / 0 failed — 23 lib, 2
  `proxy_fronts`, 5 `tcp_relay` (C1.3), 6 `wire_handshake` (C1.2 regression).
- `tcp_relay::tcp_large_single_and_parallel` (1 MiB + 8×256 KiB parallel):
  10/10 passes when repeated in-process.
- `tcp_relay::tcp_flow_limit_enforced`, `tcp_half_close_then_eof`,
  `tcp_close_aborts_flows_and_reconnect`: PASS.
- fmt clean; clippy `-D warnings` clean; musl release/static-pie build and
  self-test passed for the C1.3 tree (re-capture after the C1.4 CLI additions;
  see C1.4 report §6).
- Independent-process basic E2E: PASS (64 KiB SOCKS5/HTTP, authz, UDP
  refusal, disconnect teardown). The large/parallel independent matrix has
  reproduced failures (see §4) and is not a PASS.

## 4. Independent E2E caveat (open defects)

The independent server-process/front matrix shows, in one sample and isolated
repeats:

- 256 KiB par≥4: partial successes/stalls/RST (e.g. par 8 4/8, par 16 6/16 in
  one sample).
- 1 MiB par=1: intermittent RST/empty (1/3 pass isolated); 1 MiB par≥4 flaky.
- 10 MiB par=1: 0/2 pass isolated; a run reproduced a Python echo
  `BrokenPipeError` after the client side reset/closed around ~3.25 MiB.
- Server SSTP counters matched only the flows that reached the client while
  gateway relays had exchanged echo responses, indicating a separate
  server-process/netstack egress and/or client front/flow issue under large
  parallel load. The in-process C1.3 large test is stable 10/10, so the defect
  is not proven to be the client stack alone.

These are recorded as FAIL/BLOCKED. Next: minimize with the debug harness,
capture socket/flow counters/gdb on both processes, determine netstack-smoltcp
egress vs client Flow/front backpressure, fix or compare an unmodified smoltcp
backend per the design rules (no silent TUN/FFI switch), then re-run the full
matrix and add dedicated timeout/leak soak tests. Do not claim PASS until a
clean full matrix (or a documented, justified reduced scope) is obtained.

## 5. Not claimed

- No production deployment, external networks, real credentials, Windows
  interop, or 24 h soak. Windows native build/interop is NOT RUN (no MSVC
  toolchain/Windows hardware; the MSVC `cargo check` attempt failed in
  aws-lc-sys C compilation with the host `cc`, an environment limitation).
- No claim that the independent large/parallel matrix is PASS; in-process
  passes are not substituted for independent-process evidence.

## 6. DNS resolution constraint (PoC, not final)

C1.4 `proxy.rs::resolve_allowed` resolves a DOMAINNAME target with
`tokio::net::lookup_host`, i.e. the OS/system resolver configured for the
client process. The explicit IPv4 allow list is enforced on the returned A
records and the first allowed IPv4 address is used; IPv6-only answers are
denied because the C1 data path is IPv4. There is no per-profile DNS server
and no DNS-through-tunnel path in C1.4.

Consequences recorded as constraints:

- Resolution is not separated per profile and does not use the VPN's
  configured DNS servers. A hostname is resolved by the host/resolver, so
  split-horizon/internal names may be answered (or fail) according to the
  host's resolver configuration, not the VPN profile.
- Internal-name lookups performed by the OS resolver are a pre-production
  resolution/leakage requirement: final DNS separation must define where
  internal/resolver queries go (for example, routing DNS through the VPN to
  the profile's DNS servers, or a resolver policy that cannot leak internal
  queries) before this PoC is used for internal names. Generic UDP/53
  relay is not a DNS implementation and does not change this.
- The allow list is applied to the resolved IPv4 address, not to the
  hostname; this PoC uses the first allowed A record and does not pin a
  resolved address across reconnects. A final implementation with per-profile
  DNS should pin the authorized address and re-check it on reuse.

## 7. R1–R9 addendum (2026-12-18)

The R1/R2/R4 flow fixes (`f271070`), R3 relay logging (`bc60f02`), R5 harness
(`ccd066e`, `15f2c19`), and R6 DNS docs (`ac252a2`) are committed. Client
41/41, root lib 204/2 ignored, targeted root integration 38/38, musl
static-pie for both binaries, fmt/clippy clean. The 50-cell standard-cap
matrix is not fully clean: runs 2 (835/846) and 3 (808/846) failures are all
par=16 heavy-load; a 15 s/120 s diagnostic (281/288) shows the 5 s rc97 are
connect-timeout artifacts, most 60 s stalls complete within 120 s, and 7 real
10 MiB par16 0-byte SOCKS5 stalls remain; in-process 8×10 MiB/16×10 MiB stall
(ignored default 16×1 MiB passes). No integrity mismatches/partial
bodies/corruption. The heavy 10 MiB par16 stall is a separate remaining
constraint (client runner vs root netstack attribution, root-server
soak/memory), not claimed fixed; see `U_CLIENT_R1_R9_REPORT.md` for full data,
classification, reproduction, and before/after. This supersedes the
"defects open" wording in §4 for the R1–R9 targets, while the heavy par16
constraint remains open.