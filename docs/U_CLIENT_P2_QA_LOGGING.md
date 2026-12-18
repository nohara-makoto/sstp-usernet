# U-CLIENT P2 — QA curl/echo records and failure classification (2026-12-19)

Status: harness logging/classification updated and smoke-tested. The focused
5 s vs 15 s connect-timeout investigation is recorded below with focused
results; the 15 s run is diagnostic only and the standard 5 s remains the
official baseline.

## What changed

`client/qa_suite.sh` (QA harness only; not a product runtime dependency):

- curl now records, per cell, `http_code`, `time_total`, `time_connect`,
  `time_starttransfer`, `size_upload`, `size_download`, `speed_upload`, and
  `speed_download`. The shell exit code is recorded separately.
- The cell TSV has 18 fields:
  `front size par i rep rc http time_total time_connect time_starttransfer
  size_upload size_download speed_upload speed_download result class
  expected_sha256 request_id`.
  `MATRIX_OUT.tsv` gets a matching comment header.
- The separate echo process now logs staged events per request with an
  anonymous UUID: `REACH`, `RECV_START expected=N`, `RECV_FULL bytes=N`,
  `RESP_START bytes=N`, `RESP_DONE bytes=N`, plus `RECV_SHORT`/`ERROR` on
  abnormal termination. It spools the body to a temp file (bounded memory for
  large parallel uploads), returns it with `X-Echo-Request-Id: <uuid>`, and
  never logs bodies, credentials, or payloads.
- The client extracts the UUID from the response headers and requires both
  `RECV_FULL bytes=N` and `RESP_DONE bytes=N` for that UUID before PASS.
  Missing/partial server-side observation is its own class
  (`SERVER_OBSERVATION_MISSING` / `SERVER_OBSERVATION_INCOMPLETE`), not a
  silent PASS.
- Timeout classification now distinguishes:
  - `PARTIAL_TIMEOUT` — non-empty, incomplete output (curl rc 28);
  - `RESPONSE_TIMEOUT` — the server logged `RECV_FULL` but the response did
    not complete;
  - `UPLOAD_TIMEOUT` — no full receipt and a nonzero `time_connect`;
  - `CONNECT_TIMEOUT` — no full receipt and `time_connect == 0.000000`.
  The `time_connect` heuristic is a classifier, not proof; raw timings remain
  in the TSV/notes for the 5 s vs 15 s investigation.
- PASS/FAIL lines include `time_total`, upload/download bytes, and the relevant
  connect/start times.

The old per-connection path token correlation is replaced by the anonymous
UUID + staged events. The payload SHA256 and size checks are unchanged.

## Smoke evidence (2026-12-19)

Command: `BUILD=0 MATRIX_SIZES="1024 65536" MATRIX_PARS="1 2" MATRIX_OUT=...
MATRIX_REPEAT=1 ./qa_suite.sh matrix`

- 8 combos / 12 connection runs, all PASS; 0 failures.
- Example TSV row (socks5, 1024, par 1):
  `socks5 1024 1 0 1 0 200 0.046848 0.000453 0.046746 1024 1024 21857 21857 PASS ok <sha256> <uuid>`
- Echo log for the same run contains `REACH`, `RECV_START expected=1024`,
  `RECV_FULL bytes=1024`, `RESP_START bytes=1024`, `RESP_DONE bytes=1024`
  for each request UUID, including the 64 KiB basic/preflight requests.
- Max sampled client RSS 11,840 kB / 13 FD, server RSS 28,392 kB / 12 FD in
  this small smoke (not a load measurement).
- `bash -n qa_suite.sh` passes; the existing basic/authorization checks pass.

## 5 s vs 15 s connect-timeout investigation — results (2026-12-19)

Prior evidence: standard-cap runs used the harness client
`connect_timeout_ms=5000`; a 16-run par=16 failure cluster was rc97
“cannot complete SOCKS5 connection (1)” at ~5.004 s with 0 B, matching the
client's 5 s connect timeout. A high-cap diagnostic with 15 s classified those
as timeout artifacts, but extending the timeout is not by itself a root fix.

Focused runs (10 MiB, par16, both fronts unless noted; fresh processes):

- 6 reps, 5000, old server: 190 PASS / 2 MISSING_RESULT. The two missing were
  the outer `timeout 1100` killing in-flight cells (harness artifact), not
  rc97/timeouts. All 190 had early `time_connect` (~0.0004 s) and early
  `time_start` (~0.05–0.1 s) with long totals (~33–48 s); no 5.004 s rc97.
- 2 reps, 5000, stats server: 63 PASS / 1 MISSING_RESULT (http 10 MiB par16
  i=11 rep1, no TSV/curl error). Final inject counters: attempts 595,051,
  success 580,739, Full 14,312, Closed 0, malformed_drop 0,
  stack_sink_error 0, queue_high_water 64. The Full drops are pre-stack IPv4
  enqueue drops; all 63 completed cells passed SHA256/size and echo staged-event
  checks; the missing cell has no result to attribute. P3 S1 doc records this.
- 2 reps, 15000, same matrix: 64 PASS / 0 fail. The 5000 run's one missing
  cell (http i=11 rep1) is not reproduced as a 5 s rc97; the http-only
  10 MiB par16 rerun was 16/16 at both 5000 and 15000.

Interpretation: the 5 s client connect timeout did not bind in the focused
screens; the earlier 16/846 rc97 cluster was not reproduced. The single
5000 missing-result is a harness/transient artifact (no TSV/curl error) and
the same wave passed at 15000 and in the http-only 5000 rerun. The 15 s run
is diagnostic only; the standard 5 s remains the official baseline. There is
no evidence that raising the timeout fixed a deterministic product stall, and
no result is recorded as a clean PASS outside the standard caps/integrity
checks. The missing-result class is distinct from rc97/rc28 timeouts.

Remaining: per-cell inject correlation (P3 S1 gap) and the full 846-run
cumulative conditions that produced the original rc97 cluster were not
re-executed; if needed, rerun the full matrix with standard caps and the new
per-cell records rather than extending timeouts.

## Reproduce

```bash
cd client
BUILD=0 ./qa_suite.sh matrix
# or a focused matrix:
BUILD=0 MATRIX_SIZES="10485760" MATRIX_PARS="16" MATRIX_REPEAT=1 \
  MATRIX_OUT=/tmp/qa.tsv ./qa_suite.sh matrix
# diagnostics:
CONNECT_TIMEOUT_MS=5000 CURL_MAX_TIME=60 ./qa_suite.sh matrix
CONNECT_TIMEOUT_MS=15000 CURL_MAX_TIME=120 ./qa_suite.sh matrix
```

`KEEP=1` preserves processes/artifacts; `MATRIX_OUT` writes the TSV with the
field header plus `*.resources.log`. The echo log is in the same temporary
directory (kept with `KEEP=1`) and contains only anonymous UUIDs, counts, and
event names.