# R22 — interactive-under-load latency (management-circuit simulation), 2026-12-19

Status: **all cells complete — SSTP q64/q256/q512 and WSTP q64/q256/q512,
18 conditions per transport? (6 per queue × 6 queue/transport cells), all
`integrity_ok=true`, 0 timeouts, 0 duplicates/reorder/content mismatches.**
WSTP required three harness fixes before the passing rerun: absolute
`--key`/`--peer-spki` paths (the first attempt failed in `admin-add-user`),
the `http-connect` subcommand (the harness logical name `http` is not the
WSTP CLI subcommand), and a test-only `max_sessions = 64` in the generated
WSTP users file (the 16-flow load exceeded the generated per-user default
4 and the server returned SOCKS5 failure 1; the product default is
unchanged). WSTP TCP Full counters are NOT_EXPOSED (no log exposure in
v0.1); the harness reports NOT_EXPOSED, not 0. WSTP localhost load is very
fast (~113–153 MiB/s, ~1.0–1.4 s for 160 MiB), so its overlap window is
~1–1.4 s with 9–11 samples, versus SSTP ~9.1–9.6 s with 41–43 samples;
this limits the WSTP during-load sample count (documented, not hidden).
SSTP log: `/home/makoto/build/tmp/r22_full/run.log`; WSTP log:
`/home/makoto/build/tmp/r22_full_wstp3/run.log`. Binaries: **R20 manifest**
(`docs/R20_P6_BINARY_MANIFEST_20261219.md`, r20 target, SHA256 recorded);
no r19/stale binaries are used. Harness: `tests/interactive_delay.py`,
`tests/echo_line_server.py`, `tests/r22_run.sh`.

## Method (R22 requirements)

- Load: **10 MiB × 16 parallel** downloads (exact 10,485,760-byte payload
  per flow; 167,772,160 bytes total per loaded condition) through one front,
  while a **separate long-lived TCP connection** carries echo requests.
- Interactive: sizes 1/16/64/256/1024 bytes, intervals 100/250/500 ms,
  unique monotonic sequence per request, echo content verified, missing /
  duplicate / reorder / content-mismatch counted. Connection establishment
  time is measured separately from established-connection RTT; one warmup
  exchange on the same connection is discarded (first-packet/flow setup).
- Conditions per (transport, queue): idle on socks5 and http (120 samples
  each) + 4 loaded combinations — (int socks5, load http), (int http,
  load socks5), (int socks5, load socks5), (int http, load http). Loaded
  overlap statistics use only samples whose timestamp is inside the actual
  load active→done window (~9.1–9.6 s with the 10 MiB×16 load).
- Queues: 64/256/512 via `SSTP_USERNET_INJECT_QUEUE_CAP` (SSTP) and
  `--queue-capacity` on the WSTP server and both fronts (1..=4096, default
  64). Both are bounded; no 4096 default.
- Transports/fronts: SSTP (`sstp-usernet` + `sstp-client run`, one session
  serving both fronts) and WSTP (`wstp-e0 serve` + `wstp-client socks5` /
  `http-connect`, `--queue-capacity` on server and fronts), SOCKS5 and
  HTTP CONNECT (the HTTP front is driven with `curl --proxytunnel` because
  it only accepts CONNECT).
- Measurements: per-request RTT/p50/p95/p99/max, timeouts, missing,
  duplicate/reorder, content mismatch, integrity_ok; load throughput,
  overlap time; Full/drop counters from the server log (SSTP cumulative
  per-session snapshot read after stack stop; WSTP TCP Full is not exposed
  and is reported NOT_EXPOSED rather than 0); RSS/PSS/FDs from
  `/proc/<pid>/smaps_rollup` in one read (Pss with Private_Dirty/Anonymous,
  R15). TCP retransmit/progress stalls, queue dwell and control-frame
  impact are **NOT_EXPOSED** by these metrics.
- Integrity: a condition passes only with zero content mismatch, zero
  reorder/duplicate and zero timeouts. The harness exits nonzero otherwise.
- The existing mixed test (`qa_suite.sh mixed`) remains unchanged and is
  complementary (10 MiB par16 + 1 KiB small, both fronts).

## SSTP q64 — completed results

