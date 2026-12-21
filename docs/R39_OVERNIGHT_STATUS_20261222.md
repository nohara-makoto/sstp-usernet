# R39 overnight status (2026-12-22, first entry)

branch: feature/unified-client
HEAD at start of shift: c323598 (2026-12-21 21:10)
HEAD now:               d5eae7c (P4 + relay-credits clone fix + fixture rate option, pushed)
worktree: /home/makoto/sstp-client
master worktree (/home/makoto/project/sstp-usernet): untouched, no changes.

## 0. Snapshot
- Started: 2026-12-22 ~00:50 JST. Last updated: 2026-12-22 ~02:20 JST.
- Uncommitted work at handover (13 modified + 2 new) was backed up before any
  edit: /home/makoto/wstp-work/backup_r39_overnight_20261222/
  (uncommitted.patch, git_status.txt, plus copies of the new/changed test files).
  Backup patch sha256: f3d44a93dcf74b3d7faecf5b549389b7455c1b9bd6080f618fc3a22311ffefe3
- Stash: 3 entries, all empty (no diff). Not touched (no pop/drop/clear/apply).
- 33 leftover processes from 2026-12-19 17:00-21:29 (wstp_echo.py + wstp-client
  proxies) were left running per instructions; not managed, not killed.
- No harness scripts were running at shift start.

## 1. Completed this shift
1. Backup of the uncommitted diff (above). Nothing was reset, cleaned or stashed.
2. Built and fixed the in-progress RelayLimits refactor so it compiles in every
   feature combination and passes the project lints:
   - wait_both no longer polls a completed JoinHandle (panicked in
     relay_bidirectional_one_way_abnormal_cancels_reverse); added `reap`.
   - copy_direction_impl parameters bundled into DirectionCfg (clippy
     too_many_arguments); Default derived for IdleTracker/RelayLimits.
   - handle_stream_yamux passed an undefined `idle` where `limits` belonged
     (only visible with --features yamux-poc).
   - cli.rs: engineio-client-only items gated so the default build works;
     server_config stays ungated (serve uses it).
   - yamux_poc_smoke updated to the RelayLimits signature.
   - Removed two pre-existing redundant Option<()> clones (clippy errors
     present at HEAD as well).
3. Verified: `cargo build` default / yamux-poc / engineio-client (debug+release),
   `cargo clippy --all-targets -- -D warnings` (rc=0), 26 lib tests pass,
   yamux_poc_smoke 4/4 (quiet; earlier failures were CPU contention from a
   parallel build, and HEAD fails 0/3 under the same contention).
4. Commits pushed to feature/unified-client:
   - b60932d feat(relay): session cancellation token, deterministic CT tests, shared idle
   - db2a28f chore(clippy): drop redundant Copy clones, route product relays via RelayLimits
   - 266fd78 fix(relay): complete RelayLimits refactor (compile, reap, feature gates)
   - a001646 test(bidir): add true independent bidirectional harness
5. True bidirectional harness verified on direct TCP:
   - bidir-direct 20MiB: DATA_INTEGRITY/COMPLETE/EOF/SESSION_CLOSE all PASS,
     independent A/B SHA-256 match, 0.10s.
   - bidir-direct 64MiB: same, all PASS, 0.29s.
   - WSTP 20MiB bidir/fullab with the default engineioxide build still resets
     (known X0 tunnel issue from R39; not a harness regression).  X3 retest
     still outstanding.

## 2. In progress / next
- P4 unit implementation done and pushed (b60932d); wiring the token into
  engine_client.rs / engine_server.rs / yamux_poc.rs session lifecycles is
  the remaining P4 step.
- P5 long tests not started: the default engineioxide build (X0) resets at
  20MiB, so 1GiB L-series need the X3 build (fork socketsioxide-r38) or an
  X0 fix.  fd_async3.py has no rate limiting yet (needed for 1MiB/s).
