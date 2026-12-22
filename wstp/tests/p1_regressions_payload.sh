#!/usr/bin/env bash
# R39 payload-based (pre-generated payload-a/b + manifest) WSTP transfer test.
#
# Usage: p1_regressions_payload.sh <wstp-binary> <size> <mode> [--reps N] [--tmo S]
#   mode: full | full-ab | bidir | bidir-direct | bidir-keepopen |
#         bidir-direct-keepopen | upload | download
#
#   bidir/bidir-direct use the true concurrent target (no send-first/echo);
# bidir-direct talks to the target without the WSTP+socks5 front.
# bidir-keepopen/bidir-direct-keepopen do not half-close the upload after the
# client sends it, so the result does not depend on WSTP half-close propagation.
# YAMUX=1 uses the server --mode relay-yamux and the SOCKS5 front --yamux
# (the X3/Yamux experimental build), instead of the plain relay path.
#
# Uses PAYLOAD_DIR (default /home/makoto/wstp-work/payloads) with
# payload-a.bin/payload-b.bin/payload-manifest.json.  The client is
# fd_async3.py (bounded chunks, sleep(0), streaming SHA, per-1MiB progress,
# timings).  Targets are the file-based fixtures.  Results are classified
# independently by classify_transfer.py.  Logs/timing are kept in the printed
# run directory (under TMPDIR, normally /home/makoto/wstp-work/tmp).
set -u

HERE="$(cd "$(dirname "$0")" && pwd)"
FIXTURES="$HERE/fixtures"
TMO="${TMO:-100}"
QCAP="${QCAP:-256}"
PAYLOAD_DIR="${PAYLOAD_DIR:-/home/makoto/wstp-work/payloads}"
REPS=1
BIN=""; SIZE=""; MODE=""; YAMUX="${YAMUX:-0}"

die() { echo "ERROR: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
  case "$1" in
    --reps) REPS="$2"; shift 2 ;;
    --tmo) TMO="$2"; shift 2 ;;
    --payload-dir) PAYLOAD_DIR="$2"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) if [ -z "$BIN" ]; then BIN="$1"
       elif [ -z "$SIZE" ]; then SIZE="$1"
       elif [ -z "$MODE" ]; then MODE="$1"
       else die "unexpected argument $1"; fi
       shift ;;
  esac
done
[ -n "$BIN" ] && [ -n "$SIZE" ] && [ -n "$MODE" ] || die "usage: $0 <bin> <size> <full|full-ab|bidir|bidir-direct|upload|download> [--reps N] [--tmo S]"
case "$MODE" in
  full|full-ab|fullab) MODE="$([[ "$MODE" = "fullab" ]] && echo full-ab || echo "$MODE")" ;;
  bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen) ;;
  upload|download) ;;
  *) die "mode must be full|full-ab|bidir|bidir-direct|upload|download" ;;
esac
case "$SIZE" in ''|*[!0-9]*) die "size must be bytes" ;; esac
[ -x "$BIN" ] || die "binary not executable: $BIN"
command -v python3 >/dev/null || die "python3 not found"

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()
PY
}

# Ensure the payloads/manifest exist and are valid (generate once, then reuse).
if [ ! -f "$PAYLOAD_DIR/payload-manifest.json" ]; then
  python3 "$FIXTURES/gen_payload.py" --dir "$PAYLOAD_DIR" || die "payload generation failed"
fi
python3 "$FIXTURES/gen_payload.py" --dir "$PAYLOAD_DIR" >/dev/null 2>&1 \
  || die "payload manifest verification failed (regenerate with gen_payload.py)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/wstp_payload.XXXXXX")" || die "mktemp failed"
RUN="$WORK/run"
mkdir -p "$RUN"
SP=""; FP=""; SK=""; SE=""; TP=""
cleanup() { kill $SP $FP $SK $SE $TP 2>/dev/null; wait 2>/dev/null; }
trap cleanup EXIT

# R39 P2: per-rep process state (PID / alive / LISTEN / exit status).
proc_state() {
  local pid="$1" port="$2" label="$3" out="$4"
  local alive=no listen=no rc=na
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    alive=yes
    if command -v ss >/dev/null 2>&1; then
      ss -ltn 2>/dev/null | awk '{print $4}' | grep -qE "[:.]${port}$" && listen=yes
    fi
  else
    wait "$pid" 2>/dev/null; rc=$?
  fi
  printf '%s pid=%s alive=%s listen=%s exit=%s\n' \
    "$label" "${pid:-none}" "$alive" "$listen" "$rc" >> "$out"
}

