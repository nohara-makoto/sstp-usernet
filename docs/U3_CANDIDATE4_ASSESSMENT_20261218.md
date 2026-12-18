# U3 Candidate4 Assessment (2026-12-18)

Scope: research prototype `research/u3-candidate4` (netstack-smoltcp 0.2.5 +
smoltcp 0.14, direct raw IP, no TUN/privileges, no real WSTP/TUN/ABC).
Base results: `aa55130`, `60a9fa7`, `e1b2b4d`, plus the 2026-12-18
measurement/probe additions (not yet committed at the time of this assessment;
see Git section in the nightly report). This is a research assessment, not a
product release/adoption decision. Product adoption and master/tag/release/
production remain separate owner approval.

## 1. Conclusion

**CONDITIONAL GO** for candidate4 as a research prototype for passive TCP
accept and userspace TCP/UDP relay, with **CONDITIONAL GO / product adoption
only after owner review and resolution/documentation of the lifecycle limits**.
Not BLOCKED for ordinary TCP/UDP/internal traffic. It would be **BLOCKED** only
if a product requirement mandates immediate same-4-tuple reuse during TIME-WAIT
or shutdown completion well below smoltcp's 10s TIME-WAIT; those are not
established v0.1 requirements and should be classified as desirable/optional
unless the owner explicitly requires them.

Established without fork/unsafe/0.2.5 change: passive accept, TCP echo/data,
new-source-port reconnect after TIME-WAIT/CLOSED, staged/scaled resource
recovery with stable FD/OS-task counts, and clean measurement harness fixes.
Not established: immediate same-4-tuple reuse during TIME-WAIT (expected),
short same-4-tuple reuse after a failed same-tuple SYN (needs ~12s cooldown),
`poll_shutdown` completion within 10s for the active closer (10s TIME-WAIT),
FIN emission in accept-only/yield without a wait/read/data action, and
library-internal socket/Tokio task visibility. Real WSTP/TUN/ABC and product
integration are not measured.

## 2. Established / not established

### 2.1 Established (observed in this repository)

- Passive TCP accept through netstack-smoltcp 0.2.5's public `TcpListener`
  over a simulated raw-IP link; accepted streams echo/data correctly.
- TCP handshake/ESTABLISHED, data both directions, FIN/CLOSE-WAIT/LAST-ACK/
  TIME-WAIT/CLOSED transitions, parse-checked IPv4/TCP frames, no parser
  failures in the measured scenarios.
- New-source-port reconnect after TIME-WAIT and after old CLOSED: verified
  with ESTABLISHED + new accept seq + unique data echo + FIN handshake.
- Same 4-tuple during TIME-WAIT: NOT ESTABLISHED (SYN-SENT, no accept) —
  recorded, not treated as a pass.
- Clean isolated same 4-tuple after old CLOSED + ~3s: VERIFIED (fresh harness,
  no prior failed same-tuple attempt).
- Same 4-tuple after a deliberately failed same-tuple SYN during TIME-WAIT:
  NOT ESTABLISHED at ~3s after CLOSED; VERIFIED after ~12s (and a 30s run
  also verified). The 12s cooldown is the measured margin; the exact leftover
  is not fully isolated.
- Staged resource recovery (normal/drop/timeout/cancel/reconnect) and scaled
  100/500/1000 batches: FD 4 stable, OS task count 3 stable, parse 0,
  frames cleared to 0, connection success implicit/recorded; RSS high-water
  rises (test/allocator) and is not a leak proof. Internal netstack sockets
  and Tokio task counts are NOT_EXPOSED.
- shutdown timing matrix (6 scenarios) with a 15s shutdown/observe limit and a
  fixed peer EOF detection: FIN/shutdown behavior separated; scenarios with a
  wait/read/data emit FIN and complete shutdown ~10.0-10.1s (TIME-WAIT);
  accept-only/yield do not emit FIN within 15s and remain pending.
- `is_active()` is true in SYN-SENT; verified-success logic now requires
  ESTABLISHED + new accept + unique data + FIN. `run_peer_hold` no longer uses
  `is_active()` for establishment.
