# U-CLIENT C1.3/C1.4 Test Matrix (2026-12-18)

Scope: the isolated research PoC — a client-only active TCP stack (C1.3) and
loopback SOCKS5/HTTP CONNECT fronts sharing one authenticated SSTP session
(C1.4). This matrix records **what was actually run**, with independent
processes distinguished from in-process tests. It is not a production or
third-party/Windows interop claim.

Legend: PASS = executed and met the criterion; FAIL = executed and did not;
BLOCKED = not achievable in this environment/blocked by a reproduced defect;
NOT RUN = not executed. Mock/in-process results are labelled; they never
substitute for independent-process evidence.

## 1. C1-T01〜T24

| ID | Requirement | Test / evidence | Result |
|---|---|---|---|
| C1-T01 | Authenticated SSTP + LCP/MS-CHAPv2 + Crypto Binding + IPCP, Ready gate | `tests/wire_handshake.rs` 6 tests (Ready/IP/close/reconnect, wrong password, wrong ServerName/CA, CB tampering recovery, abrupt drop) | PASS (in-process) |
| C1-T02 | Active TCP basic bidirectional relay | `tests/tcp_relay.rs::tcp_echo_basic_and_bidirectional`; independent basic E2E 64 KiB | PASS (in-process + independent) |
| C1-T03 | Multiple independent flows on one session | `tcp_relay` 2-flow test; E2E 2-flow matrix cells | PASS (in-process + independent small) |
| C1-T04 | Half-close / EOF / bidirectional close | `tcp_relay::tcp_half_close_then_eof`; large E2E half-close/truncation | PASS (in-process); **BLOCKED** for large E2E body integrity (see §2) |
| C1-T05 | Large single transfer (1 MiB/10 MiB) | `tcp_relay::tcp_large_single_and_parallel` (1 MiB + 8×256 KiB) 10/10; E2E 1 MiB/10 MiB single | PASS (in-process); **FAIL/BLOCKED** (independent E2E: intermittent RST/empty/truncation; 10 MiB 2/2 fail, 1 MiB 1/3 pass) |
| C1-T06 | Parallel flows / multiplexing | `tcp_relay` 8×256 KiB + 1 MiB 10/10; E2E 8×256 KiB | PASS (in-process); **BLOCKED** (independent E2E flaky: 256 KiB par 8 4/8 in one sample, stalls/RST) |
| C1-T07 | Flow limit / max_flows rejection | `tcp_relay::tcp_flow_limit_enforced` (max_flows=2, third rejected) | PASS (in-process) |
| C1-T08 | Close/abort cleanup, IP/socket/task reclamation, reconnect | `tcp_relay::tcp_close_aborts_flows_and_reconnect`; session ownership unit tests; E2E server-disconnect | PASS (in-process + independent disconnect) |
| C1-T09 | Bounded buffers/backpressure, no unbounded growth | `tcp_buffer` design + C1.3 integration large/parallel; resource samples | PASS (in-process); E2E resource sample stable (client FD 12–28, server FD 11–45) but data failures obscure the cell |
| C1-T10 | Idle/connect timeout and fail-closed | `wire_handshake` timeouts/close; proxy refused connections | PARTIAL (unit/in-process); no dedicated E2E idle-timeout test |
| C1-T11 | SOCKS5 CONNECT basic + error reply | `tests/proxy_fronts.rs` shared-session test; independent basic E2E | PASS |
| C1-T12 | HTTP CONNECT basic + error status | `proxy_fronts` HTTP bad-request test (400/502/403/407); independent basic E2E | PASS |
| C1-T13 | Both fronts concurrent on one shared session, no re-auth | `proxy_fronts::fronts_share_session_authorize_and_refuse` (SOCKS5 + HTTP concurrent); E2E basic | PASS |
| C1-T14 | Explicit destination authorization (allow/deny; empty deny) | `proxy_fronts` denied 10.100.0.2 → SOCKS5 0x02 / HTTP 403; E2E denied=0x02 | PASS |
| C1-T15 | UDP ASSOCIATE/BIND refused (never success) | `proxy_fronts` 0x03/0x02 → 0x07; E2E UDP ASSOCIATE → 0x07 | PASS |
| C1-T16 | IPv6/invalid authority refusal (not success) | `proxy` unit `parses_ipv4_authorities` (IPv6/invalid → None); HTTP 502 for unresolvable | PARTIAL (unit/HTTP); no end-to-end IPv6 E2E |
| C1-T17 | Proxy credentials rejected (407), no auth bypass | `proxy_fronts` Proxy-Authorization → 407 | PASS |
| C1-T18 | Session not established/closed: new refused, existing ends | `proxy_fronts` teardown (listeners closed, existing ends); E2E server-disconnect | PASS |
| C1-T19 | Data matrix sizes × parallelism (1 KiB–10 MiB × 1–16) | Independent E2E `qa_suite.sh` matrix (see §2) | **FAIL/BLOCKED** for large/parallel cells; small cells PASS |
| C1-T20 | Independent client/server processes + server-side observation | `qa_suite.sh` (separate echo/server/client; echo log; matrix TSV) | PASS for basic; **FAIL/BLOCKED** for large/parallel matrix cells |
| C1-T21 | Resource limits/FD/RSS/no leak under load | `qa_suite.sh` sampler; in-process flow-limit/close tests | PARTIAL (FD/RSS bounded; matrix data failures and the need for a dedicated leak/soak test) |
| C1-T22 | Error/timeout/no false success (connect/refused/unresolvable) | `proxy_fronts` HTTP 502/403/407, UDP refusal; E2E denied/UDP | PASS for covered paths; dedicated timeout E2E NOT RUN |
| C1-T23 | OS non-intervention (no TUN/routing/DNS/FW/sysctl/caps) | Design/quickstart; QA uses loopback/test CA; no OS commands | PASS by construction; before/after diff NOT RUN |
| C1-T24 | Windows native build / Windows client interop | No MSVC toolchain/Windows hardware available | **NOT RUN** (build blocked by missing MSVC cross-toolchain; see report) |

