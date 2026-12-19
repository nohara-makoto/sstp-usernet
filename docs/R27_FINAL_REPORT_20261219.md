# R27 final report — credit-control correctness, small buffers, low-latency WSTP (2026-12-19)

English final report. R26 acknowledged. R26 HEAD `cbcfa5e`, R25 candidate
`fc1cce9`, R24 commits/manifests/binaries/evidence preserved. No production
wire/data-path change, no Engine.IO replacement/fork, no new own-code
`unsafe`, no auth/ACL/Crypto Binding/privilege weakening, no master/tag/
Release/production/new 24 h soak, no host route/DNS/firewall change. R27 is
reassessment, PoC correction/partial fixes, design/status, controlled
regression, and TUN prep; the real Engine.IO/inner-TLS credit integration is
NOT IMPLEMENTED in this pass.

## P0 — Baseline: PASS
Queue default 256 preserved (512 comparison, 4096 experimental only); SSTP
846/846 PASS preserved; `git diff fc1cce9 HEAD -- wstp/src src/ client/`
empty for the SSTP data path; production WSTP wire compatibility unchanged
during experimental work.

## P1 — Reassessment: hypothesis plausible; compliant non-pausing end-to-end BLOCKED
The R26 nofire experiment was a fire-and-forget sender + unbounded buffer and
does not prove a pause-capable receiver is mandatory. A compliant sender
enforcing byte/frame credits before DATA can, in principle, operate over the
unmodified engineioxide callback with a bounded/fail-closed receiver. Partial
evidence: non-compliant sender + bounded non-pausing receiver fails closed at
the window with bounded memory (`nofire_bounded` 32 MiB slow: RSS ~23.4 MB,
queue ~4–5, `credit_violation`); compliant non-pausing (`credit_bounded`)
echo 1 MiB/32 MiB stalls (PoC backpressure/queue/FIN defect); pausing-receiver
small passes observed but large final-FIN/result and decoupled-echo small runs
BLOCKED. Accounting must include TLS records, Engine.IO fragmentation/frame
counts, queue elements, control capacity, intermediate buffers, budgets, and
malicious-peer violations; normal exhaustion waits, violations fail closed.
No Engine.IO replacement proposed; real-path integration NOT IMPLEMENTED.

## P2 — PoC corrections: partial; several BLOCKED
Applied: bounded non-pausing modes (`credit_bounded`/`nofire_bounded`),
window-based credit-violation detection (not ordinary full-queue abort),
`received_total` accounting fix, decoupled echo with sentinel. PASS:
`nofire_bounded` 32 MiB slow bounded fail-closed. BLOCKED: >window upload
credit return (300,000 > 262,144), `credit_bounded` compliant echo stall,
decoupled-echo small credit deadlock, large final FIN/result/hash completion,
and the task/cancellation/FIN-ordering/reverse-after-FIN/EOF-dependent-
upstream/bidirectional-exhaustion/deadlock/absolute-deadline/persistent-
cancellation fixes/tests. No arbitrary sleep as delivery proof; deterministic
tests added for the bounded fail-closed/violation path, with the rest to add
after the fixes.

## P3 — Real Engine.IO experimental integration: design only, NOT IMPLEMENTED/NOT RUN
Design (`R27_P3_...`) targets the pinned engineioxide/inner TLS 1.3/RPK with
the existing unmodified `on_binary`, sender enforcement before DATA/control,
receiver release accounting, byte+frame+control bounds, four transports
(WS/WSS/HTTP(S) polling), per-session/global budgets, isolated experimental
path, no production wire. Integration points and test plan documented; the
custom-TCP PoC is not a substitute. No production wire/enablement.

## P4 — Small buffers: partial/BLOCKED
Non-compliant bounded fail-closed at 64 KiB/16 queues bounded (PASS); pausing
small interleaved-echo passes observed; full 4–256 KiB window × 1–16 KiB
frame × 8–64 queue matrix, 10/128 MiB/1 GiB staged, and compliant non-pausing
small-buffer path BLOCKED/NOT RUN. No green P4; representative small matrix
first after fixes, then staged expansion.

## P5 — Low-latency/real-time: NOT RUN/BLOCKED
No interactive+bulk coexistence, app-level simulated RTT 1–100 ms, or metrics
matrix; single-stream PoC and P2 blockers. No claims; no host network changes.

