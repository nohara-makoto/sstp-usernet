#!/bin/bash
# 660s+ idle/backpressure check (test-only).  Each rep gets its own
# front/server/target/keys/ports/PID/logs; the idle fixture keeps one session
# open across the idle, and a rate-limited fd_async3 run exercises backpressure.
# Usage: idle_backpressure_r39.sh <bin> [reps] [idle_sec] [backpressure_size]
set -u
BIN=${1:?usage: $0 <bin> [reps] [idle_sec] [bp_size]}
REPS=${2:-1}
IDLE=${3:-660}
BP=${4:-33554432}
WORK=${IDLE_BP_WORK:-/home/makoto/wstp-work}
REPO=${REPO:-/home/makoto/sstp-client}
FIXTURES="$REPO/wstp/tests/fixtures"
PAYLOAD_DIR="${PAYLOAD_DIR:-$WORK/payloads}"
export TMPDIR="${TMPDIR:-$WORK/tmp}" TMP="$TMPDIR" TEMP="$TMPDIR"
export SOCKETIO_MEASURE=1 WSTP_MEASURE=1
mkdir -p "$WORK/results/r39/idle_backpressure"
SUMMARY="$WORK/results/r39/idle_backpressure/summary.txt"
: > "$SUMMARY"

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()
PY
}

run_idle_rep() {
  local rep=$1
  local run="$WORK/results/r39/idle_backpressure/run-${rep}-$(date +%s%N)-$$"
  mkdir -p "$run"
  cd "$run"
  local ECHO_PORT SRV_PORT FRONT_PORT
  ECHO_PORT=$(free_port); SRV_PORT=$(free_port); FRONT_PORT=$(free_port)
  "$BIN" genkey --out srv >/dev/null 2>&1 || { echo "rep=$rep genkey srv FAIL"; return 1; }
  "$BIN" genkey --out cli >/dev/null 2>&1 || { echo "rep=$rep genkey cli FAIL"; return 1; }
  openssl req -x509 -newkey rsa:2048 -keyout "$run/ca.key" -out "$run/ca.crt" -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout "$run/srv.key" -out "$run/srv.csr" -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in "$run/srv.csr" -CA "$run/ca.crt" -CAkey "$run/ca.key" -CAcreateserial -out "$run/srv.crt" -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat "$run/srv.crt" "$run/srv.key" > "$run/fullchain.pem"; mv "$run/srv.key" "$run/privkey.pem"
  python3 "$FIXTURES/echo_target.py" "$ECHO_PORT" > "$run/echo.log" 2>&1 &
  local echo_pid=$!
  R38_METRICS_PATH="$run/srv.jsonl" "$BIN" serve --mode relay-yamux --listen "127.0.0.1:$SRV_PORT" \
    --transport ws --key srv --peer-spki "$run/cli.spki.der" --allow-cidr 127.0.0.1/32 \
    --queue-capacity 256 > "$run/srv.log" 2>&1 &
  local srv_pid=$!
  "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
    --transport ws --key cli --peer-spki "$run/srv.spki.der" --yamux \
    --queue-capacity 256 > "$run/front.log" 2>&1 &
  local front_pid=$!
  local i=0
  while [ $i -lt 100 ]; do
    if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2);
try: s.connect(('127.0.0.1', int(sys.argv[1]))); s.close()
except Exception: sys.exit(1)" "$FRONT_PORT" 2>/dev/null; then break; fi
    i=$((i+1)); sleep 0.1
  done
  sleep 0.2
  local out="$run/client.out"
  local attempt=0 rc=1
  while [ $attempt -lt 15 ]; do
    timeout $((IDLE + 120)) python3 -u "$FIXTURES/fd_idle660.py" "$FRONT_PORT" "$ECHO_PORT" "$IDLE" > "$out" 2>&1 && { rc=0; break; }
    rc=$?
    if grep -qE "Connection refused|Connect call failed|Errno 111" "$out"; then sleep 1; attempt=$((attempt+1)); continue; fi
    break
  done
  local ok=no
  grep -q "PRE_OK=1" "$out" && grep -q "POST_OK=1" "$out" && grep -q "IDLE_RESULT=PASS" "$out" && ok=yes
  grep -qE "HeartbeatTimeout|ERROR=|reset" "$out" && ok=no
  echo "idle rep=$rep rc=$rc idle_ok=$ok $(grep -E 'PRE_OK|POST_OK|IDLE_SECONDS|ERROR' "$out" | tr '\n' ' ')" | tee -a "$SUMMARY"
  kill "$echo_pid" "$srv_pid" "$front_pid" 2>/dev/null
  wait "$echo_pid" "$srv_pid" "$front_pid" 2>/dev/null
  [ "$ok" = yes ] && [ "$rc" -eq 0 ]
}

