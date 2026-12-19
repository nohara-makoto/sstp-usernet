R30/R31 Overnight Status, Architecture Review, and Candidate Manifest — 2026-12-20
================================================================================

Baseline preserved: R29 GREEN `9e603ae`, CI `50505166111` all four jobs success.
R28 HEAD `9e59dc2`; R27 `a1410e5`; R26 `cbcfa5e`; R25 candidates and all prior
artifacts remain. No production wire/master/tag/Release/deploy, no Engine.IO
fork/replace, no new unsafe, no auth/ACL/Crypto Binding/TLS/RPK/privilege
weakening, no SSTP data-path change, no host network/DNS/firewall change, no
production queue-default change (256 default; 512 comparison; 4096 experimental
only). Dummy credentials, loopback, temporary test certificates only.

Completed this session
--------------------
R30 — lifecycle/full-duplex validation (isolated credit PoC):
  * Added blocked-wait instrumentation (credit/read/write) to the PoC
    connection and new behaviors: cancel-at-wait (credit/data/write) with
    reset and abrupt/RST modes, absolute total deadline (not extendable by
    partial progress), repeated connections (8x), server read-stall for
    sustained downstream write backpressure, and slow-send/slow-read asymmetry.
  * `r26_poc/r26_poc/test_regressions_r30.py`: 13/13 PASS —
    simultaneous bidirectional exhaustion (both-slow), asymmetric slow
    server-send/fast-client download, cancel-credit/data/write + recovery
    (reset and abrupt), absolute deadline with partial progress (28 MiB
    partial at the 3 s deadline, not extended), FIN drain-before-EOF
    (total == 1 MiB), control/NDONE not starved under a DATA flood at w4K,
    8 sequential connections with bounded RSS/queue (~23.5 MB, q=0), ordinary
    credit exhaustion waiting instead of terminating (8 MiB w4K, no
    credit_violation), and a static check that the data-path functions use
    events/condition variables (no polling sleep; the metrics sampler sleep
    is excluded as non-data-path).
  * R28 baseline re-run: 10/10 PASS with the harness changes.
  * Fixes found: cancel_recover re-raised CancelledError after cancelling the
    receiver (now tolerant _cancel_task); the write-cancel needed a sustained
    server read-stall (500 ms per-read was not enough; added stall_then_echo
    with a 3 s stall); harness tag slashes broke metrics/log paths (fixed in
    the matrix runner); FIN response is `EOF:<total>` (parse fixed);
    write-cancel tuning (8 MiB window + 3 s stall); event-check narrowed to
    data-path functions (metrics sampler sleep excluded).
  * R30 evidence: `r26_poc/evidence/r29/r30/summary.txt`.

R31/R32 — small-buffer and high-BDP matrix:
  * `r26_poc/run_matrix_r31.py`: representative (non-Cartesian) matrix,
    25/25 PASS, memory_governance_ok=True. Windows 4–256 KiB and 512 KiB–4 MiB,
    chunks/frames 1–16 KiB, queues 8–64, transfers 10 MiB/32 MiB/128 MiB/
    256 MiB, plus fullduplex 4 MiB.
  * Observations: small windows/chunks ~1.3–1.5 MiB/s; high-BDP 32 MiB at
    512 KiB–4 MiB ~31–32 MiB/s; 10 MiB w32K ~8.9 MiB/s; 32 MiB w32K
    ~14.6 MiB/s; 128/256 MiB at w8K/q8 ~12.3–12.5 MiB/s with server peak
    RSS ~23.5–23.6 MB (memory governed by bounds, not total bytes).
  * Not instrumented by the PoC metrics: credit-wait duration, control-frame
    latency, CPU, and steady-state (vs peak) RSS/PSS separately. Recorded as
    such; no claim is made for them.
  * Evidence: `r26_poc/evidence/r29/r31/` (per-case JSON + summary.json).

