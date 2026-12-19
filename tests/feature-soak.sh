#!/usr/bin/env bash
# Feature-enabled short soak: repeatedly exercise PAP/Argon2id,
# saslauthd mock, and VXLAN mock-VTEP integration paths for a bounded
# duration, recording iteration count and failures. This evidences
# churn stability of the NEW features only; it is not the MS-CHAPv2
# soak (tests/soak-local.sh) and not a long soak.
#
# Usage: bash tests/feature-soak.sh [SECONDS]   (default 240)
set -u
SECONDS_TOTAL="${1:-240}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
cd "$HERE"
START="$(date +%s)"
ITER=0
FAIL=0
LOG="${SOAK_RESULTS_DIR:-/home/makoto/build/tmp/feature-soak}/feature-soak.log"
mkdir -p "$(dirname "$LOG")"
: > "$LOG"
echo "feature-soak start duration=${SECONDS_TOTAL}s $(date -Is)" >> "$LOG"
while :; do
  NOW="$(date +%s)"
  ELAPSED=$((NOW - START))
  [ "$ELAPSED" -ge "$SECONDS_TOTAL" ] && break
  ITER=$((ITER + 1))
  if ! timeout 600 cargo test --locked --test pap_auth --test saslauthd_mock --test vxlan_integration -- --test-threads=2 >> "$LOG" 2>&1; then
    FAIL=$((FAIL + 1))
    echo "ITER $ITER FAILED" >> "$LOG"
    break
  fi
  echo "ITER $ITER ok elapsed=${ELAPSED}s" >> "$LOG"
done
END="$(date +%s)"
echo "SUMMARY iterations=$ITER failures=$FAIL elapsed=$((END - START))s" >> "$LOG"
cat "$LOG"
[ "$FAIL" -eq 0 ] && [ "$ITER" -ge 1 ]