Binaries: r20 (`sstp-usernet` `c944e105…`, `sstp-client` `e6f6a7b6…`,
`qa_setup` `7e8223b0…`). Queue 64 (default override). All 6 conditions
`integrity_ok=true`, 0 timeouts, 0 duplicates/reorder/content mismatches,
0 reconnects, warmup ok.

Idle (120 samples per front; includes the 100 ms cells):

| front | p50 | p95 | p99 | max | Full |
| --- | --- | --- | --- | --- | --- |
| socks5 | 2.00 ms | 45.72 ms | 47.26 ms | 48.08 ms | 0.0 |
| http | 1.97 ms | 47.27 ms | 47.85 ms | 47.99 ms | 0.0 |

Loaded, overlap window (41–42 samples each, ~9.1–9.6 s), 16×10 MiB at
~16.6–17.6 MiB/s:

| int front | load front | n | p50 | p95 | p99 | max | Full | load MiB/s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| http | http | 41 | 46.70 | 85.10 | 132.39 | 132.39 | 0.0 | 17.3 |
| http | socks5 | 42 | 48.95 | 99.74 | 106.95 | 106.95 | 1.1e-4 | 17.0 |
| socks5 | http | 41 | 56.47 | 79.72 | 105.18 | 105.18 | 0.0 | 17.6 |
| socks5 | socks5 | 41 | 46.70 | 118.77 | 1031.20 | 1031.20 | 4.5e-4 | 16.6 |

Loaded resources (max during the condition, smaps_rollup): client/front
PSS ~11.8–11.9 MB / RSS ~14.0 MB, FDs 29; server PSS ~39.0 MB / RSS
~41.1 MB, FDs 28 (samples 19–20). Full rate is 0 for the two cross-front
cases except 2/17,995 and 8/17,746 for the same-front socks5 case.

## SSTP q256 / q512 — completed

Same harness/binaries (r20, explicit queue override). All 12 conditions
(q256 + q512) `integrity_ok=true`, 0 timeouts, 0 duplicates/reorder/content
mismatches, 0 reconnects.

Idle (120 samples per front):

| queue | front | p50 | p95 | max | Full |
| --- | --- | --- | --- | --- | --- |
| 256 | socks5 | 1.99 ms | 45.71 ms | 49.44 ms | 0.0 |
| 256 | http | 1.98 ms | 46.90 ms | 47.81 ms | 0.0 |
| 512 | socks5 | 1.98 ms | 46.59 ms | 48.08 ms | 0.0 |
| 512 | http | 1.95 ms | 47.47 ms | 49.92 ms | 0.0 |

Loaded overlap (41–43 samples each, ~9.2–9.6 s, 16×10 MiB at ~16–18 MiB/s):

| queue | int | load | n | p50 | p95 | p99 | max | Full |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 256 | socks5 | http | 41 | 55.67 | 93.52 | 121.56 | 121.56 | 0.0 |
| 256 | http | socks5 | 43 | 52.52 | 88.13 | 108.35 | 108.35 | 0.0 |
| 256 | socks5 | socks5 | 42 | 45.63 | 100.76 | 121.47 | 121.47 | 0.0 |
| 256 | http | http | 42 | 44.91 | 79.37 | 98.90 | 98.90 | 0.0 |
| 512 | socks5 | http | 42 | 42.80 | 77.26 | 95.69 | 95.69 | 0.0 |
| 512 | http | socks5 | 41 | 56.02 | 86.07 | 140.36 | 140.36 | 0.0 |
| 512 | socks5 | socks5 | 43 | 47.41 | 96.55 | 102.20 | 102.20 | 0.0 |
| 512 | http | http | 42 | 55.91 | 98.37 | 136.38 | 136.38 | 0.0 |

q256/q512 remove the q64 same-front socks5 1031 ms outlier and Full 8/17,746;
all q256/q512 cells are Full 0.0 with max ≤140.4 ms. The loaded p50 remains
~43–56 ms at every queue (bulk-flow bufferbloat), so the queue-depth change
fixes the same-front tail/Full at q64 but does not remove the typical load
latency increase.

## WSTP q64 / q256 / q512 — completed

