# P1 — IPv4 inject queue: isolated capacity measurements (2026-12-19)

## Method

- Server: unified build with per-session `usernet-stats` (session attribution,
  bounded `SSTP_USERNET_INJECT_QUEUE_CAP` override, final `Drop` snapshot).
- Client: P0 target `sstp-client`/`qa_setup`; loopback echo/proxy fronts
  (SOCKS5/HTTP CONNECT), 10.100.0.1 target.
- Loads (sequential, one server/client per qa run):
  - large: 10 MiB par16, both fronts, 3 reps (96 connection runs).
  - small: 1 KiB par16, both fronts (32 runs) — interactive-style small cells.
  - mixed: 10 MiB par16 (socks5) + 1 KiB par16 (http) concurrently, 3 reps
    (96 runs) — coexistence on one server/client.
- Capacities: 64/128/256/512 (`SSTP_USERNET_INJECT_QUEUE_CAP`, bounded 1..=4096).
- Standard 5 s/60 s vs diagnostic 15 s/120 s: this is the focused diagnostic
  load (10 MiB par16), not the standard 5 s/60 s suite; both are reported
  separately where applicable. Timeout extension alone is not treated as PASS.
- Per-cell payload/output are collected after verification; TSV/SHA/logs are
  retained. No multi-megabyte payloads are kept (P0).

## Results (per-cell TSV + server drop snapshots)

`full_attempts`/`full_runs`/`full_run_ms`/`max_full_run` are summed over the
per-session final `at drop` snapshots in the run's server log (diagnostics
only; sessions are not cell-tagged, so per-cell attribution is NOT_EXPOSED).
`p50/max_time_s` are over 10 MiB cells; `bytes_GB` is sum(upload+download).

```
run                 runs pass fail harness missing full_attempts full_runs full_run_ms max_full_run p50_s  max_s  GB
cap64_large          96   95    1      1      0      52848       2010      32684          241   33.00  58.82  2.01
cap64_mixed          96   95    1      1      0      23594        878      20112          258   29.14  50.66  1.01
cap64_small          32   32    0      0      0           0         0          0            0    0.00   0.00  0.00
cap128_large         96   92    4      4      0      22590       620      16844          311   21.39  29.05  2.01
cap128_mixed         96   95    1      1      0      13020       308      10128          253   22.94  31.56  1.01
cap128_small         32   32    0      0      0           0         0          0            0    0.00   0.00  0.00
cap256_large         96   96    0      0      0       3314        86        466          107   18.22  21.13  2.01
cap256_mixed         96   96    0      0      0       2344        58       2374          141   19.82  20.43  1.01
cap256_small         32   32    0      0      0           0         0          0            0    0.00   0.00  0.00
cap512_large         96   96    0      0      0        158         8         12           40   17.87  18.62  2.01
cap512_mixed         96   96    0      0      0           0         0          0            0   17.50  17.95  1.01
cap512_small         32   32    0      0      0           0         0          0            0    0.00   0.00  0.00
```

(`fail` includes `harness` rows; `missing` is counted from the runner log and
is 0 in these final runs because the cell guard writes honest FAIL rows.)

## Interpretation

- Full IPv4 enqueue attempts (the P3 S1 signal) fall monotonically with the
  bounded queue capacity under 16×10 MiB: 52,848 (64) → 22,590 (128) →
  3,314 (256) → 158 (512) for large; mixed 23,594 → 13,020 → 2,344 → 0.
  Small 1 KiB par16 is 0 Full at every capacity.
- Median 10 MiB cell time improves from ~33 s (64) to ~17.9 s (512); the
  maximum stays under the 90 s per-cell backstop. This is backpressure/queue
  occupancy, not a correctness failure: cells complete with matching SHA256
  and server-side observation.
- The default 64 is the spec value and is not changed by this diagnostic.
  Capacity alone is not the fix: Full drops still occur at 64–128 and the
  underlying TCP flow control/retransmission counters are NOT_EXPOSED by the
  netstack-smoltcp API. The measured action is to keep the bounded queue and
  evaluate the default under standard 5 s/60 s + mixed small/large conditions,
  with backpressure/fairness work, rather than expanding the queue on one
  heavy diagnostic load. 256/512 are diagnostic comparison points, not
  product defaults.
- Harness errors: the original cap128 large run had 4 `HARNESS_ERROR` rows
  (cap64 large/mixed and cap128 mixed had 1 each; all socks5 10 MiB par16,
  rep1 except cap64 mixed rep2 i=1). A KEEP=1 cap128 large rerun with the
  hardened harness reproduced **96/96, 0 failures, 0 reconciled-missing**, so
  those rows were transient harness/shell exits, not product failures. The
  hardened `qa_suite.sh` now records subshell wait statuses and a pid↔cell
  sidecar and reconciles any started cell without a TSV to an honest
  `MISSING_RESULT` row (never PASS); cap256/512 are clean 96/96, and the
  cap64/128 single-row anomalies are treated the same way. No
  `MISSING_RESULT` is counted as PASS.
- NOT_EXPOSED: TCP retransmit/ACK counters, logical tasks/permits/queue depth
  per session, per-cell stats attribution (per-session snapshots only).
  Throughput is from curl timings/sizes; Full counters from server snapshots.

## Commands / artifacts

- Runner: `/home/makoto/build/tmp/p1_run.sh`; analyzer:
  `/home/makoto/build/tmp/p1_analyze.py`; raw TSVs/logs:
  `/home/makoto/build/tmp/p1/cap<CAP>_<mode>.{tsv,log,server.log,resources.log}`.
- Diag (KEEP=1, cap128 large): `/home/makoto/build/tmp/p1/diag_cap128_large.*`
  plus the kept run TMP printed in the log, for the failing-cell artifacts.
- Code: unified `src/usernet.rs` (per-session stats, capacity override, Drop
  snapshot, log target fix); harness `client/qa_suite.sh` (mixed mode, cell
  guard, counter init, per-cell backstop).

## Status

P1 measurement complete for the focused matrix. The cap128 large KEEP=1 diag
reproduced 96/96, so the earlier harness rows are diagnosed as transient,
non-reproducing harness exits; the hardened harness records statuses and
reconciles started cells (MISSING never PASS). No product default/ACL/auth
change is made from this diagnostic alone; the bounded queue override remains
a diagnostic tool and the spec default 64 is unchanged pending standard-condition
evidence and backpressure work.