run_bp_rep() {
  local rep=$1
  local run="$WORK/results/r39/idle_backpressure/bp-run-${rep}-$(date +%s%N)-$$"
  mkdir -p "$run"
  cd "$run"
  local ECHO_PORT SRV_PORT FRONT_PORT
  ECHO_PORT=$(free_port); SRV_PORT=$(free_port); FRONT_PORT=$(free_port)
  "$BIN" genkey --out srv >/dev/null 2>&1 || return 1
  "$BIN" genkey --out cli >/dev/null 2>&1 || return 1
  openssl req -x509 -newkey rsa:2048 -keyout "$run/ca.key" -out "$run/ca.crt" -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout "$run/srv.key" -out "$run/srv.csr" -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in "$run/srv.csr" -CA "$run/ca.crt" -CAkey "$run/ca.key" -CAcreateserial -out "$run/srv.crt" -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat "$run/srv.crt" "$run/srv.key" > "$run/fullchain.pem"; mv "$run/srv.key" "$run/privkey.pem"
  python3 "$FIXTURES/bidirectional_target_true.py" "$ECHO_PORT" \
    "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$BP" "$run/target.jsonl" \
    > "$run/bidi.log" 2>&1 &
  local target_pid=$!
  R38_METRICS_PATH="$run/srv.jsonl" "$BIN" serve --mode relay-yamux --listen "127.0.0.1:$SRV_PORT" \
    --transport ws --key srv --peer-spki "$run/cli.spki.der" --allow-cidr 127.0.0.1/32 \
    --queue-capacity 256 > "$run/srv.log" 2>&1 &
  local srv_pid=$!
  "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
    --transport ws --key cli --peer-spki "$run/srv.spki.der" --yamux \
    --queue-capacity 256 > "$run/front.log" 2>&1 &
  local front_pid=$!
  local i=0
  while [ $i -lt 100 ]; do
    if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2);
try: s.connect(('127.0.0.1', int(sys.argv[1]))); s.close()
except Exception: sys.exit(1)" "$FRONT_PORT" 2>/dev/null; then break; fi
    i=$((i+1)); sleep 0.1
  done
  sleep 0.2
  local attempt=0 rc=1
  while [ $attempt -lt 15 ]; do
    FD_RATE_MIB=1 timeout $((BP / 1048576 + 120)) python3 -u "$FIXTURES/fd_async3.py" \
      "$FRONT_PORT" "$ECHO_PORT" "$BP" bidir 60 "$PAYLOAD_DIR" "$run/timing.jsonl" \
      > "$run/client.out" 2>&1 && { rc=0; break; }
    rc=$?
    if grep -qE "Connection refused|Connect call failed|Errno 111" "$run/client.out"; then sleep 1; attempt=$((attempt+1)); continue; fi
    break
  done
  local ok=no
  grep -qE "ASYNC_BIDIR ok=True|got=$BP" "$run/client.out" && ! grep -qE "ERROR=|reset" "$run/client.out" && ok=yes
  echo "backpressure rep=$rep rc=$rc rate_limited_1MiB/s size=$BP ok=$ok $(grep -E 'ASYNC_BIDIR|ERROR' "$run/client.out" | tail -1)" | tee -a "$SUMMARY"
  kill "$target_pid" "$srv_pid" "$front_pid" 2>/dev/null
  wait "$target_pid" "$srv_pid" "$front_pid" 2>/dev/null
  [ "$ok" = yes ] && [ "$rc" -eq 0 ]
}

fail=0
for r in $(seq 1 "$REPS"); do
  run_idle_rep "$r" || fail=1
done
# One backpressure rep per idle rep (rate-limited to exercise flow control).
for r in $(seq 1 "$REPS"); do
  run_bp_rep "$r" || fail=1
done
if [ "$fail" = 0 ]; then echo "IDLE_BACKPRESSURE_RESULT=PASS"; else echo "IDLE_BACKPRESSURE_RESULT=FAIL"; fi
exit "$fail"