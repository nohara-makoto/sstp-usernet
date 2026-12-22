# R39 P3 layer trace: Yamux tail truncation and EOF (2026-12-22)

Status: diagnosis only. No product fix applied. The previous close-drain
experiment was reverted and is deliberately not reapplied without a new,
bounded measurement.

## Instrumentation

`r39-layer-metrics` now emits per-session JSONL with the connection id scoped
into the relay tasks (`spawn_direction(..., metrics_conn)` in `relay.rs`,
`metrics_conn` in `yamux_poc.rs`). Counters: app read/written/flush/eof and
Yamux stream read/write/eof/shutdown/flush/error, plus driver/relay end
notes. Default builds do not compile the metrics module.

## First divergence (1MiB, session 6)

Server side (`srv-r39.jsonl`):
- Yamux stream read/write = 1048576 each.
- App read/write = 2097152 each (both directions).
- stream_eof/shutdown present, driver_stop_no_close.

Front side (`front-r39.jsonl`):
- Yamux stream read = 1043712 (4864 short), stream write = 1048576.
- App read/write = 2092288 each (same 4864 short).
- Client got 1043712, sha mismatch, EOF observed.

Conclusion: the server app and server-side Yamux stream are complete; the
first missing bytes appear at the front-side Yamux stream read. The loss is
between the server's stream write and the front's stream read (Yamux
connection/transport delivery or server teardown before final flush), not in
the server app and not in the server-side stream. The front-side stream EOF
arrived much later than the last data in some traces.

## Size matrix (current Y2 + metrics binary, YAMUX=1, bidir)

| Size | reps | PASS | CONDITIONAL | FAIL (data trunc.) | FAIL/COND (no EOF) | got/status |
| --- | --- | --- | --- | --- | --- | --- |
| 1MiB | 30 | 23 | 3 | 1 (4864) | 6 | 1043712 short |
| 24MiB | 3 | 0 | 1 | 1 (896) | 2 | 25164928 short |
| 20MiB | 10 | 7 | 2 | 0 | 3 | all got 20971520 |
| 64MiB | 10 | 5 | 2 | 3 (46464/58496/72320) | 2 | 67036544..67062400 short |

Data completeness and EOF are independent: 20MiB has no data loss but 3
sessions did not deliver EOF to the client within the rep window; 64MiB has
both data loss and no-EOF sessions.

## Hypothesis / next measurement

Likely server Yamux driver/transport teardown before the final stream bytes
are flushed (stream write complete, front read short). A bounded flush/close
at the driver after both directions complete is the candidate, but the
previous close-drain regressed at 20MiB. Do not reapply blindly; measure with
the 64MiB/20MiB matrices and revert on any EOF/CLOSE regression.

No fixed sleeps, timeout extensions, or data discards were used to hide the
failures. The harness records per-rep PID/LISTEN/exit and target restarts.

## Commands

```
YAMUX=1 bash wstp/tests/p1_regressions_payload.sh <bin> 1048576 bidir --reps 30
YAMUX=1 bash wstp/tests/p1_regressions_payload.sh <bin> 25165824 bidir --reps 3
YAMUX=1 bash wstp/tests/p1_regressions_payload.sh <bin> 20971520 bidir --reps 10
YAMUX=1 bash wstp/tests/p1_regressions_payload.sh <bin> 67108864 bidir --reps 10
```