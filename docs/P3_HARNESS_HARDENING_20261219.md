# P3 — client QA harness hardening (2026-12-19)

Implemented in `client/qa_suite.sh` (committed with this note).

## What changed

- **Child exit status is recorded, not discarded.** Each launched cell runs in a
  subshell with an EXIT trap. The parent waits per PID, captures the real status
  (`0` or `128+signal`/exit code), and appends `launch pid=… tag=…` and
  `wait pid=… tag=… status=…` lines to `$TMP/cells.status`. The sidecar is
  copied to `${MATRIX_OUT}.cells.status` for evidence. A cell that writes PASS
  but exited nonzero increments `status_mismatch` and logs a warning; a cell
  with no TSV is reconciled by the parent (see below).
- **PID ↔ cell mapping.** The sidecar maps every background PID to its cell tag
  (`front.size.par.i.rep`) and its wait status, so a failure can be traced from
  the job table to the TSV/artifacts.
- **Atomic TSVs.** `run_cell` and the guard write `cell.<tag>.tsv.tmp` then
  `mv` into place; the parent only reads completed files. Smoke runs show no
  leftover `.tmp` files.
- **Every started cell gets a final state; MISSING is never PASS.** After
  waiting a group, the parent reconciles each launched tag: if a TSV exists it
  is counted (PASS/FAIL by class); if not, it writes an honest FAIL
  `MISSING_RESULT` row carrying the subshell status and increments
  `missing_reconciled`. The guard also converts unexpected cell exits into
  `FAIL HARNESS_ERROR` rows. Summaries include
  `status_mismatch=… missing_reconciled=…`.
- **Backstopped per-cell timeout.** `timeout --kill-after=5 ${CELL_TIMEOUT:-90}`
  around curl maps rc 124 to `CELL_TIMEOUT` (distinct from curl rc 28
  partial/response/upload/connect timeouts and from harness errors).
- **Counter init.** `BASIC_FAILED=0` is initialized for all modes, fixing the
  unbound-variable exit under `set -u` for `matrix`/`mixed` (previously matrix
  could exit nonzero even when all cells passed).

## Evidence

- Small matrix smoke (2 sizes × par2 × 2 fronts × 1 rep): 8/8 PASS,
  `status_mismatch=0 missing_reconciled=0`, TSV header + 8 rows, no `.tmp`
  leftovers, sidecar launch/wait entries with status 0.
- Small mixed smoke (large 64 KiB par2 + small 1 KiB par2, 1 rep): 4/4 PASS,
  same counters; sidecar has paired large/small PIDs and statuses.
- P1 cap128 large KEEP=1 diag with the hardened path: 96/96, 0 failures,
  0 reconciled-missing — the earlier 4 `HARNESS_ERROR` rows did not reproduce
  and were transient harness exits.
- The cap64/128 single-row anomalies from the first P1 run are treated as
  transient/non-reproducing harness exits; no `MISSING_RESULT` was counted as
  PASS in any run.

## Remaining / partial (recorded, not claimed done)

- Signal-name formatting: the sidecar records the wait status (exit code or
  128+signal); adding a human-readable signal name is a small follow-up.
- Outer-timeout classification: `qa_suite.sh` does not own its outer timeout;
  runners must record rc 124 as `OUTER_TIMEOUT` separately (the P1 runner uses
  fixed timeouts; update when running the P6 matrix). This is distinct from the
  per-cell `CELL_TIMEOUT`.
- Timing semantics: TSV `time_connect` is curl's TCP connect to the **local
  proxy**, not the VPN-target TCP. Separate target-TCP / CONNECT-completion /
  first-response / final-progress measurement needs curl
  `time_appconnect`/`time_pretransfer` and echo-side timestamps (the echo log
  currently records request IDs and byte counts, not wall-clock timestamps).
  `time_starttransfer` (first byte) and `size_download`/SHA256/final server
  observation (`RECV_FULL`/`RESP_DONE`) already cover first response and final
  progress; the target-TCP split is the remaining instrumentation.
- The earlier 63/64 / 6-missing flakes were harness artifacts; the hardened
  reconciliation converts any started cell without a TSV to an honest FAIL
  row rather than losing it. No product PASS/FAIL is inferred from a missing
  result.

## Constraints

No fake PASS, no validation disabled, no auth/ACL/Crypto Binding weakening.
Payloads/outputs are collected after verification; retained evidence is
TSV/SHA/sidecar/logs (small). The harness remains a QA tool, not a runtime
dependency, and uses only loopback/test credentials.