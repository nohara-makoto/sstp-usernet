R40.4 reproduction

Prerequisites:
- Reviewer branch review/r40-4-close-cancellation at 0fe29d63bcc79e1321e196b721ee1d93346f8df5
- Fork: /home/makoto/wstp-work/forks/socketioxide-r40-4 (R38 + cumulative R39 patch)
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-4

Smoke test:
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-4
  SMOKE=/home/makoto/wstp-work/logs/r40_4_smoke
  python3 scripts/r40_gc.py "$SMOKE" --run A --reps 1 --bin "$BIN"

Matrix (50 trials):
  BIN=/home/makoto/wstp-work/builds/target/release/wstp-r40-4
  OUT=/home/makoto/wstp-work/logs/r40_4_matrix
  python3 scripts/r40_gc.py "$OUT" --run A --reps 50 --bin "$BIN"

Replay / aggregation:
  python3 scripts/r40_gc.py "$OUT"

R40.3 recalculated (for comparison):
  OLD=$(mktemp -d)
  cp -a docs/results/R40_3_GC/. "$OLD/"
  python3 scripts/r40_gc.py "$OLD"

Environment variables (set by env.sh):
  TMPDIR=/home/makoto/wstp-work/tmp
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target
  PAYLOAD_DIR=/home/makoto/wstp-work/payloads
  R39_RCVBUF=8388608
  WSTP_GC_DEADLINE_SEC=10 (set by harness)
