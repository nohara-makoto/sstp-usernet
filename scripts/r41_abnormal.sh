#!/usr/bin/env bash
# R41 abnormal termination test harness.
# Reuses p3_pause_r39.sh setup but kills a side mid-transfer.
# Usage: r41_abnormal.sh <binary> <kill_target: server|client|both> <pause_sec> <size>
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${WSTP_FIXTURE_ROOT:-/home/makoto/wstp-work/repo-r41}"
BIN="${1:-}"; KILL_TARGET="${2:-server}"; PAUSE="${3:-5}"; SIZE="${4:-67108864}"
[ -n "$BIN" ] || { echo "usage: $0 <binary> <server|client|both> <pause> <size>" >&2; exit 2; }
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN";; esac
[ -x "$BIN" ] || { echo "ERROR: binary not executable: $BIN" >&2; exit 2; }
source /home/makoto/wstp-work/env.sh
WORK=/home/makoto/wstp-work
FIX="$HERE/fixtures"
D="$(mktemp -d /tmp/opencode/r41abn.XXXXXX)"
cd "$D" || exit 2
"$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
SPKI_SRV=$(openssl x509 -in srv.crt -pubkey -noout 2>/dev/null | openssl pkey -pubin -outform DER 2>/dev/null | sha256sum | cut -d' ' -f1)
# use spki files
"$BIN" genkey --out srv >/dev/null 2>&1
"$BIN" genkey --out cli >/dev/null 2>&1
# regenerate spki der files
python3 - "$BIN" "$D" <<'PY' 2>/dev/null
import subprocess,sys,os
# just ensure keys exist
PY
# Start server
"$BIN" serve --listen "127.0.0.1:21998" --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --queue-capacity 4096 > "$D/srv.log" 2>&1 &
SP=$!
"$BIN" socks5 --listen "127.0.0.1:21999" --url "ws://127.0.0.1:21998/" --transport ws --key cli --peer-spki srv.spki.der --queue-capacity 4096 > "$D/front.log" 2>&1 &
FP=$!
# wait for ready
ready() { python3 - "$1" <<'PY' 2>/dev/null
import socket,sys
p=int(sys.argv[1]); s=socket.socket(); s.settimeout(0.5)
try:
    s.connect(('127.0.0.1',p)); s.close(); sys.exit(0)
except OSError: sys.exit(1)
finally: s.close()
PY
}
for _ in $(seq 1 200); do ready 21998 && ready 21999 && break; sleep 0.1; done
if ! ready 21998 || ! ready 21999; then echo "READY_FAIL"; kill $SP $FP 2>/dev/null; exit 2; fi
# Start target (pause)
python3 "$HERE/fixtures/target_pause.py" --listen "127.0.0.1:19991" --pause "$PAUSE" > "$D/target.log" 2>&1 &
TP=$!
sleep 0.5
# Start client transfer in background
python3 "$HERE/fixtures/fd_async3.py" 21999 19991 "$SIZE" full /tmp/scratchpad/r41_abn_result.json /tmp/scratchpad/r41_abn_timing.json --direct > "$D/client.log" 2>&1 &
CP=$!
# Wait for transfer to start (a few seconds), then kill
sleep 3
# Kill target
case "$KILL_TARGET" in
  server) kill $SP 2>/dev/null ;;
  client) kill $CP 2>/dev/null ;;
  both) kill $SP $CP 2>/dev/null ;;
esac
# Wait
sleep 5
# Collect results
echo "=== ABNORMAL TEST RESULT ==="
echo "KILL_TARGET=$KILL_TARGET PAUSE=$PAUSE SIZE=$SIZE"
echo "SERVER_PID=$SP CLIENT_PID=$CP TARGET_PID=$TP"
echo "=== server.log (tail) ==="
tail -5 "$D/srv.log" 2>/dev/null
echo "=== front.log (tail) ==="
tail -5 "$D/front.log" 2>/dev/null
echo "=== client.log (tail) ==="
tail -10 "$D/client.log" 2>/dev/null
echo "=== target.log (tail) ==="
tail -5 "$D/target.log" 2>/dev/null
# FD count
echo "FD_COUNT_SP=$(ls /proc/$SP/fd 2>/dev/null | wc -l)"
echo "FD_COUNT_FP=$(ls /proc/$FP/fd 2>/dev/null | wc -l)"
# Cleanup
kill $SP $FP $TP $CP 2>/dev/null
wait $SP $FP $TP $CP 2>/dev/null
echo "=== DONE ==="
exit 0