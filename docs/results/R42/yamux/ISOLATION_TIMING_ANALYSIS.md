# R42 Yamux isolation: timing organization from existing logs (iso7/9/10)

Purpose: organize the existing iso7/9/10 per-connection logs as requested by
dot-review 8088238748 (report 8088227362): test start, the actual target
connection interruption, the other connections' progress/end, and the
same-time correspondence. This is an analysis of existing records; it does
not claim a new controlled run and does not narrow the root-cause layer.

## Data sources

- Per-connection JSONL: `docs/results/R42/yamux/iso7_0..3.json`,
  `iso9_0..3.json`, `iso10_0..3.json` (events: run_start, connect_start,
  connect_ok, full_send_mib/full_recv_mib ticks, sender/receiver start/end,
  full_write_eof/full_eof, loop_max_gap/loop_tick).
- Orchestrator result: `iso7.log` (the iso9/iso10 logs are not present in
  this directory; the per-connection JSONL is used).
- All runs: 4 parallel connections, 64MiB (67108864 bytes), polling+yamux
  (iso7/iso9) or ws+yamux (iso10), target `closing_echo` (29200), nominal
  kill of conn0 at 2.0s, waits of 90-200s depending on the run.
- Timestamps are the harness monotonic clock (`mono`) from each connection's
  JSONL; they share the process start basis used by the runner.

## Per-connection summary (existing logs)

| run / transport | conn | start mono | connect_ok mono | last mono | sent/recv MiB | terminal / eof | result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| iso7 polling+yamux | 0 | 0.127 | 0.134 | 1.844 | 27/21 | none | killed at nominal 2.0s |
| iso7 polling+yamux | 1 | 0.119 | 0.124 | 4.757 | 64/64 | full_write_eof 4.756, full_eof 4.757 | completed |
| iso7 polling+yamux | 2 | 0.127 | 0.138 | 4.927 | 64/64 | full_write_eof 4.926, full_eof 4.927 | completed |
| iso7 polling+yamux | 3 | 0.120 | 0.125 | 204.901 | 30/26 | none | timeout / incomplete |
| iso9 polling+yamux | 0 | 0.115 | 0.121 | 1.879 | 28/23 | none | killed at nominal 2.0s |
| iso9 polling+yamux | 1 | 0.114 | 0.121 | 91.868 | 24/19 | none | timeout / incomplete |
| iso9 polling+yamux | 2 | 0.113 | 0.120 | 4.536 | 64/64 | full_write_eof 4.535, full_eof 4.536 | completed |
| iso9 polling+yamux | 3 | 0.111 | 0.115 | 4.746 | 64/64 | full_write_eof 4.745, full_eof 4.746 | completed |
| iso10 ws+yamux | 0 | 0.116 | 0.214 | 0.278 | 12/3 | none | failed early |
| iso10 ws+yamux | 1 | 0.115 | 0.214 | 0.719 | 64/64 | full_write_eof 0.718, full_eof 0.719 | completed |
| iso10 ws+yamux | 2 | 0.114 | 0.217 | 0.354 | 18/7 | none | failed early |
| iso10 ws+yamux | 3 | 0.112 | 0.214 | 0.459 | 31/22 | none | failed early |

`iso7.log` result line: conn0 27/21 eof=false; conn1 64/64 eof=true;
conn2 64/64 eof=true; conn3 timeout.

## Same-time correspondence and interpretation

- iso7/9: the target connection (conn0) stops at about 1.84-1.88s, consistent
  with the nominal 2.0s kill. The other connections are still transferring
  after that; conn1/2 complete at 4.54-4.93s, while one victim (iso7 conn3,
  iso9 conn1) remains at 30/26 and 24/19 until the wait's last sample
  (204.901s / 91.868s) without a terminal event. The pattern is a
  cross-connection stall/latency after one teardown, with the victim varying
  between runs.
- The logs alone do not distinguish a permanent block from a slow recovery
  past the wait timeout. `BASELINE.md` records an isolation re-test with a
  150s wait in which conn0 was killed at 2s (28/22 MiB) and conn1/2/3 all
  completed 64/64 within 150s; an earlier 90s run appeared to time out but
  completed later. That makes a permanent block unproven and points to a
  teardown/backpressure latency (possible yamux head-of-line or shared-relay
  effect) that needs a controlled measurement, not a permanent-block claim.
- iso10: every connection's last sample is at or before 0.719s, before the
  nominal 2.0s kill. conn1 completed 64/64; conn0/2/3 stopped early
  (12/3, 18/7, 31/22). The nominal kill never applied in this run, so the
  early failures cannot be attributed to the kill; this run is invalid for
  the isolation-causality question. The reviewer's observation (client-local
  time within ~0.72s) matches the per-connection JSONL.
- The root-cause layer is still not narrowed: front yamux client teardown,
  server relay-yamux stream/connection teardown, or yamux connection state.
  The victim varies and the 150s re-test recovered, so the next step is a
  controlled per-case fixture, not a code change.

## Controlled fixture plan (not run in this round)

The old runner and payloads under `/tmp/scratchpad/r42_lp/yamux` and
`/tmp/scratchpad/r41_parallel_payloads` are absent in this workspace; the
repo retains the per-connection JSONL and the baseline summary. Reconstructing
the runner is a separate setup, so the controlled fixture has not been run
here. When run, minimal and comparable cases:

1. 2 connections first (minimal isolation): 64MiB each, same chain
   (fd_async3 -> socks5 front `--transport polling --yamux` -> serve
   `--mode relay-yamux --transport polling` -> closing_echo), kill the target
   after `connect_ok` and after at least 1MiB has been transferred, using a
   measured per-connection timestamp rather than a nominal 2s; deadline 20s;
   verify the survivor's SHA-256, full EOF, and deadline completion. One case
   at a time, no external targets.
2. If the 2-connection case reproduces a survivor stall, the trigger is a
   single teardown (not a 4-connection interaction); then test the layer with
   a front-only vs server-only teardown observation if the harness supports
   it. If it does not reproduce, repeat with 4 connections and the same
   measured-kill protocol before concluding a 4-connection interaction.
3. Record per-connection start/kill/last/terminal mono, sent/recv MiB, SHA,
   EOF, and the orchestrator kill timestamp in the same JSONL/result format
   as the existing runs, so the new data is directly comparable.

No product code change or fix is claimed by this document. The defect remains
FAIL/BLOCKED with the latency caveat; permanent blocking is not established.