# R41.5 Isolation (one connection paused, others continue)

Result: **PASS** — 8/8 reps.
Setup: 4 parallel connections through one front/server; conn0 paused after 2MiB for 2s; others full 64MiB.

| Rep | conn0 ok (after resume) | others ok | all ok | server alive | FD front after |
|-----|------------------------|-----------|--------|--------------|----------------|
| 1 | True | True | True | True | 7 |
| 2 | True | True | True | True | 7 |
| 3 | True | True | True | True | 7 |
| 4 | True | True | True | True | 7 |
| 5 | True | True | True | True | 7 |
| 6 | True | True | True | True | 7 |
| 7 | True | True | True | True | 7 |
| 8 | True | True | True | True | 7 |

## Finding
- Pausing one target-side connection did NOT block others: other connections completed full 64MiB.
- conn0 resumed and completed full transfer (conn0_ok_after_resume=True).
- Server alive; front FD returned to baseline (7).
- Per-connection isolation (no shared TCP/stream between CONNECTs) confirmed at this level.

Note: Long Polling variant not yet run (same fixture would apply to the reqwest pool path).