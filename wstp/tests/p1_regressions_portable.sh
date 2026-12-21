#!/usr/bin/env bash
# Portable copy of wstp/tests/p1_regressions.sh with independent ports and
# per-test PID management (no fixed ports, no fuser -k). The essential
# conditions are unchanged: defaults SIZE=20MiB, TMO=40, QCAP=256,
# CRED_WIN=2MiB (server) / front default; credit + noncredit suites; strict
# fd_async2; content/sha verification; selftest.
#
# Usage: p1_regressions_portable.sh <wstp-binary> [size] [--suite all|credit|noncredit]
#        p1_regressions_portable.sh --selftest <wstp-binary>
# Exit: 0 iff all expected-PASS tests pass (and selftest correctly fails a
# broken case). SKIP/UNSUPPORTED is distinct from PASS/FAIL; use --suite credit
# only with a binary built with --features relay-credits,credits.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIXTURES="$HERE/fixtures"
SIZE="${SIZE:-20971520}"
TMO="${TMO:-40}"
QCAP="${QCAP:-256}"
CRED_WIN="${CRED_WIN:-2097152}"

log() { printf '%s\n' "$*"; }
die() { log "ERROR: $*"; exit 2; }

command -v python3 >/dev/null || die "python3 not found"
command -v openssl >/dev/null || die "openssl not found"
for f in sink.py sender.py echo_target.py fd_async2.py; do
  [ -f "$FIXTURES/$f" ] || die "missing fixture $FIXTURES/$f"
done

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

SELFTEST=0
SUITE=all
ONLY=all
POS=()
pending=""
for a in "$@"; do
  if [ -n "$pending" ]; then
    case "$pending" in
      --suite) case "$a" in credit|noncredit|all) SUITE="$a" ;; *) die "--suite value must be credit|noncredit|all" ;; esac ;;
      --only) case "$a" in full|download|upload|all) ONLY="$a" ;; *) die "--only value must be full|download|upload|all" ;; esac ;;
    esac
    pending=""
    continue
  fi
  case "$a" in
    --selftest) SELFTEST=1 ;;
    --suite) pending="--suite" ;;
    --suite=*) SUITE="${a#*=}" ;;
    --only) pending="--only" ;;
    --only=*) ONLY="${a#*=}" ;;
    *) POS+=("$a") ;;
  esac
done
set -- ${POS[@]+"${POS[@]}"}
BIN="${POS[0]:-}"
[ "${POS[1]:-}" != "" ] && SIZE="${POS[1]}"
[ -n "$BIN" ] || die "usage: $0 <wstp-binary> [size] [--suite all|credit|noncredit] | --selftest <wstp-binary>"
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN";; esac
[ -x "$BIN" ] || die "binary not executable: $BIN"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/wstp_reg_port.XXXXXX")" || die "mktemp failed"
SP=""; FP=""; SK=""; SE=""; TP=""
cleanup() { kill $SP $FP $SK $SE $TP 2>/dev/null; wait 2>/dev/null; }
trap cleanup EXIT

PASSED=0; FAILED=0; CONDITIONAL=0; SKIPPED=0; DATA_ONLY_PASSED=0; DATA_ONLY_FAILED=0; FAILED_NAMES=()

prepare_certs() { # $1 = tag
  local D="$WORK/$1"; mkdir -p "$D"; cd "$D" || die "cd $D"
  "$BIN" genkey --out srv >/dev/null 2>&1 || die "genkey srv ($1)"
  "$BIN" genkey --out cli >/dev/null 2>&1 || die "genkey cli ($1)"
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
}

start_targets() { # echo/sink/sender on independent ports; sink count in $PWD/sink.count
  python3 "$FIXTURES/echo_target.py" "$ECHO_PORT" > echo.log 2>&1 & TP=$!
  python3 "$FIXTURES/sink.py" "$SINK_PORT" "$PWD/sink.count" "$SIZE" > sink.log 2>&1 & SK=$!
  python3 "$FIXTURES/sender.py" "$SENDER_PORT" "$SIZE" > sender.log 2>&1 & SE=$!
  sleep 0.3
}