- Peer EOF now detects smoltcp `RecvError::Finished`; the previous empty-buffer
  callback flag was a harness bug (it did not observe FIN/EOF).

### 2.2 Not established / limitations

- Immediate same-4-tuple reuse during TIME-WAIT: not established (standard
  TIME-WAIT behavior; not guaranteed). Product requirement status: desirable
  at most, not mandatory unless the owner says otherwise.
- Same 4-tuple after CLOSED with only ~3s wait **after a failed same-tuple
  SYN**: not established in the matrix; ~12s cooldown verifies. This is a
  harness contamination/cooldown measurement, retained as the intentional red,
  not a product requirement failure.
- `poll_shutdown` completion: the 0.2.5 `TcpStream::poll_shutdown` returns
  Pending until the smoltcp socket reaches Closed; for the active closer this
  includes ~10s TIME-WAIT. FIN may be sent promptly, but the Future completes
  late. This is a library semantics/limitation; whether it is a bug vs.
  intended backpressure requires upstream confirmation/reduction.
- FIN emission: accept-only/yield scenarios did not emit FIN within 15s;
  50ms wait/read/data did. The difference is consistent with needing the
  server task/runtime to yield/wait for the runner, but the exact scheduling
  cause is not isolated. It is not a product fix to add sleeps.
- Accepted-stream Drop-only gap: Drop without shutdown did not reliably close
  in 0.2.5 (observed A/D; the harness echo explicitly shutdown/lingers).
  This is a characterization, not a product workaround.
- Server-side socket state/half-open cleanup is not exposed; the ~12s cooldown
  is consistent with a TIME-WAIT/leftover but the exact socket/state is not
  observed. A failed SYN may leave non-Closed state longer than the client
  CLOSED; the 30s run also verified.
- Internal netstack socket count, Tokio task count, and library-only RSS are
  not publicly exposed/not separable; process-wide metrics include the test,
  allocator high-water, and runtime.
- Real WSTP, TUN, ABC interop, Windows/Linux client runtime, product
  integration, throughput/latency benchmarks, and vendor SSTP interop are not
  measured in this prototype.

## 3. Measurements (2026-12-18)

### 3.1 Reconnect matrix (intentional red retained)

`reconnect_matrix_verified` (peer-first close, TIME-WAIT ~6ms, old CLOSED
~10006ms, 3s after CLOSED before the after-closed attempt):

| mode | local port | result | detail |
|---|---|---|---|
| same_timewait | 40001 | NOT ESTABLISHED | SYN-SENT, 3000ms, no accept |
| new_port_timewait | 40002 | VERIFIED | ESTABLISHED, accept seq 3, 9→9, TIME-WAIT |
| same_after_closed | 40001 | NOT ESTABLISHED | SYN-SENT, 3001ms, no accept (after failed same-TIME-WAIT attempt + 3s wait) |
| new_after_closed | 40003 | VERIFIED | ESTABLISHED, accept seq 7, 13→13, TIME-WAIT |

The test asserts `after_same.verified()`, so it is intentionally red. The
dedicated probes show the valid behavior:

- `same_tuple_release_probe` (clean harness, no prior failed same-tuple SYN):
  old CLOSED ~10007ms, same 4-tuple after ~3s VERIFIED (accept seq 1,
  data echo, TIME-WAIT), 16.01s total.
- `same_tuple_after_failed_syn_wait` (failed same-tuple SYN during TIME-WAIT,
  old socket CLOSED, ~12s wait): `failed_syn_wait` NOT ESTABLISHED (expected);
  `same_after_wait` VERIFIED (accept seq 3, data echo, TIME-WAIT); new-port
  control VERIFIED; 28.02s total. An earlier 30s wait also verified.
- Interpretation: the matrix red is associated with the preceding failed
  same-tuple SYN and the short 3s cooldown, not with an inherent inability to
  reuse the same 4-tuple after a clean CLOSED. The 12s cooldown is retained
  as the practical margin; do not add a fixed sleep as a product fix. The
  exact server-side leftover is not fully isolated; a 30s wait also passes.

### 3.2 Shutdown/teardown matrix (15s limit, peer EOF fixed)

