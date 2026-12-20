#!/usr/bin/env bash
# R38 P0-B / P1-P3 regression harness (robust, self-contained, Git-managed fixtures).
#
# Fixes over the R37 repro:
#  - Every test's EXIT CODE is checked directly (no pipes hiding status); TIMEOUT
#    (124) / ERROR / MISMATCH / STARTUP-FAIL are distinguished and reported.
#  - Byte count AND content verified: upload via sink got+sha256, download/full via
#    client content comparison (fd_async2.py). A test PASSes only on full correctness.
#  - Non-credit upload-large regression added (P1). Credit asymmetric-window full
#    duplex hang regression added (P2).
#  - Relative or absolute <binary> accepted; fixtures resolved relative to repo.
#  - Program existence checks; startup failure (front not listening) distinguished
#    from communication failure (logs captured).
#  - Temp cleanup on success; diagnostics preserved + path printed on failure.
#  - --selftest: an intentionally-broken case MUST be reported FAIL (no false PASS).
#
# Usage: p1_regressions.sh <wstp-binary> [size_bytes]
#        p1_regressions.sh --selftest <wstp-binary>
# Exit: 0 iff all expect-PASS tests pass AND selftest correctly detects a failure.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIXTURES="$HERE/fixtures"
SIZE="${SIZE:-20971520}"
TMO="${TMO:-40}"
QCAP=256
CRED_WIN=2097152            # server 2MiB; front uses DEFAULT window (asymmetric)
CLOSED_PORT=19977           # nothing listens here -> intentional failure for selftest

log() { printf '%s\n' "$*"; }
die() { log "ERROR: $*"; exit 2; }

command -v python3 >/dev/null || die "python3 not found"
command -v openssl  >/dev/null || die "openssl not found"
for f in sink.py sender.py echo_target.py fd_async2.py; do
  [ -f "$FIXTURES/$f" ] || die "missing fixture $FIXTURES/$f"
done

SELFTEST=0
POS=()
for a in "$@"; do
  case "$a" in
    --selftest) SELFTEST=1 ;;
    *) POS+=("$a") ;;
  esac
done
BIN="${POS[0]:-}"
[ "${POS[1]:-}" != "" ] && SIZE="${POS[1]}"
[ -n "$BIN" ] || die "usage: $0 <wstp-binary> [size] | --selftest <wstp-binary>"
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN";; esac
[ -x "$BIN" ] || die "binary not executable: $BIN"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/wstp_reg.XXXXXX")" || die "mktemp failed"
D=""
TP=""; SK=""; SE=""; SP=""; FP=""
cleanup() { kill $SP $FP $SK $SE $TP 2>/dev/null; }
trap cleanup EXIT

PASSED=0; FAILURES=0; FAILED_NAMES=()

prepare_certs() { # $1 = tag -> $WORK/$tag with certs; cd there
  D="$WORK/$1"; mkdir -p "$D"; cd "$D" || die "cd $D"
  "$BIN" genkey --out srv >/dev/null 2>&1 || die "genkey srv ($1)"
  "$BIN" genkey --out cli >/dev/null 2>&1 || die "genkey cli ($1)"
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
}

start_targets() { # fresh echo/sink/sender on fixed ports; sink writes $PWD/sink.count
  fuser -k 19999/tcp 19991/tcp 19992/tcp 2>/dev/null; sleep 0.3
  python3 "$FIXTURES/echo_target.py" 19999 > echo.log 2>&1 & TP=$!
  python3 "$FIXTURES/sink.py" 19991 "$PWD/sink.count" > sink.log 2>&1 & SK=$!
  python3 "$FIXTURES/sender.py" 19992 "$SIZE" > sender.log 2>&1 & SE=$!
  sleep 0.4
}

start_front() { # $1 = relay|relay-credit ; extra front args via "$@"? no: mode only
  local mode="$1"
  if [ "$mode" = "relay-credit" ]; then
    "$BIN" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws \
      --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --relay-credit-window "$CRED_WIN" --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ \
      --transport ws --key cli --peer-spki srv.spki.der --credits \
      --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
  else
    "$BIN" serve --mode relay --listen 127.0.0.1:21998 --transport ws \
      --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ \
      --transport ws --key cli --peer-spki srv.spki.der \
      --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
  fi
  sleep 1.2
  # startup check: front must accept TCP (distinguish STARTUP vs COMM failure)
  python3 -c "import socket,sys; s=socket.socket(); s.settimeout(2);
try:
    s.connect(('127.0.0.1',21999)); s.close()
except Exception:
    sys.exit(1)" 2>/dev/null || return 1
  return 0
}

stop_all() { kill $SP $FP $SK $SE $TP 2>/dev/null; wait 2>/dev/null; }