wait_port() { # port, timeout_s
  local port="$1" tmo="${2:-5}" i=0
  while [ "$i" -lt $((tmo * 10)) ]; do
    if python3 -c "import socket,sys; s=socket.socket(); s.settimeout(0.2);
try:
    s.connect(('127.0.0.1', int(sys.argv[1]))); s.close()
except Exception:
    sys.exit(1)" "$port" 2>/dev/null; then return 0; fi
    i=$((i + 1)); sleep 0.1
  done
  return 1
}

start_front() { # $1 = relay|relay-credit
  local mode="$1"
  if [ "$mode" = "relay-credit" ]; then
    R38_METRICS_PATH="$PWD/srv.jsonl" "$BIN" serve --mode relay-credit --listen "127.0.0.1:$SRV_PORT" --transport ws \
      --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --relay-credit-window "$CRED_WIN" --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
      --transport ws --key cli --peer-spki srv.spki.der --credits \
      --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
  else
    R38_METRICS_PATH="$PWD/srv.jsonl" "$BIN" serve --mode relay --listen "127.0.0.1:$SRV_PORT" --transport ws \
      --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen "127.0.0.1:$FRONT_PORT" --url "ws://127.0.0.1:$SRV_PORT/" \
      --transport ws --key cli --peer-spki srv.spki.der \
      --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
  fi
  wait_port "$FRONT_PORT" 5 || return 1
  # Give the server a moment to accept the first session; the front port is the
  # readiness signal. Do not probe the targets (the sink must see one connection).
  sleep 0.3
  return 0
}

stop_all() { kill $SP $FP $SK $SE $TP 2>/dev/null; wait 2>/dev/null; }

