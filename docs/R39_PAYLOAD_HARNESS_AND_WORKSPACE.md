# R39 — payload-based harness, workspace migration, and interim re-comparison

This document records the R39 P0-P6 work (pre-generated payloads/manifest,
file-based improved harness, independent judgments, workspace/disk migration)
and the interim re-comparison. The full re-comparison is running in
`/home/makoto/wstp-work/results/r39/recomparison.txt`; the numbers below are
interim and will be refreshed when it finishes.

## 1. Workspace / disk migration (urgent request)

Created `/home/makoto/wstp-work/{tmp,builds,forks,binaries,harness,payloads,logs,results}`
(work root and tmp `0700`). Environment for subsequent work:

```sh
export TMPDIR=/home/makoto/wstp-work/tmp
export TMP="$TMPDIR"; export TEMP="$TMPDIR"
export CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
export PAYLOAD_DIR=/home/makoto/wstp-work/payloads
```

(the same exports are in `/home/makoto/wstp-work/env.sh`).

* Moved `/tmp/opencode/socketioxide-r38` -> `forks/`, `socketio-next-r39` ->
  `forks/`, `r38-bin` -> `binaries/`, `r38-harness` -> `harness/r38-harness`,
  and the current R39 logs/scripts -> `logs/r39/`. Updated the harness
  `[patch.crates-io]` paths and rebuilt the X3 measurement binary with the new
  target dir (`binaries/wstp-e0-x3m-measure`). Removed the failed/incomplete
  duplicate `r39-harness-x0` build (no unique source/bin). `/tmp/opencode`
  remains only with small old logs/scripts (34M).
* Moved the 1 GiB x2 payloads + manifest from the repo cache to
  `/home/makoto/wstp-work/payloads/` and verified both SHA-256s and the 1024
  per-1MiB progress entries. The huge files are outside the repo and not
  git-managed. `gen_payload.py` defaults to this directory.
* Disk before/after: `/tmp` tmpfs 97% used (142M free) -> 9% used (3.6G free)
  after moving ~3.5G of large build/clone items and removing the failed X0
  duplicate. `/home` 158G free; `/` 77G free. Inodes were ~3% everywhere.
* `grep` for `No space left|ENOSPC|Cannot allocate memory|OutOfMemory` in
  `/tmp/opencode` logs found 0 hits. The /tmp pressure did not show an ENOSPC
  in the past test logs; the large payload data was on /home, and the harness
  WORK/diag files are small. The observed 11.5 s WSTP stalls match the
  reviewer's Python event-loop starvation reproduction, not disk exhaustion.
* No bulk `/tmp` deletion; only the named failed duplicate build was removed.
  Running processes/uncommitted changes were preserved (the re-comparison was
  started after the migration; the repo working tree was committed/pushed
  incrementally).

## 2. Pre-generated payloads and manifest

`wstp/tests/fixtures/gen_payload.py` (git-managed) generates, once into
`PAYLOAD_DIR` (default `/home/makoto/wstp-work/payloads`):

* `payload-a.bin` (client->server) and `payload-b.bin` (server->client), each
  1 GiB by default, different fixed seeds (0xA11CE / 0xB0B), reproducible
  position-dependent pseudo-random data via `random.Random(seed).randbytes(chunk)`
  (fast/C, all 256 byte values verified, no simple repeat), chunked writes.
* `payload-manifest.json` with each file's size/full SHA-256, the SHA-256 at
  every 1 MiB boundary (1024 entries per file, covering the requested prefix
  sizes), the requested prefix SHAs (1 MiB..1 GiB), the generation conditions
  (seeds, chunk, progress step, size_each), and the byte-value count.
* One-pass generation: file + full SHA + per-1MiB SHAs + byte set in a single
  stream; no per-test regeneration. The harness reuses the files/manifest and
  verifies them (`gen_payload.py` reuse path); if missing/invalid it generates
  once (setup, not per test). Disk space is checked before writing.
* The huge `.bin` files are gitignored/out-of-repo; the generator, manifest
  format, reproduction/verification code, and this doc are git-managed.

`wstp/tests/fixtures/fd_async3.py` (improved client):

