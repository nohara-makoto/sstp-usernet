# P9 — final consolidated report (2026-12-19, draft; P6 rerun/P8 sections appended)

Scope: cross-cutting quality program P4–P9 plus review items R15–R23, on the
U-CLIENT / unified WSTP codebase, with the R19/R20/R21 binary manifests and
the P6 100-cell (SSTP) matrix. Constraints maintained throughout: no master
integration/tags/Release/production, no new 24 h soak, no real customers or
third-party devices, no auth/ACL/Crypto Binding weakening, no upstream
forks/mods, no new unsafe, no server privileges/host route/DNS/firewall
changes, Maildir/old soak/evidence preserved, dummy credentials only,
`/tmp` avoided for large artifacts (use `/home/makoto/build/tmp`), no
concurrent heavy builds/tests, no fake PASS/validation disabling.

## R19–R21 — manifests, Windows CI, default queue

- R19 manifest (`docs/R19_P6_BINARY_MANIFEST_20261219.md`): r19 binaries and
  cherry-pick gate; retained for history.
- R20 manifest (`docs/R20_P6_BINARY_MANIFEST_20261219.md`): after the WSTP
  `--queue-capacity` product change (`9924026`), r20 rebuild and new
  manifest; R22 used r20 with explicit 64/256/512 overrides.
- R21 manifest (`docs/R21_P6_BINARY_MANIFEST_20261219.md`): after the R22
  default-queue decision (256), r21 rebuild (`5d20d74`: `usernet.rs` SSTP
  default and `wstp/src/adapter.rs` default → 256; 1..=4096, no 4096
  default) and new manifest. r21 SHAs: server `77e91ee7…`, client
  `e6f6a7b6…`, qa_setup `7e8223b0…`, wstp-e0 `134e2b78…`,
  wstp-client `e8851532…`; build 03:19:08–03:20:58Z. r21 quick R22 SSTP
  q256: 6/6 integrity OK, 0 timeouts, Full 0.0; root lib tests 204/0.
- R21 Windows CI: runs 50431306909 (c3ef6fd), 50431890110 (9924026),
  50434030064 (efa2f78), 50434352203 (ad7ec35) all **success** with all
  jobs incl. `real-comms`. The previously failing `build-sstp-client`
  (Unix-only APIs) now builds via cfg-gated Unix code; `pap_saslauthd` is
  rejected on non-unix and saslauthd fails closed. `real-comms` reuses
  `tests/windows_transport_matrix.sh` to `TRANSPORT_MATRIX_FAIL=0` (ws/wss/
  polling/HTTPS-polling/HTTP CONNECT, negative CA/auth rejection PASS);
  SSTP server is **BUILD_ONLY** on Windows (Linux-native Unix APIs), explicitly
  not claimed as REAL_COMMS. No `continue-on-error` masks REAL_COMMS; cleanup
  is owned by the test PIDs; every cargo call checks `$LASTEXITCODE` and
  `.exe` artifacts are errors (R21.1–10).
- R22 harness fixes: WSTP absolute `--key`/`--peer-spki` paths, `http-connect`
  subcommand (the logical `http` name), and a test-only `max_sessions = 64`
  in the generated WSTP users file (the 16-flow load exceeded the generated
  per-user default 4; product default unchanged). These are harness/test
  changes, not product runtime changes.

## R22 — interactive-under-load (complete)

Method: 10 MiB × 16 exact payload (160 MiB/condition), separate long-lived
echo connection, sizes 1/16/64/256/1024, intervals 100/250/500 ms, unique
sequences, missing/duplicate/reorder/content checks, connection-establishment
vs established RTT, overlap-window stats, RSS/PSS (smaps_rollup one read),
SSTP/WSTP × SOCKS5/HTTP CONNECT × queue 64/256/512. Full results:
`docs/R22_INTERACTIVE_UNDER_LOAD_20261219.md`; logs
`/home/makoto/build/tmp/r22_full/run.log` (SSTP) and
`/home/makoto/build/tmp/r22_full_wstp3/run.log` (WSTP).

