R40.6 reproduction

Prerequisites:
- Reviewer branch review/r40-6-client-disconnect at eef6de491c452b6acc3271ec5af7d0c65d4d9dcb
- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-4 (R40.4)
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-5 (R40.5)
- Client crate SHA256: 531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-6

Smoke test:
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-6
  SMOKE=/home/makoto/wstp-work/logs/r40_6_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-6
  RUN=/home/makoto/wstp-work/logs/r40_6_disconnect_50
  python3 scripts/r40_gc.py "$RUN" --run A --reps 50 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$RUN"

R40.5 recalculated (for comparison):
  OLD=$(mktemp -d)
  cp -a docs/results/R40_5_GC/. "$OLD/"
  python3 scripts/r40_gc.py "$OLD"

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
  WSTP_GC_CLIENT_TRACE=1 (set by r40_gc.py)
  WSTP_EXPLICIT_WS_DISCONNECT=1 (set by WSTP when engineio-fork feature active)
