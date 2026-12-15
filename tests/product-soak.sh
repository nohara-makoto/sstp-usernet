#!/usr/bin/env bash
# Single-product-process feature soak (PAP/Argon2id).
#
# Starts ONE musl `sstp-usernet serve` process (PAP/Argon2id mode) and
# repeatedly drives the external-client PAP E2E (`pap_external_env`)
# against it, sampling RSS/FD/threads of the server PID per cycle.
# This is distinct from feature-soak.sh (cargo-test repetition with a
# fresh in-process server per test) and from soak-local.sh (MS-CHAPv2).
#
# Usage: bash tests/product-soak.sh [SECONDS]   (default 3600)
set -uo pipefail
DURATION="${1:-3600}"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
BIN="${SSTP_BIN:-$REPO/target/x86_64-unknown-linux-musl/release/sstp-usernet}"
TS="$(date +%Y%m%d%H%M%S)"
RESULTS="${SOAK_RESULTS_DIR:-$HOME/sstp-soak-results/product-$TS}"
mkdir -p "$RESULTS"
EVIDENCE="$RESULTS/evidence.log"
PORT="${SOAK_PORT:-18445}"
log() { echo "$(date -Is) $*" | tee -a "$EVIDENCE"; }
[ -x "$BIN" ] || { echo "FATAL binary missing: $BIN" >&2; exit 1; }
log "product-soak start duration=${DURATION}s binary=$BIN sha256=$(sha256sum "$BIN" | awk '{print $1}')"

CFG="$RESULTS/config"
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "127.0.0.1:$PORT" "none" "disabled" |
    timeout 120 script -qec "$BIN init --auth-mode pap_argon2id --output-dir $CFG" /dev/null \
    >"$RESULTS/init.out" 2>&1
[ -f "$CFG/config.toml" ] || { log "FAIL host init (see init.out)"; exit 1; }
"$BIN" check-config --config "$CFG/config.toml" >>"$EVIDENCE" 2>&1 || { log "FAIL check-config"; exit 1; }
openssl x509 -inform DER -in "$CFG/test-ca.crt" -out "$RESULTS/test-ca.pem" >/dev/null 2>&1

"$BIN" serve --config "$CFG/config.toml" >"$RESULTS/serve.log" 2>&1 &
SVPID=$!
log "server pid=$SVPID port=$PORT"
cleanup() {
    kill "$SVPID" >/dev/null 2>&1 || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$SVPID" >/dev/null 2>&1 || break
        sleep 1
    done
    kill -9 "$SVPID" >/dev/null 2>&1 || true
}
trap cleanup EXIT
sleep 2
kill -0 "$SVPID" >/dev/null 2>&1 || { log "FAIL server died at startup (see serve.log)"; exit 1; }

sample() {
    local rss fd threads
    rss="$(awk '/VmRSS/{print $2}' /proc/$SVPID/status 2>/dev/null || echo "?")"
    fd="$(ls /proc/$SVPID/fd 2>/dev/null | wc -l)"
    threads="$(awk '/Threads/{print $2}' /proc/$SVPID/status 2>/dev/null || echo "?")"
    echo "rss_kb=$rss fd=$fd threads=$threads"
}

export SSTP_PAP_ADDR="127.0.0.1:$PORT"
export SSTP_PAP_CA="$CFG/test-ca.crt"
export SSTP_PAP_CERT="$CFG/fullchain.pem"
export SSTP_PAP_USER="alice"
export SSTP_PAP_PASS="clientPass"

START=$SECONDS
OK=0; FAIL=0
while [ $((SECONDS - START)) -lt "$DURATION" ]; do
    if timeout 180 cargo test --locked --test pap_auth pap_external_env >>"$RESULTS/client.log" 2>&1; then
        OK=$((OK + 1))
    else
        FAIL=$((FAIL + 1))
        log "cycle FAILED ok=$OK fail=$FAIL $(sample)"
        break
    fi
    log "cycle ok=$OK fail=$FAIL $(sample)"
done

# Normal termination: SIGTERM, verify exit and port release.
kill "$SVPID" >/dev/null 2>&1 || true
for _ in $(seq 1 15); do kill -0 "$SVPID" >/dev/null 2>&1 || break; sleep 1; done
if kill -0 "$SVPID" >/dev/null 2>&1; then
    log "FAIL server did not exit on SIGTERM"
    FAIL=$((FAIL + 1))
else
    wait "$SVPID" 2>/dev/null; RC=$?
    log "server exited rc=$RC"
    trap - EXIT
fi
if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then
    log "FAIL port $PORT still bound after exit"; FAIL=$((FAIL + 1))
else
    log "port $PORT released"
fi
log "SUMMARY ok=$OK fail=$FAIL duration=${DURATION}s"
[ "$FAIL" -eq 0 ] && [ "$OK" -ge 1 ]