wait_target_log() {
  local log="$1" i=0
  while [ $i -lt 100 ]; do
    grep -q "listening on" "$log" 2>/dev/null && return 0
    i=$((i+1)); sleep 0.1
  done
  return 1
}

cd "$RUN" || die "cd $RUN"
"$BIN" genkey --out srv >/dev/null 2>&1 || die "genkey srv"
"$BIN" genkey --out cli >/dev/null 2>&1 || die "genkey cli"
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
  -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem

ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port)
BIDI_PORT=$(free_port); SRV_PORT=$(free_port); FRONT_PORT=$(free_port)

case "$MODE" in
  full)    python3 "$FIXTURES/echo_target.py" "$ECHO_PORT" > echo.log 2>&1 & TP=$! ;;
  # full-ab target is started/stopped per rep below (multi-accept fixture).
  bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen)
             python3 "$FIXTURES/bidirectional_target_true.py" "$BIDI_PORT" \
               "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$SIZE" \
               "$RUN/target.jsonl" > bidi_true.log 2>&1 & TP=$! ;;
  upload)  python3 "$FIXTURES/sink_file.py" "$SINK_PORT" \
             "$PAYLOAD_DIR/payload-a.bin" "$SIZE" "$RUN/sink.count" \
             > sink.log 2>&1 & SK=$! ;;
  download) python3 "$FIXTURES/sender_file.py" "$SENDER_PORT" \
             "$PAYLOAD_DIR/payload-b.bin" "$SIZE" > sender.log 2>&1 & SE=$! ;;
esac
sleep 0.3

DIRECT=0
if [ "$MODE" = "bidir-direct" ] || [ "$MODE" = "bidir-direct-keepopen" ]; then
  DIRECT=1
else
  if [ "$YAMUX" = 1 ]; then
  R39_METRICS_PATH="$RUN/srv-r39.jsonl" R38_METRICS_PATH="$RUN/srv.jsonl" "$BIN" serve --mode relay-yamux --listen "127.0.0.1:$SRV_PORT" \
    --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
    --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
  R39_METRICS_PATH="$RUN/front-r39.jsonl" "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
    --transport ws --key cli --peer-spki srv.spki.der --yamux \
    --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
else
  R38_METRICS_PATH="$RUN/srv.jsonl" "$BIN" serve --mode relay --listen "127.0.0.1:$SRV_PORT" \
    --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
    --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
  R39_METRICS_PATH="$RUN/front-r39.jsonl" "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
    --transport ws --key cli --peer-spki srv.spki.der \
    --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
fi

  # Wait for the front port.
  i=0
  while [ $i -lt 50 ]; do
    if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2);
try:
    s.connect(('127.0.0.1', int(sys.argv[1]))); s.close()
except Exception:
    sys.exit(1)" "$FRONT_PORT" 2>/dev/null; then break; fi
    i=$((i+1)); sleep 0.1
  done
  sleep 0.2
fi

TARGET_PORT="$ECHO_PORT"
[ "$MODE" = "full-ab" ] && TARGET_PORT="$BIDI_PORT"
{ [ "$MODE" = "bidir" ] || [ "$MODE" = "bidir-direct" ] || \
    [ "$MODE" = "bidir-keepopen" ] || [ "$MODE" = "bidir-direct-keepopen" ]; } \
  && TARGET_PORT="$BIDI_PORT"
[ "$MODE" = "upload" ] && TARGET_PORT="$SINK_PORT"
[ "$MODE" = "download" ] && TARGET_PORT="$SENDER_PORT"

