#!/usr/bin/env bash
# P4 staged server-memory measurement (debug builds, loopback QA stack).
# Samples the server RSS/PSS/FD/threads/socket-FD count at startup, session
# establishment, during/just after a transfer, idle +30/+60/+180 s, repeated
# load, and post-repeat idle. Logical tasks/permits/queue usage are not exposed
# by the server and are recorded as NOT_EXPOSED; socket FD count is a proxy.
# P0 (AGENTS §17): temp/build under /home/makoto/build; /tmp and /tmp/opencode
# are the same small tmpfs and are not used for large artifacts. Per-batch
# payloads/outputs are collected immediately; only stages/batches/logs remain.
set -euo pipefail
umask 077

export TMPDIR="${TMPDIR:-/home/makoto/build/tmp}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/home/makoto/build/sstp-usernet/target}"
mkdir -p "$TMPDIR"

CLIENT_BIN="${CLIENT_BIN:-/home/makoto/build/sstp-usernet/target/debug/sstp-client}"
SERVER_BIN="${SERVER_BIN:-/home/makoto/build/unified/target/debug/sstp-usernet}"
QA_SETUP="${QA_SETUP:-/home/makoto/build/sstp-usernet/target/debug/qa_setup}"
SIZE="${SIZE:-10485760}"
PAR="${PAR:-8}"
REPEATS="${REPEATS:-5}"
WORK="$(mktemp -d "${TMPDIR}/p4.XXXXXX")"
SRV="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
ECHO="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
SOCKS="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
HTTP="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1]);s.close()')"
SERVER_PID=""; CLIENT_PID=""; ECHO_PID=""
cleanup() {
  for pid in "$CLIENT_PID" "$SERVER_PID" "$ECHO_PID"; do
    [[ -n "${pid:-}" ]] && kill "$pid" 2>/dev/null || true
  done
  echo "artifacts: $WORK"
}
trap cleanup EXIT

# P0: binaries must exist in the P0 target dirs; fail before starting.
for b in "$CLIENT_BIN" "$SERVER_BIN" "$QA_SETUP"; do
  [[ -x "$b" ]] || { echo "missing binary: $b (build with the P0 target dirs)" >&2; exit 2; }
done
avail_kb=$(df -Pk "$TMPDIR" | awk 'NR==2{print $4}')
home_avail_kb=$(df -Pk /home | awk 'NR==2{print $4}')
required_kb=$(( (REPEATS * PAR * 2 * SIZE / 1024) * 6 / 5 ))
(( home_avail_kb < 30*1024*1024 )) && { echo "CAPACITY STOP: /home free <30G" >&2; exit 2; }
(( avail_kb < required_kb )) && { echo "CAPACITY STOP: TMPDIR avail < required" >&2; exit 2; }
echo "CAPACITY p4 tmp_avail_kb=$avail_kb home_avail_kb=$home_avail_kb required_kb=$required_kb"

