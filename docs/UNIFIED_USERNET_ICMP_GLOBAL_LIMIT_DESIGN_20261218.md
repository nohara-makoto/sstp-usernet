# U-NET ICMP Global Pending Limit — Design/Analysis (2026-12-18)

Status: **design/analysis only; no implementation, no product change, no test
claim**. A product code change (new config key/enforcement) needs separate
owner approval per the static review (R-RES-1) and AGENTS.md §12.6. This
document records necessity, relation to existing limits, resource cost,
compatibility, and a test method. It also inventories the 7 `#[ignore]` tests
with execution conditions/reasons.

Current HEAD: `/tmp/opencode/unified` `feature/unified-usernet` at `6b6c726`.
(The review doc header still says stale `bd80f06`; current is `6b6c726`.)

## 1. Current ICMP/resource behavior (code-derived)

| Item | Location | Current |
|---|---|---|
| Per-client ICMP pending | `src/config.rs:471-472`, defaults `528-545`, validation `866-896` | `max_icmp_pending_per_client`, default 16, valid 1..=1024; 0/>1024 rejected |
| `max_clients` | `src/config.rs:39-56`, validation `721-722` | default 16, valid 1..=65535 |
| `max_unauthenticated` / `max_parallel_hashes` | config `41-48`/`277-279` | defaults 32 / 2; pre-auth slots / Argon2 KDF parallelism only |
| Global semaphores | `src/serve.rs:662-675` | only max_clients, max_unauthenticated, max_parallel_hashes. **No global ICMP semaphore/cap/assert/warn.** |
| Per-session ICMP channel | `src/usernet.rs:565-580` | hard-coded capacity 32 (`IcmpEchoRequest` channel) |
| Per-client ICMP semaphore | `src/usernet.rs:1323-1390` (1333, 1355-1370) | `Semaphore::new(max_pending.max(1))`; acquired per request in the relay; task spawned after acquire |
| Per-request socket/task | `src/usernet.rs:1413-1520` (1436 socket, 1452 getsockname, 1471 send, 1483 recv/verify, 1507-1520 reply) | One connected non-privileged `SOCK_DGRAM`/`IPPROTO_ICMP` ping socket per outstanding request; one Tokio task per request |
| ICMP enable | `src/serve.rs:1140-1148` | `enabled = icmp_echo_enabled && external_access`; per-client max_pending |
| Injection | `src/serve.rs:1370-1400` | only after ACL/external route and `network_ready`; failures debug-logged |

**Important nuance:** the per-session channel is hard-coded to 32, so the
effective per-session outstanding is about `min(max_icmp_pending_per_client, 32)`
(scheduling-dependent). The static review's theoretical
`65535 × 1024 ≈ 67,108,864` is the config-product maximum, while the current
effective maximum at max settings is about `65535 × 32 ≈ 2,097,120`; default
is `16 × 16 = 256`. If the channel is later raised to `max_pending`, the
theoretical value becomes reachable. These are code inferences, not dynamic
measurements.

## 2. Necessity and relation to existing limits

- The spec (AGENTS.md §6.4) requires a global cap in addition to per-session
  limits, with finite overall pending requests. Currently only the product of
  `max_clients` and the per-client semaphore/channel is implicit; there is no
  explicit aggregate admission policy, assert, or warning.
- Per-client semaphores cannot see other sessions; `max_clients` bounds
  sessions but not the aggregate pending pressure. Each pending request owns
  an FD, a Tokio task, buffers, and state; the aggregate determines FD/memory/
  scheduler pressure and `EMFILE`/OOM risk.
- A global cap gives one admission/accounting point, logging/warn/assert, and
  sizing against `RLIMIT_NOFILE`/cgroup/memory. It is necessary but not
  sufficient: it does not replace OS limits, `max_clients`, per-client limits,
  MRU/memory sizing, or TCP/UDP flow caps (separate).
- Aggregate tests exist only for TCP/UDP (`tests/global_resource_limits.rs`);
  they prove N×M capacity and no OS resource for a rejected 5th flow, not an
  ICMP global policy. ICMP remains per-client only.

