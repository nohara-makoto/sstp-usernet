#!/usr/bin/env bash
# P3 660s+ application read-pause harness (WSTP/Yamux/Y2/C, local loopback).
# TARGET_READ_PAUSE / CLIENT_READ_PAUSE pause the application-level read:
#   target: target_pause.py sleeps before recv (upload backpressure)
#   client: fd_async3 receiver sleeps before reading B (reverse backpressure)
# Both can be paused (both directions pending).  Samples RSS/CPU/FD/tasks and
# R39 metric line counts during the pause, then resumes and verifies full data,
# EOF, clean close and cleanup.  No heartbeat-timeout extension/disable, no
# unlimited queue, no data discard.  Not a product behavior; test fixture only.
set -uo pipefail
source /home/makoto/wstp-work/env.sh
ROOT=${WSTP_FIXTURE_ROOT:-/home/makoto/sstp-client}
WORK=/home/makoto/wstp-work
BIN=${BIN:-$WORK/builds/target/release/wstp-y2c_clean}
SIZE=${SIZE:-268435456}          # 256MiB default
PAUSE=${PAUSE:-660}              # seconds per pause window
MODE=${MODE:-target}             # target | client | both
REPS=${REPS:-1}
TMO=${TMO:-1200}
PAYLOAD_DIR=${PAYLOAD_DIR:-$WORK/payloads}
FIX=$ROOT/wstp/tests/fixtures
LOG=$WORK/logs/r39/overnight
mkdir -p "$LOG"
RUN=$(mktemp -d "$WORK/tmp/wstp_pause.XXXXXX")
echo "P3_RUN=$RUN BIN=$BIN SIZE=$SIZE PAUSE=$PAUSE MODE=$MODE REPS=$REPS"
echo "P3_START $(date -u +%FT%TZ) HEAD=$(git -C "$ROOT" rev-parse --short HEAD)"

free_port() { python3 - <<'PY'
import socket
s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()
PY
}
SRV_PORT=$(free_port); FRONT_PORT=$(free_port); TARGET_PORT=$(free_port)
cd "$RUN" || exit 1
"$BIN" genkey --out srv >/dev/null 2>&1 || exit 1
"$BIN" genkey --out cli >/dev/null 2>&1 || exit 1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
  -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
QCAP=${QCAP:-4096}

STATE="$RUN/state"; mkdir -p "$STATE"
# front/server persistent across reps (target restarts per rep)
R39_METRICS_PATH="$STATE/srv-r39.jsonl" R38_METRICS_PATH="$STATE/srv.jsonl" \
  "$BIN" serve --mode relay-yamux --listen "127.0.0.1:$SRV_PORT" \
  --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
  --queue-capacity "$QCAP" >"$STATE/server.out" 2>&1 &
SP=$!
R39_METRICS_PATH="$STATE/front-r39.jsonl" "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" \
  --url "ws://127.0.0.1:$SRV_PORT/" --transport ws --key cli --peer-spki srv.spki.der \
  --yamux --queue-capacity "$QCAP" >"$STATE/front.out" 2>&1 &
FP=$!
ready() { python3 - "$1" <<'PY' 2>/dev/null
import socket,sys
p=int(sys.argv[1])
s=socket.socket(); s.settimeout(0.5)
try:
    s.connect(('127.0.0.1',p)); s.close(); sys.exit(0)
except OSError: sys.exit(1)
finally: s.close()
PY
}
for _ in $(seq 1 200); do ready "$FRONT_PORT" && ready "$SRV_PORT" && break; sleep 0.05; done
if ! ready "$FRONT_PORT" || ! ready "$SRV_PORT"; then
  echo "P3_READY_FAIL front=$FRONT_PORT server=$SRV_PORT"
  kill $FP $SP 2>/dev/null; wait $FP $SP 2>/dev/null; exit 2
fi

if [ -n "${R409_SOAK_DIR:-}" ]; then
  trap 'kill "$FP" "$SP" 2>/dev/null; wait "$FP" "$SP" 2>/dev/null || true' EXIT
  python3 "$ROOT/scripts/r409_soak.py" "$R409_SOAK_DIR" --live "$FP" "$SP" "$FRONT_PORT"
  exit $?
