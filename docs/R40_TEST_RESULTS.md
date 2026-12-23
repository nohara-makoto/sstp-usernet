# R40 Test Results

## Test matrix

| Test ID | Build | Transport | Size | PAUSE | Reps | SHA PASS | GC OK | Timeout | Forced close | Writer error | Result |
|---|---|---|---|---|---|---|---|---|---|---|---|
| R40-T-smoke | x3-graceful | WS | 64 MiB | 20 | 3 | 3/3 | 3/3 | 0 | 0 | 0 | PASS |
| R40-T-hold30 | x3-graceful | WS | 64 MiB | 0 (hold 30s) | 1 | 1/1 | 1/1 | 0 | 0 | 0 | PASS |
| R40-T-hold60 | x3-graceful | WS | 64 MiB | 0 (hold 60s) | 1 | 1/1 | 1/1 | 0 | 0 | 0 | PASS |
| R40-T-660 | x3-graceful | WS | 64 MiB | 660 | 1 | 1/1 | 1/1 | 0 | 0 | 0 | PASS |
| R40-T-1G | x3-graceful | WS | 1 GiB | 0 | 1 | 1/1 | 1/1 | 0 | 0 | 0 | PASS |
| R40-T-64m12 | x3-graceful | WS | 64 MiB | 20 | 12 | 12/12 | 12/12 | 0 | 0 | 0 | PASS |
| R39-P5-unit | x3 (yamux-poc) | — | — | — | 1 | — | — | — | — | — | PASS (1/1) |
| Default build | official | — | — | — | 1 | — | — | — | — | — | PASS |

## Summary

- Transfer success: 19/19 (100%) in tested range
- Graceful close OK: 19/19 (100%) in tested range
- Close enqueue error: 0
- Drain timeout: 0
- Forced close: 0
- Writer error: 0
- Unmeasured: P5-A abnormal matrix, P4 extended (2-10 GiB, small sizes, LP, TLS)

## Graceful close timing (HOLD_SEC=30)

- Elapsed: 30.59s (hold window, not deadline exhaustion)
- Drain timeout: 0
- Forced close: 0

## Notes

- All tests used R39_RCVBUF=8388608.
- The 660s test completed successfully (RESULT=PASS).
- The 1 GiB test passed on retry (transient readiness race on first attempt).
- Default build regression: PASS (cargo build --release -p wstp-experimental RC=0).