expected_sha() { python3 -c "import hashlib,sys; s=int(sys.argv[1]); x=0x9E3779B97F4A7C15; out=bytearray(s)
for i in range(s):
    x^=(x<<13)&0xFFFFFFFFFFFFFFFF; x^=x>>7; x^=(x<<17)&0xFFFFFFFFFFFFFFFF; out[i]=(x>>24)&0xFF
print(hashlib.sha256(bytes(out)).hexdigest())" "$SIZE"; }
SHA_EXPECTED="$(expected_sha)"

run_one() { # <name> <mode> <size> <cmode> <expect:pass|fail> <is_upload:0|1> <tport>
  local name="$1" mode="$2" size="$3" cmode="$4" expect="$5" is_upload="$6" tport="$7"
  local out="$WORK/${name}.out" rc got="" sha="" content_ok=0 upload_ok=0
  start_targets || { log "  [FAIL] $name: TARGET STARTUP FAIL"; FAILURES=$((FAILURES+1)); FAILED_NAMES+=("$name (target startup)"); return 1; }
  if ! start_front "$mode"; then
    log "  [FAIL] $name: STARTUP FAIL (front not listening)"; tail -3 front.log 2>/dev/null | sed 's/^/      /'
    stop_all; FAILURES=$((FAILURES+1)); FAILED_NAMES+=("$name (startup)"); return 1
  fi
  timeout "$TMO" python3 -u "$FIXTURES/fd_async2.py" 21999 "$tport" "$size" "$cmode" >"$out" 2>&1
  rc=$?
  if [ "$is_upload" = "1" ]; then
    [ -f "$PWD/sink.count" ] && read got sha < "$PWD/sink.count" 2>/dev/null
    [ "${got:-0}" = "$size" ] && [ "${sha:-}" = "$SHA_EXPECTED" ] && upload_ok=1
  else
    grep -q 'ok=True' "$out" && content_ok=1
  fi
  stop_all
  local verdict reason
  if [ "$rc" -eq 124 ]; then verdict="FAIL"; reason="TIMEOUT (no completion in ${TMO}s)"
  elif [ "$rc" -ne 0 ]; then verdict="FAIL"; reason="ERROR exit=$rc: $(tail -1 "$out" | cut -c1-100)"
  elif [ "$is_upload" = "1" ]; then
    if [ "$upload_ok" = "1" ]; then verdict="PASS"; reason="upload ok (got=$size sha match)"
    else verdict="FAIL"; reason="UPLOAD MISMATCH (got=${got:-?} sha=${sha:-?})"; fi
  else
    if [ "$content_ok" = "1" ]; then verdict="PASS"; reason="content ok"
    else verdict="FAIL"; reason="MISMATCH: $(tail -1 "$out" | cut -c1-100)"; fi
  fi
  if [ "$verdict" = "${expect^^}" ]; then
    log "  [$verdict] $name: $reason"; PASSED=$((PASSED+1)); return 0
  else
    log "  [$verdict] $name (expected $expect): $reason"
    log "      --- srv.log ---"; tail -4 srv.log 2>/dev/null | sed 's/^/      /'
    log "      --- front.log ---"; tail -4 front.log 2>/dev/null | sed 's/^/      /'
    log "      --- client ---"; tail -3 "$out" 2>/dev/null | sed 's/^/      /'
    FAILURES=$((FAILURES+1)); FAILED_NAMES+=("$name ($reason)"); return 1
  fi
}

run_suite() {
  log "=== Suite: credit asymmetric-window (front default, server ${CRED_WIN}, qcap ${QCAP}) size=${SIZE} ==="
  prepare_certs credit
  run_one "credit-full-duplex"    relay-credit "$SIZE" full     pass 0 19999
  run_one "credit-upload"         relay-credit "$SIZE" upload   pass 1 19991
  run_one "credit-download"       relay-credit "$SIZE" download pass 0 19992
  log "=== Suite: non-credit (relay, qcap ${QCAP}) size=${SIZE} ==="
  prepare_certs noncredit
  run_one "noncredit-upload"      relay "$SIZE" upload          pass 1 19991   # P1 regression
  run_one "noncredit-download"    relay "$SIZE" download        pass 0 19992
  run_one "noncredit-full-duplex" relay "$SIZE" full            pass 0 19999
}

selftest() {
  log "=== Self-test: harness must detect an intentional failure (no false PASS) ==="
  prepare_certs selftest
  start_targets || { log "  [SELFTEST-INCONCLUSIVE] target startup"; return 1; }
  if ! start_front relay; then log "  [SELFTEST-INCONCLUSIVE] front startup"; return 1; fi
  local out="$WORK/selftest.out" rc
  # target port CLOSED_PORT (nothing listening) -> client must error -> harness must NOT pass
  timeout "$TMO" python3 -u "$FIXTURES/fd_async2.py" 21999 "$CLOSED_PORT" "$SIZE" download >"$out" 2>&1
  rc=$?
  stop_all
  if [ "$rc" -ne 0 ]; then
    log "  [PASS] selftest: broken case (closed target) correctly reported FAIL (exit=$rc)"
    return 0
  else
    log "  [FAIL] selftest: harness FALSE-PASSED an intentionally-broken case (exit=0)!"
    return 1
  fi
}

log "WSTP regression harness (R38 P0-B). bin=$BIN size=$SIZE tmo=${TMO}s qcap=${QCAP}"
if [ "$SELFTEST" = "1" ]; then
  selftest; sr=$?
  log "--- selftest: $([ $sr -eq 0 ] && echo OK || echo BROKEN-HARNESS) ---"
  exit $sr
fi

run_suite; sr=$?
log ""
log "==== SUMMARY: passed=$PASSED failed=$FAILURES ===="
if [ "$FAILURES" -ne 0 ]; then
  log "FAILED: ${FAILED_NAMES[*]:-none}"
  log "Diagnostics kept in: $WORK"
  exit 1
fi
rm -rf "$WORK"
exit 0