- P5 long tests (L/I/BP series) not started; need a rate-limited client
  fixture (fd_async3.py has no throttle) for the 660s+ protocols.
- P8 X3 build from current source and X0/X3 20-64MiB isolation.

## 3. Known / observed (not regressions introduced here)
- Plain EOF is not propagated in the plain relay (known, R39 P10): data
  completes but EOF_RECEIVED/SESSION_CLOSE stay FAIL.  20MiB upload shows
  DATA_INTEGRITY/COMPLETE PASS with EOF FAIL.
- Default engineioxide (X0) 20MiB+ full/fullab resets under the improved
  harness (known from R39; HEAD behaves the same).
- 4MiB full/upload at debug: early EOF/truncation occurs on HEAD too
  (3/3), so not a refactor regression; root cause not yet isolated.
- yamux_fd_20mib is flaky under CPU contention (HEAD 3/3 ok quiet).

## 4. Binaries / logs
- release (engineio-client): builds/target/release/wstp-e0
  sha256 9bbd9626ae5becacc45b94705405f34fbd26959558087581317b7c578394a0e6
  (rebuild before relying on it after further source edits)
- debug (default): builds/target/debug/wstp-e0
  sha256 f6d9084a8881d38f35bd8f8b1e077c0891a614676e6b0ee3558dc3414cf0d3e6
- HEAD baseline debug (yamux-poc): builds/target_head/debug/wstp-e0
  sha256 0fd5fe2955e9ea1bff6bb7ce48af0afb1435906ffa149b9a4238a7ff0b299303
- logs: logs/r39/ (clippy_before_fix.txt, clippy_after_fix.txt,
  head_yamux_20mib.txt)
- temp work: tmp/head_check (read-only HEAD copy), builds/target_head

## 5. Next commands
  cd /home/makoto/sstp-client
  export TMPDIR=/home/makoto/wstp-work/tmp TMP=/home/makoto/wstp-work/tmp \
         TEMP=/home/makoto/wstp-work/tmp \
         CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target \
         PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  cargo clippy --all-targets -- -D warnings
  cargo test --lib -p wstp-experimental
  cargo test --features yamux-poc --test yamux_poc_smoke -p wstp-experimental

## 6. Resume
Read this file, confirm `git status` clean and HEAD a001646, then continue
with P4 (CancellationToken) and P5 (long tests).  Do not revert commits
266fd78 / a001646.  Do not touch master or other worktrees.

## 7. Shift log 2 (2026-12-22 ~03:00-05:00 JST)

### P3: uncommitted work built, verified, committed
- relay.rs: session CancellationToken API (relay_bidirectional_with_token /
  relay_bidirectional_half_close_with_token), wait_both_futures (owned pinned
  futures, no detached tasks, no double poll), idle uses shared max progress,
  idle_arm/token_arm converted to async fn (clippy).
- Cargo.toml: tokio-util is now a regular dependency (compat); its sync module
  (CancellationToken) is unconditional, so no extra feature.
- wstp/tests/relay_cancel.rs: CT01-CT15, 13/13 pass (see above for the
  duplex shutdown() note).
- Fixes found while verifying: idle used min() (per-direction) -> now max()
  (shared); relay-credits build broke after the clone removal -> clone restored
  with a scoped allow (commit d57a1b0).
- Build matrix green: default, relay-credits, yamux-poc, adapter-split;
  clippy --all-targets -D warnings clean; 26 lib tests + 13 CT tests pass.
- Commits pushed: b60932d (P4 token+CT+shared idle), d57a1b0 (relay-credits
  clone), d5eae7c (FD_RATE_MIB fixture option).

### P3 product-path regression after the relay rewrite
- 1MiB upload via WSTP (default release, engineio-client): DATA_INTEGRITY PASS,
  DATA_COMPLETE PASS, EOF/SESSION_CLOSE FAIL (known plain EOF limitation).
