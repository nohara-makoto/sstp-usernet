# R23 — fmt-normalization rebuild / P6 re-run manifest (2026-12-19, supersedes R22 for current binaries)

R22 (clippy-fix build) is retained for history. P8 found
`cargo fmt --all -- --check` had **10 pre-existing diffs** (P1/R17-era
formatting in `src/usernet.rs` and the WSTP engine files), not from the
R21/R22 changes. Rather than leave the fmt gate red, commit `87910d0`
applied rustfmt normalization to those pre-existing diffs
(behavior-preserving; 28 insertions/33 deletions across `src/usernet.rs`
and `wstp/src/engine_client.rs` / `engine_server.rs`; no logic change).
Per R23 this product source change required a rebuild and a new manifest.
The P6 100-cell and default-R22 quick checks were re-run on these R23
binaries. Any further product source change requires a rebuild and a new
manifest (R24) before measuring; r19/r20/r21/r22/r23 binaries are not
mixed in one result set.

## Git SHAs (test subject)

- `feature/unified-client` (U-CLIENT): manifest commit HEAD `87910d0`.
  Relevant commits:
  - `c3ef6fd` — cfg-only Unix APIs / saslauthd fail-closed (Windows build),
    R21 workflow REAL_COMMS fix.
  - `9924026` — `wstp --queue-capacity` (1..=4096; r21 default 256 via
    the adapter constant).
  - `5d20d74` — default queue 256 (`usernet.rs` SSTP inject default and
    `wstp/src/adapter.rs` Engine.IO default).
  - `1fc4927` — clippy needless_return fix (P8).
  - `87910d0` — rustfmt normalization of the 10 pre-existing diffs
    (P8; behavior-preserving).
  - `881dca3` — test-only R22 harness fixes (`tests/interactive_delay.py`:
    WSTP load `max_sessions=64`; `tests/echo_line_server.py`: TCP_NODELAY)
    and the P5 doc. No product binary change from this commit.
- `feature/unified-usernet` (unified): `5c1fc74` (R17); no product change.

## Build (r23, dedicated target `/home/makoto/build/r21/target`)

- Profile: `dev`, `CARGO_PROFILE_DEV_DEBUG=0`,
  `CARGO_PROFILE_TEST_DEBUG=0`, `CARGO_INCREMENTAL=0` for the dev binaries.
- Dev rebuild after `87910d0`: started `2026-12-19T04:18:07Z`; all five
  dev binaries rebuilt/verified before clippy/tests (04:19–04:2xZ).
- Dev binaries (SHA256):
  - `sstp-usernet`: `e623b0840ed4a7c235e9aea3bb3270aec3dcf90f9f280e4740a7e8c785d12717`
  - `sstp-client`: `388d0489046bd81c4b4db6a0162ade90fec7d67ed164916e241e555c507c0318`
    (unchanged by rustfmt; it does not link the reformatted root/WSTP
    engine code in this build)
  - `qa_setup`: `46277e273a7a08c1fd33899f179b027b3d978783c242e7b1b68a14e6a0b9de4e`
    (unchanged)
  - `wstp-e0`: `6937d5ebe0337322baff773fbc6d36e941a0f66833a9ae3d5f6ac69f5cc3cee0`
  - `wstp-client`: `767be889bfc858722db76d8bf3a4421440bccbce649d5beb749fa24fcd2579cb`
- Musl release rebuild after fmt: `2026-12-19T04:40:00Z`–`04:42:52Z`,
  `cargo build --release --locked --target x86_64-unknown-linux-musl
  --bin sstp-usernet`, rc=0. ELF static-pie, stripped, **no PT_INTERP,
  no DT_NEEDED**, `ldd` statically linked. SHA256:
  `7a547a0d4f134ae2a2501beb46bc384eb2a2a38485afd57254adeb3b389ef78b`.

## Effective queue / feature presence

- SSTP default: **256** (`SSTP_USERNET_INJECT_QUEUE_CAP`, 1..=4096; R22
  overrode 64/256/512; r23 default 256). WSTP default: **256**
  (`--queue-capacity`, 1..=4096; r23 default via
  `adapter::DEFAULT_QUEUE_CAPACITY`). R22 measured 64/256/512 explicitly.
- R23 quick R22 SSTP q256 (override = new default): 6/6 conditions
  `integrity_ok=true`, 0 timeouts, Full 0.0 (see below).
- R17 markers and R15/R16 sampler markers remain present (as in R19–R22).

## P8 quality (final, on R23 source/binaries)

- `cargo fmt --all -- --check`: **rc=0** (gate green; the 10 pre-existing
  diffs were normalized in `87910d0`).
- `cargo clippy --locked --all-targets -- -D warnings`: **rc=0**.
- `cargo test --locked -- --skip idle_30min_tcp_still_works`: **386 passed,
  0 failed, 7 ignored** across 38 test binaries (includes the full
  `cli_pty` suite 18/18 in this run; the earlier flaky PTY failures were
  a parallel-load artifact and did not recur). `idle_30min_tcp_still_works`
  is an existing 30-minute soak and was excluded from this focused gate;
  it was started separately at `2026-12-19T04:43:03Z`
  (`/home/makoto/build/tmp/p8_idle_long.log`) and **passed**:
  `test idle_30min_tcp_still_works ... ok`, 1 passed / 0 failed,
  1801.93 s (~30 min). Combined with the focused run, the full suite is
  **387 passed, 0 failed, 7 ignored** across 39 test binaries.
- Musl release rebuild after fmt: rc=0, static checks clean (see above).

## P6 100-cell on R23 (authoritative)

`/home/makoto/build/tmp/p6_100cell/run4_r23.log`, retained
`/home/makoto/build/tmp/sstp-qa.DNpQET/` (`matrix.tsv`, `cells.status`,
client/server/echo logs):

```
MATRIX_SUMMARY fronts=socks5 http base_cells_per_front=25 combos=50
  runs=846 pass=846 fail=0 status_mismatch=0 missing_reconciled=0
MATRIX PASS: 50 (size,par,front) combos, 846 connection runs
```

**846/846 PASS, 0 failures, 0 status_mismatch, 0 missing_reconciled** on
the R23 binaries (default queue 256, no override). Pre-fix/history:
first run `845/1 HARNESS_ERROR`; KEEP=1 run2 `843/3 UPLOAD_TIMEOUT` at
`socks5 262144 par8 rep2 i=2/3/5` (60 s cap/known long-tail), 0
status_mismatch, 0 missing; R22 clean rerun `846/846` on pre-fmt binaries.
No INTEGRITY_MISMATCH/partial-body/corruption in any run; completed runs
pass per-cell SHA/observation. WSTP 100-cell size/parallelism grid remains
a documented gap (R22 covers WSTP interactive/queue cells; the qa_suite
matrix is SSTP-only).

## Default R22 q256 quick on R23

`/home/makoto/build/tmp/r22_r23_q256_quick/` (quick mode, 6 conditions):
`integrity_failures=0`, 0 timeouts, Full 0.0, all conditions
`integrity_ok=true`; default queue 256, no override. This is a quick
default-binary validation; the full R22 dataset remains the r20-measured
64/256/512 matrix (default 256 equals the r21/r23 default cap).

## Superseded / next

R22 manifest SHAs (`554e501d…`/`388d0489…`/`46277e27…`/
`134e2b78…`/`e8851532…`) predate `87910d0` and are historical. If any
product source changes again, rebuild affected binaries and issue R24
before measuring; do not mix manifests in one result set.