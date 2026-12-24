R40.8 reproduction

Prerequisites:
- Reviewer branch review/r40-8-peer-close at 3b96a57386971990c69ccffad111c7538d18fceb
- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-8 (R40.7 + R40_8 incremental patch)
  - Base blob socket.rs: c590d81f0365d9b56037c5f3b0ee953807589855
  - After patch socket.rs: 5ea825aa93152acc1d308c44a654dd2f10114ac9
  - Base blob ws.rs: fbcbff127274550587ab75f0e1a40430f38f7d35
  - After patch ws.rs: a010980fee15d5de158e3e8a7f80259ea0c23050
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-8 (fresh socketio-next 0.2.1 + R40_8 patch)
  - Client crate SHA256: 531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-8

Smoke test (PAUSE=0):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-8
  SMOKE=/home/makoto/wstp-work/logs/r40_8_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix PAUSE=0 (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-8
  RUN=/home/makoto/wstp-work/logs/r40_8_pause0_50
  python3 scripts/r40_gc.py "$RUN" --run A --reps 50 --bin "$BIN"

Matrix PAUSE=20 (12 trials):
  RUN=/home/makoto/wstp-work/logs/r40_8_pause20_12
  python3 scripts/r40_gc.py "$RUN" --run C --reps 12 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$RUN"

Half-close + EIO_FIRST (11 trials):
  export WSTP_GC_CLIENT_TRACE=1
  export WSTP_EXPLICIT_WS_DISCONNECT=1
  export WSTP_WS_REPLY_WAIT=1
  HALF=/home/makoto/wstp-work/logs/r40_8_half_close
  python3 scripts/r408_half_close.py "$HALF" --manifest "$EXP/Cargo.toml"

R40.7 recalculated (for comparison):
  OLD=$(mktemp -d)
  cp -a docs/results/R40_7_GC/. "$OLD/"
  python3 scripts/r40_gc.py "$OLD"

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
  WSTP_GC_CLIENT_TRACE=1 (set by r40_gc.py)
  WSTP_EXPLICIT_WS_DISCONNECT=1 (set by WSTP when engineio-fork feature active)
  WSTP_WS_REPLY_WAIT=1 (set by r40_gc.py)