## P6 — Security/resource bounds: partial
Non-compliant bounded fail-closed PASS (32 MiB slow, window-based violation,
RSS ~23.4 MB/queue ~4–5). Full negative matrix (unauthorized expansion,
duplicate/invalid credits, overflow, oversized DATA/fragmentation, invalid
SETTINGS/version, RESET/cancellation, abrupt failure, multi-session fairness,
recovery) and real-engineioxide security tests NOT RUN/BLOCKED. TLS 1.3/RPK,
ACLs, Crypto Binding, privileges preserved; no product weakening.

## P7 — Independent regression/TUN: controlled results; full matrix NOT GREEN
Controlled single-front par2 q4096: SOCKS5 7 PASS/1 malformed harness artifact
(`cell.?.?.?.?.?.tsv`), HTTP 6/6 PASS; the full-matrix 262,144 par>=2 `rc=97`/
preflight anomaly was not reproduced in controlled isolation, but the full
matrix remains NOT GREEN and is not classified harness-only solely. Clean
isolated full re-run with per-front/par isolation/resource limits, preflight/
artifact fixes, and a controlled repeat is required. TUN design/plan intact,
no product TUN code; isolated harness prep continues; real passive/ABC 12-
direction, Windows real comms, any TUN implementation NOT RUN/BLOCKED. CI:
R25 50478325745/50478468663 success; R26 docs/evidence runs were in progress;
new R27 CI will be recorded when concluded.

## P8 — Architecture review: submitted
`R27_P8_ARCHITECTURE_REVIEW_20261219.md`: corrected PoC source/results; evidence
for/against pause (non-compliant bounded fail-closed PASS; compliant
non-pausing BLOCKED; pausing small passes/large final BLOCKED); small-buffer
partial; memory-bound calculations and custom-TCP measurements (nofire
unbounded ~57.7 MB/~1,702 vs nofire_bounded ~23.4 MB/~5 at the window;
credit_bounded stall); four-transport and low-latency NOT RUN; FIN/RESET/
negative partial; recommended plan (fix PoC, then real engineioxide/inner-TLS
isolated four-transport credit path, then P4/P5/P6 matrices, controlled P7
full re-run, candidate manifest/review). If the architecture is shown
insufficient, provide reproducible evidence and request review before an
Engine.IO replacement. Preferred direction remains WSTP-owned credits over
unmodified Engine.IO.

## Explicit status
PASS: P0; P1 reassessment/hypothesis plausibility; P2 bounded fail-closed fix;
P3 design; P4 non-compliant bounded fail-closed/small pausing partial; P6
non-compliant bounded fail-closed; P7 controlled single-front par2 results/TUN
plan intact; P8 review.
BLOCKED: P1 compliant non-pausing end-to-end; P2 >window upload, credit_bounded
echo, decoupled-echo small credit, large final FIN/result, task/cancellation/
FIN/reverse/EOF/bidirectional/deadlock/absolute-deadline/persistent-cancellation
fixes/tests; P4 full small-buffer/staged matrix; P6 full negative matrix;
P7 full-matrix clean re-run/root-cause.
NOT RUN: P3 real engineioxide/inner-TLS four-transport credit path; P5
low-latency/bulk coexistence/simulated RTT/metrics; 128 MiB/1 GiB staged; real
passive/ABC 12-direction, Windows real comms, any TUN implementation; new
soak/master/tag/Release/production.
No production wire/data-path change, no Engine.IO replacement/fork, no new
unsafe, no auth/ACL/Crypto Binding/privilege weakening, no master/tag/Release/
production/soak/host network change; R24/R25/R26 evidence preserved.

## Next steps
1. Fix the PoC blockers in P2 (upload credit return, credit_bounded echo/
   backpressure, final FIN/result, task/cancellation/FIN/reverse/EOF/
   bidirectional/deadlocks/absolute deadlines/persistent cancellation) and add
   deterministic tests.
2. Implement the isolated real-engineioxide/inner-TLS four-transport credit
   path (P3) with sender enforcement, receiver release accounting, byte+frame+
   control bounds, budgets, and the P4/P5/P6 matrices; then a controlled full
   P7 re-run.
3. If the architecture is insufficient, provide reproducible evidence and request
   review before an Engine.IO replacement; otherwise candidate manifest +
   architecture/security review before any production wire change. Keep queue
   256/512 comparison/4096 experimental, SSTP 846/846, and the production WSTP
   wire unchanged during experimental work.