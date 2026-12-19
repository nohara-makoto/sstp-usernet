# C1 Final Completion — WSTP 100-cell, transports, Engine.IO, proxy stop, Windows CI, load samples (2026-12-19)

Baseline: `f4935103b99f75de366d06a62b93d3944ad19f76` is preserved as the
quality baseline. This C1 added test harnesses, workflow classification and
documentation only; **no product runtime source was changed**, so no R24
manifest was issued for this C1. If the WSTP 10 MiB POST defect below is
fixed later, that is a product change: rebuild affected binaries, issue R24
(and rerun the affected cells) before measuring.

Legend: PASS = executed and met the criterion; FAIL = executed and did not;
BLOCKED = not achieved/not run; NOT RUN = not executed. Mock/in-process
results never substitute for independent-process evidence.

## 1. WSTP 100-cell (50 cells) and SSTP 50-cell coverage

New harness: `wstp/tests/wstp_matrix.sh` + `wstp/tests/wstp_echo.py`.
Grid: 5 sizes (1 KiB…10 MiB) × 5 parallelism (1…16) × 2 fronts
(SOCKS5, HTTP CONNECT) = **50 WSTP combos**; the SSTP matrix
(`client/qa_suite.sh matrix`) is the other 50 combos, so the original
100-cell grid is SSTP 50 + WSTP 50. The WSTP script uses the independent
`wstp-e0`/`wstp-client` pair, the same echo/observation model (SHA256 +
request-id correlated `RECV_FULL`/`RESP_DONE`), hostile proxy env with an
explicit forced front, per-cell status/pid sidecars and missing-result
reconciliation, and a resource sampler. Test-only `max_sessions = 64` is
used for the 16-flow cells (product default unchanged).

Command:

```
BIN_DIR=/home/makoto/build/r21/target/debug \
TMPDIR=/home/makoto/build/tmp EVIDENCE=/home/makoto/build/tmp/wstp_100cell \
bash wstp/tests/wstp_matrix.sh matrix
```

Result on the R23 binaries (default queue 256, no queue override):
**846 runs, 676 PASS, 170 FAIL, 0 status_mismatch, 0 missing_reconciled.**
All 170 failures are the **10 MiB POST** cells (both fronts, all pars/reps):
curl rc=52/56, upload complete, download 0; the echo log shows
`RECV_SHORT` (e.g. 4,011,392 / 4,194,304) and the server logs
`cannot decrypt peer's message`. This is a reproduced **product defect**,
not a harness pass: the WSTP client front propagates the application
write-side EOF by shutting down/closing the inner TLS stream, truncating
the in-flight upload tail before the server receives it. Thresholds
observed on isolated fresh runs: 2 MiB pass, 2.5 MiB pass, 3 MiB flaky
(one front fail/one pass), 4 MiB flaky, 8/10 MiB fail consistently. The
100-cell **coverage** is complete; the 10 MiB POST class is **BLOCKED**
with retained evidence (`/home/makoto/build/tmp/wstp_100cell/run_.../`,
`matrix.tsv`, echo/server/front logs). A clean 100-cell PASS is not claimed.

Root-cause/fix direction (requires design/approval and a product change):
protocol-level FIN/half-close or a no-close hold-relay that keeps the
inner TLS session open after app write EOF, detects app/socket close, and
still propagates a true upstream half-close; then R24 rebuild and a full
rerun. Do not paper over it with a test-only echo change.

The separate `resilience` mode (same harness, 2 MiB, below the defect)
PASSes: baseline large + final small request (drain), duplicate-id check
(no request id with duplicate `RECV_FULL`/`RESP_DONE`), proxy stop on both
fronts with no new echo reach, abnormal server exit with front FDs
7→7 after 10 s (listener may remain but new connections fail/no reach),
and recovery with a fresh server/front. This covers C1 drain/dedup/
abnormal-exit/no-direct for the non-defective size. A mid-upload abort at
10 MiB is represented by the truncation defect above, not a separate clean
scenario.

## 2. WS/WSS/HTTP Polling/HTTPS Polling regression

`tests/windows_transport_matrix.sh` was executed on Linux with `.exe`/python
symlinks against the R23 binaries (`BIN_DIR=...`, PATH shim). Result:
**TRANSPORT_MATRIX_FAIL=0**, covering `ws`, `wss`, HTTP long polling,
HTTPS long polling, HTTP CONNECT over HTTPS polling, UDP ASSOCIATE/echo,
negative inner-CA/outer-CA/default-CA rejection, post-negative health, and
script-owned cleanup. Windows CI run **50451407801** (`2c3c535`) is
**success** with all jobs including `real-comms` (WSTP REAL_COMMS) and
independent of the SSTP client job; run 50451356407 (`6650dbb`) is a
superseded green run. The four transports and HTTPS polling are therefore
exercised on both Linux and Windows CI, not just mocked.