fi
SAMPLER_PID=""
sample() {
  # $1 = label; writes a line to $STATE/samples.tsv every second while paused
  local label=$1
  while [ -f "$STATE/sample_on" ] && [ ! -f "$STATE/sample_done" ]; do
    local ts rss cpu fdtasks
    ts=$(date -u +%s)
    rss=$(ps -o rss= -p $SP,$FP 2>/dev/null | awk '{s+=$1} END{print s+0}')
    cpu=$(ps -o pcpu= -p $SP,$FP 2>/dev/null | awk '{s+=$1} END{print s+0}')
    fdtasks=0
    for p in $SP $FP; do
      fdtasks=$((fdtasks + $(ls /proc/$p/fd 2>/dev/null | wc -l) + $(ls /proc/$p/task 2>/dev/null | wc -l)))
    done
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$label" "$ts" "$rss" "$cpu" "$fdtasks" \
      "$(wc -l < "$STATE/srv-r39.jsonl" 2>/dev/null || echo 0)" >> "$STATE/samples.tsv"
    sleep 1
  done
}
: > "$STATE/samples.tsv"

verify_rep() {
  local out=$1
  local got eof sha
  line=$(grep -oE 'ASYNC_(BIDIR|FULL_AB|FULL) size=[0-9]* ok=[A-Za-z]* got=[0-9]*.*' "$out" | tail -1)
  got=$(printf '%s' "$line" | grep -o 'got=[0-9]*' | head -1 | cut -d= -f2)
  eof=$(grep -oiE '(BIDIR|FULL_AB|FULL)_EOF received=(true|false)' "$out" | tail -1 | grep -oiE '(true|false)$')
  sha=$(printf '%s' "$line" | grep -o 'sha256=[0-9a-f]*' | head -1 | cut -d= -f2)
  [ -n "$sha" ] || sha=$(printf '%s' "$line" | grep -o 'expected_sha256=[0-9a-f]*' | head -1 | cut -d= -f2)
  if [ -n "$sha" ] && printf '%s' "$line" | grep -q 'expected_a='; then
    sha=$(grep -oE 'FULL_SENT bytes=[0-9]+ sha256=[0-9a-f]*' "$out" | tail -1 | grep -o 'sha256=[0-9a-f]*' | cut -d= -f2)
  fi
  [ -n "$sha" ] || sha=$(printf '%s' "$line" | grep -o 'sha_a=[0-9a-f]*' | head -1 | cut -d= -f2)
  [ -n "$sha" ] || sha=$(grep -oE 'FULL_SENT bytes=[0-9]+ sha256=[0-9a-f]*' "$out" | tail -1 | grep -o 'sha256=[0-9a-f]*' | cut -d= -f2)
  echo "P3_REP_RESULT got=${got:-NA} eof=${eof:-NA} sha256=${sha:-NA} size=$SIZE"
}

overall=0
for rep in $(seq 1 "$REPS"); do
  TP=""
  # Client mode must match the target's wire spec:
  #   target  : target_pause echoes A only          -> client "full"      (send A, recv echo A)
  #   both    : target_pause sends B then echoes A   -> client "full-ab"  (send A, recv B then echo A)
  #   client  : bidirectional_target_true sends B, receives A (no echo) -> client "bidir"
  CMODE=full
  TB=""
  if [ "$MODE" = both ]; then
    CMODE=full-ab
    TB="--b $PAYLOAD_DIR/payload-b.bin --b-limit $SIZE"
  fi
  if [ "$MODE" = client ]; then
    CMODE=bidir
    python3 "$FIX/bidirectional_target_true.py" "$TARGET_PORT" \
      "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$SIZE" \
      "$STATE/target-r$rep.json" >"$STATE/target-r$rep.out" 2>&1 &
    TP=$!
  else
    python3 "$FIX/target_pause.py" --listen "127.0.0.1:$TARGET_PORT" --pause "$PAUSE" $TB \
      --tag "target-pause-r$rep" >"$STATE/target-r$rep.out" 2>&1 &
    TP=$!
  fi
  # Large targets build prefix hashes before listening.
  for _ in $(seq 1 2400); do
    ready "$TARGET_PORT" && break
    kill -0 "$TP" 2>/dev/null || break
    sleep 0.02
  done
# Full readiness (per rep, after the target is listening): the front's SOCKS5 ->
# WSTP -> server handshake must be usable before the client runs.  A bare TCP
# connect can succeed while the WSTP handshake is still completing, which
# produced immediate "socks5 connect failed" in the client mode.
ready_ok=0
for _ in $(seq 1 200); do
  if python3 - "$FRONT_PORT" "$TARGET_PORT" <<'PY' 2>/dev/null
import socket, sys
front, target = int(sys.argv[1]), int(sys.argv[2])
try:
    s = socket.create_connection(("127.0.0.1", front), timeout=0.5)
    s.sendall(b"\x05\x01\x00")
    if s.recv(2) != b"\x05\x00":
        sys.exit(1)
    ipb = socket.inet_aton("127.0.0.1")
    s.sendall(b"\x05\x01\x00\x01" + ipb + target.to_bytes(2, "big"))
    if len(s.recv(10)) != 10:
        sys.exit(1)
    sys.exit(0)