## 3. Resource cost per pending request (qualitative; assumptions marked)

- FD: 1 socket FD (`socket2`/`UdpSocket`/`tokio::net::UdpSocket`), connected to
  the external destination; kernel-assigned ICMP ID read via `local_addr()`.
- Task: 1 Tokio task in the relay `JoinSet` plus future state/clones; tasks
  are not OS processes (`pids-limit` does not count them), but memory/FD/
  scheduler pressure does.
- Permits: 1 per-client (and under the recommended design 1 global) permit;
  small ownership values, not per-request allocations of consequence.
- Buffers: the request payload Vec (client-controlled, bounded by the validated
  IPv4/MRU path), a receive buffer of `payload.len()+9`, a transient send/
  echo buffer of `payload+8`, and the reply `payload+8`; rough user-space
  `2 × payload` plus task/state (~1 KiB/task assumed, not measured). With MRU
  4095 this can be several KiB per pending; default MRU 1400 a few KiB.
- Kernel socket memory: default send/receive buffers (no SO_SNDBUF/RCVBUF set);
  environment-dependent, may matter even when RSS looks stable.
- Queued requests: the 32-slot channel holds `IcmpEchoRequest` values including
  the payload; queued memory is bounded by `max_clients × 32 × payload`, not
  by an active-only global cap. A global cap should count **queued + active**.
- Order-of-magnitude (not measured): 256 pending × ~1–3 KiB ≈ a few hundred
  KiB–1 MiB user space + 256 FDs/tasks; ~2M pending would be ~2 GiB+ plus 2M
  FDs/tasks and is not viable; 67M is worse and not reachable with the 32
  channel unless changed.

## 4. Proposed design (not implemented)

Suggested additive key under `[limits]`:

```toml
[limits]
max_icmp_pending_per_client = 16
# Optional global cap for external ICMP Echo pending requests (queued+active).
# Absent => derived as max_clients * min(max_icmp_pending_per_client, 32),
# where 32 is the current per-session channel bound. 0 is invalid; no unlimited.
max_icmp_pending_global = 256
```

Rust shape: `#[serde(default, skip_serializing_if = "Option::is_none")]
pub max_icmp_pending_global: Option<usize>`.

- **Derivation:** `max_clients * min(max_icmp_pending_per_client, 32)` with
  checked u64; named constant `ICMP_QUEUE_CAP = 32` used in `usernet.rs` so
  derivation/runtime cannot drift. Default 16×16 = 256; max effective
  65535×32 = 2,097,120. Preserves current effective behavior.
- **Explicit value:** valid `1..=max_clients * max_icmp_pending_per_client`
  (checked; max 67,108,864). Do not impose a hard cap below the current
  effective default (would change high-capacity configs). Operational guidance
  to size below FD/memory headroom; no unlimited mode.
- **Validation order:** after max_clients and per-client ICMP checks; checked
  multiplication; reject 0 and >theoretical; no panic/overflow;
  `check-config` reports the effective/derived cap without listening/opening
  external sockets; `serve` creates the global semaphore after validation and
  the `icmp_echo` availability probe (so `enabled` failure leaves no cap/
  sockets). `init` writes the derived value or omits it consistently; no new
  question; default docs/values stay consistent.
- **Enforcement (recommended):** acquire per-client and global permits at
  enqueue time in `Usernet::inject_icmp_echo` (after `icmp_on`, `network_ready`,
  ACL/external-route), carry both permits in `IcmpEchoRequest` (or an admission
  guard), `try_send` to the 32-slot channel; the relay spawns the existing
  task holding the permits until completion. Acquire per-client then global
  with non-blocking `try_acquire_owned`; on failure drop both and fail closed
  (no Echo Reply/pseudo-success). Do not await the global semaphore (a full
  cap must reject immediately, not stall). Count queued+active; release on
  completion/timeout/channel-full/rate-limit drop/session close/abort. Remove
  `IcmpEchoRequest` Clone if permits are carried (grep shows only
  construction/relay use). Rate-limit ordering must be explicit; briefly
  holding permits on a rate-limited drop is acceptable if documented/tested.
  Minimal alternative (active-only global permit in the relay after the
  per-client permit) is less invasive but does not count queued backlog and
  may not satisfy the spec's "overall incomplete requests" wording; document
  the semantic if chosen.
