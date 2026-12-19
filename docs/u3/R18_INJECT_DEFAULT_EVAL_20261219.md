# R18 — inject queue default evaluation (256/512), 2026-12-19

## Method

- Binaries: R19 manifest (`/home/makoto/build/r19/target/debug/*`),
  SHA256 in `docs/R19_P6_BINARY_MANIFEST_20261219.md` (U-CLIENT).
- Mixed (large16 + small1 interactive), both fronts, 3 reps: 10 MiB par16 +
  1 KiB par1 concurrent; per-cell TSV, resources, server drop snapshots.
- Staged PSS/TIME-WAIT: `qa_memory_staged.sh` with the R15 (smaps_rollup Pss)
  / R16 (TIME-WAIT distinctions) sampler, caps 256/512, REPEATS=2, 10 MiB
  par8 batches; integrity per batch.
- Default queue override: `SSTP_USERNET_INJECT_QUEUE_CAP` (bounded 1..=4096);
  product default remains 64 until this evaluation concludes.

## Results

Mixed large16+small1 (51 runs/cap, 51/51 PASS, 0 harness/missing):
- cap256: large p50 20.27 s / max 22.03 s; small (n=3) p50/p95/p99/max
  0.057/0.057/0.057/0.057 s; Full 1171 / 433681 attempts = 0.27%;
  max client RSS 17.2 MB, server 54.9 MB.
- cap512: large p50 16.80 s / max 17.49 s; small (n=3)
  0.066/0.110/0.110/0.110 s; Full 0 / 431761 = 0%;
  max client RSS 17.9 MB, server 56.3 MB.
- Caveat: only 3 small interactive samples (small_par=1 × 3 reps), so p95/p99
  are not statistically meaningful; R22 must add adequate samples.

Staged memory (PSS now populated via smaps_rollup; RSS/PSS kB):
- cap256: start 24,032 / 21,893; load 35,224 / 33,205; repeated load
  44,160 / 42,022; repeat idle +30/60/180 34,696 / 32,558.
- cap512: start 24,252 / 22,069; load 31,168 / 29,309; repeated load
  44,932 / 42,749; repeat idle +30/60/180 39,984 / 37,801 (and
  repeat_idle_plus180 43,856 / 41,673).
- TIME-WAIT (R16 columns): os_tw_host decays 150→2 (256) / 6→4 (512) at
  idle; os_tw_test_ports 1→0; tw_pid_matched 0 (informational only; PID
  mismatch is not proof of zero); smoltcp_tw NOT_EXPOSED (no API);
  socket_fds/threads stable (11/7 → 24/7 → 11/7).
- Batch integrity 0 mismatches in all stages.

## Interpretation / recommendation

- 512 removes Full under this mixed load and improves large-transfer p50
  (~16.8 vs 20.3 s), but leaves ~+9 MB higher residual RSS/PSS at repeat
  idle (+43.9/41.7 vs 34.7/32.6 MB).
- 256 has 0.27% Full and lower residual memory; the limited interactive
  samples showed no visible latency blow-up, but n=3 is insufficient.
- Recommendation: **256 as the default first candidate, 512 as the high-load
  candidate**; do not adopt 4096. Finalize only after standard 5 s/60 s and
  R22 (adequate interactive samples, SSTP/WSTP, SOCKS5/HTTP, queue
  64/256/512, idle vs loaded, fairness/starvation, bufferbloat) and after
  confirming the root cause is not solely capacity (Full/backpressure/flow
  control; TCP retransmit counters NOT_EXPOSED; queue dwell not directly
  exposed; control-frame impact not isolated). Simple capacity expansion is
  not treated as root-cause resolution.

## R15/R16 comparison evidence

- PSS is now read from `smaps_rollup` `Pss` in the same read as
  Private_Dirty/Anonymous (populated above; the preserved 10-repeat run used
  the old VmPSS path and is NOT_EXPOSED).
- TIME-WAIT is split into OS host-wide, test address/port, PID-matched
  (informational, not proof), and smoltcp-internal (NOT_EXPOSED); process FDs
  remain socket_fds. The preserved run's old PID-based `time_wait=0` is not
  used as proof.

## Gaps / next

- Adequate interactive samples and SSTP/WSTP × SOCKS5/HTTP × queue 64/256/512
  (R22); multi-session memory (not measured; one client/session in the
  harness); TCP retransmit/progress stalls (NOT_EXPOSED); queue dwell/control
  frame impact not directly exposed; WSTP uses a separate NAT path (not this
  IPv4 inject queue).
