#!/usr/bin/env bash
# C1 independent-process QA suite: real server binary + real client binary +
# separate echo process, SOCKS5/HTTP CONNECT data, authorization, teardown,
# and a data matrix (sizes x parallelism x front) with per-connection unique
# payloads (size + SHA256) and client/server RSS/FD samples.
#
# The matrix deliberately poisons proxy/NO_PROXY environment variables and
# passes --noproxy "" plus an explicit front. A harness/environment bypass
# therefore fails instead of silently testing a direct path. Every response
# is compared with the SHA256 of that connection's own payload and the echo
# log must contain a per-connection token, so shared-seed or cross-connection
# mixing cannot produce a false PASS.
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
# each request path (server-side observation, including a per-connection token).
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
connect_timeout_ms = ${CONNECT_TIMEOUT_MS:-5000}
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

# Run one request through an explicit front with hostile proxy environment.
# $1=front $2=size $3=par $4=i $5=rep; writes a TSV cell and logs PASS/FAIL.
# The payload and output are per-connection, and the echo path carries a
# unique token so the echo log proves this exact request traversed the proxy.
run_cell() {
  local front=$1 size=$2 par=$3 i=$4 rep=$5
  local tag="${front}.${size}.${par}.${i}.${rep}"
  local payload="$TMP/payload.$tag.bin"
  local out="$TMP/out.$tag.bin"
  local err="$TMP/curl.$tag.err"
  local res="$TMP/curl.$tag.res"
  local tok="tok-${front}-${size}-${par}-${i}-${rep}-$$-${RANDOM}"
  head -c "$size" /dev/urandom > "$payload"
  local expected
  expected=$(sha256sum "$payload" | awk '{print $1}')

  local -a pargs
  if [[ "$front" == "socks5" ]]; then
    pargs=(--socks5 "127.0.0.1:$SOCKS")
  else
    pargs=(--proxy "http://127.0.0.1:$HTTP" --proxytunnel)
  fi

  # Deliberately bogus proxy env plus NO_PROXY for the target. The explicit
  # front and --noproxy "" must win; any env bypass fails this cell with
  # PROXY_ENV_LEAK instead of silently bypassing the VPN front.
  local rc=0 http=0 time=0 dl=0
  env http_proxy="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
      all_proxy="http://127.0.0.1:1" HTTP_PROXY="http://127.0.0.1:1" \
      HTTPS_PROXY="http://127.0.0.1:1" ALL_PROXY="http://127.0.0.1:1" \
      NO_PROXY="10.100.0.0/24,10.100.0.1" no_proxy="10.100.0.0/24,10.100.0.1" \
      curl "${pargs[@]}" --noproxy "" \
        --max-time "${CURL_MAX_TIME:-60}" \
        -X POST --data-binary @"$payload" \
        "http://10.100.0.1:$ECHO/echo/$tok" \
        -o "$out" \
        -w '%{http_code} %{time_total} %{size_download}\n' > "$res" 2>"$err" || rc=$?
  if [[ -s "$res" ]]; then read -r http time dl < "$res" || true; fi

  local result=FAIL class=""
  if [[ $rc -ne 0 ]]; then
    if grep -q '127\.0\.0\.1' "$err" 2>/dev/null && ! grep -q '10\.100\.0\.1' "$err" 2>/dev/null; then
      class=PROXY_ENV_LEAK
    elif [[ $rc -eq 28 ]]; then class=TIMEOUT
    elif [[ $rc -eq 56 ]]; then class=CONNECTION_RESET
    elif [[ $rc -eq 52 ]]; then class=EMPTY_REPLY
    elif [[ $rc -eq 7 ]]; then class=CONNECTION_REFUSED
    elif [[ $rc -eq 6 ]]; then class=DNS_FAILURE
    else class=CURL_ERROR
    fi
  elif [[ "$http" != "200" ]]; then
    class=HTTP_ERROR
  elif [[ ! -s "$out" ]]; then
    class=NO_OUTPUT
  else
    local actual asize
    actual=$(sha256sum "$out" | awk '{print $1}')
    asize=$(stat -c%s "$out")
    if [[ "$actual" != "$expected" || "$asize" != "$size" ]]; then
      class=INTEGRITY_MISMATCH
    elif ! grep -qF -- "$tok" "$TMP/echo.log" 2>/dev/null; then
      class=SERVER_OBSERVATION_MISSING
    else
      result=PASS
      class=ok
    fi
  fi

  printf '%s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
    "$front" "$size" "$par" "$i" "$rep" "$rc" "${http:-0}" "$time" "${dl:-0}" \
    "$result" "$class" "$expected" "$tok" > "$TMP/cell.$tag.tsv"
  if [[ "$result" == PASS ]]; then
    # Keep hashes/tokens in the TSV, not the multi-megabyte payloads.
    if [[ "${KEEP:-0}" != "1" ]]; then rm -f "$payload" "$out"; fi
    echo "PASS cell front=$front size=$size par=$par i=$i rep=$rep time=${time}s bytes=$dl" >&2
  else
    echo "FAIL cell front=$front size=$size par=$par i=$i rep=$rep rc=$rc http=$http class=$class" >&2
    sed -n '1,5p' "$err" >&2 || true
  fi
}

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

