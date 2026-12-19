#!/usr/bin/env bash
# R22 matrix runner: SSTP/WSTP x queue 64/256/512, interactive under
# 10 MiB x 16 load plus idle baselines. Sequential; writes one summary JSON
# per transport/queue under --out-dir. Requires the R20 binaries (or newer)
# and the QA setup/client binaries. No OS network changes.
set -euo pipefail

BIN_DIR="${BIN_DIR:-/home/makoto/build/r20/target/debug}"
OUT_ROOT="${OUT_ROOT:-/home/makoto/build/tmp/r22}"
TRANSPORTS="${TRANSPORTS:-sstp wstp}"
QUEUES="${QUEUES:-64 256 512}"
QUICK=0
if [[ "${1:-}" == "--quick" ]]; then QUICK=1; shift; fi

mkdir -p "$OUT_ROOT"
CLIENT_BIN="$BIN_DIR/sstp-client"
SERVER_BIN="$BIN_DIR/sstp-usernet"
QA_SETUP="$BIN_DIR/qa_setup"
WSTP_CLIENT="$BIN_DIR/wstp-client"
WSTP_E0="$BIN_DIR/wstp-e0"
for b in "$CLIENT_BIN" "$SERVER_BIN" "$QA_SETUP" "$WSTP_CLIENT" "$WSTP_E0"; do
  [[ -x "$b" ]] || { echo "missing binary: $b" >&2; exit 2; }
done

rc_all=0
for transport in $TRANSPORTS; do
  for queue in $QUEUES; do
    out="$OUT_ROOT/${transport}_q${queue}"
    echo "=== R22 $transport queue=$queue start $(date -Is) ==="
    args=(--transport "$transport" --queue "$queue" --out-dir "$out"
          --client-bin "$CLIENT_BIN" --server-bin "$SERVER_BIN"
          --qa-setup "$QA_SETUP" --wstp-client "$WSTP_CLIENT"
          --wstp-e0 "$WSTP_E0")
    if [[ "$QUICK" == "1" ]]; then args+=(--quick); fi
    if python3 -u tests/interactive_delay.py "${args[@]}"; then
      echo "=== R22 $transport q$queue PASS $(date -Is) ==="
    else
      echo "=== R22 $transport q$queue INTEGRITY FAILURE $(date -Is) ==="
      rc_all=1
    fi
  done
done
echo "R22 MATRIX DONE rc=$rc_all $(date -Is)"
exit "$rc_all"