# P3 S1 — inject/NAT drop measurement and 5 s vs 15 s focused results (2026-12-19)

Scope: root per-session `Usernet` inject path (`/tmp/opencode/unified/src/
usernet.rs`, commit `0becb1e`) and the QA harness records. This is measurement
evidence, not a product behavior change. No auth/limit weakening.

## Instrumentation

`InjectStats` counts, per VPN session/session NAT: IPv4 and ICMP enqueue
attempts/success/Full/Closed, malformed-packet drops in the stack pump, stack
sink errors, and the observed inject-queue high-water mark. With
`SSTP_USERNET_INJECT_STATS=1` the stack-inject task logs the snapshot every
10 s and `Usernet::shutdown` logs the final snapshot; the server default log
filter is `warn`, so `RUST_LOG=info` is required to see them. Counters are
aggregate, contain no packet contents, and never block the data path.

## Snapshot — 2 reps × 2 fronts, 10 MiB, par16, CONNECT_TIMEOUT_MS=5000

Final/periodic snapshot (one client session; IPv4):

```
ipv4_attempts   595051
ipv4_success   580739
ipv4_full       14312
ipv4_closed          0
icmp_attempts/success/full/closed: 0/0/0/0
malformed_drop       0
stack_sink_error     0
queue_high_water     64   (capacity)
```

Interpretation:

- `ipv4_full` is the number of externally destined IPv4 packets that found the
  64-packet inject queue full and were dropped **before the stack**. It is
  ~2.4% of attempts in this heavy par16 run. `queue_high_water` reached the
  full capacity 64.
- `malformed_drop` and `stack_sink_error` are 0, so these are not malformed
  packets or a broken stack sink; they are enqueue-full drops.
- These are IPv4 enqueue drops, not TCP stream corruption: there are no
  per-flow/stream counters exposed (NOT_EXPOSED), so the correlation is
  aggregate plus per-cell integrity. All 63 completed cells passed the
  per-connection SHA256/size and echo staged-event checks; no completed cell
  showed integrity mismatch or partial body. TCP senders would retransmit
  dropped packets; UDP would show loss (not distinguished by these counters).
- The one non-PASS cell was `MISSING_RESULT` (http 10 MiB par16 i=11 rep=1,
  no TSV, no curl error), not an integrity/timeout failure; it has no result
  to attribute to drops. A focused http-only 16/16 rerun at both 5000 and
  15000 passed, supporting a harness/transient missing-result flake for that
  cell rather than a reproducible data-path failure.
- Per-cell attribution is not possible with a single aggregate per-session
  snapshot. Recommended follow-up: timestamped/rate-limited per-drop or
  per-cell counters (not unbounded logging) to correlate drops with specific
  cells; keep fail-closed behavior and no unbounded queues.

## 5 s vs 15 s focused results

- 6 reps × 2 fronts, 10 MiB par16, 5000, old server: **190 PASS / 2
  MISSING_RESULT**; the two missing were the outer `timeout 1100` killing
  in-flight cells (harness artifact), not `rc97`/timeouts. All 190 had early
  `time_connect` (~0.0004 s) and early `time_start` (~0.05–0.1 s) with long
  totals (~33–48 s).
- 2 reps × 2 fronts, 10 MiB par16, 5000, stats server: **63 PASS / 1
  MISSING_RESULT** (http i=11 rep1, no TSV/curl error); http-only 16/16 at
  both 5000 and 15000.
- 15000 2-rep run (same matrix, CURL_MAX_TIME=120) was launched for direct
  comparison; result recorded below when complete. The 15 s run is diagnostic
  only; the standard 5 s remains the official baseline.
- Conclusion so far: the 5 s client connect timeout did not bind in the
  focused 190-/64-cell screens (no 5.004 s `rc97` 0 B cluster), and the prior
  16/846 rc97 cluster was not reproduced. The 15 s extension is not treated
  as a root fix; if the 15000 rerun differs, the per-cell TSV/timings and the
  missing-result class will determine whether it is a 5 s connect-limit
  artifact, a harness flake, or a separate load effect.

## Operational note

`/tmp` is a 3.9 G tmpfs. A `KEEP=1` 6-rep run kept ~3.3 G of
payloads/outputs and filled `/tmp`, causing an echo `OSError`/missing-result
artifact (not a product failure). Temp dirs were cleaned; future large runs
should avoid `KEEP=1` or use a larger/scratch filesystem and collect only
logs/TSVs.

## Remaining gaps

- engine_server queue-full `TransportError` count under load (W4) and a root
  UDP generation/cleanup test under queue-full/drop (W6 gap) are not yet
  measured/added.
- Per-cell/per-flow inject correlation (recommended follow-up above).