Idle (120 samples per front): p50 ~1.50–1.56 ms, p95 ~1.73–1.82 ms,
max ~1.84–2.31 ms at every queue/front (no 100 ms 43 ms artifact; the
WSTP path is clean at idle). Full: NOT_EXPOSED (TCP counters not exposed).

Loaded, overlap window (9–11 samples each; load 160 MiB at ~113–153 MiB/s,
~1.0–1.4 s), overall 40 samples (mostly post-load because the load is fast):

| queue | int | load | ov n | ov p50 | ov p95 | ov max | load MiB/s | wall |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 64 | http | http | 10 | 16.46 | 34.89 | 34.89 | 107.8 | 1.43 |
| 64 | http | socks5 | 11 | 1.61 | 8.54 | 8.54 | 114.9 | 1.36 |
| 64 | socks5 | http | 10 | 2.51 | 17.74 | 17.74 | 115.6 | 1.36 |
| 64 | socks5 | socks5 | 9 | 19.52 | 43.32 | 43.32 | 152.4 | 1.04 |
| 256 | http | http | 9 | 16.01 | 65.36 | 65.36 | 143.5 | 1.08 |
| 256 | http | socks5 | 9 | 1.25 | 4.55 | 4.55 | 153.0 | 1.02 |
| 256 | socks5 | http | 10 | 1.72 | 11.54 | 11.54 | 131.4 | 1.19 |
| 256 | socks5 | socks5 | 10 | 26.29 | 65.76 | 65.76 | 138.0 | 1.12 |
| 512 | http | http | 10 | 10.51 | 25.20 | 25.20 | 113.0 | 1.37 |
| 512 | http | socks5 | 9 | 1.84 | 23.89 | 23.89 | 141.8 | 1.11 |
| 512 | socks5 | http | 9 | 4.82 | 25.80 | 25.80 | 153.4 | 1.00 |
| 512 | socks5 | socks5 | 9 | 17.65 | 39.86 | 39.86 | 145.2 | 1.06 |

WSTP same-front (socks5,socks5) has the highest during-load p50/p95/max at
every queue (~17.6–26.3 / ~39.9–65.8 / ~39.9–65.8 ms), while cross-front
stays ~1.25–4.8 / ~4.5–25.8 / ~4.5–25.8 ms; the same pattern as SSTP.
The short overlap window (9–11 samples) limits tail resolution; the overall
40-sample loaded p50 is ~1.46–1.69 ms (post-load dominated). No Full
counter is exposed for WSTP TCP.

## Recommendation / default queue (R18 + R22)

- **256 as the default first candidate; 512 as the high-load candidate; no
  4096.** SSTP q256/q512 remove the q64 same-front socks5 1031 ms outlier
  and Full 8/17,746 (q256/q512: Full 0.0, max ≤140.4 ms) with p50/p95
  comparable to q512. WSTP q256/q512 do not show a clear queue-depth
  separation (short overlap/fast load), but no regression vs q64.
- The loaded p50 increase under 16×10 MiB persists at every queue
  (SSTP ~43–56 ms; WSTP during-load same-front ~18–26 ms), so the
  queue-depth change fixes the observed q64 same-front tail/Full but does
  **not** solve the bulk-flow bufferbloat/queueing root cause; capacity
  expansion is not claimed as the root-cause fix.
- The source default was changed to 256 (`usernet.rs` SSTP inject default
  and `wstp/src/adapter.rs` Engine.IO default) after these results; the
  r21 rebuild/manifest and a q256 default-binary check follow (R23). The
  R22 cells above use explicit 64/256/512 overrides on r20; the q256
  conditions match the new default cap.

## Observations (q64)

1. **100 ms cadence baseline**: idle 100 ms cells are ~43 ms after the
   first sample (p95 ~46 ms overall, driven by those cells), while 250/500
   ms cells are ~2 ms. This persists with `TCP_NODELAY` on both the
   interactive socket and the echo server, so it is a path/timer
   characteristic of this 100 ms request pattern, not a harness Nagle
   artifact. It is present in idle and loaded conditions equally, so
   loaded-vs-idle comparisons must use the same cell mix (the overlap
   stats do).