6 independent scenarios; `MATRIX_PEER_OBSERVE=15s`, shutdown limit 15s.

| scenario | write | FIN | shutdown completed | peer EOF | data | states / note |
|---|---|---|---|---|---|---|
| accept_only | 0 | 0 | false (15s pending) | false | 0 | ESTABLISHED; no FIN |
| accept_yield | 0 | 0 | false (15s pending) | false | 0 | ESTABLISHED; no FIN |
| accept_short_wait (50ms) | 0 | 1 | true (~10003ms) | true | 0 | CLOSE-WAIT→LAST-ACK→CLOSED |
| read_wait (200ms) | 0 | 1 | true (~10003ms) | true | 0 | same |
| small_data (256B) | 256 | 1 | true (~10006ms) | true | 256 | same |
| large_data (256KiB) | 262144 | 1 | true (~10088ms) | true | 262144 | same |

Summary: no-write FIN 2/4, data FIN 2/2 (by write_bytes grouping), shutdown
done 2/4 no-write and 2/2 data. FIN and shutdown Future are separate: when FIN
is sent, the Future completes ~10.0-10.1s (smoltcp TIME-WAIT/CLOSE_DELAY),
not immediately; accept-only/yield with no wait/read/data do not emit FIN in
the window. The previous peer EOF bug (empty-buffer callback) is fixed; the
earlier `peer_eof=false` was a harness artifact. This is measurement only; no
product sleep was added.

### 3.3 Resource scaling (100/500/1000, serial)

`RESOURCE_SCALING_BATCHES=100,500,1000`, 20 reconnect connections per batch,
sequential echo/close, process-wide /proc observations. Full test 339.46s.

| batch | added (incl. 20 reconnect) | cumulative total | elapsed | accepted | frames | parse failures | FD | RSS kB | OS tasks | FD peak |
|---|---|---|---|---|---|---|---|---|---|---|
| 100 | 120 | 120 | 24.52s | 120 | 1078→clear 0 | 0 | 4 | 8412 (base 5692) | 3 (base 2) | 4 |
| 500 | 520 | 640 | 106.27s | 640 | 4680→clear 0 | 0 | 4 | 8616 | 3 | 4 |
| 1000 | 1020 | 1660 | 208.46s | 1660 | 9180→clear 0 | 0 | 4 | 9192 | 3 | 4 |
| final | +1 | 1661 | — | 1661 | — | 0 | 4 | 8832 | 3 | 4 |
| post-drop | — | 1661 | — | — | — | — | 4 | 8832 | 3 | — |

Interpretation: FD/OS-task counts stable; RSS high-water rises ~3.5MB and stays
after frame clearing/post-drop (allocator/runtime high-water; not a leak
proof). Frames/log memory is separated by clearing (9180→0). Internal netstack
sockets and Tokio task counts are NOT_EXPOSED; RSS is process-wide (test +
library + runtime), not library-only. The 1000 batch completed in 208.46s for
1020 connections (~0.2s/connection including harness overhead). No throughput/
latency benchmark beyond echo/data; debug build; single machine.

### 3.4 Suite / quality

- Serial full excluding the intentional matrix: lib 7, lifecycle 15, passive 3
  all green; 548.31s (includes the 339.46s scaling test and the 71.59s timing
  matrix). The matrix alone: 15/16 lifecycle green, 1 intentional red
  (same_after_closed contamination/cooldown), 19.01s.