rc97 / HTTP preflight anomaly (section 8)
------------------------------------
Preserved, NOT reclassified, full-parallel q4096 remains NOT GREEN. Clean
full-matrix evidence (no concurrent PoC load): 92 CURL_ERROR `rc=97` cells
concentrated at 262,144 (and other large sizes) at par>=2, 1 CONNECTION_RESET,
1 HARNESS_ERROR, 64 PASS, plus an HTTP preflight failure. Controlled
single-front/par2 runs pass the tested cells (SOCKS5 par2 7 PASS/1 HARNESS_ERROR
malformed-tsv artifact; HTTP par2 6/6 PASS; no rc=97 in those controlled runs),
so the anomaly is associated with the full matrix's combined fronts/par/
resource/preflight setup or a harness artifact, not shown to be a reproducible
par2 product defect in isolation. Recommended isolation (not yet re-run in this
session): serial pars, single front, explicit preflight, FD/port/memory limits,
one cell at a time; determine product concurrency vs harness/resource defect.
The original failing evidence is preserved.

SSTP 846-case regression (section 9)
-----------------------------------
The specific 846-case runner was not located in this session, so the rerun is
NOT RUN; the prior 846/846 baseline is preserved and no new PASS is claimed.
The SSTP OCI phase suite is recorded in docs/oci-test-results.md as PASS 73 /
FAIL 0 / BLOCKED 0 per the prior session (preflight 15, build-image 7, smoke
13, network 15, integration 7, icmp 16). If the 846-case runner is
re-identified, rerun with the established environment/acceptance criteria.

Architecture review and candidate manifest
-----------------------------------
Evidence basis: PoC credit state machine/self-test; R28 10/10; R30 13/13;
R31 25/25 + memory governance; R29 P5 echo 7/7 unit and 8/8 four-transport
matrix; production paths untouched and default-off.

GO / CONDITIONAL GO / NO-GO:
1. Credit state machine — GO (invariants, duplicates/stale/excessive, fail-
   closed, bounded memory; PoC + Rust echo negatives).
2. Experimental full-duplex stream — CONDITIONAL GO for the PoC/custom-TCP
   (R30 independent bidirectional, cancellations, deadline, repeat, recovery);
   real-stack full-duplex relay — NOT RUN / NO-GO pending relay integration.
3. Real Engine.IO four-transport integration — GO for echo (P5 8/8 across
   ws/polling/wss/https-polling at 1 KiB/300 KiB and 64 KiB/2 MiB); relay
   four-transport — NOT RUN / NO-GO pending implementation.
4. Experimental relay integration — NOT RUN / NO-GO (not implemented/validated
   in this session; see remaining gates).
5. Low-latency performance — NOT RUN / NO-GO (no interactive/bulk coexistence
   or latency measurements; throughput measured only).
6. Resource bounds and security — CONDITIONAL GO (PoC/R29 bounds, memory
   governance, cancellation/deadline, fail-closed negatives; full R7 negative
   matrix and Engine.IO/TLS internal buffering/fuzzing NOT RUN).
7. Legacy compatibility — GO for echo P5 default-off (production paths and
   non-credit modes unchanged by construction; R28 baseline); relay legacy
   compatibility — NOT RUN (relay not implemented).
8. Production readiness — NO-GO (relay integration, low-latency coexistence,
   full security matrix, SSTP 846 rerun, rc97 isolation outstanding; feature
   remains default-off/experimental).

