#!/usr/bin/env bash
# WSTP single-process resource soak (E1 churn): ONE wstp-e0 serve
# process (users mode, relay) + ONE socks5 client process; repeated
# connect/fetch/disconnect cycles via curl through the tunnel, plus
# periodic wrong-key (bob, no grant) attempts. Samples server RSS/FD/
# threads every cycle. Distinct from cargo-test repetition.
#
# Usage: bash tests/wstp-soak.sh [SECONDS]  (default 300)
set -uo pipefail
DURATION="${1:-300}"
BIN="${WSTP_BIN:-./target/debug/wstp-e0}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
[ -x "$BIN" ] || { echo "FATAL binary missing: $BIN" >&2; exit 1; }
WORK="$(mktemp -d)"
EVIDENCE="$WORK/evidence.log"
PIDS=()
cleanup() {
    for p in "${PIDS[@]:-}"; do kill "$p" >/dev/null 2>&1 || true; done
}
trap cleanup EXIT
log() { echo "$(date -Is) $*" | tee -a "$EVIDENCE"; }
cd "$WORK"
"$BIN" genkey --out server >/dev/null
"$BIN" genkey --out alice >/dev/null
"$BIN" genkey --out bob >/dev/null
A1="$(python3 -c "print(open('alice.spki.der','rb').read().hex())")"
B1="$(python3 -c "print(open('bob.spki.der','rb').read().hex())")"
cat > users.toml <<EOF
[users.alice]
keys = ["$A1"]
grants = ["socks5-e1"]
allow_cidrs = ["127.0.0.0/8"]
max_sessions = 8

[users.bob]
keys = ["$B1"]
max_sessions = 4
EOF
echo "soak-hello" > hello.txt
python3 -m http.server 18090 --bind 127.0.0.1 >http.log 2>&1 & PIDS+=($!)
"$BIN" serve --listen 127.0.0.1:18081 --transport ws --mode relay \
    --users users.toml --users-reload-sec 3600 --key server >serve.log 2>&1 & PIDS+=($!)
SRV="${PIDS[-1]}"
"$BIN" socks5 --listen 127.0.0.1:1080 --url http://127.0.0.1:18081 \
    --transport ws --key alice --peer-spki server.spki.der >socks-a.log 2>&1 & PIDS+=($!)
"$BIN" socks5 --listen 127.0.0.1:1081 --url http://127.0.0.1:18081 \
    --transport ws --key bob --peer-spki server.spki.der >socks-b.log 2>&1 & PIDS+=($!)
sleep 2
kill -0 "$SRV" >/dev/null 2>&1 || { log "FAIL server died at startup"; exit 1; }
log "wstp-soak start duration=${DURATION}s server_pid=$SRV sha256=$(sha256sum "$BIN" | awk '{print $1}')"

OK=0; DENIED=0; FAIL=0; RETRY=0; RSS_MIN=""; RSS_MAX=0
START=$SECONDS
while [ $((SECONDS - START)) -lt "$DURATION" ]; do
    attempt_fetch() {
        env -u no_proxy -u NO_PROXY curl -s --max-time 15 --socks5-hostname 127.0.0.1:1080 \
            http://127.0.0.1:18090/hello.txt 2>/dev/null | grep -q soak-hello
    }
    if attempt_fetch; then
        OK=$((OK + 1))
    elif attempt_fetch; then
        RETRY=$((RETRY + 1)); OK=$((OK + 1))
        log "cycle retry-succeeded ok=$OK retries=$RETRY"
    else
        FAIL=$((FAIL + 1)); log "cycle FAILED ok=$OK fail=$FAIL"; break
    fi
    # Periodic unauthorized attempt (bob has no grant).
    if [ $((OK % 10)) -eq 0 ]; then
        if ! env -u no_proxy -u NO_PROXY curl -s --max-time 8 --socks5-hostname 127.0.0.1:1081 \
            http://127.0.0.1:18090/hello.txt >/dev/null 2>&1; then
            DENIED=$((DENIED + 1))
        fi
    fi
    RSS="$(awk '/VmRSS/{print $2}' /proc/$SRV/status 2>/dev/null || echo 0)"
    FD="$(ls /proc/$SRV/fd 2>/dev/null | wc -l)"
    TH="$(awk '/Threads/{print $2}' /proc/$SRV/status 2>/dev/null || echo "?")"
    [ -z "$RSS_MIN" ] && RSS_MIN="$RSS"
    [ "$RSS" -gt "$RSS_MAX" ] 2>/dev/null && RSS_MAX="$RSS"
    [ "$RSS" -lt "$RSS_MIN" ] 2>/dev/null && RSS_MIN="$RSS"
    log "cycle ok=$OK denied=$DENIED rss_kb=$RSS fd=$FD threads=$TH"
done

# Normal termination of the single server process.
kill -TERM "$SRV" >/dev/null 2>&1 || true
wait "$SRV" 2>/dev/null; RC=$?
log "server exited rc=$RC rss_min_kb=$RSS_MIN rss_max_kb=$RSS_MAX"
log "SUMMARY ok=$OK denied_attempts=$DENIED retries=$RETRY fail=$FAIL duration=${DURATION}s evidence=$EVIDENCE"
cat "$EVIDENCE" | tail -3
[ "$FAIL" -eq 0 ] && [ "$OK" -ge 1 ]
