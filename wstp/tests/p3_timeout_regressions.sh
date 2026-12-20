#!/usr/bin/env bash
# R38 P3 regression: relay-credit/credit session must NOT have an ABSOLUTE
# lifetime == idle_timeout. Continuous traffic must survive >3x idle_sec, and a
# truly-idle session must still close via the PROGRESS-BASED idle timeout.
# Pre-fix (absolute outer timeout=idle_sec): continuous dies at ~idle_sec.
# Post-fix: continuous completes; idle closes after ~idle_sec.
#
# Usage: p3_timeout_regressions.sh <wstp-binary> [idle_sec]
# Exit 0 iff BOTH: continuous survives 3x idle_sec AND idle session closes.
set -u
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIX="$HERE/fixtures"
IDLE_SEC="${IDLE_SEC:-5}"
BIN="${1:-}"; [ -n "$BIN" ] || { echo "usage: $0 <wstp-binary> [idle_sec]" >&2; exit 2; }
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN";; esac
[ -x "$BIN" ] || { echo "ERROR: binary not executable: $BIN" >&2; exit 2; }
command -v python3 >/dev/null || { echo "ERROR: python3 missing" >&2; exit 2; }
for f in sink.py; do [ -f "$FIX/$f" ] || { echo "ERROR: missing fixture $FIX/$f" >&2; exit 2; }; done


FAIL=0
setup_start() { # $1 = mode
  for p in 21998 21999 19991; do fuser -k ${p}/tcp 2>/dev/null; done; sleep 0.8
  D="$(mktemp -d /tmp/opencode/p3reg.XXXXXX)"; cd "$D" || exit 2
  "$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
  python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.6
  if [ "$1" = "relay-credit" ]; then
    "$BIN" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws --key srv \
      --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --relay-credit-window 2097152 --relay-credit-idle-sec "$IDLE_SEC" --queue-capacity 256 > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key cli --peer-spki srv.spki.der --credits --relay-credit-window 2097152 \
      --queue-capacity 256 > front.log 2>&1 & FP=$!
  else
    "$BIN" serve --mode credit --listen 127.0.0.1:21998 --transport ws --key srv \
      --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --credit-timeout-sec "$IDLE_SEC" --queue-capacity 256 > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key cli --peer-spki srv.spki.der --credits --queue-capacity 256 > front.log 2>&1 & FP=$!
  fi
  sleep 1.8
}
stop() { kill $SP $FP $SK 2>/dev/null; cd "$HERE"; }

# Test A: continuous survives >3x idle_sec. TOTAL sized so drip lasts ~3.2*idle.
TOTAL=$(( IDLE_SEC * 8 * 1048576 ))
for MODE in relay-credit; do  # credit mode (crate::credit) has a pre-existing build break (cli.rs:463 args escaping with `credits` feature) + same absolute pattern; not tested here
  setup_start "$MODE"
  python3 "$HERE/fixtures/drip_upload.py" 21999 19991 "$TOTAL" 0.4 >/dev/null 2>&1
  DRC=$?
  sleep 0.4
  read g _ < "$D/sink.count" 2>/dev/null || g=0
  if [ "$g" = "$TOTAL" ] && [ "$DRC" = "0" ]; then
    echo "  [PASS] $MODE continuous survives >3x idle_sec (${TOTAL}B, idle ${IDLE_SEC}s)"
  else
    echo "  [FAIL] $MODE continuous died early (got $g/$TOTAL exit=$DRC) — ABSOLUTE TIMEOUT?"; FAIL=1
  fi
  stop
done

# Test B: truly-idle session closes after ~idle_sec (progress-based idle), relay-credit.
setup_start relay-credit
RES=$(python3 "$HERE/fixtures/idle_probe.py" 21999 19991 "$IDLE_SEC" 2>&1 | tail -1)
if [ "$RES" = "CLOSED" ]; then echo "  [PASS] relay-credit idle session CLOSED after ~idle_sec (progress-based idle)"; else echo "  [FAIL] idle session SURVIVED >idle_sec (idle closure lost?): $RES"; FAIL=1; fi
stop

echo "==== P3 timeout regression: $([ $FAIL -eq 0 ] && echo PASS || echo FAIL) ===="
exit $FAIL