# R20 — P6/R22 binary manifest (2026-12-19, supersedes R19 for R22/P6)

R19 manifest is retained for history. A product code change after R19
(`wstp --queue-capacity`, commit `9924026`) required a rebuild and a new
manifest per R23. All R22/P6 measurements must use these r20 binaries, not
the r19 ones.

## Git SHAs (test subject)

- `feature/unified-client` (U-CLIENT): manifest commit HEAD.
  Relevant product commits:
  - `c3ef6fd` — cfg-only Unix APIs / saslauthd fail-closed (Windows build),
    R21 workflow REAL_COMMS fix.
  - `9924026` — `wstp --queue-capacity` (bounded 1..=4096, default 64) for
    `serve`/`socks5`/`http-connect`/`connect`.
- `feature/unified-usernet` (unified): `5c1fc74` (R17); no product change
  for R20.
- Cherry-pick mapping into U-CLIENT remains: W7–W11 `b207156` ← `9128cae`,
  inject instrumentation `6b277a2` ← `779735f`, per-session/Drop `3756f4f`
  ← `fe789c9`, R17 `7a7e848` ← `5c1fc74`.

## Build (fresh, dedicated target)

- Target: `/home/makoto/build/r20/target` (dedicated; not r19/P0/unified).
- Profile: `dev`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
  `CARGO_INCREMENTAL=0`.
- Build window: start `2026-12-19T02:29:14Z`; end
  `2026-12-19T02:31:03Z`.
- Binaries (SHA256):
  - `sstp-usernet`: `c944e10505a6e14fd64124ba725413362ad0bed149356f755b66711736b6a3d8`
  - `sstp-client`: `e6f6a7b6a35a9bbd808889d78298db0d857aa9d15878f113fc6d98483352b408`
  - `qa_setup`: `7e8223b0737e9d563fca252205d6e6ffda451c5ba3d20032f5f78a8b68034587`
  - `wstp-e0`: `2c5494d78ecd7738a1d9a73d839aa249b2a484788587a29b452b28b36c817d85`
  - `wstp-client`: `5e2bb7359029e632b2ae2b918e0a6d9c52bdf79f6ad886116fe958841f2fa9e3`

## Effective queue / feature presence

- SSTP: `SSTP_USERNET_INJECT_QUEUE_CAP` (1..=4096, default 64); R22 sets
  64/256/512 per condition.
- WSTP: `--queue-capacity` on `serve`, `socks5`, `http-connect`, `connect`
  (1..=4096, default 64); R22 sets 64/256/512 on both server and fronts.
  Both are bounded and separate from the Engine.IO frame/message limits.
- R17 markers present: `drain_emit_bounded`, `OUTBOUND_DRAIN_GRAPH`/
  `OUTBOUND_DRAIN_GRACE`, watchdog abort, server `try_send` drain, W10
  abort-on-error, W11 dropped-reply counter.
- R15/R16 sampler markers: `smaps_rollup` Pss/Private_Dirty/Anonymous in one
  read; `os_tw_host`/`os_tw_test_ports`/`tw_pid_matched`/`smoltcp_tw=
  NOT_EXPOSED` columns.
- Freshness: r20 binaries built after the above commits in the dedicated
  r20 target; no stale r19 binaries are used for R22/P6.

## P6/R22 gate

P6's 100-cell matrix and R22 must use `/home/makoto/build/r20/target/debug/*`
and record these SHA256 values plus the Git SHAs in their results. If any
product source changes again, rebuild and issue R21+ (or a new manifest)
before measuring; do not mix r19/r20 binaries in one result set.