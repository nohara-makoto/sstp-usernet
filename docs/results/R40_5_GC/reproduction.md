R40.5 reproduction

Prerequisites:
- Reviewer branch review/r40-5-client-close at 697d381e1222adbc01eff66d46e3d74d571d0497
- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-4 (R40.4)
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-5 (socketio-next 0.2.1 + R40_5 patch)
- Client crate SHA256: 531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-5

Smoke test:
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-5
  SMOKE=/home/makoto/wstp-work/logs/r40_5_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-5
  RUN=/home/makoto/wstp-work/logs/r40_5_client_close_50
  python3 scripts/r40_gc.py "$RUN" --run A --reps 50 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$RUN"

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
  WSTP_GC_CLIENT_TRACE=1 (set by r40_gc.py)