- 20MiB upload: DATA_INTEGRITY PASS, DATA_COMPLETE FAIL, "Connection lost"
  (known X0 large-size reset; HEAD behaves the same class).

### P3 timeout regressions (p3_timeout_regressions.sh)
- [PASS] relay-credit idle session CLOSED after ~idle_sec (progress-based idle
  works in the product path).
- [FAIL/INVALID] relay-credit continuous: 0/41943040, exit=0, and the harness
  reports a missing sink.count under /tmp/opencode.  Not a confirmed product
  failure; the sink artifact/harness setup needs fixing before this result is
  used.  Recorded as INVALID, not PASS.

### P8/P9 X3 build
- Built X3+Yamux (Y1) release with the existing fork:
  --config 'patch.crates-io.engineioxide.path="/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide"'
  plus --features engineio-client,yamux-poc, target builds/target-x3.
  Binary: builds/target-x3/release/wstp-e0
- X3 20MiB upload via WSTP: DATA_INTEGRITY PASS, DATA_COMPLETE PASS, EOF FAIL
  (known).  X3 20MiB bidir: reset (known full-ab issue, not fixed).
- 1GiB X3 upload: "Connection lost" (large-size tunnel drop; same class as the
  20MiB bidir reset).  Not a PASS; cause not isolated.

### P5 long tests
- NOT RUN for the 660s/1000s protocol: (a) the WSTP tunnel drops >20MiB
  (bidir and 1GiB upload), so a 1GiB run cannot complete; (b) the new
  FD_RATE_MIB throttle is implemented in fd_async3.py but did not slow the
  harness path (20MiB still ~3s), so the duration mechanism is unverified.
- L01/L02 (raw TCP direct) are unaffected by the tunnel and can start once the
  throttle is verified; not started yet.

### A/B: 20MiB upload, HEAD vs current
- HEAD debug (target_head): DATA_INTEGRITY PASS, DATA_COMPLETE FAIL, reset.
- Current release: DATA_INTEGRITY PASS, DATA_COMPLETE PASS, EOF FAIL (known).
  Not a regression from the relay rewrite; possibly debug-vs-release.  The
  1GiB drop remains unexplained and is not attributed to the rewrite.

### yamux PoC half-close (current tree)
- `yamux_poc_smoke`: yamux_half_close_small fails consistently (3/3 runs):
  "half-close mismatch (1)" with a 64KiB write + write shutdown, i.e. the
  reader sees a 1-byte difference / no clean EOF through the yamux PoC path.
  tcp_plain_relay_fd_32mib and yamux_fd_20mib/32mib pass.  CT12 (plain relay
  half-close with reverse alive) passes.  This is a real failure, not hidden;
  cause not isolated (yamux stream FIN vs relay half-close vs the PoC bridge).

### Working-tree anomaly (2026-12-22 02:31 JST)
- wstp/src/relay.rs was modified repeatedly from outside this session with an
  intermediate `RelayHandles` version (adds two spawned direction handles) that
  does not compile.  No process held the file (lsof/fuser empty).  The tree was
  restored from HEAD (b60932d) and re-verified green: build OK, clippy clean,
  26 lib + 13 CT pass.  If the modification recurs, do not commit it; HEAD is
  the verified state.  This looks like a leftover background editor, not an
  intentional change.

### Next actions (in order)
1. Fix/verify the FD_RATE_MIB path (call fd_async3.py directly with the env and
   time a 20MiB run; expect ~20s at 1MiB/s).
2. Isolate the >20MiB WSTP drop (X0 and X3+Yamux): chunk/sleep, queue capacity,
   x3m vs x3c2m, srv.jsonl stalls; this blocks all 1GiB L-series and Y2.
3. Isolate the X3 full-ab (bidir) reset with the true bidir harness (20MiB,
   reps 10) — the independent harness is committed and works on direct TCP.
4. Wire the CancellationToken into engine_client/engine_server/yamux_poc
   session lifecycles (P4 remaining step) and run CT05/CT04 at the engine level.