* Reads the pre-generated A/B files in bounded chunks (default 256 KiB,
  `FD_CHUNK` override), sends/receives with explicit `await asyncio.sleep(0)`
  (no sender starvation; the reviewer's P1 fix), streaming SHA-256, no full
  payload in memory, and no post-connect expected-value generation (the manifest
  prefix SHA is verified before/at setup).
* Per-1MiB progress: cumulative bytes, cumulative SHA, manifest expected SHA,
  match, elapsed, first mismatch offset (parallel byte compare with the expected
  file), last good offset; sender/receiver start/end, file read/drain times,
  loop ticks/max gap, wall/monotonic timestamps for WSTP correlation.
* Modes: `upload` (A), `download` (B), `full` (send A / receive echoed A),
  `full-ab` (send A / receive B / receive echoed A, independent bidirectional),
  and `--direct` TCP (no SOCKS5). Full/full-ab delay the upload FIN until the
  data transfer completes/fails, so DATA_COMPLETE and EOF/close are independent.
* File targets: `sink_file.py` (uploads compared to payload-a, waits for the
  client FIN before closing so the upload half-close is observed),
  `sender_file.py` (download sends payload-b and half-closes),
  `bidirectional_target.py` (sends B, echoes A for full-ab).
* `p1_regressions_payload.sh` runs the improved full/full-ab/upload/download
  with the file targets/classifier; the legacy sequential path remains in
  `fd_async2.py` + `p1_regressions_portable.sh` as the intentional
  slow-receiver/CPU stress test (not deleted). The classifier
  (`classify_transfer.py`) independently judges DATA_INTEGRITY, DATA_COMPLETE,
  EOF_RECEIVED, SESSION_CLOSE, HEARTBEAT (and full-ab), with PASS/FAIL/
  CONDITIONAL and no treating NOT_MEASURED/INFERRED as PASS.

## 3. Interim re-comparison (improved vs legacy)

Preliminary runs (20 MiB, X3/X0, improved payload harness vs legacy portable):

* Improved direct TCP echo full 20 MiB: rc=0, data ok, FULL_EOF received,
  elapsed ~0.10 s, loop max gap ~0 ms (no starvation). The file/chunk/target
  path is sound without WSTP.
* Improved WSTP full 20 MiB X0 and X3: **Connection reset / "message channel
  closed"** under non-starved load, with the client timing showing send/receive
  progress (~12 MiB send / ~1.5 MiB recv before the reset) and loop max gap
  ~100 ms (the 0.1 s heartbeat tick, not the old 11.5 s stall). The legacy
  portable full 20 MiB X3: DATA_INTEGRITY/COMPLETE PASS, EOF/SESSION_CLOSE
  FAIL (plain EOF), HEARTBEAT PASS, data-only PASS — i.e. the legacy data pass
  at 20 MiB was masked by the old event-loop starvation. The improved harness
  isolates that starvation (no 11.5 s gap, direct 0.10 s) but exposes a
  separate WSTP message-channel reset at 20 MiB X0/X3.
* X4 improved full 20 MiB: inner TLS handshake timeout / socks5 connect
  failure in the payload harness; needs isolation (binary/harness/feature) and
  is not treated as a product conclusion.
* The 11.5 s inbound-pump stalls observed earlier are consistent with the
  reviewer's Python sender/reader starvation (the old sender did not yield and
  the post-connect SHA computation blocked). The improved harness removes that
  artifact; the remaining WSTP reset is a separate, real observation under the
  accurate load. Per R39, this does **not** justify concluding WSTP/engineioxide
  normal, and it does not by itself justify rushing WSTP/socketio-next fixes;
  the reset needs isolation (improved vs legacy pattern/chunk/sleep, X0/X3/X4,
  queue/occupancy) before a product conclusion. The existing Heartbeat Full
  Duplex problem remains a separate real issue. Pass conditions are not
  relaxed; the old sequential harness is preserved as the slow-receiver/CPU
  stress test.

Re-comparison completed (improved payload harness vs legacy sequential
harness; X3M = X3 engineioxide D + metrics/instrumented front, X0 = official
engineioxide; all noncredit, Full Duplex echo unless noted; TMO 100, 1 rep per
cell; `/home/makoto/wstp-work/results/r39/recomparison.txt`):

| case | improved result | legacy result |
|---|---|---|
| X0 20 MiB full | reset ~3 s, DATA/COMPLETE FAIL, loop gap ~101 ms | ~41 s, DATA/COMPLETE PASS, EOF/SESSION_CLOSE FAIL, HEARTBEAT INFERRED, DATA_ONLY PASS |
| X0 24 MiB full | reset ~3 s | reset, data FAIL |
| X0 32 MiB full | reset ~3 s | reset, data FAIL |
| X0 64 MiB full | reset ~3 s | reset, data FAIL |
| X3 20 MiB full | DATA/COMPLETE PASS, EOF FAIL (data ~2.7 s incl. 2 s EOF grace), HEARTBEAT PASS, loop gap ~102 ms | ~41 s, DATA/COMPLETE PASS, EOF FAIL, HEARTBEAT PASS, DATA_ONLY PASS |
| X3 24 MiB full | DATA/COMPLETE PASS, EOF FAIL (~2.7 s), HEARTBEAT PASS, loop gap ~101 ms | truncated at 8,560,640 B (EOF), data FAIL |
| X3 32 MiB full | DATA/COMPLETE PASS, EOF FAIL (~2.9 s), HEARTBEAT PASS, loop gap ~101 ms | reset, data FAIL |
| X3 64 MiB full | DATA/COMPLETE PASS, EOF FAIL (~3.7 s), HEARTBEAT PASS, loop gap ~101 ms | reset, data FAIL |
| X3 20/24/32 MiB full-ab | reset (`ASYNC_FULL-AB`), data FAIL | not run (legacy harness has no full-ab) |

Interpretation:

* The 11.5 s inbound-pump stalls were the old Python sender/reader starvation:
  the improved loop max gap is ~101 ms (the 0.1 s heartbeat tick), the direct
  improved echo is ~0.10 s for 20 MiB, and the improved X3 echo full data
  completes at 20-64 MiB. The improved harness removes that artifact.
* Improved X3 echo full: **data passes 20-64 MiB**, eliminating the legacy
  24 MiB truncation and 32/64 MiB resets. The remaining X3 full failure is the
  known plain EOF non-propagation (data complete, then the 2 s EOF grace
  times out; `FULL_EOF received=False`). This is a positive data result for
  engineioxide D through 64 MiB under the improved load.
* Improved X0 echo full resets 20-64 MiB under non-starved load, while the
  legacy X0 20 MiB passes data but not EOF and 24+ MiB resets. The official
  engineioxide (X0) + improved load resets; D (X3) completes the data. This
  is the A/B signal for the D priority/flush, but the X0 reset and the plain
  EOF both need isolation before a product conclusion.
* Improved X3 full-ab (independent bidirectional) resets at 20-32 MiB, while
  the echo full passes data. The full-ab reset needs isolation
  (bidirectional target/flow/fullab mode); the independent bidirectional
  result is not passing and is not treated as a product conclusion.
* The plain EOF non-propagation is the known half-close limitation (the
  client FIN is not propagated; the data is complete). It is separate from
  the X0/fullab resets and from Heartbeat.
* Do not conclude WSTP/engineioxide normal from the legacy data pass (masked
  by starvation) or from the improved X3 data pass alone. The X0 improved
  reset, the X3 fullab reset, and the plain EOF need isolation/investigation.
  The existing Heartbeat Full Duplex problem remains a separate real issue.
  Pass conditions are not relaxed. No socketio-next FIFO/writer/Pong change
  (0 violations, microsecond-to-ms Pong latencies) is justified.

P5 durability follow-up (completed): improved X3 echo full **1 GiB** completed
the data (1,073,741,824 B, receiver ok) in ~22.7 s plus the 2 s EOF grace
(~26.7 s total), with **2 heartbeats** (hb_ok=2, pong_cycles=2), HEARTBEAT
PASS, loop max gap ~102 ms, engineioxide normal_full=0 (normal_max=128), and
the known plain EOF FAIL (`FULL_EOF received=False`, data complete). Thus the
heartbeat-crossing durability for the X3 improved echo path is satisfied for
data/heartbeat (2 crossings, 1 GiB), while the session EOF remains the known
plain half-close limitation. X3 improved full-ab 64 MiB reset
(`ASYNC_FULL-AB`, data FAIL), confirming the full-ab reset at 64 MiB. X4
improved full 20/24 MiB failed at `socks5 connect failed` (server saw 1 hb but
the client could not complete the SOCKS5 front connect), i.e. BLOCKED at the
harness/binary layer, not a transfer data result; the X4 needs isolation (the
re-comparison matrix did not include X4).

## 4. Follow-up results (P5 durability / full-ab / X4)

* X3 improved echo full 1 GiB (P5 durability): data PASS (1 GiB, receiver ok),
  sender ~22.7 s, total ~26.7 s incl. the 2 s EOF grace, **2 heartbeats**
  (hb_ok=2/pong_cycles=2), HEARTBEAT PASS, loop max gap ~102 ms,
  normal_full=0/normal_max=128, EOF FAIL (known plain half-close; data
  complete). The heartbeat-crossing durability requirement is met for data and
  heartbeat; the strict full verdict remains FAIL only because of the known
  plain EOF (pass conditions not relaxed).
* X3 improved full-ab 64 MiB: reset (`ASYNC_FULL-AB`), data FAIL — the
  independent-bidirectional full-ab reset is confirmed at 64 MiB (20/24/32/64).
* X4 improved full 20/24 MiB: `socks5 connect failed` with the server seeing
  1 hb; BLOCKED at the harness/binary layer (the re-comparison matrix did not
  include X4). This is not a transfer data result; isolate the X4 binary/
  harness/feature (and try the legacy path) before any X4 conclusion.

## 5. Next steps

1. Collect the re-comparison results; isolate the improved WSTP reset
   (pattern/chunk/sleep, X0/X3/X4, queue/occupancy, metrics) without relaxing
   any pass condition.
2. Keep the improved harness as the performance test and the legacy sequential
   harness as the slow-receiver/CPU stress test; document both.
3. Run the heartbeat-crossing durability test for a configuration that completes
   (and the independent full-ab/upload/download results), then the 256 MiB/1 GiB
   work only if the 32/64 MiB behavior is explained.
4. Do not modify socketio-next for FIFO/writer/Pong on the earlier evidence
   (0 FIFO violations, microseconds-to-ms Pong latencies); the WSTP message
   channel/backpressure and the plain EOF propagation remain the separate
   product/design items. Git-management: generator/manifest format/repro and
   the new harness/fixtures are committed; huge payloads/binaries are not.