except OSError:
    sys.exit(1)
finally:
    s.close()
PY
  then ready_ok=1; break; fi
  sleep 0.05
done
if [ "$ready_ok" != 1 ]; then
  echo "P3_FULL_READY_FAIL front=$FRONT_PORT target=$TARGET_PORT mode=$MODE"
  kill "$TP" 2>/dev/null; wait "$TP" 2>/dev/null
  overall=1; break
fi
if [ -n "${WSTP_GC_DEADLINE_SEC:-}" ]; then
  wc -c < "$STATE/server.out" > "$STATE/gc-offset-$rep"
fi
touch "$STATE/sample_on"
  sample "rep$rep" & SPID=$!
  if [ "$MODE" = client ] || [ "$MODE" = both ]; then export READ_PAUSE="$PAUSE"; else unset READ_PAUSE; fi
  START=$(date -u +%s)
  timeout "$TMO" env R39_METRICS_PATH="$STATE/srv-r39.jsonl" R38_METRICS_PATH="$STATE/srv.jsonl" \
    python3 -u "$FIX/fd_async3.py" "$FRONT_PORT" "$TARGET_PORT" "$SIZE" "$CMODE" \
    $(( TMO > 5 ? TMO - 5 : 5 )) "$PAYLOAD_DIR" timing >"$STATE/client-r$rep.out" 2>&1
  CRC=$?
  END=$(date -u +%s)
  touch "$STATE/sample_done"; wait $SPID 2>/dev/null
  echo "P3_REP rep=$rep rc=$CRC elapsed=$((END-START))s mode=$MODE pause=$PAUSE"
  verify_rep "$STATE/client-r$rep.out" | tee -a "$STATE/results.txt"
  grep -E '(BIDIR|FULL_AB|FULL)_(EOF|SENT|WRITE_EOF)|ASYNC_(BIDIR|FULL_AB|FULL)|read_pause' "$STATE/client-r$rep.out" | tail -6
  # Keep the server alive for the measured session's terminal event.
  if [ -n "${WSTP_GC_DEADLINE_SEC:-}" ]; then
    python3 - "$STATE" "$rep" "$WSTP_GC_DEADLINE_SEC" <<'PY'
from pathlib import Path
import sys, time
state = Path(sys.argv[1])
offset = int((state / ("gc-offset-" + sys.argv[2])).read_text())
end = time.monotonic() + int(sys.argv[3]) + 12
with (state / "server.out").open("rb") as f:
    f.seek(offset)
    sessions = set()
    tail_until = None
    while time.monotonic() < end:
        while True:
            pos = f.tell()
            line = f.readline()
            if not line.endswith(b"\n"):
                f.seek(pos)
                break
            if not line.startswith(b"GC sid="):
                continue
            fields = dict(x.split(b"=", 1) for x in line.split() if b"=" in x)
            if fields.get(b"event") == b"GC_SESSION":
                sessions.add(fields[b"sid"])
            if fields[b"sid"] in sessions and fields.get(b"event") in (
                b"GC_RESULT_OK", b"GC_RESULT_ERR", b"GC_OUTBOUND_TIMEOUT",
                b"GC_PUMP_SOCKET_CLOSED", b"GC_PUMP_EMIT_CLOSED",
            ):
                if tail_until is None:
                    tail_until = time.monotonic() + 1.0
        if tail_until is not None and time.monotonic() >= tail_until:
            sys.exit(0)
        time.sleep(0.1)
print("GC_OBSERVATION_INCOMPLETE")
PY
  fi
  # cleanup per rep (target), keep front/server for the next rep
  [ -n "$TP" ] && kill "$TP" 2>/dev/null
  wait "$TP" 2>/dev/null
  # if the client did not complete cleanly, stop the matrix
  if [ "$CRC" -ne 0 ]; then overall=1; break; fi
done
touch "$STATE/sample_on"; wait $SPID 2>/dev/null
kill $FP $SP 2>/dev/null; wait $FP $SP 2>/dev/null
echo "P3_MAX_RSS_KB=$(awk '{if($3>m)m=$3} END{print m+0}' "$STATE/samples.tsv")"
echo "P3_MAX_FD_TASKS=$(awk '{if($5>m)m=$5} END{print m+0}' "$STATE/samples.tsv")"
echo "P3_METRIC_LINES=$(wc -l < "$STATE/srv-r39.jsonl" 2>/dev/null || echo 0)"
echo "P3_DONE $(date -u +%FT%TZ) RESULT=$([ $overall -eq 0 ] && echo PASS || echo CHECK)"
exit $overall
