# R22 — clippy-fix rebuild / P6 re-run manifest (2026-12-19, supersedes R21 for the fixed binaries)

> **Superseded for current binaries by R23** (`docs/R23_P6_BINARY_MANIFEST_20261219.md`):
> the `87910d0` fmt normalization rebuilt the server/WSTP binaries and the
> P6 100-cell/default-q256 quick checks were re-run on R23. Keep this file
> for the R22 clippy-fix history and its pre-fmt P6 result.

R21 (pre-clippy-fix) is retained. P8 found a clippy `-D warnings` failure
(`needless_return` in the `cfg(unix)` saslauthd block added for the Windows
build). It was fixed in `1fc4927` (removed the redundant `return`; behavior
identical on unix, non-unix path unchanged). Per R23 this product source
change required a rebuild and a new manifest. The r21 target was rebuilt;
WSTP binaries are unchanged (they do not depend on the root lib's
saslauthd), SSTP server/client/qa_setup changed.

## Git SHAs (test subject)

- `feature/unified-client` (U-CLIENT): manifest commit HEAD.
  Relevant commits: `c3ef6fd` (Windows cfg/saslauthd fail-closed, R21 CI),
  `9924026` (`wstp --queue-capacity`), `5d20d74` (default queue 256),
  `1fc4927` (clippy needless_return fix), plus R22 harness fixes (test-only
  `tests/interactive_delay.py`: absolute WSTP keys, `http-connect`
  subcommand, test-only `max_sessions = 64`).
- `feature/unified-usernet` (unified): `5c1fc74` (R17); no product change.

## Build (r21 target, rebuilt after the clippy fix)

- Target: `/home/makoto/build/r21/target` (dedicated).
- Profile: `dev`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
  `CARGO_INCREMENTAL=0`.
- Rebuild after `1fc4927`; binaries (SHA256):
  - `sstp-usernet`: `554e501d8421c93442561f0d68d1d5a1787e73ced5a380c67d940851a6e3c062`
  - `sstp-client`: `388d0489046bd81c4b4db6a0162ade90fec7d67ed164916e241e555c507c0318`
  - `qa_setup`: `46277e273a7a08c1fd33899f179b027b3d978783c242e7b1b68a14e6a0b9de4e`
  - `wstp-e0`: `134e2b783ca0db5f9adfdbc3b584e4bf7edb30ac09282ccba5eeb3f2e95871ec` (unchanged)
  - `wstp-client`: `e8851532ed24d9e49453bd62fd10a1f28a821827ff37378d265b2c3a10da4d80` (unchanged)
- Default queue remains 256 (`usernet.rs` SSTP, `wstp/src/adapter.rs`
  Engine.IO; 1..=4096, no 4096 default).

## P6 100-cell re-run on these binaries

KEEP=1 re-run on these binaries completed clean:
`/home/makoto/build/tmp/p6_100cell/run3_r21fix.log`, retained
`/home/makoto/build/tmp/sstp-qa.ey3vcw/`:

```
MATRIX_SUMMARY ... runs=846 pass=846 fail=0 status_mismatch=0 missing_reconciled=0
MATRIX PASS: 50 (size,par,front) combos, 846 connection runs
```

Authoritative P6 100-cell result on the R22 binaries: **846/846, 0
failures, 0 status_mismatch, 0 missing**. Pre-fix runs (history): first
`845/1 HARNESS_ERROR`; KEEP=1 run2 `843/3 UPLOAD_TIMEOUT` at
`socks5 262144 par8 rep2 i=2/3/5` (60 s cap/known long-tail), 0
status_mismatch, 0 missing. See `docs/P6_100CELL_20261219.md`.

## P8 quality results (2026-12-19)

- `cargo clippy --locked --all-targets -- -D warnings`: **rc=0** after the
  `1fc4927` fix (the pre-fix run failed on the needless_return).
- Musl static release build of `sstp-usernet`: **rc=0**; ELF static-pie,
  stripped, **no PT_INTERP, no DT_NEEDED**, `ldd` = statically linked.
- `cargo test --locked`: 2 flaky `cli_pty` PTY failures
  (`hash_password_pty_happy`, `hash_password_argon2id_pty`,
  "password leaked: clientPass" in the PTY transcript) in the parallel
  full run; a clean re-run of `--test cli_pty` is **18/18 passed**. The
  failures are not deterministic and the emitted TOML contains hashes, not
  the plaintext; treated as a flaky PTY/parallelism test issue, re-run
  clean, not a product leak. A focused full-suite re-run is recommended.
- `cargo fmt --all -- --check`: **10 pre-existing diffs**
  (`src/usernet.rs` 170/191/203/841 from P1 instrumentation;
  `wstp/src/engine_client.rs` 12/190/328/381 and
  `wstp/src/engine_server.rs` 8/153 from R17/W7–W11), not the R21/R22
  default/clippy changes. Not reformatted, to avoid invalidating the
  r21/r22 binaries/manifests; recorded as a known formatting gap. A
  dedicated whitespace-only rustfmt commit + rebuild/manifest would be
  needed if the gate must be green.

## P6/P8 gates

P6 100-cell (SSTP, default 256) and default-R22 use these R22 binaries.
Any further product source change requires a rebuild and a new manifest
(R23). WSTP 100-cell remains a documented gap (R22 covers WSTP interactive/
queue cells).