- All 36 conditions (6 per queue × 6 queue/transport cells) `integrity_ok`,
  0 timeouts/duplicates/reorder/content mismatches, 0 reconnects.
- SSTP idle p50 ~1.97–2.00 ms (100 ms cells ~43 ms after the first, a
  path/timer characteristic persisting with TCP_NODELAY); loaded overlap
  p50 ~43–56 ms, p95 ~77–121 ms, max ~96–140 ms at q256/q512.
- SSTP q64 same-front socks5: max 1031.2 ms, Full 8/17,746; q256/q512:
  Full 0.0, max ≤140.4 ms. Cross-front q64: max ~107–132 ms, 0–2 Full.
- WSTP idle p50 ~1.50–1.56 ms; loaded overlap p50 ~1.25–26.3 ms,
  p95/max ~4.5–65.8 ms (9–11 overlap samples; WSTP localhost load is
  ~113–153 MiB/s, ~1.0–1.4 s, so the overlap window is short). WSTP TCP
  Full is NOT_EXPOSED (no log exposure), not 0.
- Recommendation: **256 default first candidate, 512 high-load, no 4096**;
  q256/q512 remove the q64 same-front Full/1 s outlier with no p50/p95
  regression. The loaded p50 increase persists at every queue (SSTP
  ~43–56 ms; WSTP same-front during-load ~18–26 ms), so the queue-depth
  change fixes the observed q64 same-front tail/Full but does **not** solve
  bulk-flow bufferbloat/queueing; capacity expansion is not claimed as the
  root-cause fix. Source default changed to 256 (`5d20d74`, r21).
- NOT_EXPOSED/gaps: TCP retransmit/progress stalls, queue dwell,
  control-frame impact; WSTP TCP Full counters; the short WSTP overlap n
  (9–11) limits tail resolution; a rate-limited WSTP rerun would increase
  overlap samples (documented, not faked).

## R23 — manifest discipline

R19/R20/R21 manifests retained; the default-256 r21 candidate is used for
the P6 100-cell (SSTP) and default-R22 checks. Any further product source
change requires a rebuild and a new manifest before measuring; r19/r20/r21
binaries are not mixed in one result set. The P6 100-cell was started with
r21 and the default queue 256 (no override); result below.

## P5 — path isolation / router/session

`docs/P5_PATH_ISOLATION_20261219.md`: single unprivileged userspace process,
no TUN/pppd/raw/route/DNS/FW changes, loopback-only fronts, egress policy
re-checked before socket creation, per-session IP+session ownership/cleanup.
Evidence: qa_suite matrix/mixed (hostile proxy env, explicit front, invalid
if not via front, per-cell SHA/echo observation), T06/T08/T09/T10,
session_teardown/idle_long/stability/fault_injection, and R22 cross-front vs
same-front isolation. Gaps: a dedicated "front stopped → no direct path"
negative script and a WSTP 100-cell path matrix are not run (recorded, not
PASSed).

## P6 — 100-cell matrix (SSTP) and WSTP gap

First r21/default-256 run: `runs=846 pass=845 fail=1`, 0 status_mismatch,
0 missing_reconciled, 1 `HARNESS_ERROR` (non-product, non-integrity; the
P3-hardened harness reconciles started cells and never PASSes a missing
result). A KEEP=1 rerun is in progress (`/home/makoto/build/tmp/p6_100cell/run2.log`)
to identify/clear the single harness error; the matrix TSV/logs are retained.
WSTP 100-cell size/parallelism grid: **not run** (gap); R22 covers WSTP
interactive/queue cells. The qa_suite matrix is SSTP-only.

## P7 — Windows CI

`docs/P7_WINDOWS_CI_PREP_20261219.md`: independent build jobs
(`build-sstp-client`, `build-wstp-client`, `build-root-server` BUILD_ONLY),
`$LASTEXITCODE`/`.exe` artifact checks, REAL_COMMS via the reused transport
matrix (no placeholder), no continue-on-error masking, test-owned cleanup,
BUILD_ONLY vs REAL_COMMS vs BLOCKED explicit. Verified green on the R21
commits; SSTP server REAL_COMMS on Windows remains BLOCKED by the Linux-native
Unix API constraint (documented, not faked).

