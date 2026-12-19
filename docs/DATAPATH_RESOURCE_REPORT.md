# Datapath resource report — QA maxima, P3 inject stats, P4 staged memory (2026-12-19)

Status: measurement report. Debug builds and loopback unless noted.
`NOT_EXPOSED` means the process/server does not expose the counter; blank PSS
means this proc did not report it. No leak conclusion is drawn from RSS alone.

## Method / limits

- QA resources sampler every 0.5 s during matrices records client/server
  RSS/FD maxima (not staged).
- P4 staged script (`client/qa_memory_staged.sh`, fixed stage name in
  `97f36b7`): debug unified server + sstp-client, loopback, par8 10 MiB
  batches, 5 repeat rounds; samples RSS/PSS/FD/threads/socket-FD count at the
  stages below. Logical tasks/permits/queue usage are not exposed; socket FD
  count is a proxy, not a logical connection count.
- Artifacts: `/tmp/opencode/p4.Ho7ihz/` (`stages.tsv`, `batches.txt`, logs);
  script is committed. `/tmp` is a 3.9 G tmpfs; use `/tmp/opencode` (large fs)
  for large QA artifacts. A `KEEP=1` 6-rep run once filled `/tmp` and caused a
  harness `OSError`/missing-result artifact (not a product failure).

## QA maxima during load (not staged)

| Run / config | Max client RSS / FD | Max server RSS / FD | Notes |
|---|---:|---:|---|
| 2 reps × 2 fronts, 10 MiB par16, 5000, stats server | 19,204 KB / 29 | 66,108 KB / 28 | all but one cell PASS; one missing-result flake |
| 6 reps × 2 fronts, 10 MiB par16, 5000, old server | 20,956 KB / 29 | 75,560 KB / 28 | 190 PASS / 2 outer-harness-timeout missing |
| Prior full 846-run (recorded earlier) | ≤24.3 MB / 44 | ~197–202 MB / 118–139 | old server; cumulative load |

These maxima include active flows/connections and allocator high-water; they
are not leak evidence.

## P3 S1 inject stats (2 reps, 10 MiB par16, 5000)

Final snapshot: IPv4 attempts 595,051; success 580,739; Full 14,312; Closed 0;
malformed_drop 0; stack_sink_error 0; queue_high_water 64 (capacity). Full =
pre-stack IPv4 enqueue drops (~2.4%), not TCP stream corruption; completed
cells passed SHA256/size and echo staged-event checks; the one missing cell
had no result. See `docs/u3/P3S1_INJECT_STATS_20261219.md` (unified branch).

## P4 staged server memory (debug, par8 10 MiB, 5 repeat rounds)

| Stage | RSS KB | PSS KB | FD | Threads | Socket FDs | Logical tasks | Permits | Queue usage |
|---|---:|---:|---:|---:|---:|---|---|---|
| server_start_no_session | 25,380 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| session_established | 25,380 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| transfer_during | 30,916 |  | 19 | 7 | 13 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| transfer_just_completed | 35,092 |  | 18 | 7 | 12 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| idle_plus30 | 27,896 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| idle_plus60 | 27,896 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| idle_plus180 | 27,896 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeated_load_round1_completed | 36,304 |  | 18 | 7 | 12 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeated_load_round5_completed | 54,688 |  | 25 | 7 | 19 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeated_load_completed | 54,688 |  | 25 | 7 | 19 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeat_idle_plus30 | 41,032 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeat_idle_plus60 | 41,032 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |
| repeat_idle_plus180 | 46,456 |  | 11 | 7 | 5 | NOT_EXPOSED | NOT_EXPOSED | NOT_EXPOSED |

All six batches (`during_transfer`, `repeat1`–`repeat5`) reported
`bad_integrity=0`.

Interpretation:

- Baseline: 25,380 KB / 11 FD / 7 threads / 5 socket FDs.
- One par8 10 MiB batch: RSS rises to 30,916 during and 35,092 just after;
  FD/sockets rise to 19/13 then return to 11/5 by idle +30.
- Initial idle +30/+60/+180: 27,896 KB / 11 / 7 / 5 — near baseline (~2.5 MB
  above start), indicating the one-batch RSS high-water is released/retained
  only slightly.
- Repeated load: round1 36,304; round5/completed 54,688 KB / 25 FD / 19
  sockets; post-repeat idle +30/+60 41,032 / 11 / 5 / 5, and +180 46,456 /
  11 / 7 / 5. FD/sockets return to baseline after idle; threads stay 7.
- RSS high-water increases with repeated load and remains elevated (41–46.5 MB)
  after idle versus 25.4 MB baseline, with a +180 bump over +30/+60. PSS and
  logical counters are not exposed, so allocator high-water/retention versus
  continuous growth is **not separable from RSS alone**; this run does not
  establish a leak. The retained RSS could be allocator/arena high-water; the
  +180 bump and lack of a PSS/allocation series need follow-up (PSS/allocator
  metrics, longer/higher-repeat run, or a build exposing allocation high-water).
  All batches integrity-pass, so the growth is not correlated with corruption
  in this run.
- This is not a production memory qualification: debug build, one session/client,
  loopback, 5 repeat rounds, no WSTP memory measurement (gap).

## NOT_EXPOSED / gaps

- Logical tasks, permits, and queue usage: not exposed (no metrics endpoint/log).
- PSS: not reported by this proc (blank).
- WSTP/engine_server memory: not measured (gap).
- Long-duration/leak qualification: not claimed; need PSS/allocator data and a
  longer soak (a new 24 h soak requires separate approval per P9).
## P4 extension — 10 repeats, new fields, NOT_EXPOSED policy (2026-12-19)

- `client/qa_memory_staged.sh` now records an 18-column `stages.tsv`:
  `rss_kb, pss_kb, private_dirty_kb, anonymous_kb` (smaps_rollup),
  `fd_count, threads, socket_fds, time_wait` (server-owned via `ss`),
  `log_kb` (server log size), and
  `active_sessions, tcp_conns, udp_flows, pending_queue, permits,
  netstack_logical, logical_tasks, queue_usage`.
- Sampling rule: unavailable measurements are `NOT_EXPOSED`, never 0.
  `VmPSS` is absent on this host/kernel (`/proc/pid/status` has VmRSS/Threads
  but no VmPSS), so `pss_kb` is NOT_EXPOSED here; the server does not expose
  logical counters, so they remain NOT_EXPOSED. `time_wait`/`log_kb` are OS/log
  observations: server-owned TIME-WAIT is 0 because external OS sockets are
  owned by the client (the server's NAT is in-process), and log_kb is the
  server log size (diagnostic; no payloads).
- Stages: `server_start_no_session`, `session_established` (connect),
  `transfer_during`/`transfer_just_completed` (load), `idle_plus30/60/180`
  (exit+idle), `repeated_load_round1/roundN/completed`,
  `repeat_idle_plus30/60/180`.
- Run: 10 identical-load rounds (SIZE=10 MiB, PAR=8) with per-batch integrity
  checks and per-batch collection of large outputs. The 10-repeat result table
  is appended when the run completes (measurement in flight at the time of
  this method note).
- Comparison: the prior 846-connection load and the 197–202 MB vs 54 MB
  figures are different load conditions, not a direct resolution; this staged
  run is a separate memory/recovery measurement, not a replacement for that
  comparison.
- No leak conclusion from RSS alone; PSS/allocator high-water and logical
  counters are NOT_EXPOSED, so retention versus continuous growth is not
  separable in this run. The earlier 5-round data and this 10-round data are
  distinct runs; both are debug/loopback, one client.
