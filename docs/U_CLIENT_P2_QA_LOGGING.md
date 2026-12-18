# U-CLIENT P2 — QA curl/echo records and failure classification (2026-12-19)

Status: harness logging/classification updated and smoke-tested. The focused
5 s vs 15 s connect-timeout investigation is in progress; this document records
the new evidence channels and the classifier limits, and does not treat a
timeout extension as a product fix.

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

## 5 s vs 15 s connect-timeout investigation (in progress)

Prior evidence: standard-cap runs used the harness client
`connect_timeout_ms=5000`; a 16-run par=16 failure cluster was rc97
“cannot complete SOCKS5 connection (1)” at ~5.004 s with 0 B, matching the
client's 5 s connect timeout. A high-cap diagnostic with 15 s classified those
as timeout artifacts, but extending the timeout is not by itself a root fix.

New records allow separating:

1. `rc97`/`rc28` at ~5.004 s with 0 B and `time_connect == 0` or tiny →
   the client tunnel/front connect phase was still waiting at the 5 s limit;
2. `rc=0` with a large `time_total` but early `time_connect` and late
   `time_starttransfer` → the connection established but the first response
   / transfer was delayed (data path or scheduling);
3. `RECV_FULL` present but no `RESP_DONE` → the upload reached the echo server
   and the response phase stalled;
4. no `RECV_FULL` and 0 B → the upload/connect phase stalled before the echo
   saw the full request.

Planned focused run: 10 MiB par=16, both fronts, 3 reps, first with
`CONNECT_TIMEOUT_MS=5000`, then 15000, comparing per-cell rc, timings, and
echo events; repeat in a fresh process to separate warm-up from cumulative
load. The standard 5 s official result remains the acceptance baseline; the
15 s run is diagnostic classification only. If the 5 s failures are client
connect-setup under par16 load, that is a separate product/load constraint
(not a data-path PASS claim). If 15 s successes show late
`time_starttransfer` with full RECV_FULL, the delay is in the response/data
phase and needs its own attribution. No result from this investigation will be
recorded as a clean PASS unless it uses the standard caps and passes integrity/
observation checks.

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