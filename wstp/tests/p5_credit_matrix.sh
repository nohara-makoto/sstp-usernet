#!/usr/bin/env bash
# R29 P5 — isolated credit echo over Engine.IO + inner TLS/RPK, four transports.
#
# Requires: wstp-e0 built with --features client-bin,engineio-client,credits
#           and openssl (for a throwaway CA/leaf for the outer-TLS cases).
# Usage: tests/p5_credit_matrix.sh [PATH_TO_WSTP_E0] [OUT_DIR]
set -euo pipefail

BIN="${1:-$(pwd)/target/release/wstp-e0}"
OUT="${2:-/tmp/opencode/p5-matrix-$$}"
RUN="$OUT/run-$$"
mkdir -p "$RUN"
cd "$RUN"

if [ ! -x "$BIN" ]; then
  echo "binary not found/executable: $BIN" >&2
  exit 2
fi

# Throwaway RPK identities (server/client) and an outer TLS CA + leaf.
"$BIN" genkey --out srv >/dev/null
"$BIN" genkey --out cli >/dev/null
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes \
  -subj "/CN=P5 Matrix CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout outer.key -out outer.csr -nodes \
  -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" >/dev/null 2>&1
printf "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n" > leaf.ext
openssl x509 -req -in outer.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
  -out outer.crt -days 2 -extfile leaf.ext >/dev/null 2>&1

pass=0
fail=0
case_run() {
  local name="$1" transport="$2" url="$3" port="$4" window="$5" bytes="$6"
  local outer=()
  case "$name" in
    wss*|https-polling*) outer=(--outer-tls-cert outer.crt --outer-tls-key outer.key --outer-ca ca.crt) ;;
  esac
  "$BIN" serve --listen 127.0.0.1:"$port" --transport "$transport" \
    --mode credit --credit-window "$window" --key srv --peer-spki cli.spki.der \
    "${outer[@]}" > "srv_$name.log" 2>&1 &
  local srv_pid=$!
  sleep 0.4
  local url="$url"
  if [[ "$url" == *localhost* ]]; then url="${url/localhost/127.0.0.1}"; fi
  local out
  if out=$(timeout 60 "$BIN" connect --url "$url" --transport "$transport" \
      --key cli --peer-spki srv.spki.der --credit \
      --credit-bytes "$bytes" --credit-window "$window" "${outer[@]}" 2>&1); then
    if grep -q "WSTP_E0_CREDIT_OK transport=$transport bytes=$bytes" <<<"$out"; then
      echo "PASS $name (window=$window bytes=$bytes)"
      pass=$((pass + 1))
    else
      echo "FAIL $name: unexpected client output: $out"
      fail=$((fail + 1))
    fi
  else
    echo "FAIL $name: client exit nonzero: $out"
    fail=$((fail + 1))
  fi
  kill "$srv_pid" 2>/dev/null || true
  wait "$srv_pid" 2>/dev/null || true
  sleep 0.2
}

# Plain and outer-TLS, WebSocket and HTTP polling, small and large windows.
case_run ws-1k-300k        ws            ws://127.0.0.1:19101/      19101 1024    300000
case_run polling-1k-300k   polling       http://127.0.0.1:19102/     19102 1024    300000
case_run wss-1k-300k       ws            wss://127.0.0.1:19103/     19103 1024    300000
case_run https-polling-1k-300k polling   https://127.0.0.1:19104/    19104 1024    300000
case_run ws-64k-2m         ws            ws://127.0.0.1:19105/      19105 65536   2097152
case_run polling-64k-2m    polling       http://127.0.0.1:19106/     19106 65536   2097152
case_run wss-64k-2m        ws            wss://127.0.0.1:19107/      19107 65536   2097152
case_run https-polling-64k-2m polling    https://127.0.0.1:19108/    19108 65536   2097152

echo "=== summary: $pass passed, $fail failed (logs: $RUN) ==="
[ "$fail" -eq 0 ]