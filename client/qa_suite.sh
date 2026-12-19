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
# server's anonymous per-request UUID must show full reception and response
# completion for that UUID, so shared-seed or cross-connection mixing (or a
# partial server-side reception) cannot produce a false PASS.
#
# P0 (AGENTS §17): builds/temp live under /home/makoto/build (TMPDIR and
# CARGO_TARGET_DIR below); /tmp and /tmp/opencode are the same small tmpfs and
# are not used for large artifacts. A capacity preflight runs before tests,
# and each cell's payload/output is collected after verification even when
# KEEP=1 (only TSV/SHA/err/logs are retained).
#
# This is a QA harness, not a product runtime dependency. It uses only local
# loopback/test credentials and a dedicated test CA; no OS network changes.

set -euo pipefail
umask 077

# P0: dedicated 0700 mktemp run dirs under TMPDIR (default /home/makoto/build/tmp)
# and Cargo target under /home/makoto/build (AGENTS §17). /tmp is a small tmpfs
# and /tmp/opencode is the same mount; neither is used for large artifacts.
export TMPDIR="${TMPDIR:-/home/makoto/build/tmp}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/home/makoto/build/sstp-usernet/target}"
mkdir -p "$TMPDIR"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CLIENT_BIN="${CLIENT_BIN:-$CARGO_TARGET_DIR/debug/sstp-client}"
SERVER_BIN="${SERVER_BIN:-$CARGO_TARGET_DIR/debug/sstp-usernet}"
QA_SETUP="${QA_SETUP:-$CARGO_TARGET_DIR/debug/qa_setup}"
MODE="${1:-all}"

if [[ "$MODE" != "basic" && "$MODE" != "matrix" && "$MODE" != "mixed" && "$MODE" != "all" ]]; then
  echo "usage: $0 [all|basic|matrix|mixed]" >&2
  exit 2
fi

if [[ "${BUILD:-1}" == "1" ]]; then
  (cd "$ROOT" && cargo build --bin sstp-usernet)
  (cd "$ROOT/client" && cargo build --bin sstp-client --bin qa_setup)
fi

TMP="$(mktemp -d "$TMPDIR/sstp-qa.XXXXXX")"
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