## R23 manifest / P8 final (2026-12-19)

P8 clippy failure was fixed in `1fc4927`; then the fmt gate was normalized
(behavior-preserving rustfmt of 10 pre-existing diffs) in `87910d0`, and a
new **R23** manifest was issued (`docs/R23_P6_BINARY_MANIFEST_20261219.md`):
dev server/client/qa_setup/wstp-e0/wstp-client SHAs (`e623b084…`,
`388d0489…`, `46277e27…`, `6937d5eb…`, `767be889…`), musl release server
`7a547a0d…`, build windows 04:18:07Z (dev) and 04:40:00–04:42:52Z (musl).
R22 SHAs predate fmt and are historical.

Final P8:
- `cargo fmt --all -- --check` rc=0 (gate green).
- `cargo clippy --locked --all-targets -- -D warnings` rc=0.
- Full `cargo test --locked -- --skip idle_30min_tcp_still_works`:
  **386 passed, 0 failed, 7 ignored** across 38 test binaries (includes
  the full `cli_pty` suite 18/18 in this run; the earlier flaky PTY
  failures under parallel load did not recur and are not treated as a
  product leak — emitted TOML contains hashes, not plaintext). The
  30-minute `idle_30min_tcp_still_works` was excluded from this focused
  gate and started separately at `2026-12-19T04:43:03Z`
  (`/home/makoto/build/tmp/p8_idle_long.log`); it was then run separately
  and **passed** (1/0, 1801.93 s), giving the combined
  **387 passed, 0 failed, 7 ignored** across 39 test binaries below.
- Musl release rebuild after fmt: rc=0; static-pie, **no PT_INTERP,
  no DT_NEEDED**, `ldd` statically linked.

## P6 100-cell result (R23 authoritative)

`runs=846 pass=846 fail=0 status_mismatch=0 missing_reconciled=0`
(`/home/makoto/build/tmp/p6_100cell/run4_r23.log`, retained
`/home/makoto/build/tmp/sstp-qa.DNpQET/`); default queue 256, 50 combos,
846 runs. History: R22 clean rerun 846/846 on pre-fmt binaries
(`run3_r21fix.log`); pre-fix first 845/1 HARNESS_ERROR and KEEP=1
843/3 UPLOAD_TIMEOUT at `socks5 262144 par8 rep2 i=2/3/5` (60 s
cap/known long-tail). No integrity mismatches in any run. WSTP 100-cell
grid: not run (gap). Quick R22 q256 on R23 default: 6/6 integrity OK,
0 timeouts, Full 0.0 (`r22_r23_q256_quick`).

## P9 — final status / remaining gaps and next steps

- P6 100-cell: authoritative R23 **846/846**, 0 failures/status/missing.
  WSTP 100-cell size/parallelism grid remains a documented gap.
- P8: fmt/clippy/full-suite green; musl static rebuild clean;
  `idle_30min_tcp_still_works` **passed** (1/0, 1801.93 s; log
  `/home/makoto/build/tmp/p8_idle_long.log`). Combined full suite:
  **387 passed, 0 failed, 7 ignored** across 39 test binaries.
- Known NOT_EXPOSED: WSTP TCP Full, TCP retransmit/progress stalls, queue
  dwell, control-frame impact; short WSTP overlap n (9–11).
- Known BLOCKED/limitation: SSTP server native Windows build/real comms
  (Unix-only APIs; BUILD_ONLY documented); WSTP 100-cell grid not scripted.
- Recommended next (outside this autonomous run, optional): a rate-limited
  WSTP R22 rerun for larger overlap n; a WSTP 100-cell matrix; a dedicated
  front-stopped negative path test; reading/completing the 30-min idle_long
  result when it finishes.
