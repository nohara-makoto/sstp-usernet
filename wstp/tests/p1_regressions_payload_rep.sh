#!/usr/bin/env bash
# R39 per-rep independent WSTP transfer test (iteration harness).
#
# Each rep starts its own target, server, front, keys/certs, ports, PIDs,
# logs, timing and SID space, then cleans up only the PIDs it started.
# This is a test harness change only: no product session/front lifetime is
# changed.  Multi-session acceptance on one front is a separate item.
#
# Usage: p1_regressions_payload_rep.sh <bin> <size> <mode> \
#          [--reps N] [--tmo S] [--qcap N] [--yamux 0|1]
#   mode: full | full-ab | bidir | bidir-direct | bidir-keepopen |
#         bidir-direct-keepopen | upload | download
#
# Exit: 0=PASS, 1=FAIL, 3=CONDITIONAL, 2=INVALID (any rep).
set -u

HERE="$(cd "$(dirname "$0")" && pwd)"
FIXTURES="$HERE/fixtures"
TMO="${TMO:-100}"
QCAP="${QCAP:-256}"
PAYLOAD_DIR="${PAYLOAD_DIR:-/home/makoto/wstp-work/payloads}"
YAMUX="${YAMUX:-0}"
REPS=1
BIN=""; SIZE=""; MODE=""

die() { echo "ERROR: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
  case "$1" in
    --reps) REPS="$2"; shift 2 ;;
    --tmo) TMO="$2"; shift 2 ;;
    --qcap) QCAP="$2"; shift 2 ;;
    --yamux) YAMUX="$2"; shift 2 ;;
    --payload-dir) PAYLOAD_DIR="$2"; shift 2 ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) if [ -z "$BIN" ]; then BIN="$1"
       elif [ -z "$SIZE" ]; then SIZE="$1"
       elif [ -z "$MODE" ]; then MODE="$1"
       else die "unexpected argument $1"; fi
       shift ;;
  esac
done
[ -n "$BIN" ] && [ -n "$SIZE" ] && [ -n "$MODE" ] || die "usage: $0 <bin> <size> <mode> [--reps N] [--tmo S] [--qcap N] [--yamux 0|1]"
case "$MODE" in
  full|full-ab|fullab) MODE="$([[ "$MODE" = "fullab" ]] && echo full-ab || echo "$MODE")" ;;
  bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen|upload|download) ;;
  *) die "mode must be full|full-ab|bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen|upload|download" ;;
esac
case "$SIZE" in ''|*[!0-9]*) die "size must be bytes" ;; esac
[ -x "$BIN" ] || die "binary not executable: $BIN"
# Resolve BIN before the per-rep cd so a relative path still works.
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
command -v python3 >/dev/null || die "python3 not found"

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()
PY
}

if [ ! -f "$PAYLOAD_DIR/payload-manifest.json" ]; then
  python3 "$FIXTURES/gen_payload.py" --dir "$PAYLOAD_DIR" || die "payload generation failed"
fi
python3 "$FIXTURES/gen_payload.py" --dir "$PAYLOAD_DIR" >/dev/null 2>&1 \
  || die "payload manifest verification failed (regenerate with gen_payload.py)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/wstp_payload_rep.XXXXXX")" || die "mktemp failed"
SUMMARY="$WORK/summary.txt"
: > "$SUMMARY"
ANY_INVALID=0; ANY_FAIL=0; ANY_COND=0

# Kill only PIDs recorded for the current rep, then reap them.
cleanup_rep() {
  local p
  for p in ${REP_PIDS:-}; do
    kill "$p" 2>/dev/null
  done
  for p in ${REP_PIDS:-}; do
    wait "$p" 2>/dev/null
  done
  REP_PIDS=""
}
trap 'cleanup_rep' EXIT INT TERM

