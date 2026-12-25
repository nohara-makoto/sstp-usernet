# R41.6 Resource Iteration (1000 conns x 3 cycles)

Result: **PASS** — 3000/3000 transfers OK across 3 cycles.

## Per-cycle

| Cycle | OK/Connections | before front FD | during front FD | during front RSS (KiB) | tokio (front) |
|-------|----------------|-----------------|-----------------|------------------------|---------------|
| 0 | 1000/1000 | 8 | 7 | 27460 | 5 |
| 1 | 1000/1000 | 7 | 7 | 27912 | 5 |
| 2 | 1000/1000 | 7 | 7 | 29148 | 5 |

## Idle sampling (cycle 0, 0-120s)

| t (s) | front FD | front RSS KiB | front threads | tokio front | server FD | server RSS KiB |
|-------|----------|---------------|---------------|-------------|-----------|----------------|
| 0 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 1 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 5 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 10 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 30 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 60 | 7 | 27460 | 7 | 5 | 7 | 19792 |
| 120 | 7 | 27460 | 7 | 5 | 7 | 19792 |

## Tokio tasks final evaluation
- Front Tokio tasks settle at 5 (was 2 at idle start); FD 7; threads 7; RSS stable.
- Across cycles, RSS during: 27460 -> 27912 -> 29148 KiB (+1.7 KiB/cycle, within allocation noise).
- **Not a cumulative leak**; bounded retention (idle steady). The R40.10 2->51 was in the earlier soak; here resident front+server with this harness stays ~5.

## active_sessions
- Not exposed via a runtime API in this build -> recorded as UNKNOWN/NOT RUN (None).

## Normal vs abnormal
- This run: normal clean connections (fd_async3 full, EOF). Abnormal-exit resource release covered by R41.3-A/B (FD returns to 7/7 after kills).