ANY_INVALID=0; ANY_FAIL=0; ANY_COND=0
for rep in $(seq 1 "$REPS"); do
  TIMING="$RUN/timing-$rep.jsonl"
  CLIENT_MODE="$MODE"
  DIRECT_ARG=""
  FD_ENV=""
  case "$MODE" in
    bidir-direct|bidir-direct-keepopen) CLIENT_MODE="bidir"; DIRECT_ARG="--direct" ;;
    bidir-keepopen) CLIENT_MODE="bidir" ;;
  esac
  case "$MODE" in
    bidir-keepopen|bidir-direct-keepopen) FD_ENV="FD_NO_HALFCLOSE=1" ;;
  esac
  # R39 P2: per-rep target lifecycle (full-ab) and process-state record.
  # The front/server stay the same processes across reps; only the (possibly
  # single-use) target is restarted so a rep-ending connection cannot break
  # the next rep.
  if [ "$MODE" = "full-ab" ] || [ "$MODE" = "fullab" ]; then
    kill "$TP" 2>/dev/null; wait "$TP" 2>/dev/null
    rm -f "$RUN/fullab-target-$rep.jsonl" "$RUN/fullab-target-$rep.log"
    python3 "$FIXTURES/bidirectional_target.py" "$BIDI_PORT" \
      "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$SIZE" \
      "$RUN/fullab-target-$rep.jsonl" > "$RUN/fullab-target-$rep.log" 2>&1 &
    TP=$!
    wait_target_log "$RUN/fullab-target-$rep.log" || true
    sleep 0.2
  elif [ "$MODE" = "upload" ]; then
    kill "$SK" 2>/dev/null; wait "$SK" 2>/dev/null
    python3 "$FIXTURES/sink_file.py" "$SINK_PORT" \
      "$PAYLOAD_DIR/payload-a.bin" "$SIZE" "$RUN/sink.count" \
      > "$RUN/sink-$rep.log" 2>&1 &
    SK=$!
    sleep 0.3
  elif [ "$MODE" = "download" ]; then
    kill "$SE" 2>/dev/null; wait "$SE" 2>/dev/null
    python3 "$FIXTURES/sender_file.py" "$SENDER_PORT" \
      "$PAYLOAD_DIR/payload-b.bin" "$SIZE" \
      > "$RUN/sender-$rep.log" 2>&1 &
    SE=$!
    sleep 0.3
  fi
  STATE="$RUN/proc-$rep.txt"
  : > "$STATE"
  proc_state "$SP" "$SRV_PORT" server "$STATE"
  proc_state "$FP" "$FRONT_PORT" front "$STATE"
  proc_state "$TP" "$BIDI_PORT" target "$STATE"
  proc_state "$SK" "$SINK_PORT" sink "$STATE"
  proc_state "$SE" "$SENDER_PORT" sender "$STATE"
  echo "REP_START rep=$rep mode=$MODE size=$SIZE server_pid=$SP front_pid=$FP target_pid=${TP:-none}"
  timeout "$TMO" env $FD_ENV python3 -u "$FIXTURES/fd_async3.py" "$FRONT_PORT" "$TARGET_PORT" \
    "$SIZE" "$CLIENT_MODE" "$(( TMO > 5 ? TMO - 5 : 5 ))" "$PAYLOAD_DIR" "$TIMING" \
    $DIRECT_ARG > "$RUN/client-$rep.out" 2>&1
  rc=$?
  case "$MODE" in
    upload) SINK_LOG="$RUN/sink.log" ;;
    bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen) SINK_LOG="$RUN/target.jsonl" ;;
    *)      SINK_LOG=/dev/null ;;
  esac
  CLEANUP_METRICS="$RUN/srv-r39.jsonl"
  [ -s "$CLEANUP_METRICS" ] || CLEANUP_METRICS=""
  python3 "$HERE/classify_transfer.py" "$MODE" "$RUN/client-$rep.out" "$SINK_LOG" \
    "$RUN/srv.log" "$RUN/front.log" "$RUN/srv.jsonl" "$SIZE" "$rc" \
    "${CLEANUP_METRICS:-}" \
    > "$RUN/classify-$rep.txt" 2> "$RUN/classify-$rep.err"
  crc=$?
  # R39 P2: capture end-of-rep process state and exit codes.
  proc_state "$SP" "$SRV_PORT" server "$STATE"
  proc_state "$FP" "$FRONT_PORT" front "$STATE"
  proc_state "$TP" "$BIDI_PORT" target "$STATE"
  proc_state "$SK" "$SINK_PORT" sink "$STATE"
  proc_state "$SE" "$SENDER_PORT" sender "$STATE"
  echo "REP_END rep=$rep rc=$rc"
  cat "$STATE"
  cls=$(sed -n 's/.*TRANSFER_CLASSIFICATION=\([A-Z]*\).*/\1/p' "$RUN/classify-$rep.txt" | head -1)
  # A target that exited while the client failed is a harness fault, not a
  # transport FAIL.  Multi-accept fixtures must not do this; if they do, the
  # rep is INVALID and the cause is recorded explicitly.
  if { [ "$MODE" = "full-ab" ] || [ "$MODE" = "fullab" ]; } && \
     grep -q '^target .* alive=no' "$STATE" && [ "$rc" -ne 0 ]; then
    echo "HARNESS_TARGET_EXIT rep=$rep target exited during run; INVALID (not transport FAIL)"
    ANY_INVALID=1
    cls=INVALID
  fi
  # A classifier crash/non-zero-unknown rc or an empty result is INVALID, never
  # an implicit PASS.  rc 0=PASS, 1=FAIL/CONDITIONAL, 2=INVALID.
  if { [ "$crc" -ne 0 ] && [ "$crc" -ne 1 ] && [ "$crc" -ne 2 ]; } || [ -z "$cls" ]; then
    cls=INVALID
    echo "CLASSIFIER_ERROR rc=$crc (empty/unknown classification)" >&2
    ANY_INVALID=1
  fi
  case "$cls" in
    INVALID) ANY_INVALID=1 ;;
    FAIL) ANY_FAIL=1 ;;
    CONDITIONAL) ANY_COND=1 ;;
  esac
  echo "=== $MODE size=$SIZE rep=$rep rc=$rc run=$RUN ==="
  cat "$RUN/classify-$rep.txt"
  if [ -n "${PREV_SP:-}" ]; then
    if [ "$SP" = "$PREV_SP" ] && [ "$FP" = "$PREV_FP" ]; then
      echo "FRONT_SERVER_SAME_PROCESS=yes"
    else
      echo "FRONT_SERVER_SAME_PROCESS=no"
    fi
  fi
  PREV_SP="$SP"; PREV_FP="$FP"
  if [ "$MODE" = "full-ab" ] || [ "$MODE" = "fullab" ]; then
    echo "NOTE=full-ab is asymmetric backpressure; independent bidir uses bidir/bidir-direct"
  fi
  grep -E '^(ASYNC_|FULL_|_EOF|_SENT|UPLOAD_|BIDIR_|(DOWNLOAD|UPLOAD|BIDIR|FULL)_EOF)' "$RUN/client-$rep.out" 2>/dev/null | head -20
  if [ "$MODE" = "fullab" ] || [ "$MODE" = "full" ] || [ "$MODE" = "download" ]; then
    echo "--- timing summary ---"
    python3 - "$TIMING" <<'PY' 2>/dev/null