- Parallel excluding matrix+scaling: lib 7, lifecycle 14, passive 3 green;
  86.80s.
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` clean
  after the peer-EOF/isActive/probe/scaling changes.
- The peer EOF fix, `run_peer_hold` ESTABLISHED replacement (not is_active),
  echo modes, probes, and scaling test are harness/test changes; no library
  source/upgrade/fork/unsafe change. 0.2.5 maintained.

## 4. Harness constraints

- Simulated raw-IP link (peer ⇄ netstack in-process), no TUN, no privileges,
  no real WSTP/OS/TUN/ABC, no real network/vendors, debug build, single
  machine; not a product integration/performance claim.
- Passive accept prototype; the client/active-connect path is not tested here.
- The harness echo explicitly calls shutdown and a 200ms linger to mitigate
  the 0.2.5 Drop-only gap; this is a harness mitigation, not a library fix.
- Peer EOF was previously not detected due to relying on an empty-buffer
  callback; fixed to use `RecvError::Finished`. Earlier results that depended
  on the old EOF behavior are superseded where relevant.
- The reconnect matrix follows a failed same-TIME-WAIT attempt and uses a
  3s after-CLOSED wait; the isolated/12s probes provide the valid comparison.
  The matrix red is retained as a contamination/cooldown record.
- Process-wide FD/RSS/OS-thread metrics include the test, allocator high-water,
  and runtime; frames are test-held and cleared. Internal netstack socket
  counts and Tokio task counts are not exposed. RSS is not a leak proof.
- The timing matrix uses a 15s limit and fixed wait/read/data actions; it does
  not test a product retry/sleep policy.

## 5. Dependency/library constraints

- netstack-smoltcp 0.2.5 and smoltcp 0.14, unmodified, no fork/patch/unsafe
  addition. `TcpStream::poll_shutdown` returns Pending until the smoltcp socket
  is Closed; the runner removes sockets only in Closed; a failed/half-open SYN
  can leave non-Closed state (exact state not exposed); smoltcp `is_active()`
  is true in SYN-SENT; CLOSE_DELAY/TIME-WAIT is 10s; the server sets a 28s
  keepalive/7200s timeout in netstack.
- These are upstream constraints/characterization findings. Upstream update or
  reduction (Issue/PR) is the preferred path if product requirements demand
  shorter shutdown completion, immediate same-tuple reuse, or robust
  half-open cleanup; no upstream change was made. 0.2.5 remains the maintained
  version for this prototype.
- Tokio/process metrics and the test harness are not library evidence of
  library-only leaks; internal socket/Tokio task counts are NOT_EXPOSED.

## 6. Performance/resource evaluation

- Resource: 100/500/1000 batches (1660 total connections incl. reconnects)
  stable FD 4/OS tasks 3, parse 0, frames clear; RSS high-water 5.7→9.2MB,
  post-clear 8.8MB, post-drop 8.8MB (high-water, not leak proof).
- Timing: reconnect attempts 3s deadlines; same-tuple clean ~3s after CLOSED
  (isolated), failed-SYN case ~12s cooldown; shutdown completion ~10.0-10.1s
  when FIN is sent; accept-only/yield no FIN within 15s; teardown matrix
  71.59s for 6 scenarios with 15s limits.
- No throughput/latency/soak numbers; no real WSTP/TUN/ABC; no product
  integration. Debug build; single machine. The 24h soak is INTERRUPTED and
  untouched; no new 24h soak.

## 7. Residual risks / upstream update need

- Same-4-tuple immediate reuse during TIME-WAIT (expected) and short cooldown
  after a failed SYN (~12s measured) may matter if the product requires
  aggressive reuse; otherwise document the cooldown/new-port policy.
- `poll_shutdown` ~10s TIME-WAIT coupling may matter for teardown latency/resource
  release; FIN is prompt in wait/data scenarios. Upstream reduction/issue is
  preferred; a fixed sleep is not a product fix.
- Drop-only FIN gap and non-Closed/half-open socket cleanup are not fully
  isolated; upstream issue/reduction and active-client tests are needed.
- Internal socket/Tokio task visibility absent; resource claims are process-wide
  and high-water-based.
- Real WSTP/TUN/ABC/product integration/vendor SSTP interop unverified; the
  prototype is not a product compatibility claim.
- If the owner mandates immediate same-4-tuple reuse during TIME-WAIT or
  sub-10s shutdown completion, candidate4 would be BLOCKED until upstream fix/
  reduction or an alternative unmodified stack is validated; do not fork by
  default.

## 8. Fork-free scope and candidate re-comparison

Fork-free/unmodified 0.2.5 scope: passive accept, TCP echo/data, new-port
reconnect, clean same-tuple after CLOSED with a proper cooldown, staged/scaled
resource recovery with stable FD/tasks, and measurement/harness fixes. This is
enough for a research prototype and for product use if the mandatory
requirements exclude immediate TIME-WAIT reuse and sub-10s shutdown completion.

Candidate3 (existing WSTP L4 passive delivery/accept bridge, no TUN) would
require extending/extending an existing crate, which must first satisfy the
unmodified/no-fork policy; it does not obviously resolve the netstack/smoltcp
lifecycle findings and adds coupling to the WSTP sidecar. Candidate2 (client
TUN + smoltcp with explicit active/passive separation) introduces TUN/privilege
and kernel dependence contrary to the user-mode policy, though it may isolate
active/passive paths; it is a later alternative, not the current fork-free
scope. Candidate4 remains the selected research candidate: no TUN/privileges,
public passive-accept API, direct IP, and the observed constraints are
characterizable. If the product's mandatory requirements conflict, evaluate
upstream reduction/another unmodified smoltcp-based stack before considering
TUN/fork; record the decision and do not silently switch.

## 9. Product adoption conditions

- Owner review of this assessment and the upstream/reduction findings; explicit
  classification of mandatory vs desirable for same-4-tuple reuse and shutdown
  latency.
- If required: upstream issue/reduction or a validated unmodified alternative;
  otherwise document cooldowns/new-port policy and accept the 10s TIME-WAIT
  semantics. No fork/unsafe by default.
- Product integration tests: active connect, auth/Crypto Binding, IP forwarding,
  external TCP/UDP/ICMP as applicable, teardown/reconnect/resource, multi-client
  limits, security negatives, static/musl build, container/unprivileged runs.
- Resource/security review of process-wide metrics, internal state, logs, and
  cleanup; no claim of library-only leak proof from RSS.
- Formal adoption/master/tag/release/production remain separate approvals; the
  old 24h soak stays INTERRUPTED, no new soak without approval.

## 10. GO / CONDITIONAL GO / BLOCKED

- **CONDITIONAL GO** (research prototype): passive TCP accept, TCP data, new-port
  reconnect, resource recovery with cooldowns, harness fixes, unmodified 0.2.5.
- **CONDITIONAL GO / product adoption only after conditions**: ordinary TCP/UDP
  and internal routing use, with documented same-tuple cooldown/shutdown TIME-WAIT
  semantics and upstream/reduction or owner acceptance of the limits.
- **BLOCKED only if** the product mandatorily requires immediate same-4-tuple
  reuse during TIME-WAIT or shutdown completion below the 10s TIME-WAIT and no
  upstream/validated alternative is available; also if a security/resource gate
  fails. Not BLOCKED for the established passive/TCP/resource scope.
- Real WSTP/TUN/ABC/product integration: NOT RUN / not claimed.

## 11. Addendum 2026-12-18 — accept-only/yield FIN minimal reproduction

See `docs/U3_ACCEPT_FIN_MINIMAL_REPRO_20261218.md`. New test
`accept_only_fin_minimal_reproduction` (3 s window) and a parameterized
`run_shutdown_scenario`; `shutdown_timing_matrix` now prints per-group
denominators. Results: accept_only/yield do not complete shutdown/emit FIN
within 3 s/15 s (no peer EOF, follow-up OK, parse 0), while short-wait/read/
data complete ~10.0–10.1 s with FIN/EOF; summary 2/4 no-write FIN, 2/2 data
FIN. Upstream note: netstack-smoltcp 0.2.5 `poll_shutdown` sets Close and
returns Pending without enqueueing a FIN; completion depends on the worker/send
path, which accept-only/yield do not progress in the window. The exact smoltcp
socket leftover is not fully isolated (partial gap). This is characterization,
not a product gate; formal criteria and intentional reds/history are unchanged.
No fork/unsafe/0.2.5 change.

Follow-up (2026-12-18): static reading shows the worker handles
`send_state==Close`/empty buffer via smoltcp `socket.close()` and smoltcp can
emit FIN from FIN-WAIT-1, so the observed no-FIN is not fully explained by
`poll_shutdown` alone; runtime wakeup/association/observation remains a
partial gap. See the follow-up §3.1 in the minimal-repro doc.