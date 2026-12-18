#!/usr/bin/env bash
# C1 independent-process QA suite: real server binary + real client binary +
# separate echo process, SOCKS5/HTTP CONNECT data, authorization, teardown,
# and a data matrix (sizes x parallelism) with client/server RSS/FD samples.
#
# This is a QA harness, not a product runtime dependency. It uses only local
# loopback/test credentials and a dedicated test CA; no OS network changes.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CLIENT_BIN="${CLIENT_BIN:-$ROOT/client/target/debug/sstp-client}"
SERVER_BIN="${SERVER_BIN:-$ROOT/target/debug/sstp-usernet}"
QA_SETUP="${QA_SETUP:-$ROOT/client/target/debug/qa_setup}"
MODE="${1:-all}"

if [[ "$MODE" != "basic" && "$MODE" != "matrix" && "$MODE" != "all" ]]; then
  echo "usage: $0 [all|basic|matrix]" >&2
  exit 2
fi

if [[ "${BUILD:-1}" == "1" ]]; then
  (cd "$ROOT" && cargo build --bin sstp-usernet)
  (cd "$ROOT/client" && cargo build --bin sstp-client --bin qa_setup)
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/sstp-qa.XXXXXX")"
CLIENT_PID=""; SERVER_PID=""; ECHO_PID=""; MON_PID=""
cleanup() {
  if [[ "${KEEP_PROC:-0}" == "1" ]]; then
    echo "processes kept (KEEP_PROC=1)"
    return
  fi
  for pid in "$CLIENT_PID" "$SERVER_PID" "$ECHO_PID" "$MON_PID"; do
    [[ -n "${pid:-}" ]] && kill "$pid" 2>/dev/null || true
  done
  if [[ "${KEEP:-0}" == "1" ]]; then
    echo "artifacts kept in $TMP"
  else
    rm -rf "$TMP"
  fi
}
trap cleanup EXIT

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

SRV="$(free_port)"; SOCKS="$(free_port)"; HTTP="$(free_port)"; ECHO="$(free_port)"

# Separate echo process: HTTP server that returns the request body, logging
# each request (server-side observation).
cat > "$TMP/echo.py" <<'PY'
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port = int(sys.argv[1])
log = sys.argv[2]

class H(BaseHTTPRequestHandler):
    def _handle(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(n) if n else b""
        with open(log, "ab") as f:
            f.write((self.command + " " + self.path + "\n").encode())
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_GET = _handle
    do_POST = _handle
    def log_message(self, *a):
        pass

ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
PY

python3 "$TMP/echo.py" "$ECHO" "$TMP/echo.log" &
ECHO_PID=$!
for _ in $(seq 1 100); do
  python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2); s.connect(('127.0.0.1',$ECHO)); s.close()" 2>/dev/null && break
  sleep 0.05
done

"$QA_SETUP" --output-dir "$TMP/server" --listen "127.0.0.1:$SRV" \
  --gateway-port "$ECHO" --username alice --password clientPass > "$TMP/setup.env"
# shellcheck disable=SC1091
source "$TMP/setup.env"

"$SERVER_BIN" serve --config "$CONFIG" > "$TMP/server.log" 2>&1 &
SERVER_PID=$!
# The server binary is large and needs a moment to bind; wait until the TCP
# listener accepts before starting the client (avoid a one-shot connect race).
SERVER_READY=0
for _ in $(seq 1 400); do
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then break; fi
  if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2); s.connect(('127.0.0.1',$SRV)); s.close()" 2>/dev/null; then
    SERVER_READY=1; break
  fi
  sleep 0.025
done
if [[ "$SERVER_READY" != "1" ]]; then
  echo "FAIL: server did not become ready"
  cat "$TMP/server.log" 2>/dev/null || true
  exit 1
fi

printf 'clientPass\n' > "$TMP/pw"
chmod 600 "$TMP/pw"

cat > "$TMP/client.toml" <<EOF
name = "qa"
server = "127.0.0.1:$SRV"
username = "alice"
credential_ref = "file:$TMP/pw"
socks5_listen = "127.0.0.1:$SOCKS"
http_connect_listen = "127.0.0.1:$HTTP"
max_flows = 64
connect_timeout_ms = 5000
server_name = "localhost"
ca_file = "$CA"
vpn_subnet = "10.100.0.0/24"
gateway_ip = "10.100.0.1"
mtu = 1400
idle_timeout_ms = 300000
allow_cidrs = ["10.100.0.1/32"]
EOF

