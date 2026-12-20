#!/usr/bin/env bash
# R32 — experimental, default-off credit-enabled RELAY over the real
# Engine.IO + inner TLS/RPK stack, four transports (ws/polling/wss/https-polling).
#
# Uses a SOCKS5(--credits) or HTTP-CONNECT(--credits) front against a
# `serve --mode relay-credit` server, and a SOCKS5/HTTP-CONNECT client through
# the front to a TCP echo target. Verifies exact bytes, full-duplex and
# half-close (upload) with small (credit-exhaustion) and large windows.
#
# Requires: wstp-e0 built with --features client-bin,engineio-client,relay-credits
#           and openssl (for the outer-TLS cases).
# Usage: tests/p32_relay_credit_matrix.sh [PATH_TO_WSTP_E0] [OUT_DIR]
set -euo pipefail

BIN="${1:-$(pwd)/target/debug/wstp-e0}"
OUT="${2:-/tmp/opencode/p32-matrix-$$}"
RUN="$OUT/run-$$"
mkdir -p "$RUN"
cd "$RUN"

if [ ! -x "$BIN" ]; then
  echo "binary not found/executable: $BIN (build with --features client-bin,engineio-client,relay-credits)" >&2
  exit 2
fi

"$BIN" genkey --out srv >/dev/null
"$BIN" genkey --out cli >/dev/null
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes \
  -subj "/CN=P32 Matrix CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout outer.key -out outer.csr -nodes \
  -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" >/dev/null 2>&1
printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n" > leaf.ext
openssl x509 -req -in outer.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
  -out outer.crt -days 2 -extfile leaf.ext >/dev/null 2>&1

python3 /tmp/opencode/echo_target.py 19999 > echo.log 2>&1 &
EPHPID=$!
sleep 0.4

pass=0
fail=0
# case NAME TRANSPORT SCHEME FRONTPORT FRONTCMD WINDOW BYTES MODE PTYPE
# FRONTCMD is "socks5" or "http-connect"; the front always gets --credits.
case_run() {
  local name="$1" transport="$2" scheme="$3" fport="$4" fcmd="$5" window="$6" bytes="$7" mode="$8" ptype="$9"
  local url
  if [[ "$transport" == polling ]]; then url="${scheme}://127.0.0.1:19500/"; else url="${scheme}://127.0.0.1:19500/"; fi
  local outer=()
  [[ "$scheme" == wss || "$scheme" == https ]] && outer=(--outer-tls-cert outer.crt --outer-tls-key outer.key)
  local fouter=()
  [[ "$scheme" == wss || "$scheme" == https ]] && fouter=(--outer-ca ca.crt)
  "$BIN" serve --mode relay-credit --listen 127.0.0.1:19500 --transport "$transport" \
    --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
    --relay-credit-window "$window" "${outer[@]}" > srv_$name.log 2>&1 &
  local srv_pid=$!
  sleep 0.5
  "$BIN" "$fcmd" --credits --listen 127.0.0.1:$fport --url "$url" --transport "$transport" \
    --key cli --peer-spki srv.spki.der --relay-credit-window "$window" "${fouter[@]}" \
    > front_$name.log 2>&1 &
  local front_pid=$!
  sleep 0.9
  local out
  if out=$(timeout 90 python3 /tmp/opencode/socks5_client.py "$fport" 19999 "$mode" "$bytes" "$ptype" 2>&1); then
    if grep -q '^PASS' <<<"$out"; then
      echo "PASS $name (transport=$transport scheme=$scheme front=$fcmd window=$window $mode $bytes B)"
      pass=$((pass + 1))
    else
      echo "FAIL $name: unexpected client output: $out"
      fail=$((fail + 1))
    fi
  else
    echo "FAIL $name: client nonzero: $out"
    fail=$((fail + 1))
  fi
  kill "$srv_pid" "$front_pid" 2>/dev/null || true
  wait "$srv_pid" "$front_pid" 2>/dev/null || true
  sleep 0.3
}

# Four transports, large window, full-duplex via SOCKS5 front.
case_run ws-full            ws        ws      21001 socks5 65536 300000 full socks5
case_run polling-full       polling   http    21002 socks5 65536 300000 full socks5
case_run wss-full           ws        wss     21003 socks5 65536 300000 full socks5
case_run https-polling-full polling   https   21004 socks5 65536 300000 full socks5
# Four transports, small window (credit exhaustion), large transfer via SOCKS5 front.
case_run ws-smallfull       ws        ws      21011 socks5 1024  2000000 full socks5
case_run polling-smallfull  polling   http    21012 socks5 1024  2000000 full socks5
case_run wss-smallfull      ws        wss     21013 socks5 1024  2000000 full socks5
case_run https-smallfull    polling   https   21014 socks5 1024  2000000 full socks5
# Half-close upload via SOCKS5 front, four transports, small window.
case_run ws-upload          ws        ws      21021 socks5 1024  1500000 upload socks5
case_run polling-upload     polling   http    21022 socks5 2048  1500000 upload socks5
case_run wss-upload         ws        wss     21023 socks5 1024  1500000 upload socks5
case_run https-upload       polling   https   21024 socks5 2048  1500000 upload socks5
# HTTP-CONNECT front (different front implementation), small window, full + upload.
case_run ws-httpfull        ws        ws      21031 http-connect 1024 1000000 full http
case_run wss-httpfull       ws        wss     21032 http-connect 1024 1000000 full http
case_run https-httpload     polling   https   21033 http-connect 1024 1500000 upload http
case_run polling-httpfull   polling   http    21034 http-connect 1024 1000000 full http

kill "$EPHPID" 2>/dev/null || true
wait "$EPHPID" 2>/dev/null || true

echo "=== summary: $pass passed, $fail failed (logs: $RUN) ==="
[ "$fail" -eq 0 ]