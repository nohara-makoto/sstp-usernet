# R21 — P6/R22-default binary manifest (2026-12-19, supersedes R19/R20 for the default-256 candidate)

R19/R20 manifests are retained for history. After R22, the source default
inject/Engine.IO queue was changed 64 → 256 (commit `5d20d74`, based on the
R22 q256/q512 results: q256 removes the q64 same-front Full/1 s outlier
with no p50/p95 regression; 512 is the high-load candidate; no 4096). A
rebuild and a new manifest are required by R23. All P6 100-cell and
default-R22 measurements use these r21 binaries.

## Git SHAs (test subject)

- `feature/unified-client` (U-CLIENT): manifest commit HEAD.
  Relevant product commits:
  - `c3ef6fd` — cfg-only Unix APIs / saslauthd fail-closed (Windows build),
    R21 workflow REAL_COMMS fix.
  - `9924026` — `wstp --queue-capacity` (1..=4096, default was 64; r21
    default 256 via the adapter constant).
  - `5d20d74` — default queue 256 (`usernet.rs` SSTP inject default and
    `wstp/src/adapter.rs` Engine.IO default); R22 WSTP harness fixes
    (http-connect subcommand, absolute key paths, test-only max_sessions
    64) are in `tests/interactive_delay.py`, not product runtime.
- `feature/unified-usernet` (unified): `5c1fc74` (R17); no product change
  for R21.

## Build (fresh, dedicated target)

- Target: `/home/makoto/build/r21/target` (dedicated; not r19/r20/P0/unified).
- Profile: `dev`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
  `CARGO_INCREMENTAL=0`.
- Build window: start in `/home/makoto/build/tmp/r21_build_start.txt`; end
  `2026-12-19T03:20:58Z`.
- Binaries (SHA256):
  - `sstp-usernet`: `77e91ee77009ec15858636b26d223bb8aea4e6c4e1b90e0446d0b867465e7572`
  - `sstp-client`: `e6f6a7b6a35a9bbd808889d78298db0d857aa9d15878f113fc6d98483352b408`
  - `qa_setup`: `7e8223b0737e9d563fca252205d6e6ffda451c5ba3d20032f5f78a8b68034587`
  - `wstp-e0`: `134e2b783ca0db5f9adfdbc3b584e4bf7edb30ac09282ccba5eeb3f2e95871ec`
  - `wstp-client`: `e8851532ed24d9e49453bd62fd10a1f28a821827ff37378d265b2c3a10da4d80`

## Effective queue / feature presence

- SSTP default: **256** (`SSTP_USERNET_INJECT_QUEUE_CAP`, 1..=4096; R22
  overrode 64/256/512; r21 default 256). WSTP default: **256**
  (`--queue-capacity`, 1..=4096; r21 default via
  `adapter::DEFAULT_QUEUE_CAPACITY`). R22 measured 64/256/512 explicitly.
- r21 quick R22 SSTP q256 (override = new default): 6/6 conditions
  `integrity_ok=true`, 0 timeouts, Full 0.0.
- Root lib tests: 204 passed / 0 failed (after the default edit).
- R17 markers and R15/R16 sampler markers remain present (as in R19/R20).

## P6/R22 gate

P6's 100-cell SSTP matrix and default-R22 use `/home/makoto/build/r21/target/debug/*`
and record these SHA256 values plus the Git SHAs. The P6 100-cell was
started with the r21 binaries and the **default queue 256** (no queue
override); its result is appended to `docs/P6_100CELL_20261219.md` and this
manifest when it completes. If any product source changes again, rebuild
and issue R22+ before measuring; do not mix r19/r20/r21 binaries in one
result set. The WSTP 100-cell size/parallelism grid remains a documented
gap (R22 covers WSTP interactive/queue cells; the qa_suite matrix is
SSTP-only).