# P0: estimate required temp bytes (payload+output per cell, +20% headroom) and
# enforce AGENTS §17 thresholds. Fail before starting heavy work, not mid-run.
capacity_preflight() {
  local mode=${1:-matrix}
  local avail_kb home_avail_kb tmp_pct
  avail_kb=$(df -Pk "$TMPDIR" | awk 'NR==2{print $4}')
  home_avail_kb=$(df -Pk /home | awk 'NR==2{print $4}')
  tmp_pct=$(df -P /tmp | awk 'NR==2{gsub("%","",$5); print $5}')
  (( tmp_pct >= 85 )) && { echo "CAPACITY STOP: /tmp ${tmp_pct}% (>=85%)" >&2; exit 2; }
  (( tmp_pct >= 70 )) && echo "CAPACITY WARN: /tmp ${tmp_pct}% (>=70%)" >&2
  (( home_avail_kb < 30*1024*1024 )) && { echo "CAPACITY STOP: /home free <30G" >&2; exit 2; }
  (( home_avail_kb < 50*1024*1024 )) && echo "CAPACITY WARN: /home free <50G" >&2

  local sizes_str=${MATRIX_SIZES:-"1024 65536 262144 1048576 10485760"}
  local pars_str=${MATRIX_PARS:-"1 2 4 8 16"}
  local fronts_str=${MATRIX_FRONS:-"socks5 http"}
  local base_repeats=${MATRIX_REPEAT:-1} important_repeats=${MATRIX_IMPORTANT_REPEAT:-3}
  local -a sizes pars fronts
  read -r -a sizes <<< "$sizes_str"
  read -r -a pars <<< "$pars_str"
  read -r -a fronts <<< "$fronts_str"
  local bytes=0 peak=0 size par reps cells batch
  if [[ "$mode" == "mixed" ]]; then
    local large_size=${MIXED_LARGE_SIZE:-10485760}
    local small_size=${MIXED_SMALL_SIZE:-1024}
    local par=${MIXED_PAR:-16}
    local small_par=${MIXED_SMALL_PAR:-$par}
    local reps=${MIXED_REPEATS:-3}
    # Per rep: par large cells + small_par small cells, each payload+output.
    bytes=$(( reps * (par * 2 * large_size + small_par * 2 * small_size) ))
    peak=$(( par * 2 * large_size + small_par * 2 * small_size ))
  elif [[ "$mode" == "basic" ]]; then
    bytes=$(( 2 * 2 * 2 * 65536 ))
    peak=$bytes
  else
    for size in "${sizes[@]}"; do
      for par in "${pars[@]}"; do
        reps=$base_repeats
        (( size >= 1048576 || par >= 8 )) && reps=$important_repeats
        cells=$(( reps * par ))
        bytes=$(( bytes + cells * 2 * size ))
        batch=$(( par * 2 * size ))
        (( batch > peak )) && peak=$batch
      done
    done
    bytes=$(( bytes * ${#fronts[@]} ))
  fi
  bytes=$(( bytes + 4 * 2 * 65536 ))  # basic/preflight cells
  local required_kb=$(( (bytes + bytes / 5) / 1024 ))
  local peak_kb=$(( (peak + peak / 5) / 1024 ))
  echo "CAPACITY mode=$mode tmp_avail_kb=$avail_kb home_avail_kb=$home_avail_kb required_kb=$required_kb peak_batch_kb=$peak_kb"
  if (( avail_kb < required_kb )); then
    echo "CAPACITY STOP: TMPDIR avail < required; free temp space or reduce MATRIX_SIZES/PARS/REPEAT" >&2
    exit 2
  fi
}

# Separate echo process: HTTP server that returns the request body and logs
# staged per-request events (reached, receive start/full, response start/done)
# with an anonymous UUID. It spools the body to a temp file so large parallel
# uploads do not accumulate in memory, and emits the UUID in a response header
# so the client can correlate the exact request without logging payloads.
cat > "$TMP/echo.py" <<'PY'
import os
import sys
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port = int(sys.argv[1])
log_path = sys.argv[2]
spool_dir = sys.argv[3]
os.makedirs(spool_dir, exist_ok=True)
lock = threading.Lock()

def log(rid, event, **fields):
    parts = [rid, event] + [f"{k}={v}" for k, v in fields.items()]
    line = " ".join(parts) + "\n"
    with lock:
        with open(log_path, "ab") as f:
            f.write(line.encode())

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _handle(self):
        n = int(self.headers.get("Content-Length", "0"))
        rid = uuid.uuid4().hex
        log(rid, "REACH", method=self.command)
        log(rid, "RECV_START", expected=n)
        tmp = tempfile.NamedTemporaryFile(delete=False, dir=spool_dir)
        tmp_path = tmp.name
        received = 0
        try:
            while received < n:
                chunk = self.rfile.read(min(65536, n - received))
                if not chunk:
                    log(rid, "RECV_SHORT", received=received, expected=n)
                    self.send_response(400)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                tmp.write(chunk)
                received += len(chunk)
            tmp.flush()
            tmp.close()
            log(rid, "RECV_FULL", bytes=received)
            with open(tmp_path, "rb") as body:
                log(rid, "RESP_START", bytes=received)
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", str(received))
                self.send_header("X-Echo-Request-Id", rid)
                self.end_headers()
                written = 0
                while True:
                    chunk = body.read(65536)
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    written += len(chunk)
            log(rid, "RESP_DONE", bytes=written)
        except Exception as e:
            log(rid, "ERROR", error=type(e).__name__)
            raise
        finally:
            try:
                tmp.close()
            except Exception:
                pass
            try:
                os.unlink(tmp_path)
            except OSError:
                pass

    do_GET = _handle
    do_POST = _handle
    def log_message(self, *a):
        pass

ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
PY

mkdir -p "$TMP/spool"
python3 "$TMP/echo.py" "$ECHO" "$TMP/echo.log" "$TMP/spool" &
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
# The payload and output are per-connection. The echo server returns an
# anonymous request UUID in X-Echo-Request-Id; the client records it and
# requires matching RECV_FULL/RESP_DONE events, so a response from another
# connection or a partial server-side reception cannot produce a false PASS.
# TSV fields (18): front size par i rep rc http time_total time_connect
# time_starttransfer size_upload size_download speed_upload speed_download
# result class expected_sha256 request_id
run_cell() {
  local front=$1 size=$2 par=$3 i=$4 rep=$5
  local tag="${front}.${size}.${par}.${i}.${rep}"
  _CELL_FRONT=$front; _CELL_SIZE=$size; _CELL_PAR=$par; _CELL_I=$i; _CELL_REP=$rep
  _CELL_TAG=$tag; _CELL_EXPECTED=""
  local payload="$TMP/payload.$tag.bin"
  local out="$TMP/out.$tag.bin"
  local err="$TMP/curl.$tag.err"
  local res="$TMP/curl.$tag.res"
  local hdr="$TMP/curl.$tag.hdr"
  head -c "$size" /dev/urandom > "$payload"
  local expected
  expected=$(sha256sum "$payload" | awk '{print $1}')
  _CELL_EXPECTED=$expected

  local -a pargs
  if [[ "$front" == "socks5" ]]; then
    pargs=(--socks5 "127.0.0.1:$SOCKS")
  else
    pargs=(--proxy "http://127.0.0.1:$HTTP" --proxytunnel)
  fi

  # Deliberately bogus proxy env plus NO_PROXY for the target. The explicit
  # front and --noproxy "" must win; any env bypass fails this cell with
  # PROXY_ENV_LEAK instead of silently bypassing the VPN front.
  local rc=0 http=0 t_total=0 t_connect=0 t_start=0 t_up=0 t_down=0 s_up=0 s_down=0
  local rid=""
  env http_proxy="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
      all_proxy="http://127.0.0.1:1" HTTP_PROXY="http://127.0.0.1:1" \
      HTTPS_PROXY="http://127.0.0.1:1" ALL_PROXY="http://127.0.0.1:1" \
      NO_PROXY="10.100.0.0/24,10.100.0.1" no_proxy="10.100.0.0/24,10.100.0.1" \
      timeout --kill-after=5 "${CELL_TIMEOUT:-90}" \
        curl "${pargs[@]}" --noproxy "" \
        --max-time "${CURL_MAX_TIME:-60}" \
        -X POST --data-binary @"$payload" \
        "http://10.100.0.1:$ECHO/echo/" \
        -o "$out" -D "$hdr" \
        -w '%{http_code}|%{time_total}|%{time_connect}|%{time_starttransfer}|%{size_upload}|%{size_download}|%{speed_upload}|%{speed_download}' > "$res" 2>"$err" || rc=$?
  if [[ -s "$res" ]]; then
    IFS='|' read -r http t_total t_connect t_start t_up t_down s_up s_down < "$res" || true
  fi
  if [[ -s "$hdr" ]]; then
    rid=$(grep -i '^X-Echo-Request-Id:' "$hdr" | head -1 | tr -d '\r' | awk '{print $2}')
  fi
  local asize=0
  [[ -f "$out" ]] && asize=$(stat -c%s "$out")

  local result=FAIL class=""
  if [[ $rc -ne 0 ]]; then
    if grep -q '127\.0\.0\.1' "$err" 2>/dev/null && ! grep -q '10\.100\.0\.1' "$err" 2>/dev/null; then
      class=PROXY_ENV_LEAK
    elif [[ $rc -eq 28 ]]; then
      # Distinguish a partial transfer, a server that received the upload but
      # did not finish the response, and a connect/upload-phase timeout. The
      # time_connect heuristic is a classifier, not proof; the TSV keeps the
      # raw timings for the 5 s vs 15 s investigation.
      if [[ "$asize" != "0" && "$asize" != "$size" ]]; then
        class=PARTIAL_TIMEOUT
      elif grep -q "^${rid:-__none__} RECV_FULL" "$TMP/echo.log" 2>/dev/null; then
        class=RESPONSE_TIMEOUT
      elif [[ "$t_connect" != "0.000000" ]]; then
        class=UPLOAD_TIMEOUT
      else
        class=CONNECT_TIMEOUT
      fi
    elif [[ $rc -eq 124 ]]; then class=CELL_TIMEOUT
    elif [[ $rc -eq 56 ]]; then class=CONNECTION_RESET
    elif [[ $rc -eq 52 ]]; then class=EMPTY_REPLY
    elif [[ $rc -eq 7 ]]; then class=CONNECTION_REFUSED
    elif [[ $rc -eq 6 ]]; then class=DNS_FAILURE
    else class=CURL_ERROR
    fi
  elif [[ "$http" != "200" ]]; then
    class=HTTP_ERROR
  elif [[ "$asize" == "0" ]]; then
    class=NO_OUTPUT
  else
    local actual
    actual=$(sha256sum "$out" | awk '{print $1}')
    if [[ "$actual" != "$expected" || "$asize" != "$size" ]]; then
      class=INTEGRITY_MISMATCH
    elif [[ -z "$rid" ]]; then
      class=SERVER_OBSERVATION_MISSING
    elif ! grep -q "^$rid RECV_FULL bytes=$size$" "$TMP/echo.log" 2>/dev/null; then
      class=SERVER_OBSERVATION_INCOMPLETE
    elif ! grep -q "^$rid RESP_DONE bytes=$size$" "$TMP/echo.log" 2>/dev/null; then
      class=SERVER_OBSERVATION_INCOMPLETE
    else
      result=PASS
      class=ok
    fi
  fi

  local tsv_tmp="$TMP/cell.$tag.tsv.tmp"
  printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
    "$front" "$size" "$par" "$i" "$rep" "$rc" "${http:-0}" "${t_total:-0}" "${t_connect:-0}" "${t_start:-0}" "${t_up:-0}" "${t_down:-0}" "${s_up:-0}" "${s_down:-0}" \
    "$result" "$class" "$expected" "${rid:-}" > "$tsv_tmp"
  mv -f "$tsv_tmp" "$TMP/cell.$tag.tsv"
  # P0: collect the per-cell payload/output after verification regardless of
  # KEEP; KEEP retains only TSV/SHA/err/logs, never multi-megabyte payloads.
  rm -f "$payload" "$out"
  if [[ "$result" == PASS ]]; then
    echo "PASS cell front=$front size=$size par=$par i=$i rep=$rep time_total=${t_total}s down=$t_down up=$t_up speed_down=${s_down} time_connect=${t_connect} time_start=${t_start}" >&2
  else
    echo "FAIL cell front=$front size=$size par=$par i=$i rep=$rep rc=$rc http=$http time_total=${t_total}s class=$class" >&2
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

# P3: always initialize harness counters; matrix/mixed skip the basic block
# but the final summary still reads these (previously unbound under set -u).
BASIC_FAILED=0
_CELL_FRONT=""; _CELL_SIZE=""; _CELL_PAR=""; _CELL_I=""; _CELL_REP=""
_CELL_TAG=""; _CELL_EXPECTED=""

# P3: if a cell exits before writing its TSV (unexpected shell error/signal),
# record an honest FAIL HARNESS_ERROR row instead of a missing result.
_write_harness_fail_tsv() {
  local f="$TMP/cell.${_CELL_FRONT:-?}.${_CELL_SIZE:-?}.${_CELL_PAR:-?}.${_CELL_I:-?}.${_CELL_REP:-?}.tsv"
  [[ -f "$f" ]] && return 0
  local tmp="$f.tmp"
  printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
    "${_CELL_FRONT:-?}" "${_CELL_SIZE:-?}" "${_CELL_PAR:-?}" "${_CELL_I:-?}" "${_CELL_REP:-?}" \
    1 0 0 0 0 0 0 0 0 FAIL HARNESS_ERROR "${_CELL_EXPECTED:-}" "" > "$tmp" 2>/dev/null || true
  mv -f "$tmp" "$f" 2>/dev/null || true
}

_cell_guard() {
  trap '_write_harness_fail_tsv' EXIT
  run_cell "$@"
}

# --- Basic independent-process checks (both fronts, unique 64 KiB payload) ---
if [[ "$MODE" == "basic" || "$MODE" == "all" ]]; then
capacity_preflight basic
BASIC_FAILED=0
for front in socks5 http; do
  run_cell "$front" 65536 1 0 0 >/dev/null 2>&1 || true
  cell="$TMP/cell.${front}.65536.1.0.0.tsv"
  if [[ -f "$cell" ]] && grep -q ' PASS ' "$cell"; then
    echo "PASS: $front CONNECT carried 64 KiB with matching SHA256 and server-side observation"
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
fi

# --- Matrix (fronts x sizes x parallelism), unique per-connection payloads ---
MATRIX_TSV="$TMP/matrix.tsv"
: > "$MATRIX_TSV"
MATRIX_RUNS=0
MATRIX_PASS=0
MATRIX_FAILED=0
STATUS_MISMATCH=0
MISSING_RECONCILED=0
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

# P3: collect one launched cell, recording the subshell status. If the cell
# produced no TSV (e.g. SIGKILL/bypass of the guard), write an honest
# MISSING_RESULT row instead of leaving the started cell without a final
# state; MISSING is never counted as PASS.
collect_cell() {
  local front=$1 size=$2 par=$3 i=$4 rep=$5 st=$6
  local tag="${front}.${size}.${par}.${i}.${rep}"
  local f="$TMP/cell.${tag}.tsv"
  if [[ -f "$f" ]]; then
    cat "$f" >> "$MATRIX_TSV"
    MATRIX_RUNS=$((MATRIX_RUNS + 1))
    # front size par i rep rc http time_total time_connect time_starttransfer
    # size_upload size_download speed_upload speed_download result class
    # expected_sha256 request_id
    read -r _ _ _ _ _ _ _ _ _ _ _ _ _ _ result class _ _ < "$f" || true
    if [[ "$result" == PASS ]]; then
      MATRIX_PASS=$((MATRIX_PASS + 1))
      if [[ "$st" != "0" ]]; then
        STATUS_MISMATCH=$((STATUS_MISMATCH + 1))
        echo "WARN cell tag=$tag wrote PASS but subshell status=$st" >&2
      fi
    else
      MATRIX_FAILED=1
      FAIL_CLASSES[$class]=$(( ${FAIL_CLASSES[$class]:-0} + 1 ))
    fi
  else
    local tmp="$TMP/cell.${tag}.tsv.tmp"
    printf '%s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s %s\n' \
      "$front" "$size" "$par" "$i" "$rep" "$st" 0 0 0 0 0 0 0 0 0 FAIL MISSING_RESULT "" "" \
      > "$tmp" 2>/dev/null || true
    mv -f "$tmp" "$f" 2>/dev/null || true
    MATRIX_RUNS=$((MATRIX_RUNS + 1))
    MATRIX_FAILED=1
    MISSING_RECONCILED=$((MISSING_RECONCILED + 1))
    FAIL_CLASSES[MISSING_RESULT]=$(( ${FAIL_CLASSES[MISSING_RESULT]:-0} + 1 ))
    echo "FAIL cell front=$front size=$size par=$par i=$i rep=$rep (missing TSV; subshell status=$st)" >&2
  fi
}

collect_tag() {
  local tag=$1 st=$2 tf ts tp ti tr
  IFS='.' read -r tf ts tp ti tr <<< "$tag"
  collect_cell "$tf" "$ts" "$tp" "$ti" "$tr" "$st"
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
  local -a pids=() tags=() statuses=()
  for size in "${sizes[@]}"; do
    for par in "${pars[@]}"; do
      reps=$base_repeats
      if (( size >= 1048576 || par >= 8 )); then reps=$important_repeats; fi
      for ((rep = 1; rep <= reps; rep++)); do
        pids=(); tags=(); statuses=()
        for ((i = 0; i < par; i++)); do
          local tag="${front}.${size}.${par}.${i}.${rep}"
          tags+=("$tag")
          ( _cell_guard "$front" "$size" "$par" "$i" "$rep" ) &
          pids+=($!)
          echo "launch pid=${pids[-1]} tag=$tag" >> "$TMP/cells.status"
        done
        for idx in "${!pids[@]}"; do
          local st=0
          wait "${pids[$idx]}" || st=$?
          statuses[$idx]=$st
          echo "wait pid=${pids[$idx]} tag=${tags[$idx]} status=$st" >> "$TMP/cells.status"
        done
        for idx in "${!pids[@]}"; do
          collect_tag "${tags[$idx]}" "${statuses[$idx]}"
        done
      done
    done
  done
}

matrix() {
  capacity_preflight matrix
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
  echo "MATRIX_SUMMARY fronts=$fronts base_cells_per_front=$MATRIX_BASE_CELLS combos=$combos runs=$MATRIX_RUNS pass=$MATRIX_PASS fail=$((MATRIX_RUNS - MATRIX_PASS)) status_mismatch=$STATUS_MISMATCH missing_reconciled=$MISSING_RECONCILED statuses=$TMP/cells.status"
  if [[ ${#FAIL_CLASSES[@]} -gt 0 ]]; then
    local k
    for k in "${!FAIL_CLASSES[@]}"; do
      echo "MATRIX_FAIL_CLASS class=$k count=${FAIL_CLASSES[$k]}"
    done
  fi
  echo "MATRIX_RESOURCES max_client_rss_kb=$max_crss client_fd=$max_cfds server_rss_kb=$max_srss server_fd=$max_sfds"
  echo "MATRIX_LOG=$MATRIX_TSV"
  # Let the client close its sessions before capturing logs, so the server
  # emits per-session final inject stats (Drop) into the copied log.
  kill -TERM "$CLIENT_PID" 2>/dev/null || true
  for _ in $(seq 1 200); do
    kill -0 "$CLIENT_PID" 2>/dev/null || break
    sleep 0.05
  done
  kill -KILL "$CLIENT_PID" 2>/dev/null || true

  if [[ -n "${MATRIX_OUT:-}" ]]; then
    mkdir -p "$(dirname "$MATRIX_OUT")"
    {
      echo '# front size par i rep rc http time_total time_connect time_starttransfer size_upload size_download speed_upload speed_download result class expected_sha256 request_id'
      cat "$MATRIX_TSV"
    } > "${MATRIX_OUT}.tsv"
    cp "$TMP/resources.log" "${MATRIX_OUT}.resources.log" 2>/dev/null || true
    cp "$TMP/server.log" "${MATRIX_OUT}.server.log" 2>/dev/null || true
    cp "$TMP/client.log" "${MATRIX_OUT}.client.log" 2>/dev/null || true
    cp "$TMP/echo.log" "${MATRIX_OUT}.echo.log" 2>/dev/null || true
    cp "$TMP/cells.status" "${MATRIX_OUT}.cells.status" 2>/dev/null || true
  fi
  if [[ "$MATRIX_FAILED" == "1" ]]; then
    echo "MATRIX FAIL: one or more cells failed (classes above; log $MATRIX_TSV)"
  else
    echo "MATRIX PASS: $combos (size,par,front) combos, $MATRIX_RUNS connection runs"
  fi
}

# P1: concurrent coexistence — one large par group on front_a and one small
# par group on front_b on the same server/client, repeating. Each cell keeps
# its own payload/output and TSV; per-cell attribution is by front/size/par/i.
mixed() {
  capacity_preflight mixed
  local front_a=${MIXED_FRONT_A:-socks5}
  local front_b=${MIXED_FRONT_B:-http}
  local large_size=${MIXED_LARGE_SIZE:-10485760}
  local small_size=${MIXED_SMALL_SIZE:-1024}
  local par=${MIXED_PAR:-16}
  local small_par=${MIXED_SMALL_PAR:-$par}
  local reps=${MIXED_REPEATS:-3}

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

  local r i f result class
  for ((r = 1; r <= reps; r++)); do
    local -a pids=() tags=() statuses=()
    for ((i = 0; i < par; i++)); do
      local ltag="${front_a}.${large_size}.${par}.${i}.${r}"
      tags+=("$ltag"); ( _cell_guard "$front_a" "$large_size" "$par" "$i" "$r" ) &
      pids+=($!); echo "launch pid=${pids[-1]} tag=$ltag" >> "$TMP/cells.status"
    done
    for ((i = 0; i < small_par; i++)); do
      local stag="${front_b}.${small_size}.${small_par}.${i}.${r}"
      tags+=("$stag"); ( _cell_guard "$front_b" "$small_size" "$small_par" "$i" "$r" ) &
      pids+=($!); echo "launch pid=${pids[-1]} tag=$stag" >> "$TMP/cells.status"
    done
    for idx in "${!pids[@]}"; do
      local st=0
      wait "${pids[$idx]}" || st=$?
      statuses[$idx]=$st
      echo "wait pid=${pids[$idx]} tag=${tags[$idx]} status=$st" >> "$TMP/cells.status"
    done
    for idx in "${!pids[@]}"; do
      collect_tag "${tags[$idx]}" "${statuses[$idx]}"
    done
  done
  kill "$MON_PID" 2>/dev/null || true

  local max_crss max_cfds max_srss max_sfds
  max_crss=$(awk '{if($1>m)m=$1} END{print m+0}' "$TMP/resources.log")
  max_cfds=$(awk '{if($2>m)m=$2} END{print m+0}' "$TMP/resources.log")
  max_srss=$(awk '{if($3>m)m=$3} END{print m+0}' "$TMP/resources.log")
  max_sfds=$(awk '{if($4>m)m=$4} END{print m+0}' "$TMP/resources.log")
  echo "MIXED_SUMMARY fronts=$front_a+$front_b large=$large_size small=$small_size par=$par small_par=$small_par reps=$reps runs=$MATRIX_RUNS pass=$MATRIX_PASS fail=$((MATRIX_RUNS - MATRIX_PASS)) status_mismatch=$STATUS_MISMATCH missing_reconciled=$MISSING_RECONCILED statuses=$TMP/cells.status"
  if [[ ${#FAIL_CLASSES[@]} -gt 0 ]]; then
    local k
    for k in "${!FAIL_CLASSES[@]}"; do
      echo "MIXED_FAIL_CLASS class=$k count=${FAIL_CLASSES[$k]}"
    done
  fi
  echo "MIXED_RESOURCES max_client_rss_kb=$max_crss client_fd=$max_cfds server_rss_kb=$max_srss server_fd=$max_sfds"
  echo "MIXED_LOG=$MATRIX_TSV"
  # Let the client close its sessions before capturing logs, so the server
  # emits per-session final inject stats (Drop) into the copied log.
  kill -TERM "$CLIENT_PID" 2>/dev/null || true
  for _ in $(seq 1 200); do
    kill -0 "$CLIENT_PID" 2>/dev/null || break
    sleep 0.05
  done
  kill -KILL "$CLIENT_PID" 2>/dev/null || true

  if [[ -n "${MATRIX_OUT:-}" ]]; then
    mkdir -p "$(dirname "$MATRIX_OUT")"
    {
      echo '# front size par i rep rc http time_total time_connect time_starttransfer size_upload size_download speed_upload speed_download result class expected_sha256 request_id'
      cat "$MATRIX_TSV"
    } > "${MATRIX_OUT}.tsv"
    cp "$TMP/resources.log" "${MATRIX_OUT}.resources.log" 2>/dev/null || true
    cp "$TMP/server.log" "${MATRIX_OUT}.server.log" 2>/dev/null || true
    cp "$TMP/client.log" "${MATRIX_OUT}.client.log" 2>/dev/null || true
    cp "$TMP/echo.log" "${MATRIX_OUT}.echo.log" 2>/dev/null || true
    cp "$TMP/cells.status" "${MATRIX_OUT}.cells.status" 2>/dev/null || true
  fi
  if [[ "$MATRIX_FAILED" == "1" ]]; then
    echo "MIXED FAIL: one or more cells failed (classes above; log $MATRIX_TSV)"
    return 1
  fi
  echo "MIXED PASS: $MATRIX_RUNS concurrent large/small connection runs"
}

if [[ "$MODE" == "mixed" ]]; then
  mixed
fi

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
  echo "QA_SUITE_FAIL mode=$MODE matrix_failures=$MATRIX_FAILED basic_failures=${BASIC_FAILED:-0} log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"
  exit 1
fi

echo "QA_SUITE_PASS mode=$MODE log=$TMP/client.log server=$TMP/server.log echo=$TMP/echo.log"