## 2. Independent-process data matrix (one sample, SOCKS5, 60 s per curl)

Sizes: 1024, 65536, 262144, 1048576, 10485760 bytes. Parallelism: 1, 2, 4, 8, 16.
`ok/total` is the number of curls that returned the full payload and matched.

| Size | par=1 | par=2 | par=4 | par=8 | par=16 |
|---|---|---|---|---|---|
| 1 KiB | 1/1 | 2/2 | 4/4 | 8/8 | 16/16 |
| 64 KiB | 1/1 | 2/2 | 4/4 | 8/8 | 16/16 |
| 256 KiB | 1/1 | 2/2 | 3/4 | 4/8 | 6/16 |
| 1 MiB | 0/1 | 2/2 | 2/4 | 0/8 | 2/16 |
| 10 MiB | 0/1 | 0/2 | 1/4 | 0/8 | 0/16 |

Failure modes observed: curl 28 (60 s, 0 bytes), curl 56 (RST), curl 52
(empty reply), and partial/mismatched bodies. The 10 MiB single transfer
reproduced with the Python echo logging `BrokenPipeError` after the client side
reset/closed around ~3.25 MiB; the server SSTP socket counters matched only
the flows that reached the client while the gateway relays had exchanged the
echo responses. Isolated repeats: 1 MiB par=1 1 pass/2 fail (RST/empty);
10 MiB par=1 0/2 pass (RST/empty). The in-process C1.3 large test
(1 MiB + 8×256 KiB) passed 10/10, so the defect is specific to the independent
server-process/front path at large/parallel loads and is not proven to be the
client stack alone.

The matrix harness now records every cell and exits nonzero on any failure
(`qa_suite.sh`; `MATRIX_OUT` writes the TSV/resource log). This sample was
produced before the final harness cleanup; reruns are flaky, so counts are
samples, not stable PASS claims.

## 3. Automated unit/integration results (current tree)

- `cargo test` (client): 36 passed / 0 failed — 23 lib (incl. proxy/policy/
  session/self-test), 2 `proxy_fronts`, 5 `tcp_relay`, 6 `wire_handshake`.
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --locked --all-targets -- -D warnings`: clean.
- In-process C1.3 large test `tcp_large_single_and_parallel`: 10/10 passes.
- Independent basic E2E: PASS (SOCKS5/HTTP 64 KiB, denied 0x02, UDP 0x07,
  server-disconnect teardown).
- Musl release/static-link check: see the C1.4 report (build/static-pie results
  recorded there; a full root release build was still running when this matrix
  was written and must be re-captured before final sign-off).

## 4. Not claimed

- No Windows native build or Windows standard-client interop (NOT RUN; no
  MSVC/Windows hardware in this environment).
- No production deployment, external networks, real credentials, or 24 h soak.
- No claim that the independent large/parallel data matrix is PASS; the
  observed resets/stalls/truncations are open defects (see the C1.3/C1.4
  reports and the next-increment task list).