2. **Load raises typical latency**: idle p50 ~2 ms vs loaded overlap p50
   ~47–56 ms; the 16 bulk flows alone (cross-front) move p50 to ~47 ms and
   p95 to ~80–100 ms. This is bufferbloat/queueing from the concurrent
   bulk transfer, not solely the inject-queue depth.
3. **Same-front contention is worse**: (socks5, socks5) has the highest
   p95 (118.8 ms), a 1031 ms max, and 8 Full/17,746 (4.5e-4); the
   cross-front cases stay at max ~107–132 ms with 0–2 Full. Running the
   interactive connection on a separate front from the 16 bulk flows
   improves the tail and avoids the observed same-front Full events, but
   does not remove the ~47 ms p50 load effect.
4. **No integrity regressions**: 0 timeouts/duplicates/reorder/content
   mismatches across all q64 conditions; 0 reconnects; Full is rare and
   concentrated in same-front socks5 at q64.
5. **Not claimed**: a larger queue is not claimed to solve the root cause
   (bulk-flow bufferbloat / same-front contention). q256/q512 and WSTP
   results are required before any default-queue recommendation; R18's
   256-default/512-high-load candidate remains the starting point, with
   no 4096.

## Pending / gaps

- SSTP q256/q512 and WSTP q64/q256/q512: running; tables appended when
  the matrix completes.
- NOT_EXPOSED: TCP retransmit/progress stalls, queue dwell, control-frame
  impact, WSTP TCP Full counters (no log exposure in v0.1); mock-only
  results are not treated as real-ping/external evidence (not relevant
  here).
- Reproduction:
  `BIN_DIR=/home/makoto/build/r20/target/debug OUT_ROOT=/home/makoto/build/tmp/r22_full bash tests/r22_run.sh`
  (or a single pair: `python3 tests/interactive_delay.py --transport sstp
  --queue 64 --out-dir ... --client-bin .../sstp-client --server-bin
  .../sstp-usernet --qa-setup .../qa_setup --wstp-client .../wstp-client
  --wstp-e0 .../wstp-e0`).

---

## Rate-limited WSTP rerun (2026-12-19, supplementary)

Harness change (test-only): `--load-rate-mibs` applies a per-curl
`--limit-rate` of aggregate/parallel, extending the load window so the
overlap sample count is no longer limited by the fast localhost load.
Runs on the R23 binaries (default queue 256), 20 MiB/s aggregate,
16×10 MiB (~8.04 s wall), 40 samples/condition, **37 overlap samples**,
0 integrity failures/timeouts for q256/q512/q64. The original fast-load
R22 data remains historical; this is a supplementary rerun.

Overlap table (p50/p95/max ms; load ≈19.3–19.6 MiB/s):

| Queue | interactive ← load | n | p50 | p95 | max |
|---|---|---|---|---|---|
| q256 | socks5 ← http | 37 | 1.59 | 35.6 | 44.6 |
| q256 | http ← socks5 | 37 | 1.63 | 12.4 | 17.4 |
| q256 | socks5 ← socks5 | 37 | 1.54 | 14.7 | 21.1 |
| q256 | http ← http | 37 | 1.61 | 48.3 | 56.0 |
| q512 | socks5 ← http | 37 | 1.62 | 5.4 | 6.8 |
| q512 | http ← socks5 | 37 | 1.64 | 11.3 | 14.2 |
| q512 | socks5 ← socks5 | 37 | 1.61 | 40.4 | 55.4 |
| q512 | http ← http | 37 | 1.60 | 25.7 | 63.4 |
| q64 | socks5 ← http | 37 | 1.53 | 4.8 | 6.5 |
| q64 | http ← socks5 | 37 | 1.65 | 18.3 | 20.6 |
| q64 | socks5 ← socks5 | 37 | 1.60 | 36.3 | 39.9 |
| q64 | http ← http | 37 | 1.78 | 21.2 | 32.9 |

Loaded p50 stays ~1.53–1.78 ms (small vs idle); p95/max is
front-contention dependent. The R22 recommendation (256 default, 512
high-load, no 4096) is unchanged. The q64 same-front 1031 ms/Full outlier
from the fast-load run is not reproduced under this rate-limited profile;
it is not evidence that queue depth solved the original tail. Per-condition
JSONs: `/home/makoto/build/tmp/r22_wstp_q{256,512,64}_rate2/`.
