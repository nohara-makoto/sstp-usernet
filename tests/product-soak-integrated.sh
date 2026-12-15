#!/usr/bin/env bash
# Integrated single-process soak: ONE sstp-usernet binary running
# SSTP (PAP/Argon2id) + WSTP sidecar simultaneously. Cycles alternate
# WSTP fetch (via wstp socks5 front + curl) and SSTP PAP external
# client sessions (pap_external_env), sampling server RSS/FD/threads.
# Verdict uses REAL elapsed time and the script exit code (0 only if
# no failures and clean termination), not the configured duration.
#
# Usage: bash tests/product-soak-integrated.sh [SECONDS] (default 3600)
set -uo pipefail
DURATION="${1:-3600}"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
BIN="${SSTP_BIN:-$REPO/target/x86_64-unknown-linux-musl/release/sstp-usernet}"
TS="$(date +%Y%m%d%H%M%S)"
RESULTS="${SOAK_RESULTS_DIR:-$HOME/sstp-soak-results/integrated-$TS}"
mkdir -p "$RESULTS"
EVIDENCE="$RESULTS/evidence.log"
PORT="${SOAK_PORT:-18445}"
WPORT="${SOAK_WPORT:-18081}"
log() { echo "$(date -Is) $*" | tee -a "$EVIDENCE"; }
[ -x "$BIN" ] || { echo "FATAL binary missing: $BIN" >&2; exit 1; }
START_EPOCH="$(date +%s)"
log "integrated-soak start configured=${DURATION}s binary=$BIN sha256=$(sha256sum "$BIN" | awk '{print $1}')"

CFG="$RESULTS/config"
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "127.0.0.1:$PORT" "none" "disabled" |
    timeout 120 script -qec "$BIN init --auth-mode pap_argon2id --output-dir $CFG" /dev/null \
    >"$RESULTS/init.out" 2>&1
[ -f "$CFG/config.toml" ] || { log "FAIL init (see init.out)"; exit 1; }
"$BIN" genkey --out "$RESULTS/wserver" >/dev/null
"$BIN" genkey --out "$RESULTS/alice" >/dev/null
"$BIN" admin-add-user --users "$CFG/users.toml" --user alice --key "$RESULTS/alice" \
    --grant socks5-e1 --allow-cidr 127.0.0.0/8 || { log "FAIL admin-add-user"; exit 1; }
cat >> "$CFG/config.toml" <<EOF

[wstp]
enabled = true
listen = "127.0.0.1:$WPORT"
path = "/maint/eio"
transport = "both"
key_prefix = "$RESULTS/wserver"
reload_sec = 3600
EOF
"$BIN" check-config --config "$CFG/config.toml" >>"$EVIDENCE" 2>&1 || { log "FAIL check-config"; exit 1; }

echo "integrated-soak-hello" > "$RESULTS/hello.txt"
python3 -m http.server 18090 --bind 127.0.0.1 --directory "$RESULTS" >"$RESULTS/http.log" 2>&1 &
HTTP_PID=$!
"$BIN" serve --config "$CFG/config.toml" >"$RESULTS/serve.log" 2>&1 &
SVPID=$!
"$BIN" socks5 --listen 127.0.0.1:1080 --url "http://127.0.0.1:$WPORT" \
    --transport ws --path /maint/eio --key "$RESULTS/alice" \
    --peer-spki "$RESULTS/wserver.spki.der" >"$RESULTS/socks.log" 2>&1 &
SKPID=$!
log "server pid=$SVPID sstp_port=$PORT wstp_port=$WPORT"
cleanup() {
    kill "$SKPID" "$HTTP_PID" 2>/dev/null || true
    kill "$SVPID" 2>/dev/null || true
}
trap cleanup EXIT
sleep 2
kill -0 "$SVPID" >/dev/null 2>&1 || { log "FAIL server died at startup (see serve.log)"; exit 1; }

export SSTP_PAP_ADDR="127.0.0.1:$PORT"
export SSTP_PAP_CA="$CFG/test-ca.crt"
export SSTP_PAP_CERT="$CFG/fullchain.pem"
export SSTP_PAP_USER="alice"
export SSTP_PAP_PASS="clientPass"

WOK=0; SOK=0; FAIL=0; RSS_MIN=""; RSS_MAX=0
while :; do
    NOW="$(date +%s)"
    [ $((NOW - START_EPOCH)) -ge "$DURATION" ] && break
    if env -u no_proxy -u NO_PROXY curl -s --max-time 15 --socks5-hostname 127.0.0.1:1080 \
        http://127.0.0.1:18090/hello.txt 2>/dev/null | grep -q integrated-soak-hello; then
        WOK=$((WOK + 1))
    else
        FAIL=$((FAIL + 1)); log "WSTP cycle FAILED w_ok=$WOK s_ok=$SOK fail=$FAIL"; break
    fi
    if [ $((WOK % 10)) -eq 0 ]; then
        if timeout 120 cargo test --locked --manifest-path "$REPO/Cargo.toml" \
            --test pap_auth pap_external_env >>"$RESULTS/client.log" 2>&1; then
            SOK=$((SOK + 1))
        else
            FAIL=$((FAIL + 1)); log "SSTP cycle FAILED w_ok=$WOK s_ok=$SOK fail=$FAIL"; break
        fi
    fi
    RSS="$(awk '/VmRSS/{print $2}' /proc/$SVPID/status 2>/dev/null || echo 0)"
    FD="$(ls /proc/$SVPID/fd 2>/dev/null | wc -l)"
    TH="$(awk '/Threads/{print $2}' /proc/$SVPID/status 2>/dev/null || echo "?")"
    [ -z "$RSS_MIN" ] && RSS_MIN="$RSS"
    [ "$RSS" -gt "$RSS_MAX" ] 2>/dev/null && RSS_MAX="$RSS"
    [ "$RSS" -lt "$RSS_MIN" ] 2>/dev/null && RSS_MIN="$RSS"
    log "cycle wstp_ok=$WOK sstp_ok=$SOK fail=$FAIL rss_kb=$RSS fd=$FD threads=$TH"
done

kill "$SVPID" >/dev/null 2>&1 || true
for _ in $(seq 1 15); do kill -0 "$SVPID" >/dev/null 2>&1 || break; sleep 1; done
SRV_RC="timeout"
if ! kill -0 "$SVPID" >/dev/null 2>&1; then
    wait "$SVPID" 2>/dev/null; SRV_RC=$?
fi
kill "$SKPID" "$HTTP_PID" 2>/dev/null || true
trap - EXIT
PORT_FREE=yes
(if (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then exit 1; fi) || PORT_FREE=no
WPORT_FREE=yes
(if (exec 3<>"/dev/tcp/127.0.0.1/$WPORT") 2>/dev/null; then exit 1; fi) || WPORT_FREE=no
ELAPSED=$(( $(date +%s) - START_EPOCH ))
log "server_exit_rc=$SRV_RC sstp_port_free=$PORT_FREE wstp_port_free=$WPORT_FREE rss_min_kb=$RSS_MIN rss_max_kb=$RSS_MAX"
log "SUMMARY wstp_ok=$WOK sstp_ok=$SOK fail=$FAIL real_elapsed=${ELAPSED}s configured=${DURATION}s"
[ "$FAIL" -eq 0 ] && [ "$WOK" -ge 1 ] && [ "$WPORT_FREE" = yes ] && [ "$PORT_FREE" = yes ]
