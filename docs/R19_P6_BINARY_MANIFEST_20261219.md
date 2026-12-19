# R19 — P6 binary/manifest gate (2026-12-19)

## Git SHAs (test subject)

- `feature/unified-client` (U-CLIENT): `3e13027` (HEAD at manifest time).
- `feature/unified-usernet` (unified): `5c1fc74` (R17).
- Cherry-pick mapping into U-CLIENT (common fixes now present):
  - `b207156` ← unified `9128cae` (W7–W11)
  - `6b277a2` ← unified `779735f` (inject run-duration/queue cap)
  - `3756f4f` ← unified `fe789c9` (per-session stats/Drop/log target)
  - `7a7e848` ← unified `5c1fc74` (R17 bounded drain/watchdog/tests)
- U-CLIENT also carries P0–P4/R15–R18 client/harness commits
  (`f99a9c6`, `87c1dde`, `29caf9d`, `32522c0`, `5c4d160`, `3db9758`,
  `0254560`, `3e13027`).

## Build (fresh, dedicated target)

- Target: `/home/makoto/build/r19/target` (dedicated; not the P0/unified targets).
- Profile: `dev`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
  `CARGO_INCREMENTAL=0`.
- Build window: start `2026-12-19T01:52:13Z`; final server build end
  `2026-12-19T01:55:01Z` (client/qa_setup 10:54Z, wstp-e0 10:52Z local).
- Binaries (SHA256):
  - `sstp-usernet`: `047d75b9ee04a85adc211d67a79c132512c35e504e42671ffe17def06d23f018`
  - `sstp-client`: `b2fa60d2f73d3983429b755b2b621754063432eac8ade64f016c8e4a5435bfd4`
  - `qa_setup`: `ccdace5f417b210c473be371daad72156ad64ab67d4886598ed2a8779df682af`
  - `wstp-e0`: `9e6714c545eceaa3f9da265a1992f6a7a99d3381796eb24855d3dbb419bb3119`

## Effective inject queue / feature presence

- Default effective queue: **64** (`SSTP_USERNET_INJECT_QUEUE_CAP` default;
  bounded 1..=4096). R18 overrides 256/512 per run via the environment.
- R17 markers present in U-CLIENT source: `drain_emit_bounded`,
  `DrainOutcome`, `OUTBOUND_DRAIN_GRACE`, watchdog abort (engine_client),
  server `try_send` drain (engine_server), W10 abort-on-error (relay),
  W11 dropped-reply counter (relay).
- R15/R16 sampler markers: `smaps_rollup` Pss/Private_Dirty/Anonymous read,
  `os_tw_host`/`os_tw_test_ports`/`tw_pid_matched`/`smoltcp_tw` columns.
- Freshness: binaries built after the above commits in the dedicated r19
  target; no stale P0/unified binaries are used for R18/P6.

## P6 gate

P6 must use `/home/makoto/build/r19/target/debug/{sstp-usernet,sstp-client,qa_setup,wstp-e0}`
and record these SHA256 values plus the Git SHAs in its results. Do not use
the older P0/unified binaries. If any source changes, rebuild r19 and update
this manifest/SHA256 before P6.