for rep in $(seq 1 "$REPS"); do
  RUN="$WORK/run-$rep"
  mkdir -p "$RUN"
  cd "$RUN" || die "cd $RUN"
  REP_PIDS=""

  # Per-rep independent keys/certs.
  "$BIN" genkey --out srv >/dev/null 2>&1 || die "genkey srv (rep $rep)"
  "$BIN" genkey --out cli >/dev/null 2>&1 || die "genkey cli (rep $rep)"
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem

  ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port)
  BIDI_PORT=$(free_port); SRV_PORT=$(free_port); FRONT_PORT=$(free_port)

  case "$MODE" in
    full)    python3 "$FIXTURES/echo_target.py" "$ECHO_PORT" > echo.log 2>&1 & REP_PIDS="$REP_PIDS $!" ;;
    full-ab|fullab) python3 "$FIXTURES/bidirectional_target.py" "$BIDI_PORT" \
             "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$SIZE" \
             > bidi.log 2>&1 & REP_PIDS="$REP_PIDS $!" ;;
    bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen)
             python3 "$FIXTURES/bidirectional_target_true.py" "$BIDI_PORT" \
               "$PAYLOAD_DIR/payload-b.bin" "$PAYLOAD_DIR/payload-a.bin" "$SIZE" \
               "$RUN/target.jsonl" > bidi_true.log 2>&1 & REP_PIDS="$REP_PIDS $!" ;;
    upload)  python3 "$FIXTURES/sink_file.py" "$SINK_PORT" \
             "$PAYLOAD_DIR/payload-a.bin" "$SIZE" "$RUN/sink.count" \
             > sink.log 2>&1 & REP_PIDS="$REP_PIDS $!" ;;
    download) python3 "$FIXTURES/sender_file.py" "$SENDER_PORT" \
             "$PAYLOAD_DIR/payload-b.bin" "$SIZE" > sender.log 2>&1 & REP_PIDS="$REP_PIDS $!" ;;
  esac
  sleep 0.3

  DIRECT=0
  if [ "$MODE" = "bidir-direct" ] || [ "$MODE" = "bidir-direct-keepopen" ]; then
    DIRECT=1
  else
    if [ "$YAMUX" = 1 ]; then
      R38_METRICS_PATH="$RUN/srv.jsonl" "$BIN" serve --mode relay-yamux --listen "127.0.0.1:$SRV_PORT" \
        --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
        --queue-capacity "$QCAP" > srv.log 2>&1 & REP_PIDS="$REP_PIDS $!"
      "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
        --transport ws --key cli --peer-spki srv.spki.der --yamux \
        --queue-capacity "$QCAP" > front.log 2>&1 & REP_PIDS="$REP_PIDS $!"
    else
      R38_METRICS_PATH="$RUN/srv.jsonl" "$BIN" serve --mode relay --listen "127.0.0.1:$SRV_PORT" \
        --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
        --queue-capacity "$QCAP" > srv.log 2>&1 & REP_PIDS="$REP_PIDS $!"
      "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
        --transport ws --key cli --peer-spki srv.spki.der \
        --queue-capacity "$QCAP" > front.log 2>&1 & REP_PIDS="$REP_PIDS $!"
    fi
    # Wait for the front port (this rep's front only).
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

  TIMING="$RUN/timing-$rep.jsonl"
  timeout "$TMO" env $FD_ENV python3 -u "$FIXTURES/fd_async3.py" "$FRONT_PORT" "$TARGET_PORT" \
    "$SIZE" "$CLIENT_MODE" "$(( TMO > 5 ? TMO - 5 : 5 ))" "$PAYLOAD_DIR" "$TIMING" \
    $DIRECT_ARG > "$RUN/client-$rep.out" 2>&1
  rc=$?

  case "$MODE" in
    upload) SINK_LOG="$RUN/sink.log" ;;
    bidir|bidir-direct|bidir-keepopen|bidir-direct-keepopen) SINK_LOG="$RUN/target.jsonl" ;;
    *)      SINK_LOG=/dev/null ;;
  esac
  # Direct modes have no WSTP server/front; provide empty logs for the classifier.
  [ "$DIRECT" = 1 ] && { : > srv.log; : > front.log; }

  python3 "$HERE/classify_transfer.py" "$MODE" "$RUN/client-$rep.out" "$SINK_LOG" \
    "$RUN/srv.log" "$RUN/front.log" "$RUN/srv.jsonl" "$SIZE" "$rc" \
    > "$RUN/classify-$rep.txt" 2> "$RUN/classify-$rep.err"
  crc=$?
  cls=$(sed -n 's/.*TRANSFER_CLASSIFICATION=\([A-Z]*\).*/\1/p' "$RUN/classify-$rep.txt" | head -1)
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

  # Failure reason: connection failure vs mid-data reset vs tail truncation vs
  # data-complete-but-EOF-fail vs HeartbeatTimeout.  Record the raw ERROR line.
  ERR=$(grep -m1 -E 'ERROR|HeartbeatTimeout|reset|incomplete|EOF' "$RUN/client-$rep.out" | head -1)
  echo "rep=$rep cls=$cls rc=$rc err=${ERR:-none} run=$RUN" | tee -a "$SUMMARY"
  sed -n '1,20p' "$RUN/classify-$rep.txt" | tee -a "$SUMMARY"
  echo | tee -a "$SUMMARY"

  cleanup_rep
done

echo "WORK_DIR=$WORK"
echo "SUMMARY=$SUMMARY"
if [ "$ANY_INVALID" = 1 ]; then echo "AGGREGATE=INVALID"; exit 2
elif [ "$ANY_FAIL" = 1 ]; then echo "AGGREGATE=FAIL"; exit 1
elif [ "$ANY_COND" = 1 ]; then echo "AGGREGATE=CONDITIONAL"; exit 3
else echo "AGGREGATE=PASS"; exit 0; fi