http_connect_status() {
  # $1=host $2=port; prints the proxy CONNECT status code.
  python3 - "$HTTP" "$1" "$2" <<'PY'
import socket, sys
proxy = int(sys.argv[1]); host = sys.argv[2]; port = int(sys.argv[3])
s = socket.create_connection(("127.0.0.1", proxy), timeout=5)
s.sendall(f"CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n".encode())
line = s.recv(64).split(b"\r\n")[0].decode()
parts = line.split()
print(parts[1] if len(parts) > 1 else "0")
s.close()
PY
}

# --- Basic independent-process checks (both fronts, unique 64 KiB payload) ---
BASIC_FAILED=0
for front in socks5 http; do
  run_cell "$front" 65536 1 0 0 >/dev/null 2>&1 || true
  cell="$TMP/cell.${front}.65536.1.0.0.tsv"
  if [[ -f "$cell" ]] && grep -q ' PASS ' "$cell"; then
    echo "PASS: $front CONNECT carried 64 KiB with matching SHA256 and server-side token"
  else
    echo "FAIL: $front 64 KiB basic check" >&2
    [[ -f "$cell" ]] && cat "$cell" >&2
    BASIC_FAILED=1
  fi
done
[[ "$BASIC_FAILED" == "0" ]] || exit 1

DENIED="$(socks5_code 0x01 10.100.0.2 1234)"
[[ "$DENIED" == "2" ]] || { echo "FAIL: denied SOCKS5 rep=$DENIED (expected 02)"; exit 1; }
UDP="$(socks5_code 0x03 10.100.0.1 "$ECHO")"
[[ "$UDP" == "7" ]] || { echo "FAIL: UDP ASSOCIATE rep=$UDP (expected 07)"; exit 1; }
HTTP_DENIED="$(http_connect_status 10.100.0.2 1234)"
[[ "$HTTP_DENIED" == "403" ]] || { echo "FAIL: denied HTTP CONNECT status=$HTTP_DENIED (expected 403)"; exit 1; }
echo "PASS: explicit authorization (SOCKS5 denied=02, HTTP CONNECT denied=403) and UDP ASSOCIATE refused (07), not success"

# --- Matrix (fronts x sizes x parallelism), unique per-connection payloads ---
MATRIX_TSV="$TMP/matrix.tsv"
: > "$MATRIX_TSV"
MATRIX_RUNS=0
MATRIX_PASS=0
MATRIX_FAILED=0
declare -A FAIL_CLASSES=()

preflight_front() {
  local front=$1
  # 1 KiB through the explicit front with the hostile env. If this fails the
  # harness cannot prove the front was used, so the matrix is invalid.
  run_cell "$front" 1024 1 0 0 >/dev/null 2>&1 || true
  local f="$TMP/cell.${front}.1024.1.0.0.tsv"
  if [[ -f "$f" ]] && grep -q ' PASS ' "$f"; then
    return 0
  fi
  echo "FAIL: proxy/NO_PROXY preflight for $front did not pass; explicit front required" >&2
  [[ -f "$f" ]] && cat "$f" >&2
  [[ -f "$TMP/curl.${front}.1024.1.0.0.err" ]] && sed -n '1,10p' "$TMP/curl.${front}.1024.1.0.0.err" >&2
  return 1
}