- **On rejection:** drop the request, no Echo Reply/pseudo-success, rate-limit
  logs, existing sessions/TCP/UDP untouched; do not close the session or weaken
  ACL/Crypto Binding/auth. Process-global for SSTP external ICMP; WSTP/TUN/
  VXLAN flow limits are separate. Per-process cap; multiple replicas would be
  replicas × cap (single-Pod spec). Log configured/derived cap and
  admitted/denied/released counts rate-limit-style; never log payloads,
  identifiers/sequences if avoidable, NT hashes, or secrets. Optional metrics.
- **Compatibility:** `external_access=false` → ICMP disabled/global cap unused;
  `icmp_echo=disabled` → unused, TCP/UDP unaffected; `enabled` → probe at
  startup, unavailable → startup error before reloader/VXLAN (no cap/sockets);
  `auto` → probe, unavailable → warning + external ICMP only (TCP/UDP/internal
  continue), cap unused; available → cap active. Ping Socket unavailable after
  startup → per-request errors, that request dropped, no fake success, slot
  released, server alive, TCP/UDP unaffected. Old configs without the key load
  and derive; if the derived value equals the current effective aggregate,
  default configs do not change capacity. Explicit cap below the effective
  aggregate is a new denial path (document/warn; existing sessions continue,
  new ICMP dropped). Non-Linux: external ICMP is Linux-specific; positive
  tests Linux-only with explicit non-PASS skip. Kubernetes/cgroup/ulimit:
  per-process; size below `RLIMIT_NOFILE` headroom for TLS/TCP/UDP/control;
  Tokio tasks are not OS processes; memory cgroup/FD limits apply; the app
  must not raise limits. Rootless: Ping Socket needs no capability if
  `ping_group_range` allows; the app does not change sysctl/escalate; if
  unavailable, `auto` degrades, `enabled` fails startup, `disabled` works.

## 5. Test method (proposed; not run because the code/key do not exist)

### 5.1 Config validation unit tests (no Ping Socket)
Absent key → derived for several `(max_clients, per-client)` (default 16/16 =
256; max-effective 65535/1024 → 2,097,120 with the 32 channel); explicit =
aggregate accepted, 1 accepted, 0/>theoretical/negative/non-integer rejected;
checked multiplication/no panic at max; unknown key still rejected; all
`external_access`/`icmp_echo` combos validate (cap does not force ICMP on);
`check-config` accepts/rejects and does not listen/open external sockets.

### 5.2 Integration aggregate test (Ping Socket + controlled echo peer)
Small deterministic values, e.g. `max_clients=2`, per-client=8, global=4; a
separate per-client-binding case. Requires a non-loopback reachable echo peer
(or a test-only transport seam); if unavailable, a dedicated job reports
BLOCKED(mandatory) → FAIL, not a silent PASS.
1. Fill the global cap (4 pending, e.g. 2 per client) to a peer that delays/
   drops replies; record FD before/after and, if available, a test-only
   pending/task counter.
2. Send a 5th request (unique sport/ident/seq/payload); wait > one timeout/2.
3. Assert: no Echo Reply for the 5th (no fake success); FD unchanged (no new
   socket); pending/task counter unchanged if instrumented (FD alone proves no
   socket, not no task — state that task count needs instrumentation or a
   code-order assertion); the rejected request does not consume a slot (after a
   slot frees, a new request is admitted).
4. Recovery: let one reply/timeout; wait pending=3; send a new request and
   assert admission/reply or pending increment.
5. Per-client independence: with global high, one client reaches per-client 8
   and its 9th is rejected while the other client still has 8; after one
   completes, the 9th proceeds.
