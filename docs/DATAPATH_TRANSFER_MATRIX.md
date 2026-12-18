# Datapath transfer matrix — results and classification (2026-12-19)

Scope: U-CLIENT independent-process matrix (SOCKS5/HTTP CONNECT fronts) and
in-process R10 transfer modes. Standard-cap results are the official baseline;
high-cap/extended-timeout runs are diagnostic classification only. No WSTP
100-cell matrix was run (gap).

## Matrix definition

- Fronts: SOCKS5, HTTP CONNECT (explicit, hostile proxy/NO_PROXY env, preflight).
- Sizes: 1 KiB, 64 KiB, 256 KiB, 1 MiB, 10 MiB. Parallelism: 1, 2, 4, 8, 16.
- Important cells (≥1 MiB or par≥8): 3 repeats; standard cap
  `CONNECT_TIMEOUT_MS=5000`, `CURL_MAX_TIME=60`.
- Per-connection unique payload + SHA256, echo server staged events (anonymous
  UUID: REACH/RECV_START/RECV_FULL/RESP_START/RESP_DONE), integrity/observation
  required for PASS.
- Records: 18-field TSV (front,size,par,i,rep,rc,http,time_total,time_connect,
  time_starttransfer,size_upload,size_download,speed_upload,speed_download,
  result,class,expected_sha256,request_id); resources sampled every 0.5 s.
- Diagnostic overrides: `CONNECT_TIMEOUT_MS=15000`, `CURL_MAX_TIME=120` for
  classification only; a 1100 s/2400 s outer harness timeout is not a product
  limit and missing results from it are harness artifacts.

## Official standard-cap runs (50-cell definition)

- Run 1 partial: 264/266; 2 SOCKS5 256 KiB par8 rep1 0 B timeouts, not
  reproducible.
- Run 2: 835/846; 11 HTTP par16 rep2/3 60 s stalls.
- Run 3: 808/846; all at par16: 16 rc97 “cannot complete SOCKS5 connection
  (1)” at ~5.004 s 0 B (matches the harness client 5 s connect limit) and 22
  60 s 0-byte/partial stalls.
- No INTEGRITY_MISMATCH/partial-body/corruption failures in any full run; all
  passes verify per-connection SHA256 + echo observation.
- High-cap diagnostic (15000/120, 288 runs): 281/288; 7 real 10 MiB par16
  SOCKS5 0 B stalls at 120 s; the rest classified as the 5 s rc97 artifact or
  60 s cap/throughput. The high-cap run is not used as PASS evidence.

## R10 in-process modes (client/tests/tcp_relay.rs)

- A (old write-all-then-read/immediate echo): 8×10 MiB circular-wait repro
  confirmed (ignored test fails with the explicit repro); A is not product
  evidence.
- B (concurrent send/receive): 8×10 pass; 16×10 pass (78 s).
- C (upload-only), D (download-only), E (bidirectional simultaneous): 8×10
  pass with server-side byte/integrity checks.
- F (HTTP full-receive-then-respond): 1×10 pass; 8×1 and 8×10 hang (ignored,
  under characterization; separate from A).
- Default `tcp_relay`: 10 passed / 10 ignored / 0 failed; heavy 16×10 B–F and
  A/F 8-parallel repros ignored. B 8×10 re-run after R11–R14: pass 21.25 s.

## Focused P2/P3 runs (10 MiB par16)

- 6 reps × 2 fronts, 5000, old server: 190 PASS / 2 MISSING_RESULT; the 2
  missing were the 1100 s outer harness timeout, not rc97/timeouts. All 190
  early connect/start, long totals.
- 2 reps × 2 fronts, 5000, stats server: 63 PASS / 1 MISSING_RESULT (http
  i=11 rep1, no TSV/curl error). Inject: attempts 595,051, success 580,739,
  Full 14,312, Closed 0, malformed_drop 0, stack_sink_error 0,
  queue_high_water 64. Full = pre-stack IPv4 enqueue drops; completed cells
  pass integrity/observation; the missing cell has no result.
- 2 reps × 2 fronts, 15000, same matrix: 64 PASS / 0 fail. The 5000 missing
  is not reproduced as a 5 s rc97; http-only 16/16 at both 5000 and 15000.
- Interpretation: the 5 s limit did not bind in focused screens; the earlier
  16/846 rc97 cluster was not reproduced; the single 5000 missing is a
  harness/transient artifact. 15 s is diagnostic only; standard 5 s remains
  official.

## Not run / limits

- Full 100-cell matrix (P6) and WSTP matrix not run.
- Windows native client/WSTP CI not run (P7); Linux MSVC cross-build failure
  is environmental (aws-lc-sys host cc).
- No 24 h soak (P9 constraint); no master integration/tag/release/production.
- Missing results are distinct from failures/timeouts; a missing result has no
  integrity/observation evidence and is not counted as a product PASS/FAIL
  without attribution. High-cap results are classification only.

## Reproduce

```bash
cd client
# standard focused screen
BUILD=1 MATRIX_FRONS="socks5 http" MATRIX_SIZES="10485760" MATRIX_PARS="16" \
  MATRIX_IMPORTANT_REPEAT=2 CONNECT_TIMEOUT_MS=5000 CURL_MAX_TIME=60 \
  MATRIX_OUT=/tmp/matrix.tsv ./qa_suite.sh matrix
# diagnostic classification only
CONNECT_TIMEOUT_MS=15000 CURL_MAX_TIME=120 ./qa_suite.sh matrix
# R10 modes (ignored heavy repros need --ignored)
cargo test --test tcp_relay -- --test-threads=1
```