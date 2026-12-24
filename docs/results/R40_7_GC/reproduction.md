R40.7 reproduction

Prerequisites:
- Reviewer branch review/r40-7-ws-handshake at 1683992cb00544090f6b3ed1117457b12f928065
- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-7 (R40.4 + R40_7 incremental patch)
  - Base blob ws.rs: 0d5aef501e6e322141690d6315dda6a4159b4db5
  - After patch blob ws.rs: fbcbff127274550587ab75f0e1a40430f38f7d35
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-7 (fresh socketio-next 0.2.1 + R40_7 patch)
  - Client crate SHA256: 531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-7

Smoke test:
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-7
  SMOKE=/home/makoto/wstp-work/logs/r40_7_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-7
  RUN=/home/makoto/wstp-work/logs/r40_7_ws_handshake_50
  python3 scripts/r40_gc.py "$RUN" --run A --reps 50 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$RUN"

R40.6 recalculated (for comparison):
  OLD=$(mktemp -d)
  cp -a docs/results/R40_6_GC/. "$OLD/"
  python3 scripts/r40_gc.py "$OLD"

Half-close test (10 trials):
  export WSTP_GC_CLIENT_TRACE=1
  export WSTP_EXPLICIT_WS_DISCONNECT=1
  export WSTP_WS_REPLY_WAIT=1
  cargo test --offline --manifest-path $EXP/Cargo.toml -p wstp-experimental --features $FEATURES --lib r407_ws_half_close -- --ignored --nocapture

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
  WSTP_GC_CLIENT_TRACE=1 (set by r40_gc.py)
  WSTP_EXPLICIT_WS_DISCONNECT=1 (set by WSTP when engineio-fork feature active)
  WSTP_WS_REPLY_WAIT=1 (set by r40_gc.py)