## 3. Engine.IO final drain, duplicate prevention, abnormal exit

Unit-level: `drain_emit_bounded` normal/deadline/emit-error cases assert
no retry after an ambiguous emit; existing Engine.IO/RPK/UDP tests cover
transports and UDP flows. Real-process resilience (2 MiB, above the 10 MiB
defect threshold) PASSes: 2 MiB POST followed by a 1 KiB request (final
drain) passes on both fronts; no duplicate request ids in the echo log;
proxy stop yields no new echo reach; server kill yields front FDs 7→7 after
10 s, listener-retained fail-closed behavior (new connections fail, no
reach), and recovery with a fresh server/front. The 10 MiB POST truncation
is the open product defect (§1); no fake success is reported for it.

## 4. Proxy stop / no unintended direct communication

Resilience mode: kill the SOCKS5 front and the HTTP CONNECT front
separately; a new request through the dead port fails and the echo log's
`REACH` count does not increase (no direct fallback). After the server kill,
new connections through the retained listeners fail and still produce no
new echo reach; a fresh server/front then completes a 1 KiB request
(recovery). The harness starts/kills only its own PIDs and changes no host
routing/DNS/firewall state.

## 5. Windows CI: explicit BUILD_ONLY / UNIT_TEST / REAL_COMMS

Workflow `.github/workflows/windows-native.yml` now has:

- `build-sstp-client`: SSTP client build + artifacts, and
  **SSTP UNIT_TEST** (`cargo test --release` in `client/`).
- `build-wstp-client`: WSTP e0/client build + artifacts, **WSTP UNIT_TEST**
  (`cargo test` + client-only rejection + key-management smoke).
- `build-root-server`: **BUILD_ONLY** (root server Unix-only; explicit,
  does not block client jobs).
- `real-comms`: needs only `build-wstp-client`, so an SSTP unit-test
  failure cannot mask WSTP REAL_COMMS. It runs the WSTP transport matrix
  (**WSTP REAL_COMMS**) and records SSTP server/client as
  **BUILD_ONLY/BLOCKED** (no Windows server; root Unix-only). The summary
  table separates the three classifications per component.

CI run 50451407801 (`2c3c535`): **success** — `build-sstp-client`,
`build-wstp-client`, `build-root-server`, and `real-comms` all success.
SSTP server REAL_COMMS remains BLOCKED by the Linux-native Unix API
constraint and is not claimed.

## 6. WSTP continuous-load samples / latency re-evaluation

Harness change (test-only): `--load-rate-mibs` applies a per-curl
`--limit-rate` of aggregate/parallel, extending the load window. Runs on
R23 binaries, 20 MiB/s aggregate, 16×10 MiB (~8.04 s wall), 40 samples per
condition, 37 samples inside the overlap. All 6/6 conditions per queue are
`integrity_ok`, 0 timeouts. Overlap table (p50/p95/max ms; load ≈19.3–19.6
MiB/s):

| Queue | interactive ← load | overlap n | p50 | p95 | max |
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

(Overlap table file order maps to the printed condition order; the exact
per-condition JSONs are under `/home/makoto/build/tmp/r22_wstp_q{256,512,64}_rate2/`.)

Interpretation: overlap samples increased from 9–11 to **37**; loaded p50
stays ~1.53–1.78 ms (small vs idle), while p95/max is front-contention
dependent (same-front ~20–48 p95 / ~21–63 max; cross-front ~5–18 p95 /
~7–21 max). The loaded p50 increase persists at all queues but is small at
20 MiB/s. The R22 recommendation (**256 default, 512 high-load, no 4096**)
is unchanged; the q64 same-front 1031 ms/Full outlier from the fast-load
R22 run is not reproduced under this rate-limited load profile, so it must
not be cited as a queue-depth fix. The original R22 fast-load data remains
historical; this is a supplementary rerun on R23 binaries.

## 7. Gaps / BLOCKED / next

- **WSTP 10 MiB POST upload truncation: BLOCKED/FAIL** (root cause above;
  fix proposal; product change → R24 + full rerun). Not a PASS.
- Windows SSTP server/client REAL_COMMS: BLOCKED (root server Unix-only /
  no Windows server); WSTP REAL_COMMS green.
- WSTP TCP Full counters: NOT_EXPOSED (not 0). WSTP passive accept/TUN:
  C2/BLOCKED (U3 public accept API missing; candidate 4 research, real ABC
  12 cells NOT RUN).
- No master integration/tags/Release/production, no new 24 h soak, no
  host route/DNS/FW/sysctl changes, no auth/ACL/Crypto Binding weakening,
  no upstream forks/mods, no new unsafe, dummy credentials only, `/tmp`
  avoided for large artifacts. Test/workflow/doc changes did not require
  R24; a product fix will.