#!/usr/bin/env bash
# Local 24h soak driver (Phase 7a-3c preparation).
#
# Independent of the interactive session: launch detached, e.g.
#   nohup bash tests/soak-local.sh 86400 >/tmp/opencode/soak-driver.log 2>&1 &
# The server runs under `systemd-run --user` with MemoryMax=512M,
# CPUQuota=25% and Nice=19 so it coexists with other host services
# (this host also runs a mail server). Fallback without systemd-run:
# `nice -n 19 nohup` (no memory cap).
#
# Workload: repeating cycles of (a) TLS handshake probes and
# (b) 4-session hold/connect/disconnect churn via the ignored
# tests/phase7_measure.rs `hold_sessions` harness, sampling the server
# process (/proc/<pid> RSS/FDs/threads) every cycle into the evidence log.
# No host sysctl/routing/firewall changes; no sudo; loopback only.
set -uo pipefail

DURATION="${1:-86400}"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
BIN="${SSTP_BIN:-$REPO/target/x86_64-unknown-linux-musl/release/sstp-usernet}"
TS="$(date +%Y%m%d%H%M%S)"
# Default to disk-backed storage (NOT /tmp tmpfs): a full tmpfs once
# aborted a 24h run at 12h when evidence writes failed (2026-12-13).
RESULTS="${SOAK_RESULTS_DIR:-$HOME/sstp-soak-results/$TS}"
mkdir -p "$RESULTS"
EVIDENCE="$RESULTS/evidence.log"
PORT="${SOAK_PORT:-18444}"
DEADLINE=$((SECONDS + DURATION))

log() { echo "$(date -Is) $*" | tee -a "$EVIDENCE"; }

if [ ! -x "$BIN" ]; then
    echo "FATAL: binary missing at $BIN (build: cargo build --locked --release --target x86_64-unknown-linux-musl)" >&2
    exit 1
fi
log "soak start duration=${DURATION}s results=$RESULTS binary=$BIN sha256=$(sha256sum "$BIN" | awk '{print $1}')"
# Preflight: refuse to start on a nearly-full evidence filesystem
# (a full tmpfs aborted the previous 12h run via evidence-write ENOSPC).
DISK_AVAIL_KB="$(df --output=avail -k "$RESULTS" | tail -1 | tr -d ' ')"
log "disk_avail_kb_at_start=$DISK_AVAIL_KB"
if [ "$DISK_AVAIL_KB" -lt 1048576 ]; then
    log "FAIL-DISK-SPACE at start: only ${DISK_AVAIL_KB} KiB available on $RESULTS filesystem"
    exit 1
fi

# --- throwaway config (dummy users only) ------------------------------------
CFG="$RESULTS/config"
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "127.0.0.1:$PORT" "none" "auto" |
    timeout 120 script -qec "$BIN init --output-dir $CFG" /dev/null >"$RESULTS/init.out" 2>&1
for u in user2 user3 user4; do
    printf '%sPass\n%sPass\n' "$u" "$u" |
        timeout 60 script -qec "$BIN hash-password --user $u" /dev/null 2>/dev/null |
        tr -d '\r' | sed -n '/^\[users\./,$p' >>"$CFG/users.toml"
done
"$BIN" check-config --config "$CFG/config.toml" >>"$EVIDENCE" 2>&1 || {
    log "FAIL check-config"; exit 1; }
openssl x509 -inform DER -in "$CFG/test-ca.crt" -out "$RESULTS/test-ca.pem" >/dev/null 2>&1

# --- start server under resource caps ---------------------------------------
UNIT="sstp-soak-local"
if systemd-run --user --unit="$UNIT" --collect \
    --property=MemoryMax=512M --property=CPUQuota=25% --property=Nice=19 \
    "$BIN" serve --config "$CFG/config.toml" >"$RESULTS/serve.log" 2>&1; then
    sleep 2
    SVPID="$(systemctl --user show -p MainPID --value "$UNIT" 2>/dev/null || echo 0)"
    log "server started via systemd-run unit=$UNIT pid=$SVPID (MemoryMax=512M CPUQuota=25% Nice=19)"
else
    log "systemd-run unavailable/failed; falling back to nice+nohup (no memory cap)"
    nice -n 19 "$BIN" serve --config "$CFG/config.toml" >"$RESULTS/serve.log" 2>&1 &
    SVPID=$!
fi
[ -n "${SVPID:-}" ] && [ "$SVPID" != "0" ] || { log "FAIL server pid unknown"; exit 1; }

cleanup() {
    if systemctl --user cat "$UNIT" >/dev/null 2>&1; then
        systemctl --user stop "$UNIT" >/dev/null 2>&1 || true
    fi
    kill "$SVPID" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

sample() {
    if [ -r "/proc/$SVPID/status" ]; then
        local avail
        avail="$(df --output=avail -k "$RESULTS" 2>/dev/null | tail -1 | tr -d ' ')"
        log "sample rss_kb=$(awk '/VmRSS/{print $2}' "/proc/$SVPID/status") \
threads=$(awk '/Threads/{print $2}' "/proc/$SVPID/status") fds=$(ls "/proc/$SVPID/fd" 2>/dev/null | wc -l) disk_avail_kb=$avail"
        if [ -n "$avail" ] && [ "$avail" -lt 524288 ]; then
            INFRA_FAIL=1
            log "FAIL-DISK-SPACE during run: only ${avail} KiB available (infrastructure abort, not a product failure)"
            return 1
        fi
    else
        log "FAIL server pid $SVPID gone"
        return 1
    fi
}

tls_probe() {
    openssl s_client -connect "127.0.0.1:$PORT" -servername localhost \
        -CAfile "$RESULTS/test-ca.pem" -verify_hostname localhost -tls1_2 \
        </dev/null 2>/dev/null | grep -q 'Verify return code: 0'
}

export PATH="$HOME/.cargo/bin:$PATH"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
cycles=0 tls_ok=0 tls_fail=0 INFRA_FAIL=0
sample || exit 1
while [ "$SECONDS" -lt "$DEADLINE" ]; do
    cycles=$((cycles + 1))
    # (a) TLS probe
    if tls_probe; then tls_ok=$((tls_ok + 1)); else tls_fail=$((tls_fail + 1)); log "FAIL tls probe cycle=$cycles"; fi
    # (b) session churn: hold 4 sessions ~15s, then drop (timeout kills holder)
    SSTP_MEASURE_ADDR="127.0.0.1:$PORT" SSTP_MEASURE_CA="$CFG/test-ca.crt" \
        SSTP_MEASURE_CERT="$CFG/fullchain.pem" SSTP_MEASURE_N=4 \
        timeout 25 cargo test --locked --quiet --manifest-path "$REPO/Cargo.toml" \
        --test phase7_measure hold_sessions -- --ignored --exact --nocapture \
        >>"$RESULTS/churn.log" 2>&1 || true
    sample || break
    sleep 5
done

log "SUMMARY cycles=$cycles tls_ok=$tls_ok tls_fail=$tls_fail duration_sec=$DURATION infra_fail=$INFRA_FAIL"
[ "$tls_fail" -eq 0 ] && [ "$INFRA_FAIL" -eq 0 ]
