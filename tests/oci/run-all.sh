#!/usr/bin/env bash
# Run the whole rootless OCI rig sequentially (the host has ~1 GiB RAM:
# never parallel). Each phase is captured separately; a phase failing does
# not stop later phases. Overall exit: 1 if any phase FAILed, 2 if any
# phase was BLOCKED without failures, 0 if everything passed.
#
# Results directory: $OCI_RESULTS_DIR or /home/makoto/build/tmp/sstp-oci-results/<ts>
set -uo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
TS="$(date +%Y%m%d%H%M%S)"
RESULTS="${OCI_RESULTS_DIR:-/home/makoto/build/tmp/sstp-oci-results/$TS}"
mkdir -p "$RESULTS"
echo "INFO: results_dir=$RESULTS"
echo "INFO: git_commit=$(git -C "$HERE/../.." rev-parse HEAD 2>/dev/null || echo unknown)"

OVERALL_FAIL=0
OVERALL_BLOCKED=0
for phase in preflight build-image smoke-test network-test integration-test icmp-test throughput-test tls-reload-test pap-test sasl-test vxlan-test; do
    echo "===== $phase ====="
    set +e
    timeout 3600 bash "$HERE/$phase.sh" >"$RESULTS/$phase.log" 2>&1
    rc=$?
    set -e 2>/dev/null || true
    set +e
    grep -E "^(PASS|FAIL|BLOCKED|SUMMARY):" "$RESULTS/$phase.log" | tail -40 || true
    echo "INFO: $phase exit=$rc log=$RESULTS/$phase.log"
    case "$rc" in
        0) ;;
        2) OVERALL_BLOCKED=1 ;;
        *) OVERALL_FAIL=1 ;;
    esac
done

echo "OVERALL: $RESULTS"
if [ "$OVERALL_FAIL" = 1 ]; then exit 1; fi
if [ "$OVERALL_BLOCKED" = 1 ]; then exit 2; fi
exit 0
