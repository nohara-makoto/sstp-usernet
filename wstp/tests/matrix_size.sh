#!/bin/bash
# R39 matrix runner: per-rep independent harness across variants/modes/sizes.
# Usage: matrix_size.sh <sizeMiB> <reps> [outfile]
set -u
WORK=/home/makoto/wstp-work
REPO=/home/makoto/sstp-client
HARNESS="$REPO/wstp/tests/p1_regressions_payload_rep.sh"
SIZEMI="${1:?size MiB}"; REPS="${2:?reps}"; OUT="${3:-$WORK/results/r39/matrix_${SIZEMI}MiB_x${REPS}.txt}"
SIZE=$((SIZEMI*1024*1024))
mkdir -p "$(dirname "$OUT")"; : > "$OUT"
export TMPDIR="$WORK/tmp" TMP="$WORK/tmp" TEMP="$WORK/tmp"
export PAYLOAD_DIR="$WORK/payloads" SOCKETIO_MEASURE=1 WSTP_MEASURE=1

run_combo() {
  local tag=$1 bin=$2 q=$3 mode=$4
  local log="$OUT.$tag.$mode.tmp"
  echo "##### $tag bin=$bin qcap=$q mode=$mode size=${SIZEMI}MiB reps=$REPS" | tee -a "$OUT"
  YAMUX=1 QCAP="$q" "$HARNESS" "$WORK/builds/target/release/$bin" "$SIZE" "$mode" \
    --reps "$REPS" --tmo 180 > "$log" 2>&1
  local rc=$?
  # Compact per-rep lines + aggregate.
  grep -E '^rep=|^AGGREGATE|^WORK_DIR' "$log" | sed "s/^/[$tag $mode] /" | tee -a "$OUT"
  echo "[$tag $mode] RC=$rc" | tee -a "$OUT"
  echo | tee -a "$OUT"
  # Keep the full log alongside.
  cp "$log" "$OUT.$tag.$mode.log" 2>/dev/null
}

# Y1-A = legacy channel, 256 entries; Y1B4096 = legacy channel, 4096 (max
# accepted by the current CLI; 8192 is rejected with "--queue-capacity must
# be 1..=4096" -- documented, not hidden); Y2 = byte-bounded budget
# (16 MiB / 8192 entries from the default 256x64KiB limits).
run_combo Y1A wstp-y1 256 bidir
run_combo Y1A wstp-y1 256 full-ab
run_combo Y1A wstp-y1 256 bidir-keepopen
run_combo Y1B4096 wstp-y1 4096 bidir
run_combo Y1B4096 wstp-y1 4096 full-ab
run_combo Y1B4096 wstp-y1 4096 bidir-keepopen
run_combo Y2 wstp-y2 256 bidir
run_combo Y2 wstp-y2 256 full-ab
run_combo Y2 wstp-y2 256 bidir-keepopen

echo "MATRIX_DONE $OUT" | tee -a "$OUT"