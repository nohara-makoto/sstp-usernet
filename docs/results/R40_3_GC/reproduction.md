R40.3 reproduction

Prerequisites:
- Reviewer branch review/r40-3-writer-lifecycle at 4c5e47c780c158cea6134a5e2e1bc4283235c3f3
- Fork: /home/makoto/wstp-work/forks/socketioxide-r40-3 (R38 + cumulative R39 patch)
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-3

Smoke test:
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-3
  SMOKE=/home/makoto/wstp-work/logs/r40_3_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-3
  OUT=/home/makoto/wstp-work/logs/r40_3_matrix
  python3 scripts/r40_gc.py "$OUT" --run A --reps 50 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$OUT"

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