"$CLIENT_BIN" run --profile "$TMP/client.toml" > "$TMP/client.log" 2>&1 &
CLIENT_PID=$!
READY=0
for _ in $(seq 1 200); do
  grep -q '^READY' "$TMP/client.log" && { READY=1; break; }
  kill -0 "$CLIENT_PID" 2>/dev/null || break
  sleep 0.05
done
if [[ "$READY" != "1" ]]; then
  echo "FAIL: client did not become ready"
  cat "$TMP/client.log" "$TMP/server.log" 2>/dev/null || true
  exit 1
fi
echo "READY: client=$CLIENT_PID server=$SERVER_PID echo=$ECHO_PID socks=$SOCKS http=$HTTP target=10.100.0.1:$ECHO"

socks5_code() {
  # $1=cmd $2=ip $3=port; prints the SOCKS5 REP byte.
  python3 - "$SOCKS" "$1" "$2" "$3" <<'PY'
import socket, sys
front = int(sys.argv[1]); cmd = int(sys.argv[2], 0)
ip = sys.argv[3]; port = int(sys.argv[4])
s = socket.create_connection(("127.0.0.1", front), timeout=5)
s.sendall(bytes([5, 1, 0]))
resp = s.recv(2)
assert resp == b"\x05\x00", resp
req = bytes([5, cmd, 0, 1]) + bytes(map(int, ip.split("."))) + port.to_bytes(2, "big")
s.sendall(req)
rep = s.recv(10)[1]
print(rep)
s.close()
PY
}

# --- Basic independent-process checks ---
head -c 65536 /dev/urandom > "$TMP/payload.bin"
curl -sS --max-time 20 --socks5 "127.0.0.1:$SOCKS" \
  -X POST --data-binary @"$TMP/payload.bin" \
  "http://10.100.0.1:$ECHO/echo" -o "$TMP/out.socks"
cmp "$TMP/payload.bin" "$TMP/out.socks"
curl -sS --max-time 20 --proxytunnel -x "http://127.0.0.1:$HTTP" \
  -X POST --data-binary @"$TMP/payload.bin" \
  "http://10.100.0.1:$ECHO/echo" -o "$TMP/out.http"
cmp "$TMP/payload.bin" "$TMP/out.http"
echo "PASS: SOCKS5 CONNECT and HTTP CONNECT carried 64 KiB bidirectionally"

DENIED="$(socks5_code 0x01 10.100.0.2 1234)"
[[ "$DENIED" == "2" ]] || { echo "FAIL: denied SOCKS5 rep=$DENIED (expected 02)"; exit 1; }
UDP="$(socks5_code 0x03 10.100.0.1 "$ECHO")"
[[ "$UDP" == "7" ]] || { echo "FAIL: UDP ASSOCIATE rep=$UDP (expected 07)"; exit 1; }
echo "PASS: explicit authorization (denied=02) and UDP ASSOCIATE refused (07), not success"