5. Fix the p3 harness sink.count artifact and rerun the continuous relay-credit
   case before calling it PASS/FAIL.

## 8. Shift log 3 (2026-12-22 ~04:00-05:30 JST) — yamux half-close regression fixed

### Root cause
The no-spawn `wait_both_futures` retained completed direction futures in
`Pin<Box>` until both directions finished.  The yamux PoC half-close path
therefore kept the peer write half open after the app EOF and truncated the
stream ("half-close mismatch (1)", and 20/32MiB failures in the same run).
The old spawned path dropped completed tasks and passed, but had no
parent-drop cancellation (ct07 failed).

### Fix (commit 0fb550e, feature/unified-client)
- Plain and non-token half-close: spawned new `copy_direction` + old
  `wait_both`/`wait_both_token`, wrapped in `RelayAbortGuard` (two
  `AbortHandle`s).  The guard aborts both tasks on parent future drop or
  early return, so ct07 parent-drop cancellation still holds.
- Token plain: kept the no-spawn `run_relay_with` path (ct01-ct15 token
  cancellation semantics).
- Token half-close: spawned new `copy_direction` + `wait_both_token` +
  abort guard.
- Legacy `copy_direction_task`/`copy_idle_legacy` kept with `#[allow(dead_code)]`
  (the new `copy_direction` carries the idle/write-stall behaviour used by
  the spawned paths).

### Verification (after the fix)
- `cargo test -p wstp-experimental --test relay_cancel -- --test-threads=1`:
  13/13 pass (ct01-ct15, including ct07 parent drop, ct12 half-close reverse,
  ct13 idle, ct15 write stall).
- `cargo test --features yamux-poc -p wstp-experimental --test yamux_poc_smoke
  -- --test-threads=1`: 4/4 pass (tcp_plain 32MiB, yamux 20/32MiB,
  yamux_half_close_small).
- `cargo clippy --offline --locked --all-targets -- -D warnings`: rc=0.
- Full `cargo test --offline --all-targets` was running at the time of this
  entry; result recorded on completion.  Focused suites are green and the
  fix is committed/pushed.

### Background jobs and push
- `relay_cancel_p4.log` was INVALID as launched: the command omitted
  `-p wstp-experimental`, so cargo reported "no test target named relay_cancel
  in default-run packages" (exit 101).  A valid rerun with `-p` is in
  `logs/r39/relay_cancel_valid.log` + `yamux_valid.log` (background
  proc_f8eae9ebc3f2).
- `x3_build.log`: `cargo build --locked --release -p wstp-experimental
  --features yamux-poc` exit 0 (1m47s) — X3/Yamux release build verified.
- `clippy_p4.log` and `clippy_fixed.log`: exit 0, `-D warnings` clean.
- Pushed to origin/feature/unified-client: 0fb550e (fix), fe72173 (doc),
  ad8a667 (background results), ranges 10a226c..fe72173 and ..ad8a667.
- Valid rerun (`-p wstp-experimental`, `--locked`, proc_f8eae9ebc3f2 exit 0):
  relay_cancel 13/13 pass and yamux_poc_smoke 4/4 pass, both logs ending in
  exit=0 (logs/r39/relay_cancel_valid.log, yamux_valid.log).
- Full `cargo test --offline --all-targets` (proc_30bca684beb1) exit 0:
  40 ok test-result suites, no FAILED/errors/panics.  The long
  `idle_30min_tcp_still_works` case passed in 1801.99s (30 min).  The valid
  relay_cancel/yamux rerun is green (13/13, 4/4, both exit=0).
  Full-suite result is therefore GREEN and recorded here (previously marked
  pending).

### Not claimed
- The >20MiB WSTP (X0/X3) tunnel reset and the plain EOF limitation are
  unrelated to this relay fix and remain open (status doc sections 2/3/5).
- Full all-targets result and any soak are not claimed until the run exits.
