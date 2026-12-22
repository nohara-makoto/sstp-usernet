# R39 size matrix and keepopen classification (test-only)

This note records the size/repeat matrix results and the test-only keepopen
classifier change.  It does not change product behavior; the close-drain
experiment remains reverted.

## Matrices (per-rep independent front/server/target, YAMUX=1, qcap<=4096)

Sizes: 1MiB x3 (earlier), 20MiB x10, 64MiB x10, 256MiB x10, 1GiB x3.
Y1-A = wstp-y1 qcap256 (x3m,yamux-poc), Y1-B = wstp-y1 qcap4096,
Y2 = wstp-y2 qcap256 (+y2-bounded-receive).  full-ab is the traditional
comparison; bidir/bidir-keepopen are the primary bidirectional cases.

256MiB x10 counts (PASS/FAIL/CONDITIONAL):

| bin/mode | bidir | full-ab | bidir-keepopen |
| --- | --- | --- | --- |
| Y1-A qcap256 | 8F/2C | 6F/4C | 9F/1C |
| Y1-B qcap4096 | 5F/5C | 1F/9C | 10C |
| Y2 qcap256 | 9F/1C | 8F/2C | 8F/2C |

1GiB x3: all 27 combos FAIL (Y1-A/Y1-B/Y2 x bidir/full-ab/keepopen).

20MiB x10 after the keepopen classifier fix: keepopen data was complete
(all CONDITIONAL with EOF/CLOSE not asserted for keepopen); normal bidir/full-ab
retained download-tail truncation and reset failures.

## Failure taxonomy observed

- Connection reset / mid-data failure: `[Errno 104] Connection reset by peer`
  (client rc=1).  Common at 64MiB+ and dominant at 256MiB/1GiB.
- Download tail truncation: upload complete, download `got < expected`, then
  EOF (e.g. 1MiB 1002240/1048576; 20MiB 20351744/20971520, 20811776/20971520).
- Data complete but EOF/session-close not received within the client timeout,
  plus heartbeat not periodic (the engineioxide fork observed only the first
  Pong; `pong_cycles==1`).  full-ab/keepopen CONDITIONAL/FAIL with
  `FULL_AB_WRITE_EOF ok=True` / `BIDIR_WRITE_EOF ok=True`.
- keepopen: the upload is not half-closed; EOF/CLOSE are not asserted for data
  transfer.  Normal bidir/full-ab still assert EOF/CLOSE and heartbeat.

## Keepopen classifier fix (test-only)

`wstp/tests/classify_transfer.py` now excludes EOF_RECEIVED/SESSION_CLOSE from
the hard-fail set for `bidir-keepopen`/`bidir-direct-keepopen` only when data
integrity and completeness PASS, and prints
`KEEPOPEN_DATA_PASS_EOF_CLOSE_NOT_ASSERTED=1`.  The raw EOF/CLOSE fields remain
reported as observed.  Normal modes are unchanged.  The per-rep harness
(`wstp/tests/p1_regressions_payload_rep.sh`) and `wstp/tests/matrix_size.sh`
are included for reproducibility.

## Instrumentation (test-only, default-off, build plumbing still to verify)

Added `wstp/src/r39_metrics.rs` behind the default-off `r39-layer-metrics`
feature and cfg-gated per-direction relay read/write/flush/EOF events and
yamux_poc session/driver events (monotonic ts, conn id, direction).  The
x3_build final binary did not contain the metric strings in the last build
(the feature was not present in the produced binary despite compiling the
lib), so metrics were not observed; the first-loss analysis currently uses the
client/server logs.  Fixing the x3_build feature plumbing and capturing a
truncating rep is a remaining step.

## Not done / queued

- P4 receive-window/byte-budget verification and P6 CancellationToken real
  session connection: not completed in this note.
- 660s+ idle/backpressure: no script yet; to be implemented/run independently.
- 64MiB+ clean normal completion (resets/truncations/EOF) remains unresolved.
## 660s+ idle/backpressure (item 5)

`wstp/tests/idle_backpressure_r39.sh` (per-rep independent front/server/target/
keys/ports/PIDs/logs) keeps one TCP/WS/Yamux session open across a 660s idle
(PRE_OK -> idle -> POST_OK on the same session) and runs a rate-limited
(1 MiB/s) 32MiB bidir transfer for flow-control/backpressure.

Result: PASS
- idle rep=1 rc=0 PRE_OK=1 POST_OK=1 IDLE_SECONDS=660.2
- backpressure rep=1 ok=yes got=33554432 sha256 match, elapsed=17.29s

Harness/fixture fixes (test-only):
- fd_idle660.py: read the full SOCKS5 CONNECT reply (IPv4 is 10 bytes; the old
  code read 4, leaving address/port that polluted the first echo read).
- idle_backpressure_r39.sh: retry on connection refused (readiness race),
  cd run + relative genkey (matrix layout), unique run dirs per invocation
  (stale genkey outputs caused "File exists").
