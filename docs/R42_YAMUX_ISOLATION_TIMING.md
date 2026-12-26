# R42 Yamux isolation — timing correlation note (2026-12-26)

## Scope
Investigation of `docs/results/R42/yamux/iso7_*`, `iso9_*`, `iso10_*` per review 8088238748.
No product code change. Cause layer not pinpointed; status remains FAIL/BLOCKED.

## Wall-clock correlation (per-connection, relative to each run_start, seconds)

| run | conn0 | conn1 | conn2 | conn3 |
|---|---|---|---|---|
| iso7 (polling+yamux) | stalled (sender_end none) | 4.093s / match True | 4.249s / match True | stalled (sender_end none) |
| iso9 (polling+yamux) | stalled | stalled | 4.040s / match True | 4.229s / match True |
| iso10 (ws+yamux) | stalled | 0.525s / match True | stalled | stalled |

All four connections in each run start within ~5 ms of each other (wall_us spread
1798265069094558..1798265069104559 for iso7). Therefore the nominal "kill conn0 at 2s"
schedule is consistent with the coordinator wall clock; however, the victim set is
non-deterministic and includes connections that, in iso10, completed in <1s, i.e. the
kill cannot be the sole trigger of their failure (they should have finished before 2s).
This weakens a simple "kill at 2s stalls in-flight streams" causal claim and points to
shared-state/teardown interaction rather than per-stream backpressure alone.

## Conclusion
- Phenomenon reproduced in evidence (iso7/9/10): at least one in-flight CONNECT stalls
  or resets when another is killed; victim varies.
- Cause layer (front yamux teardown vs server relay-yamux vs yamux connection state)
  is NOT pinpointed by timing alone. No minimal product fix applied.
- Status remains FAIL/BLOCKED. R43 large-scale repetition stays postponed until a
  controlled small-scale fixture isolates the layer and a regression test exists.
- No external targets tested; no host/network/sysctl changes made.
PY