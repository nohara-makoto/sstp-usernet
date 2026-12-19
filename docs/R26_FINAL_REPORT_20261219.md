# R26 final report — credit-based stream control design, isolated PoC, and regression review (2026-12-19)

English final report. R25 results acknowledged. R25 HEAD `5165bf9`, product
candidate `fc1cce9`, R24 commits `389977b`/`60515c2`, manifests, binaries,
and all prior evidence preserved. No master integration, tag, Release,
production, new 24 h soak, wire change, host route/DNS/firewall change,
auth/ACL/Crypto Binding/privilege weakening, upstream fork/mod, or new
own-code `unsafe`. R26 is design + isolated PoC/regression work only; no
product data-path change.

## 1. P0 — Baseline preservation

- Default queue 256 preserved; 512 comparison, 4096 experimental only.
- SSTP 846/846 PASS baseline preserved (R25 evidence); `git diff
  fc1cce9 HEAD -- src/ client/src/` empty for the SSTP data path.
- No production SSTP/WSTP data-path change in R26.

## 2. P1 — Upstream alternatives

- `engineioxide` max/stable 0.18.1 (2026-12-05), MIT, MSRV 1.94/edition
  2024; `on_binary` is synchronous and fire-and-forget in the WS/polling
  inbound loops (`transport/ws.rs:238`, `transport/polling.rs:205`);
  `Socket::reserve`/Permit is outbound-only; `engineioxide-core 0.3.0` has
  no inbound pause/stream API; `ws_slow_reader` covers outbound writer
  parking, not inbound backpressure.
- `socketioxide` 0.19.2 (2026-12-18) is Socket.IO, not Engine.IO; its
  full-channel behavior is outbound emit/reserve, not inbound pause.
- No unmodified Engine.IO implementation/version checked provides
  receive-side async backpressure. GitHub issue/PR search found no such
  implementation. See `docs/R26_P1_UPSTREAM_ALTERNATIVES_20261219.md`.
- Options: custom minimal Engine.IO server owning the read stream (recommended
  if credits are approved), a future upstream receive-stream/pause API, or
  an approved in-band flow-control wire design; credits above engineioxide
  alone are insufficient (PoC nofire gap).

## 3. P2 — Credit-based stream control design

`docs/R26_P2_CREDIT_STREAM_CONTROL_DESIGN_20261219.md`: SETTINGS/DATA/
CREDIT(FIN/RESET), independent directional byte credits, release-only
credits, max frame, per-session/global budgets, bounded control capacity
independent of data credits, no overflow/duplicate/unauthorized expansion,
no silent loss/ambiguous retransmission, fairness, directional FIN/reverse,
bounded abnormal termination, TLS/ACL preservation, four-transport
compatibility, and the central integration constraint: logical credits bound
memory only with a pause-capable transport/read boundary; the PoC models
credit-aware vs non-credit-aware transports.

## 4. P3 — Compatibility/version negotiation

`docs/R26_P3_COMPATIBILITY_DESIGN_20261219.md`: explicit v0/v1 negotiation,
both-way SETTINGS/nonce, no silent downgrade, fail closed on
unsupported/invalid/mismatched negotiation, legacy opt-in/mixed mode with
limitations separated, unchanged auth/ACL/Crypto Binding, wire format,
state machines, invariants (I1–I11), error table, legacy matrix, transport
accounting, security analysis, and acceptance tests.

## 5. P4 — Isolated PoC (partial; not green)

`docs/R26_P4_ISOLATED_POC_RESULTS_20261219.md`, source `r26_poc/`
(protocol/connection/app + `run_case.py` harness), TCP loopback only,
credit vs nofire, `/proc` metrics.

- PASS: 256 KiB credit echo/upload/download with hash integrity; release-based
  credits; nofire 32 MiB discard completes and demonstrates the integration
  gap (server peak RSS 57,708 KB / PSS 46,639 KB vs ~23 MB baseline; peak
  queue+hold 1,702 buffers ~27 MiB with a slow reader).
- BLOCKED/NOT RUN: 1 MiB+/32 MiB echo final FIN/result/hash assertion within
  the harness timeout despite credits/bytes reaching the full size (32 MiB
  log shows credits to 33,456,128 both directions); >window upload
  (300,000 > 262,144) client path did not process server credits (server
  logged 16K..262,144, client logged none) while the concurrent echo path
  did — treated as a PoC app/harness path issue; WS/WSS/HTTP Polling/
  HTTPS Polling adapters, cancellation/RESET/invalid-credit/oversized-frame
  scenarios, and 128 MiB/1 GiB not implemented/run. Full P4 matrix not green.
- The nofire result is the key P2/P1 evidence: logical credits alone do not
  bound transport/queue memory without a read pause.

## 6. P5 — Window/performance evaluation

`docs/R26_P5_WINDOW_EVALUATION_20261219.md`.