# --- Matrix (sizes x parallelism) through SOCKS5, RSS/FD sampled ---
MATRIX_FAILED=0
matrix() {
  local sizes_str=${MATRIX_SIZES:-"1024 65536 262144 1048576 10485760"}
  local pars_str=${MATRIX_PARS:-"1 2 4 8 16"}
  read -r -a sizes <<< "$sizes_str"
  read -r -a pars <<< "$pars_str"
  local results="$TMP/matrix.tsv"
  : > "$results"
  # Resource sampler: max RSS (kB) and FD count for client/server.
  (
    while kill -0 "$CLIENT_PID" 2>/dev/null && kill -0 "$SERVER_PID" 2>/dev/null; do
      local_crss=$(awk '/VmRSS/{print $2}' "/proc/$CLIENT_PID/status" 2>/dev/null || echo 0)
      local_cfds=$(ls "/proc/$CLIENT_PID/fd" 2>/dev/null | wc -l)
      local_srss=$(awk '/VmRSS/{print $2}' "/proc/$SERVER_PID/status" 2>/dev/null || echo 0)
      local_sfds=$(ls "/proc/$SERVER_PID/fd" 2>/dev/null | wc -l)
      echo "$local_crss $local_cfds $local_srss $local_sfds"
      sleep 0.5
    done
  ) > "$TMP/resources.log" &
  MON_PID=$!

  for size in "${sizes[@]}"; do
    head -c "$size" /dev/urandom > "$TMP/seed.bin"
    for par in "${pars[@]}"; do
      local pids=() i=0
      local start=$(date +%s%N)
      for ((i = 0; i < par; i++)); do
          rm -f "$TMP/out.$i"
          curl -sS --max-time 60 --socks5 "127.0.0.1:$SOCKS" \
            -X POST --data-binary @"$TMP/seed.bin" \
            "http://10.100.0.1:$ECHO/echo" -o "$TMP/out.$i" \
            -w "$size $par %{time_total} %{size_download}\n" >> "$results" &
          pids+=($!)
        done
        local cell_ok=1
        local failed=0
        for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
        local end=$(date +%s%N)
        local ms=$(( (end - start) / 1000000 ))
        if [[ "$failed" != "0" ]]; then cell_ok=0; fi
        for ((i = 0; i < par; i++)); do
          cmp -s "$TMP/seed.bin" "$TMP/out.$i" || { echo "FAIL: matrix payload mismatch size=$size par=$par i=$i"; cell_ok=0; }
        done
        if [[ "$cell_ok" == "1" ]]; then
          echo "PASS matrix size=$size par=$par wall_ms=$ms" >&2
        else
          echo "FAIL: matrix size=$size par=$par (see $results)" >&2
          MATRIX_FAILED=1
        fi
      done
    done
  kill "$MON_PID" 2>/dev/null || true
  local max_crss max_cfds max_srss max_sfds
  max_crss=$(awk '{if($1>m)m=$1} END{print m+0}' "$TMP/resources.log")
  max_cfds=$(awk '{if($2>m)m=$2} END{print m+0}' "$TMP/resources.log")
  max_srss=$(awk '{if($3>m)m=$3} END{print m+0}' "$TMP/resources.log")
  max_sfds=$(awk '{if($4>m)m=$4} END{print m+0}' "$TMP/resources.log")
  if [[ "$MATRIX_FAILED" == "1" ]]; then
    echo "MATRIX FAIL: one or more cells failed (see $results)"
  else
    echo "MATRIX PASS: ${#sizes[@]} sizes x ${#pars[@]} parallelisms; max client RSS=${max_crss}kB FD=${max_cfds}; server RSS=${max_srss}kB FD=${max_sfds}"
  fi
  echo "MATRIX_LOG=$results"
  if [[ -n "${MATRIX_OUT:-}" ]]; then
    mkdir -p "$(dirname "$MATRIX_OUT")"
    cp "$results" "${MATRIX_OUT}.tsv"
    cp "$TMP/resources.log" "${MATRIX_OUT}.resources.log" 2>/dev/null || true
  fi
}

if [[ "$MODE" == "matrix" || "$MODE" == "all" ]]; then
  matrix
fi

# --- Disconnect: kill the server, verify the client exits and ports close ---
if [[ "$MODE" == "all" || "$MODE" == "basic" ]]; then
  kill -TERM "$SERVER_PID" 2>/dev/null || true
  for _ in $(seq 1 100); do
    kill -0 "$CLIENT_PID" 2>/dev/null || break
    sleep 0.05
  done
  if kill -0 "$CLIENT_PID" 2>/dev/null; then
    echo "FAIL: client did not exit after server disconnect"
    exit 1
  fi
  sleep 0.3
  if python3 -c "import socket; s=socket.socket(); s.settimeout(0.3); s.connect(('127.0.0.1',$SOCKS))" 2>/dev/null; then
    echo "FAIL: SOCKS port still open after client exit"
    exit 1
  fi
  echo "PASS: server disconnect ended the client and closed the loopback fronts"
fi

if [[ "${MATRIX_FAILED:-0}" == "1" ]]; then
  echo "QA_SUITE_FAIL mode=$MODE matrix_failures=1 log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"
  exit 1
fi

echo "QA_SUITE_PASS mode=$MODE log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"