#!/usr/bin/env bash
# R37 P1 regression repro — WRAPPER to the robust harness (R38 P0-B fixes).
#
# The original script had: download's exit code not reflected in the final verdict,
# upload judged only by sink.count, no content check, no TIMEOUT/ERROR distinction,
# no non-credit upload regression, no false-PASS guard, and /tmp-only fixtures.
# It now delegates to wstp/tests/p1_regressions.sh (fixtures in wstp/tests/fixtures/),
# which: checks every exit code (TIMEOUT/ERROR/MISMATCH/STARTUP distinguished),
# verifies byte count AND content (upload via sink sha256, download/full via client),
# adds the non-credit upload-large regression (P1) and the credit asymmetric-window
# full-duplex hang regression (P2), and runs an intentional-failure self-test that
# must FAIL (no false PASS).
#
# Usage: bash R37_p1_fullduplex_repro.sh <wstp-binary> [size_bytes]
# Exit: 0 iff all expect-PASS tests pass AND selftest correctly detects a failure.
#       Non-zero on regression (pre-fix) or harness false-PASS (broken harness).
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
HARNESS="$REPO/wstp/tests/p1_regressions.sh"
[ -x "$HARNESS" ] || { echo "ERROR: missing harness $HARNESS" >&2; exit 2; }
exec "$HARNESS" "$@"