- PASS (small): 256 KiB echo across byte windows 64 KiB/256 KiB/512 KiB/1
  MiB/4 MiB, queue elements fixed at 256, all PASS, ~0.10 s, server RSS
  ~23.4 MB, queue occupancy 0; the 64 KiB window still exercises
  exhaustion/replenishment (payload > window). Byte window is distinguished
  from queue element count.
- BLOCKED/NOT RUN: 32/128 MiB/1 GiB sweeps, BDP, credit-update batching,
  control-message overhead, interactive latency under load, queue-element
  sweep at scale, and four-transport performance. Reasons: PoC large
  finalization/final-FIN and >window upload client-path issues; no host
  network changes; a full app-level delay/BDP harness was not completed.
  No production performance claim; a larger window is not claimed as a
  root-cause fix.

## 7. P6 — Independent regression/CI/TUN prep

`docs/R26_P6_INDEPENDENT_REGRESSION_20261219.md`.

- CI: `50478325745` (fc1cce9) and `50478468663` (5165bf9) success; R24
  `50465388512`/`50465714072` success; base `50453429908` success.
- SSTP 846/846 baseline preserved; no SSTP data-path diff; R25 binaries.
- WSTP clean 10 MiB-only rep1 q4096 62/62 (par 2–16) and pars1 full q4096
  10/10 remain clean. The full pars1–16 all-size q4096 matrix is NOT GREEN:
  two runs (one with concurrent PoC load, one clean) reproducibly show 92
  CURL_ERROR `rc=97` at 262,144 par>=2 plus larger sizes, 1
  CONNECTION_RESET, 1 HARNESS_ERROR, 64 PASS, and an HTTP preflight
  failure. Per R26 P6 this is not classified harness-only; isolation/root-
  cause (serial pars/single front/preflight/FD-port-memory limits) is the
  next step. q256 full parallel has the known P1 10 MiB POST cells (not a
  harness-only claim).
- Linux TUN prep: design/plan intact, no product TUN code/dependency/CLI/
  route/DNS/firewall change; isolated harness prep (T57–T59, resource/
  cleanup, TUN-off regression, musl/scratch, Windows spike only if approved)
  independent of the unresolved WSTP defect; real passive/ABC 12-direction
  and Windows real comms NOT RUN/BLOCKED; Wintun investigation unchanged.

## 8. P7 — Architecture review

`docs/R26_P7_ARCHITECTURE_REVIEW_20261219.md`: alternatives comparison
(no unmodified Engine.IO inbound pause; custom pause-capable server/future
API/in-band wire with a read boundary; credits above engineioxide
insufficient), proposed protocol/summary, state machines, memory-bound
calculations (transport in-flight <= min(window, bounded transport capacity,
frame/TLS/buffers); global budget; release-only credits), PoC evidence,
compatibility/security analysis, and a recommended plan (fix PoC harness/
four transports/negative scenarios; build/select a pause-capable read
boundary; implement P2/P3 behind an isolated path/feature flag; run P5/P6
full matrices on fixed binaries; candidate manifest/review before any
production wire change).

## 9. Explicit status

- PASS: P0 baseline; P1 investigation; P2/P3 designs; P4 small credit-aware
  256 KiB integrity/upload/download and the nofire 32 MiB memory gap;
  P5 small 64 KiB–4 MiB window sweep; P6 CI success/SSTP 846/846/no SSTP
  diff/clean 10 MiB-only 62/62 and pars1 clean cells/TUN plan intact.
- FAIL/BLOCKED: P1 inbound pause absent in pinned engineioxide; P4 full
  matrix not green (large final-FIN/result, >window upload client path,
  four transports, negative scenarios, 128 MiB/1 GiB); P5 large/BDP/latency
  BLOCKED/NOT RUN; full pars1–16 q4096 matrix NOT GREEN with a reproducible
  262,144 par>=2 `rc=97`/preflight anomaly (not classified harness-only);
  q256 full parallel has the known P1 10 MiB POST cells; raw TCP FIN,
  WSTP passive/TUN, U3 real ABC, Windows real comms, new soak/master/tag/
  Release/production NOT RUN/BLOCKED.
- No production wire change/integration, no unsafe/fork/auth weakening, no
  master/tag/Release/production/soak/host route-DNS-FW changes.

## 10. Recommended next steps

1. Isolate/root-cause the full-parallel q4096 262,144 par>=2 `rc=97`/preflight
   anomaly; do not classify it as harness-only without a controlled
   single-front/serial-par/resource-limited rerun.
2. Fix the PoC harness finalization/final-FIN and the >window upload client
   path; implement the four transports and negative scenarios; rerun the full
   P4/P5 matrices with metrics.
3. Build/select a pause-capable Engine.IO read boundary (custom unmodified
   server or future upstream API) and implement P2/P3 behind an isolated
   experimental path/feature flag; keep the production wire unchanged until a
   reviewed candidate manifest and approval.
4. Continue Linux TUN isolated harness prep (T57–T59 etc.) independently; any
   TUN implementation is a product change requiring an R26+ manifest and
   measurement before master/tag/Release/production/soak.