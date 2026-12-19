# R28 manifest and status — credit-control deadlocks and minimal stream (2026-12-19)

English. R28 is experimental PoC correction/docs only; **no product binary,
production wire, SSTP/WSTP data-path, auth/ACL/Crypto Binding, privilege,
upstream, or host-network change**.

## Preservation

- R27 HEAD `a1410e5a93d8420f597fec4d6cd68083ed7aa841` (R27 PoC/docs).
- R26 `cbcfa5e0af75ab87d54cd259a32c1b1568a954de`; R25 candidate `fc1cce9` /
  `5165bf9`; R24 `389977b` / `60515c2`.
- Production queue default 256 (512 comparison, 4096 experimental only);
  SSTP 846/846 PASS preserved; no SSTP data-path diff vs `a1410e5`.
- No master integration, tag, Release, deployment, new 24 h soak, upstream
  fork, new unsafe, or host route/DNS/firewall change.

## R28 changes (experimental PoC + docs)

- `r26_poc/r26_poc/connection.py`: event-based outbound waiter (CREDIT
  priority, no lost items via cancelled getters); byte-accurate non-drop
  inbound buffer (`recv_q` + overflow up to the window, abort only on true
  window exceed); EOF only after draining; restored `read()` return of DATA;
  removed the stray block; event-based inbound wakeup (no polling sleep);
  debug-gated per-frame logs.
- `r26_poc/r26_poc/app.py`: echo queue byte-bounded to the send window;
  echo client always half-closes; gated DONE/echo debug logs.
- `r26_poc/r26_poc/credit_state.py`: minimal per-direction credit state
  machine (window/sent/released/last_grant/available/outstanding, frame and
  total budgets, FIN/RESET, duplicate/stale/overflow rejection, event-based
  wait) with self-test.
- `r26_poc/run_matrix_r28.py`: representative matrix runner (p3-small,
  p3-windows, p3-bounded, lifecycle) with per-behavior acceptance.
- `r26_poc/r26_poc/test_regressions_r28.py`: deterministic regression tests
  for the R26/R27 failures (read return/EOF drain, writer credit starvation,
  echo queue/window, credit-bounded, non-compliant fail-closed, state machine).
- `docs/R28_P1_...`, `R28_P2_...`, `R28_P3_...`: root causes/wait-for graph,
  state machine/fixes/regression results, minimal-stream status and explicit
  PASS/PARTIAL/NOT RUN.
- `r26_poc/evidence/r28/`: matrix summaries/per-case JSON, regression summary,
  `nofire_bounded_32m.json` (fail-closed evidence).

## Results (custom TCP loopback PoC; not the real Engine.IO path)

- p3-small 24/24, p3-windows 12/12, p3-bounded 12/12, lifecycle 6/6 PASS.
- Non-compliant fail-closed: `credit_violation`, RSS ~23.4 MB, queue 4 at
  32 MiB (bounded, independent of total size).
- Regression suite 6/6 PASS; credit state machine PASS.
- Previously blocked R27 items resolved in the PoC: compliant non-pausing
  (`credit_bounded`), >window upload credit return, large final FIN/result,
  256 KiB/q32 echo truncation, and writer credit starvation.
- P4 independent full-duplex/reset/abrupt/cancellation/deadline tests: NOT YET
  RUN (code paths exist). P5 real Engine.IO/inner-TLS: NOT IMPLEMENTED/NOT
  RUN. P6 full negative matrix: NOT RUN beyond fail-closed. No production
  wire/integration.

## CI

R27 CI `50487772770` was success. This R28 commit triggers a new run; its
result is recorded when concluded. No R28 product build/test is claimed beyond
the PoC matrices above.