6. TCP/UDP and internal traffic unaffected while the ICMP global cap is full:
   TCP/UDP flows to the echo peer exchange data; internal VPN-to-VPN traffic
   continues (internal path does not use external ICMP relay).
7. Reclamation: close a session with pending ICMP; wait; FD/task counts return/
   stable and permits released; a new session can refill the cap; reuse the
   fail-closed FD/RSS helper pattern (`tests/session_teardown.rs:528-557,621`;
   `Result`/positive asserts, Linux-only explicit skip), and reuse/stale reply
   isolation.
8. Denial/no fake success: rejected request never receives an Echo Reply; no
   synthesized reply/payload; the session remains alive (LCP echo).
Notes: allowed flows need a real Echo Reply from a controlled peer; a mock
that always replies does not prove the relay. If active-only, the test must
fill active requests or explicitly document that queued backlog is not counted;
otherwise it may pass while the spec's queued+active bound is unmet. Test both
reply completion and timeout/blackhole release with short timeouts and polling
(deadlines, not tight timing). Run the aggregate test with `RUST_TEST_THREADS=1`
or a dedicated job; FD is the primary assertion, RSS with a generous bound and
baseline noise. Do not claim exact bytes without measurement.

### 5.3 Degradation tests (can run without Ping Socket)
`auto` unavailable: starts with warning, external ICMP disabled, TCP/UDP and
internal ping work, no ICMP sockets (FD stable), cap config accepted.
`enabled` unavailable: startup error, no listener/reloader/cap/sockets left,
clear reason. `disabled`: no probe/sockets, TCP/UDP works, cap unused.
`external_access=false`: no external ICMP/TCP/UDP, internal works, cap unused.
Non-Linux: explicit non-PASS skip/Linux-only, never silent pass.
CI placement: positive aggregate needs Ping Socket; prefer a dedicated
job/container with Ping Socket allowed and a non-ignored test. If the default
runner cannot guarantee it, use a dedicated job rather than `#[ignore]`
(policy: no ignored security/resource tests). `ci.yml` currently treats
`BLOCKED(mandatory)` as failure and does not run `--ignored`/count ignores, so
a mandatory blocked test must not silently pass.

## 6. Ignored tests: 7 items, execution conditions, reasons

Verified by `grep -rn '#\[ignore' --include='*.rs' .` = 7. No
authentication/ACL/Crypto Binding/session resource-reclamation test is ignored.