import json, sys
try:
    rows = [json.loads(l) for l in open(sys.argv[1]) if l.startswith('{')]
except OSError:
    sys.exit()
mx = [r for r in rows if r.get('ev') == 'loop_max_gap']
for r in mx:
    print(f"loop_max_gap_ms={r.get('max_gap_ms')} ticks={r.get('ticks')}")
snd = [r for r in rows if str(r.get('ev','')).endswith('_sender_end')]
rcv = [r for r in rows if str(r.get('ev','')).endswith('_receiver_end')]
for r in snd[-1:]:
    print(f"sender_end bytes={r.get('bytes')} elapsed_ms={r.get('elapsed_ms')} received={r.get('received')}")
for r in rcv[-1:]:
    print(f"receiver_end bytes={r.get('bytes')} ok={r.get('match')} eof={r.get('eof')} first_mismatch={r.get('first_mismatch')} last_good={r.get('last_good')}")
PY
  fi
done

# Keep the run directory under TMPDIR (normally /home/makoto/wstp-work/tmp);
# the caller/recomparison can copy it to results.
echo "RUN_DIR=$RUN"
if [ "$ANY_INVALID" = 1 ]; then
  echo "AGGREGATE=INVALID"; exit 2
elif [ "$ANY_FAIL" = 1 ]; then
  echo "AGGREGATE=FAIL"; exit 1
elif [ "$ANY_COND" = 1 ]; then
  echo "AGGREGATE=CONDITIONAL"; exit 3
else
  echo "AGGREGATE=PASS"; exit 0
fi