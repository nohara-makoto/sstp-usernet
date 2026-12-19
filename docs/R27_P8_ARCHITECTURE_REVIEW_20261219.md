# R27 P8 — Architecture review (2026-12-19)

Status: review of corrected/partial PoC evidence and the preferred
WSTP-owned-credit-over-unmodified-Engine.IO direction. No production wire
change, no Engine.IO replacement/fork, no new unsafe, no auth/ACL/Crypto
Binding/privilege change, no master/tag/Release/production/soak/host network
change. R26 HEAD `cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved.

## 1. Corrected PoC source and reproducible results

`r26_poc/` (experimental, TCP loopback, credit vs nofire, bounded non-pausing
modes, `/proc` metrics) and `run_case.py`. Key results:
- `nofire_bounded` non-compliant sender + bounded non-pausing receiver,
  32 MiB discard/slow reader/window 64 KiB/queue 16: **bounded fail-closed**;
  server aborts `credit_violation` at the window, RSS ~23.4 MB / PSS ~12.4 MB,
  queue ~4–5 buffers. Deterministic negative/security evidence.
- Old unbounded `nofire` 32 MiB (no flow control): RSS ~57.7 MB / queue ~1,702
  buffers — the R26 counterexample, not a compliant sender.
- `credit_bounded` compliant non-pausing echo 1 MiB/32 MiB: BLOCKED/stall
  (server credits to ~114–245 KiB, then EOF/timeout); PoC backpressure/queue
  deadlock. `credit` pausing receiver: small interleaved-echo passes observed;
  large final FIN/result/hash and decoupled-echo small runs BLOCKED in this
  pass. >window upload (300,000 > 262,144): client path does not return
  credits/blocks; BLOCKED.
- Full P4/P5/P6 matrices and the real engineioxide/inner-TLS four-transport
  path are NOT RUN/BLOCKED (P3 not implemented).

## 2. Evidence for/against the need for Engine.IO receive-side pause

- The R26 nofire experiment was a **fire-and-forget sender + unbounded
  buffer**, so it does not prove that a compliant sender enforcing credits
  needs a pause-capable receiver.
- A non-pausing **bounded** receiver with window-based violation detection
  fail-closes a non-compliant sender at the window with bounded memory
  (PASS). This shows a receiver can be non-pausing and still bounded/fail-
  closed for violations; normal credit exhaustion should wait, not disconnect.
- The compliant sender + non-pausing receiver end-to-end (`credit_bounded`)
  is BLOCKED by PoC backpressure/queue/FIN defects, so the hypothesis is
  **plausible and partially supported but not demonstrated green** over the
  real Engine.IO path. The pausing-receiver path has small passes but large
  final-FIN/result and decoupled-echo issues.
- Accounting must include TLS records, Engine.IO fragmentation/frame counts,
  queue elements, control capacity, intermediate buffers, per-session/global
  budgets, and malicious-peer violations; a byte window alone is insufficient
  if fragmentation can exhaust a bounded message queue. The design (P2/P3)
  specifies these; the PoC/real-path tests are not complete.

## 3. Small-buffer results

Partial: non-compliant bounded fail-closed at 64 KiB window/16 queues is
bounded and independent of 32 MiB; pausing-receiver small interleaved-echo
passes observed (1 MiB/256 KiB-class); the full 4–256 KiB window × 1–16 KiB
frame × 8–64 queue matrix, 10/128 MiB/1 GiB staged runs, and the compliant
non-pausing small-buffer path are BLOCKED/NOT RUN. No large-buffer
dependence claim; no green P4.

## 4. Memory-bound calculations and measurements

Per direction/session: `transport_in_flight <= min(credit_window,
transport_bounded_capacity, frame/TLS/queue-element/intermediate bounds)`;
`global_in_flight <= sum(session windows) + headroom <= global_budget`;
credits denominated in application bytes require a transport reserve factor
or transport-byte units; frame/count budgets bound fragmentation. Measured:
nofire unbounded 32 MiB ~57.7 MB RSS/~1,702 buffers (no flow control);
nofire_bounded violation 32 MiB ~23.4 MB RSS/~5 buffers (bounded fail-closed
at the window); credit_bounded stall prevents a compliant large measurement;
pausing small runs ~23 MB with queue at the configured bound. These are
custom-TCP model measurements, not real-engineioxide/inner-TLS production
numbers.

## 5. Four-transport performance comparisons

NOT RUN: the real engineioxide/inner-TLS four-transport (WS/WSS/HTTP(S)
polling) credit path is not implemented (P3). The custom PoC is TCP-only. No
transport comparison/claim.

## 6. Low-latency and bulk coexistence

NOT RUN (P5): no interactive+bulk concurrency, app-level simulated-RTT
harness, or metrics matrix; single-stream PoC and P2 blockers. No claims.

## 7. FIN/RESET correctness and negative tests

Partial: window-based credit violation and non-compliant bounded fail-closed
PASS; RESET/cancellation, invalid/duplicate credits, overflow, oversized
frames/fragmentation, invalid SETTINGS/version, abrupt failure, multi-session
fairness, recovery, FIN ordering, reverse after local FIN, EOF-dependent
upstream, simultaneous bidirectional exhaustion, and deadlocks where exhausted
DATA credits block CREDIT/FIN are NOT green/NOT RUN in this pass. The PoC has
some paths/tests but the full P2/P6 matrix is not complete. No production
wire change.

## 8. Explicit PASS/FAIL/BLOCKED/NOT RUN

- PASS: non-compliant bounded fail-closed (`nofire_bounded` 32 MiB slow);
  P0 baseline (queue 256, SSTP 846/846, no SSTP diff); P1 reassessment
  argument; P7 controlled single-front par2 SOCKS5 7 PASS/1 harness artifact
  and HTTP 6/6 PASS (full matrix NOT GREEN); TUN design/plan intact, no
  product TUN code.
- BLOCKED: compliant non-pausing (`credit_bounded`) end-to-end; >window
  upload credit return; large final FIN/result/hash; decoupled-echo small
  credit deadlock; P2 task/cancellation/FIN/reverse/EOF/bidirectional/
  deadlock/absolute-deadline/persistent-cancellation fixes/tests; P4 full
  small-buffer/staged matrix; P6 full negative matrix; P7 full-matrix clean
  re-run/root-cause.
- NOT RUN: P3 real engineioxide/inner-TLS four-transport credit integration;
  P5 low-latency/bulk coexistence/simulated RTT/metrics; 128 MiB/1 GiB
  staged; real passive/ABC 12-direction, Windows real comms, any TUN
  implementation; new soak/master/tag/Release/production.

## 9. Recommended production integration plan

1. Fix the PoC: >window upload credit return; `credit_bounded` echo/backpressure
   and queue/full-queue semantics (wait for compliant exhaustion, abort only
   true violations); final FIN/result/hash completion; task ownership/
   cancellation/persistent cancellation; FIN ordering, reverse after local
   FIN, EOF-dependent upstream, simultaneous bidirectional exhaustion,
   deadlocks where DATA credits block CREDIT/FIN; absolute deadlines; add
   deterministic regression tests for every fix.
2. Build the isolated real-engineioxide/inner-TLS experimental credit path
   (P3): sender enforcement before DATA/control, receiver release accounting
   (TLS/framing/queue/control/intermediate), byte+frame+control bounds,
   per-session/global budgets, four transports, small-buffer/staged matrices,
   low-latency coexistence, security negatives, controlled P7 full re-run.
3. If the architecture is demonstrated insufficient, provide reproducible
   evidence and request review before proposing an Engine.IO replacement. Do
   not replace/fork/reimplement Engine.IO without that approval.
4. Candidate manifest + architecture/security review before any production
   wire change/integration; master/tag/Release/production/new 24 h soak remain
   separate approvals. Keep queue 256, 512 comparison, 4096 experimental,
   SSTP 846/846, and the production WSTP wire unchanged during experimental
   work.