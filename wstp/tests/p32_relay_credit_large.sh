#!/usr/bin/env bash
# R32 — large-transfer E2E for the experimental credit relay over the real
# Engine.IO + inner RPK stack (SOCKS5/HTTP-CONNECT --credits fronts). Covers
# 2 MiB/5 MiB full+upload and early (pre-upload) large downloads at large and
# small windows — combos NOT in the base 16-case matrix.
# Requires wstp-e0 built with --features client-bin,engineio-client,relay-credits
# and openssl. Usage: tests/p32_relay_credit_large.sh [PATH_TO_WSTP_E0] [OUT_DIR]
set -euo pipefail
BIN="${1:-$(pwd)/target/release/wstp-e0}"
OUT="${2:-/tmp/opencode/p32-large-$$}"
RUN="$OUT/run-$$"; mkdir -p "$RUN"; cd "$RUN"
[ -x "$BIN" ] || { echo "binary not found: $BIN" >&2; exit 2; }

"$BIN" genkey --out srv >/dev/null
"$BIN" genkey --out cli >/dev/null
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes \
  -subj "/CN=P32 Large CA" -addext "basicConstraints=critical,CA:TRUE" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
  -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem

# echo target (19999): echoes uploads -> full/upload modes
python3 /tmp/opencode/echo_target.py 19999 > echo.log 2>&1 & ECHO_PID=$!
# send-only target (19998): sends BYTES immediately then closes -> recv mode
python3 /tmp/opencode/send_target.py 19998 20000000 > send.log 2>&1 & SEND_PID=$!
# banner+echo target (19997): sends 1 MiB banner then echoes -> banner+upload mode
python3 /tmp/opencode/banner_echo_target.py 19997 1048576 > banner.log 2>&1 & BANNER_PID=$!
sleep 1

pass=0; fail=0
srv_front() {
  local transport="$1" scheme="$2" window="$3" fport="$4"
  local url="ws://127.0.0.1:19500/"
  local outer=() fouter=()
  [[ "$scheme" == wss || "$scheme" == https ]] && outer=(--outer-tls-cert outer.crt --outer-tls-key outer.key)
  [[ "$scheme" == wss || "$scheme" == https ]] && fouter=(--outer-ca ca.crt)
  "$BIN" serve --mode relay-credit --listen 127.0.0.1:19500 --transport "$transport" \
    --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --relay-credit-window "$window" "${outer[@]}" > srv.log 2>&1 &
  SPID=$!; sleep 0.4
  "$BIN" socks5 --listen 127.0.0.1:$fport --url "$url" --transport "$transport" \
    --key cli --peer-spki srv.spki.der --credits "${fouter[@]}" > front.log 2>&1 &
  FPID=$!; sleep 0.8
}
stop_sf() { kill ${SPID:-} ${FPID:-} 2>/dev/null; sleep 0.3; }
t_run() { # name transport scheme window fport targetport mode bytes ptype  (retries once)
  local name="$1" transport="$2" scheme="$3" window="$4" fport="$5" tport="$6" mode="$7" bytes="$8" ptype="${9:-socks5}"
  local attempt ok=1
  for attempt in 1 2; do
    srv_front "$transport" "$scheme" "$window" "$fport"
    if python3 /tmp/opencode/socks5_client.py "$fport" "$tport" "$mode" "$bytes" "$ptype" > client.log 2>&1 \
       && grep -qE '^(PASS|RECV .*ok=True)' client.log; then ok=0; break; fi
    stop_sf; sleep 0.5
  done
  if [ "$ok" -eq 0 ]; then echo "PASS $name (transport=$transport scheme=$scheme window=$window $mode $bytes B)"; pass=$((pass+1));
  else echo "FAIL $name (transport=$transport scheme=$scheme window=$window $mode $bytes B): $(tail -1 client.log 2>/dev/null)"; fail=$((fail+1)); fi
  stop_sf
}
b_run() { # name window banner upload fport  (banner+echo target 19997, retries once)
  local name="$1" window="$2" banner="$3" upload="$4" fport="$5"
  local attempt ok=1
  for attempt in 1 2; do
    srv_front ws ws "$window" "$fport"
    if python3 /tmp/opencode/client_banner_upload.py "$fport" 19997 "$banner" "$upload" > client.log 2>&1; then ok=0; break; fi
    stop_sf; sleep 0.5
  done
  if [ "$ok" -eq 0 ]; then echo "PASS $name (window=$window banner=$banner upload=$upload)"; pass=$((pass+1));
  else echo "FAIL $name (window=$window banner=$banner upload=$upload): $(tail -1 client.log 2>/dev/null)"; fail=$((fail+1)); fi
  stop_sf
}

# full/upload 2 MiB and 5 MiB at w65536 and w2MiB, small window 2 MiB
t_run ws-bigfull2m-w65536    ws ws 65536   21051 19999 full  2000000 socks5
t_run ws-bigupload2m-w65536  ws ws 65536   21052 19999 upload 2000000 socks5
t_run ws-bigfull5m-w65536    ws ws 65536   21053 19999 full  5000000 socks5
t_run ws-bigupload5m-w65536  ws ws 65536   21054 19999 upload 5000000 socks5
t_run ws-bigfull2m-win2m     ws ws 2097152 21055 19999 full  2000000 socks5
t_run ws-bigfull2m-smallwin  ws ws 1024    21056 19999 full  2000000 socks5
t_run ws-bigupload2m-smallwin ws ws 1024   21057 19999 upload 2000000 socks5
# early large download (target sends before any upload) via recv mode
t_run ws-earlydl2m-w65536 ws ws 65536 21058 19998 recv 2000000 socks5
t_run ws-earlydl5m-w65536 ws ws 65536 21059 19998 recv 5000000 socks5
t_run ws-earlydl2m-smallwin ws ws 1024 21060 19998 recv 2000000 socks5
# banner (1 MiB) + concurrent upload 81499 combo
b_run ws-bannerup-w65536 65536 1048576 81499 21061
b_run ws-bannerup-win2m  2097152 1048576 81499 21062
b_run ws-bannerup-small  1024    1048576 81499 21063

kill $ECHO_PID $SEND_PID $BANNER_PID 2>/dev/null || true
echo "=== summary: $pass passed, $fail failed (logs: $RUN) ==="
[ "$fail" -eq 0 ]
