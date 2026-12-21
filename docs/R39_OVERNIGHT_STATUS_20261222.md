# R39 overnight status (2026-12-22, first entry)

branch: feature/unified-client
HEAD at start of shift: c323598 (2026-12-21 21:10)
HEAD now:               b60932d (P4 relay token + CT tests, pushed)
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