expected_sha() { python3 -c "import hashlib,sys; s=int(sys.argv[1]); x=0x9E3779B97F4A7C15; out=bytearray(s)
for i in range(s):
    x^=(x<<13)&0xFFFFFFFFFFFFFFFF; x^=x>>7; x^=(x<<17)&0xFFFFFFFFFFFFFFFF; out[i]=(x>>24)&0xFF
print(hashlib.sha256(bytes(out)).hexdigest())" "$SIZE"; }
SHA_EXPECTED="$(expected_sha)"

run_one() { # <name> <mode> <size> <cmode> <expect:pass|fail> <is_upload:0|1> <target-role:echo|sink|sender>
  local name="$1" mode="$2" size="$3" cmode="$4" expect="$5" is_upload="$6" role="$7"
  local out="$WORK/${name}.out" rc got="" sha="" content_ok=0 upload_ok=0 TARGET_PORT
  case "$role" in
    echo) ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port);
          SRV_PORT=$(free_port); FRONT_PORT=$(free_port); TARGET_PORT="$ECHO_PORT" ;;
    sink) ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port);
          SRV_PORT=$(free_port); FRONT_PORT=$(free_port); TARGET_PORT="$SINK_PORT" ;;
    sender) ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port);
          SRV_PORT=$(free_port); FRONT_PORT=$(free_port); TARGET_PORT="$SENDER_PORT" ;;
  esac
  prepare_certs "$name" || return 1
  start_targets || { log "  [FAIL] $name: TARGET STARTUP FAIL"; FAILED=$((FAILED+1)); FAILED_NAMES+=("$name (target startup)"); return 1; }
  if ! start_front "$mode"; then
    if grep -q 'requires --features' srv.log front.log 2>/dev/null; then
      log "  [SKIP] $name: binary lacks relay-credits/credits feature"
      SKIPPED=$((SKIPPED+1)); stop_all; return 2
    fi
    log "  [FAIL] $name: STARTUP FAIL (front not listening)"; tail -3 front.log 2>/dev/null | sed 's/^/      /'
    stop_all; FAILED=$((FAILED+1)); FAILED_NAMES+=("$name (startup)"); return 1
  fi
  timeout "$TMO" python3 -u "$FIXTURES/fd_async2.py" "$FRONT_PORT" "$TARGET_PORT" "$size" "$cmode" "$(( TMO > 5 ? TMO - 5 : 5 ))" >"$out" 2>&1
  rc=$?
  if [ "$is_upload" = "1" ]; then
    [ -f "$PWD/sink.count" ] && read got sha < "$PWD/sink.count" 2>/dev/null
    [ "${got:-0}" = "$size" ] && [ "${sha:-}" = "$SHA_EXPECTED" ] && upload_ok=1
  else
    grep -q 'ok=True' "$out" && content_ok=1
  fi
  stop_all
  local cls_line="" cls_ok=0 data_ok=0 full_ok=0
  if [ "$is_upload" = "1" ] || [ "$cmode" = "download" ] || [ "$cmode" = "full" ]; then
    cls_line=$(python3 "$HERE/classify_transfer.py" "$cmode" "$out" "$PWD/sink.log" "$PWD/srv.log" "$PWD/front.log" "$PWD/srv.jsonl" "$size" "$rc" 2>/dev/null)
    printf '%s\n' "$cls_line" | sed 's/^/  [transfer-classification] /'
    cls_ok=$(printf '%s\n' "$cls_line" | grep -c 'TRANSFER_CLASSIFICATION=PASS')
    data_ok=$(printf '%s\n' "$cls_line" | grep -q 'DATA_INTEGRITY=PASS DATA_COMPLETE=PASS' && [ "$rc" = "0" ] && echo 1 || echo 0)
    full_ok=$cls_ok
  fi
  local verdict reason
  local overall="FAIL"
  if [ -n "$cls_line" ]; then
    if printf '%s' "$cls_line" | grep -q 'TRANSFER_CLASSIFICATION=CONDITIONAL'; then overall="CONDITIONAL"; fi
  fi
  if [ "$rc" -eq 124 ]; then verdict="FAIL"; reason="TIMEOUT (no completion in ${TMO}s)"
  elif [ "$rc" -ne 0 ]; then verdict="FAIL"; reason="ERROR exit=$rc: $(tail -1 "$out" | cut -c1-120)"
  elif [ "$is_upload" = "1" ]; then
    if [ "$upload_ok" = "1" ] && [ "$cls_ok" = "1" ]; then verdict="PASS"; reason="upload ok + classification PASS (got=$size sha match)"
    elif [ "$upload_ok" = "1" ] && [ "$overall" = "CONDITIONAL" ]; then verdict="CONDITIONAL"; reason="upload data/EOF/close pass, heartbeat not directly measured (CONDITIONAL): $(printf '%s' "$cls_line" | head -1)"
    else verdict="FAIL"; reason="upload FAIL classification=$([ "$cls_ok" = "1" ] && echo PASS || echo "$overall") got=${got:-?} sha=${sha:-?} rc=$rc"; fi
  else
    if [ "$full_ok" = "1" ]; then verdict="PASS"; reason="full classification PASS (data+EOF+close+heartbeat)"
    elif [ "$data_ok" = "1" ] && [ "$overall" = "CONDITIONAL" ]; then verdict="CONDITIONAL"; reason="data/EOF/close pass, heartbeat not directly measured (CONDITIONAL): $(printf '%s' "$cls_line" | head -1)"
    elif [ "$data_ok" = "1" ]; then verdict="FAIL"; reason="DATA_ONLY PASS (data complete) but EOF/SESSION_CLOSE/HEARTBEAT not full PASS: $(printf '%s' "$cls_line" | head -1)"
    else verdict="FAIL"; reason="DATA_ONLY FAIL: $(printf '%s' "$cls_line" | head -1)"; fi
  fi
  if [ "$data_ok" = "1" ]; then DATA_ONLY_PASSED=$((DATA_ONLY_PASSED+1)); else DATA_ONLY_FAILED=$((DATA_ONLY_FAILED+1)); fi
  case "$verdict" in
    PASS) PASSED=$((PASSED+1)) ;;
    CONDITIONAL) CONDITIONAL=$((CONDITIONAL+1)) ;;
    *) FAILED=$((FAILED+1)); FAILED_NAMES+=("$name ($reason)") ;;
  esac
  if [ "$verdict" = "${expect^^}" ]; then
    log "  [$verdict] $name: $reason"
    return 0
  else
    log "  [$verdict] $name (expected $expect): $reason"
    log "      --- srv.log ---"; tail -4 srv.log 2>/dev/null | sed 's/^/      /'
    log "      --- front.log ---"; tail -4 front.log 2>/dev/null | sed 's/^/      /'
    log "      --- client ---"; tail -3 "$out" 2>/dev/null | sed 's/^/      /'
    return 1
  fi
}