cat > "$WORK/echo.py" <<'PY'
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
port = int(sys.argv[1]); log = sys.argv[2]
class H(BaseHTTPRequestHandler):
    def _h(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(n) if n else b""
        with open(log, "ab") as f:
            f.write((self.command + " " + self.path + "\n").encode())
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    do_GET = _h
    do_POST = _h
    def log_message(self, *a):
        pass
ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
PY

python3 "$WORK/echo.py" "$ECHO" "$WORK/echo.log" &
ECHO_PID=$!
for _ in $(seq 1 100); do
  python3 -c "import socket;s=socket.socket();s.settimeout(0.2);s.connect(('127.0.0.1',$ECHO));s.close()" 2>/dev/null && break
  sleep 0.05
done

"$QA_SETUP" --output-dir "$WORK/server" --listen "127.0.0.1:$SRV" \
  --gateway-port "$ECHO" --username alice --password clientPass > "$WORK/setup.env"
# shellcheck disable=SC1091
source "$WORK/setup.env"

"$SERVER_BIN" serve --config "$CONFIG" > "$WORK/server.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 400); do
  kill -0 "$SERVER_PID" 2>/dev/null || break
  if python3 -c "import socket;s=socket.socket();s.settimeout(0.2);s.connect(('127.0.0.1',$SRV));s.close()" 2>/dev/null; then break; fi
  sleep 0.025
done

printf 'clientPass\n' > "$WORK/pw"; chmod 600 "$WORK/pw"
cat > "$WORK/client.toml" <<EOF
name = "p4"
server = "127.0.0.1:$SRV"
username = "alice"
credential_ref = "file:$WORK/pw"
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

"$CLIENT_BIN" run --profile "$WORK/client.toml" > "$WORK/client.log" 2>&1 &
CLIENT_PID=$!
for _ in $(seq 1 200); do
  grep -q '^READY' "$WORK/client.log" && break
  kill -0 "$CLIENT_PID" 2>/dev/null || break
  sleep 0.05
done
grep -q '^READY' "$WORK/client.log" || { echo "client not ready"; cat "$WORK/client.log" "$WORK/server.log"; exit 1; }

make_payload() {
  head -c "$SIZE" /dev/urandom > "$WORK/payload.bin"
  EXPECTED=$(sha256sum "$WORK/payload.bin" | awk '{print $1}')
}

sample() {
  local stage=$1 pid=${2:-$SERVER_PID}
  local rss pss threads fds sock_fds pd anon tw logk
  rss=$(awk '/VmRSS/{print $2}' "/proc/$pid/status" 2>/dev/null) || true
  pss=$(awk '/VmPSS/{print $2}' "/proc/$pid/status" 2>/dev/null) || true
  threads=$(awk '/Threads/{print $2}' "/proc/$pid/status" 2>/dev/null) || true
  # P4: unavailable measurements must be NOT_EXPOSED, never fabricated 0.
  # VmPSS is absent on this host/kernel, so PSS is NOT_EXPOSED here.
  [[ -n "$rss" ]] || rss=NOT_EXPOSED
  [[ -n "$pss" ]] || pss=NOT_EXPOSED
  [[ -n "$threads" ]] || threads=NOT_EXPOSED
  if [[ -d "/proc/$pid/fd" ]]; then
    fds=$(ls "/proc/$pid/fd" 2>/dev/null | wc -l)
    sock_fds=$(ls -l "/proc/$pid/fd" 2>/dev/null | grep -c 'socket:' || true)
  else
    fds=NOT_EXPOSED
    sock_fds=NOT_EXPOSED
  fi
  # smaps_rollup private-dirty/anonymous (unavailable -> NOT_EXPOSED).
  pd=$(awk '/^Private_Dirty:/{print $2; exit}' "/proc/$pid/smaps_rollup" 2>/dev/null) || true
  anon=$(awk '/^Anonymous:/{print $2; exit}' "/proc/$pid/smaps_rollup" 2>/dev/null) || true
  [[ -n "$pd" ]] || pd=NOT_EXPOSED
  [[ -n "$anon" ]] || anon=NOT_EXPOSED
  # TIME-WAIT owned by the server (external OS sockets are normally owned by
  # the client; the server's NAT is in-process). ss unavailable -> NOT_EXPOSED.
  if command -v ss >/dev/null 2>&1 && ss -tanp state time-wait >/dev/null 2>&1; then
    tw=$(ss -tanp state time-wait 2>/dev/null | grep -c "pid=$pid," || true)
  else
    tw=NOT_EXPOSED
  fi
  logk=$(stat -c%s "$WORK/server.log" 2>/dev/null) || true
  [[ -n "$logk" ]] || logk=NOT_EXPOSED
  # Logical counters are not exposed by the server: never fabricate 0.
  printf '%s,%s,%s,%s,%s,%s,%s,%s,%s,%s,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED,NOT_EXPOSED\n' \
    "$stage" "$rss" "$pss" "$pd" "$anon" "$fds" "$threads" "$sock_fds" "$tw" "$logk" \
    >> "$WORK/stages.tsv"
}

run_batch() {
  local tag=$1 i bad=0 got
  local pids=()
  make_payload
  for ((i = 0; i < PAR; i++)); do
    curl --socks5 "127.0.0.1:$SOCKS" --noproxy "" \
      -X POST --data-binary @"$WORK/payload.bin" \
      "http://10.100.0.1:$ECHO/echo/$tag-$i" \
      -o "$WORK/out.$tag.$i" \
      -w '%{http_code} %{time_total} %{size_download}\n' \
      > "$WORK/curl.$tag.$i" 2>&1 &
    pids+=($!)
  done
  for pid in "${pids[@]}"; do wait "$pid" || true; done
  # Integrity: every output must match the payload.
  for ((i = 0; i < PAR; i++)); do
    got=$(sha256sum "$WORK/out.$tag.$i" | awk '{print $1}')
    [[ "$got" == "$EXPECTED" ]] || bad=1
  done
  echo "batch $tag bad_integrity=$bad payload_sha256=$EXPECTED" >> "$WORK/batches.txt"
  # P0: collect large outputs/payload immediately; keep only the small summary.
  rm -f "$WORK/out.$tag."* "$WORK/payload.bin"
}

echo "stage,rss_kb,pss_kb,private_dirty_kb,anonymous_kb,fd_count,threads,socket_fds,time_wait,log_kb,active_sessions,tcp_conns,udp_flows,pending_queue,permits,netstack_logical,logical_tasks,queue_usage" > "$WORK/stages.tsv"
sample server_start_no_session
sample session_established

# Transfer during: start a batch, sample while it is running, then wait.
run_batch during_transfer &
BATCH_PID=$!
sleep 5
sample transfer_during
wait "$BATCH_PID" || true
sample transfer_just_completed

sleep 30; sample idle_plus30
sleep 30; sample idle_plus60
sleep 120; sample idle_plus180

for ((r = 1; r <= REPEATS; r++)); do
  run_batch "repeat$r"
  if ((r == 1 || r == REPEATS)); then sample "repeated_load_round${r}_completed"; fi
done
sample repeated_load_completed

sleep 30; sample repeat_idle_plus30
sleep 30; sample repeat_idle_plus60
sleep 120; sample repeat_idle_plus180

echo "== stages =="
cat "$WORK/stages.tsv"
echo "== batches =="
cat "$WORK/batches.txt" 2>/dev/null || true
echo "== work = $WORK =="