Candidate manifest (key fields):
  * Commits: R29 baseline `9e603ae`; R30 `c576edf`; R31 `8aef80a`; this
    status doc commit (pending).
  * CI: baseline run `50505166111` success; R30 run `50510424153` and R31 run
    `50510957878` were in progress at the last check (Python-only commits; no
    Rust change; baseline green).
  * Build/test commands: `cargo build/test --features engineio-client,credits
    --bins/--test credit_smoke`; `python3 r26_poc/r26_poc/
    test_regressions_r30.py`; `python3 r26_poc/run_matrix_r31.py`;
    `python3 r26_poc/r26_poc/test_regressions_r28.py`.
  * Evidence: `r26_poc/evidence/r29/r30/`, `r26_poc/evidence/r29/r31/`,
    `docs/R29_P5_CREDIT_ECHO_STATUS_20261220.md`, rc97 docs cited above.
  * Known limitations: relay four-transport and low-latency coexistence not
    run; full R7 matrix/fuzzing not run; credit-wait/control-latency/CPU not
    instrumented; 846 runner not located; rc97 isolation not re-run; memory
    governance uses raised harness budgets (not production defaults).

Remaining gates / recommended next actions
-----------------------------------------
1. Implement isolated experimental relay credit (versioned prelude, capability
   exchange, CONNECT/UDP, credits tied to actual buffer release, independent
   directional byte/frame accounting, control processing under DATA exhaustion)
   and validate over all four transports plus SOCKS5/HTTP CONNECT, upload/
   download/full-duplex/echo/half-close/EOF/slow consumers/concurrent
   sessions/hashes, legacy-with-feature-disabled, and unsupported-version/
   capability handling. Default-off/feature-gated, preserving production
   CONNECT/STATUS and all security boundaries.
2. Add a low-latency coexistence harness (application-level delay simulation,
   independent interactive and bulk sessions; 60/120 Hz, RTT 1–100 ms,
   interactive sizes 1–1024 B) and measure p50/p95/p99/max/jitter, bulk
   throughput, credit starvation, queue residence, control delay, fairness;
   distinguish scheduling/credit/Engine.IO/polling/TCP HOL causes.
3. Complete the R7 negative matrix (credit expansion/duplicate/stale/excessive,
   overflow/underflow, direction errors, DATA beyond credits, oversized/fragmented
   frames, invalid SETTINGS/versions/caps, unknown opcodes, truncated frames,
   FINAL/DONE mismatches, DATA after FIN/RESET, repeated RESET/cancel, abrupt
   failure, slow/stalled peers, control floods, concurrent malicious/compliant
   sessions, isolation/fairness, repeated attempts/resource recovery) plus
   bounded deterministic fuzz/property tests with seeds/preserved inputs; no
   new unsafe.
4. Re-run the SSTP 846-case suite once the runner is identified; if it cannot
   be run, report NOT RUN and preserve the prior baseline.
5. Isolate the rc97 full-parallel anomaly (serial pars/single front/explicit
   preflight/FD-port-memory/one cell at a time) and determine product vs
   harness/resource defect; keep q4096 full-parallel NOT GREEN until resolved.
6. Instrument credit-wait duration, control-frame latency, CPU, and steady-state
   RSS/PSS; then re-run R31/R32 with the full requested combination set at
   progressive sizes and update the candidate manifest.

Explicit confirmation of preserved restrictions
----------------------------------------------
No production wire activation or incompatible production wire change; no master
integration; no tags/Releases; no deployment; no new 24-hour soak; no Engine.IO
fork/replace/reimplementation; no new unsafe; no authentication/ACL/Crypto
Binding/TLS/RPK/privilege-boundary weakening; no SSTP production data-path
modification; no host routing/DNS/firewall/network modification; no destructive
changes to existing environments/Maildir/artifacts/evidence; no production
queue-default changes (256 default, 512 comparison, 4096 experimental only).
Experimental feature-gated development and commits to the existing feature
branch are within the authorized boundaries. The experimental relay integration
and low-latency coexistence were not activated or claimed.

This document distinguishes measured results (R30 13/13, R31 25/25 + memory
governance, R28 10/10, R29 P5 7/7 + 8/8) from NOT RUN items (relay
four-transport, low-latency coexistence, full R7 matrix/fuzzing, SSTP 846
rerun, rc97 isolation) and from hypotheses/unverified assumptions.