matrix_front() {
  local front=$1
  local sizes_str=${MATRIX_SIZES:-"1024 65536 262144 1048576 10485760"}
  local pars_str=${MATRIX_PARS:-"1 2 4 8 16"}
  local base_repeats=${MATRIX_REPEAT:-1}
  local important_repeats=${MATRIX_IMPORTANT_REPEAT:-3}
  read -r -a sizes <<< "$sizes_str"
  read -r -a pars <<< "$pars_str"
  MATRIX_BASE_CELLS=$(( ${#sizes[@]} * ${#pars[@]} ))
  local size par reps i rep pid
  local -a pids=()
  for size in "${sizes[@]}"; do
    for par in "${pars[@]}"; do
      reps=$base_repeats
      if (( size >= 1048576 || par >= 8 )); then reps=$important_repeats; fi
      for ((rep = 1; rep <= reps; rep++)); do
        pids=()
        for ((i = 0; i < par; i++)); do
          run_cell "$front" "$size" "$par" "$i" "$rep" &
          pids+=($!)
        done
        for pid in "${pids[@]}"; do wait "$pid" || true; done
        for ((i = 0; i < par; i++)); do
          local f="$TMP/cell.${front}.${size}.${par}.${i}.${rep}.tsv"
          if [[ -f "$f" ]]; then
            cat "$f" >> "$MATRIX_TSV"
            MATRIX_RUNS=$((MATRIX_RUNS + 1))
            # front size par i rep rc http time dl result class expected tok
            read -r _ _ _ _ _ _ _ _ _ result class _ _ < "$f" || true
            if [[ "$result" == PASS ]]; then
              MATRIX_PASS=$((MATRIX_PASS + 1))
            else
              MATRIX_FAILED=1
              FAIL_CLASSES[$class]=$(( ${FAIL_CLASSES[$class]:-0} + 1 ))
            fi
          else
            MATRIX_RUNS=$((MATRIX_RUNS + 1))
            MATRIX_FAILED=1
            FAIL_CLASSES[MISSING_RESULT]=$(( ${FAIL_CLASSES[MISSING_RESULT]:-0} + 1 ))
            echo "FAIL cell front=$front size=$size par=$par i=$i rep=$rep (missing result)" >&2
          fi
        done
      done
    done
  done
}

matrix() {
  MATRIX_BASE_CELLS=0
  local fronts=${MATRIX_FRONS:-"socks5 http"}
  read -r -a front_arr <<< "$fronts"
  # Resource sampler for the whole matrix (previous version sampled only the
  # first size and stopped early).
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

  local front
  for front in "${front_arr[@]}"; do
    if ! preflight_front "$front"; then
      kill "$MON_PID" 2>/dev/null || true
      MATRIX_FAILED=1
      return
    fi
    matrix_front "$front"
  done
  kill "$MON_PID" 2>/dev/null || true

  local max_crss max_cfds max_srss max_sfds
  max_crss=$(awk '{if($1>m)m=$1} END{print m+0}' "$TMP/resources.log")
  max_cfds=$(awk '{if($2>m)m=$2} END{print m+0}' "$TMP/resources.log")
  max_srss=$(awk '{if($3>m)m=$3} END{print m+0}' "$TMP/resources.log")
  max_sfds=$(awk '{if($4>m)m=$4} END{print m+0}' "$TMP/resources.log")
  local combos=$(( MATRIX_BASE_CELLS * ${#front_arr[@]} ))
  echo "MATRIX_SUMMARY fronts=$fronts base_cells_per_front=$MATRIX_BASE_CELLS combos=$combos runs=$MATRIX_RUNS pass=$MATRIX_PASS fail=$((MATRIX_RUNS - MATRIX_PASS))"
  if [[ ${#FAIL_CLASSES[@]} -gt 0 ]]; then
    local k
    for k in "${!FAIL_CLASSES[@]}"; do
      echo "MATRIX_FAIL_CLASS class=$k count=${FAIL_CLASSES[$k]}"
    done
  fi
  echo "MATRIX_RESOURCES max_client_rss_kb=$max_crss client_fd=$max_cfds server_rss_kb=$max_srss server_fd=$max_sfds"
  echo "MATRIX_LOG=$MATRIX_TSV"
  if [[ -n "${MATRIX_OUT:-}" ]]; then
    mkdir -p "$(dirname "$MATRIX_OUT")"
    cp "$MATRIX_TSV" "${MATRIX_OUT}.tsv"
    cp "$TMP/resources.log" "${MATRIX_OUT}.resources.log" 2>/dev/null || true
  fi
  if [[ "$MATRIX_FAILED" == "1" ]]; then
    echo "MATRIX FAIL: one or more cells failed (classes above; log $MATRIX_TSV)"
  else
    echo "MATRIX PASS: $combos (size,par,front) combos, $MATRIX_RUNS connection runs"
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
  if python3 -c "import socket; s=socket.socket(); s.settimeout(0.3); s.connect(('127.0.0.1',$HTTP))" 2>/dev/null; then
    echo "FAIL: HTTP CONNECT port still open after client exit"
    exit 1
  fi
  echo "PASS: server disconnect ended the client and closed the loopback fronts"
fi

if [[ "${BASIC_FAILED:-0}" == "1" || "${MATRIX_FAILED:-0}" == "1" ]]; then
  echo "QA_SUITE_FAIL mode=$MODE matrix_failures=$MATRIX_FAILED basic_failures=$BASIC_FAILED log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"
  exit 1
fi

echo "QA_SUITE_PASS mode=$MODE log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"