| # | Test | Path:line | What | How to run | Why ignored | Default CI? |
|---|---|---|---|---|---|---|
| 1 | `flow_expiry_frees_cap_after_ttl` | `tests/vxlan_integration.rs:302` attr / `:303` fn | Fills the VXLAN per-session UDP flow cap (128), verifies the 129th distinct flow is dropped, waits past the 60 s UDP flow TTL, then verifies the same tuple is delivered again. | `cargo test --test vxlan_integration flow_expiry_frees_cap_after_ttl -- --ignored --nocapture` with `timeout 180` (or more), optionally `RUST_TEST_THREADS=1`; loopback VTEP; no special features/env. | Long: waits past the 60 s UDP flow TTL (>60 s + setup). | Not as a default CI test (duration); suitable for a nightly/manual job with a generous timeout and clear pass/fail. Functional/cap test, not a security/resource-reclamation gate. |
| 2 | `measure_tcp_bulk` | `tests/phase7_measure.rs:213`/`:214` | External TCP relay throughput (pipelined windows; default 16 MiB, `SSTP_MEASURE_TOTAL_BYTES`; echo target overrides). | `cargo test --release --test phase7_measure measure_tcp_bulk -- --ignored --nocapture` (or `--test-threads=1`), `timeout`; check stdout `MEASURE_TCP`; missing egress prints BLOCKED/returns. | Manual Phase 7a-3c measurement; not a pass/fail gate; numbers need release/control. | Not a default CI gate; manual only; missing env is not PASS. |
| 3 | `measure_udp_bulk` | `tests/phase7_measure.rs:260`/`:261` | External UDP relay throughput (2000 datagrams in batches; local/external serve). | `cargo test --release --test phase7_measure measure_udp_bulk -- --ignored --nocapture`, `timeout`; check `MEASURE_UDP`; missing egress BLOCKED/returns. | Manual measurement. | Not a default CI gate; manual only. |
| 4 | `measure_tcp_bulk_piggyback` | `tests/phase7_measure.rs:313`/`:314` | 4 MiB stop-and-wait/piggyback TCP A/B measurement; asserts byte count. | `cargo test --release --test phase7_measure measure_tcp_bulk_piggyback -- --ignored --nocapture`, `timeout`; check `MEASURE_TCP_PIGGYBACK`; missing env/egress returns/BLOCKED. | Manual measurement. | Not a default CI gate; manual only. |
| 5 | `hold_sessions` | `tests/phase7_measure.rs:384`/`:385` | Connects `SSTP_MEASURE_N` (default 8) sessions to an external serve (`SSTP_MEASURE_ADDR/CA/CERT`), prints ready, then loops forever until killed for operator `/proc/<pid>/status`,`/proc/<pid>/fd` sampling; no leak/reclamation assertions. | Requires external serve/env; run in background, sample `/proc`, terminate. `timeout` is not a substitute for operator sampling; if env unset prints `MEASURE_HOLD BLOCKED` and returns. | Manual measurement / `/proc` sampling; infinite hold by design. | Not default CI; manual harness; no pass/fail reclamation claim. Not a reclamation test with assertions. |
| 6 | `bench_flow_insert_old_vs_new` | `src/vxlan.rs:1608`/`:1609` | Perf bench: old retain-purge/flow-count insert vs new `FlowTable`; sizes 128/1024/4000, 2000 reps; prints timings; no correctness assertions. | `cargo test --release --lib -- --ignored --nocapture bench_` (or exact), optional `timeout`; debug works but numbers unrepresentative. | Perf bench. | Not default CI; release-only manual/perf job; not pass/fail. |
| 7 | `bench_copy_paths` | `src/vxlan.rs:1668`/`:1669` | Perf bench: allocate build/parse vs reused buffer/borrowed parse for 64/512/1400-byte payloads, 20k reps; prints timings; no correctness assertions. | Same as #6 (`--release --lib -- --ignored --nocapture bench_`). | Perf bench. | Not default CI; release-only manual/perf job; not pass/fail. |

Notes: default `cargo test` excludes all ignored tests; `-- --ignored` runs only
ignored tests; `-- --include-ignored` runs normal+ignored (do not use in default
CI: it would include the >60 s test, manual loop, benches). Libtest has no
default per-test timeout; wrap long/manual/infinite tests in `timeout`/job
timeouts. None require `fault-injection`/`insecure-debug-pap`; the VXLAN test
compiles with default features. `phase7_measure` prints BLOCKED when egress/env
is missing; `--ignored` alone does not guarantee a measurement. The VXLAN long
test is flow-table capacity/expiry, not session FD/IP/task reclamation;
`hold_sessions` is a manual sampling harness, not a pass/fail reclamation
test. CI ignored-count/security-gate tooling is **not implemented**
(`ci.yml` does not run `--ignored`/`--include-ignored`, count ignores, or gate
on auth/ACL/Crypto Binding/reclamation being non-ignored; it only greps
`BLOCKED(mandatory)`). The review doc's tooling gap remains NOT RUN.

## 7. Approval / non-claims

- Implementing the key/enforcement is a product code change and needs separate
  owner approval/review (it adds a denial path and changes admission behavior
  when explicitly set below the effective aggregate; even a derived default
  requires moving/adjusting admission and possibly the 32-channel derivation).
- This document is design-only; no key, code, or test was added/run here. The
  TCP/UDP aggregate tests and the FD/RSS helper fix remain as previously
  committed and documented; they do not establish an ICMP global policy.
- No formal release/merge/tag/production/Soak without separate approval.