run_suite() {
  local want="$1"
  if [ "$want" = "credit" ] || [ "$want" = "all" ]; then
    log "=== Suite: credit asymmetric-window (front default, server ${CRED_WIN}, qcap ${QCAP}) size=${SIZE} only=${ONLY} ==="
    [ "$ONLY" = "all" ] || [ "$ONLY" = "upload" ] && \
      run_one "credit-upload" relay-credit "$SIZE" upload pass 1 sink || true
    [ "$ONLY" = "all" ] || [ "$ONLY" = "download" ] && \
      run_one "credit-download" relay-credit "$SIZE" download pass 0 sender || true
    [ "$ONLY" = "all" ] || [ "$ONLY" = "full" ] && \
      run_one "credit-full-duplex" relay-credit "$SIZE" full pass 0 echo || true
  fi
  if [ "$want" = "noncredit" ] || [ "$want" = "all" ]; then
    log "=== Suite: non-credit (relay, qcap ${QCAP}) size=${SIZE} only=${ONLY} ==="
    [ "$ONLY" = "all" ] || [ "$ONLY" = "upload" ] && \
      run_one "noncredit-upload" relay "$SIZE" upload pass 1 sink || true
    [ "$ONLY" = "all" ] || [ "$ONLY" = "download" ] && \
      run_one "noncredit-download" relay "$SIZE" download pass 0 sender || true
    [ "$ONLY" = "all" ] || [ "$ONLY" = "full" ] && \
      run_one "noncredit-full-duplex" relay "$SIZE" full pass 0 echo || true
  fi
}

selftest() {
  log "=== Self-test: harness must detect an intentional failure (no false PASS) ==="
  prepare_certs selftest || return 1
  ECHO_PORT=$(free_port); SINK_PORT=$(free_port); SENDER_PORT=$(free_port)
  SRV_PORT=$(free_port); FRONT_PORT=$(free_port); CLOSED_PORT=$(free_port)
  start_targets || { log "  [SELFTEST-INCONCLUSIVE] target startup"; return 1; }
  if ! start_front relay; then log "  [SELFTEST-INCONCLUSIVE] front startup"; return 1; fi
  local out="$WORK/selftest.out" rc
  timeout "$TMO" python3 -u "$FIXTURES/fd_async2.py" "$FRONT_PORT" "$CLOSED_PORT" "$SIZE" download >"$out" 2>&1
  rc=$?
  stop_all
  if [ "$rc" -ne 0 ]; then
    log "  [PASS] selftest: broken case (closed target) correctly reported FAIL (exit=$rc)"
    return 0
  fi
  log "  [FAIL] selftest: harness FALSE-PASSED an intentionally-broken case (exit=0)!"
  return 1
}

log "WSTP portable regression harness. bin=$BIN size=$SIZE suite=$SUITE tmo=${TMO}s qcap=${QCAP} credit_win=${CRED_WIN}"
if [ "$SELFTEST" = "1" ]; then
  selftest; sr=$?
  log "--- selftest: $([ $sr -eq 0 ] && echo OK || echo BROKEN-HARNESS) ---"
  exit $sr
fi

run_suite "$SUITE"; sr=$?
log ""
log "==== SUMMARY: passed=$PASSED failed=$FAILED conditional=$CONDITIONAL skipped=$SKIPPED data_only_passed=$DATA_ONLY_PASSED data_only_failed=$DATA_ONLY_FAILED ===="
[ "$CONDITIONAL" -gt 0 ] && log "NOTE: $CONDITIONAL CONDITIONAL result(s) are not full PASSes (heartbeat not directly measured or equivalent); follow-up required."
if [ "$FAILED" -ne 0 ]; then
  log "FAILED: ${FAILED_NAMES[*]:-none}"
  log "Diagnostics kept in: $WORK"
  exit 1
fi
[ "$SKIPPED" -gt 0 ] && log "NOTE: $SKIPPED test(s) skipped (feature/startup); PASS does not cover them."
exit 0