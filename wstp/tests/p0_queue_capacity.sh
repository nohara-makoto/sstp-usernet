#!/usr/bin/env bash
# R40 P0 regression: --queue-capacity must be REFLECTED on the non-users server
# side (it was silently ignored = always 256 before the fix). Verifies, via the
# test-only wstp-diagnostics build (logs the handler's queue_capacity):
#   - non-credit relay & relay-credit server: effective server queue == requested N
#   - default (no flag) -> 256
#   - out-of-range (0 / 5000 / non-numeric) -> rejected (non-zero exit)
#   - functional relay-credit full 32MiB at applied qcap 4096 (integrity ok)
# Does NOT claim non-credit large upload is fixed (separate P1/P2 engineioxide
# sync-API NO-GO); it verifies the SETTING REFLECTION, which was the actual P0
# bug. Requires a diagnostics build (DIAG_BIN or builds it).
#
# Usage: p0_queue_capacity.sh <wstp-e0-binary>
# Exit 0 iff all reflection/out-of-range/functional checks pass.
set -u
BIN="${1:-/home/makoto/sstp-client/target/debug/wstp-e0}"
FIX="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/fixtures"
DIAG="${DIAG_BIN:-/tmp/opencode/wstp-diag}"
if [ ! -x "$DIAG" ]; then
  ( cd "$(dirname "$BIN")/../.." && cargo build --package wstp-experimental --bin wstp-e0 \
      --features engineio-client,relay-credits,wstp-diagnostics 2>/dev/null )
  cp "$(dirname "$BIN")/wstp-e0" "$DIAG" 2>/dev/null
fi
[ -x "$DIAG" ] || { echo "ERROR: no diagnostics binary (need wstp-diagnostics build)"; exit 2; }
FAIL=0
ok()  { echo "  [PASS] $*"; }
bad() { echo "  [FAIL] $*"; FAIL=1; }

setup_certs() { # $1 = dir
  local D="$1"
  "$DIAG" genkey --out "$D/srv" >/dev/null 2>&1
  "$DIAG" genkey --out "$D/cli" >/dev/null 2>&1
  openssl req -x509 -newkey rsa:2048 -keyout "$D/ca.key" -out "$D/ca.crt" -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout "$D/srv.key" -out "$D/srv.csr" -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in "$D/srv.csr" -CA "$D/ca.crt" -CAkey "$D/ca.key" -CAcreateserial -out "$D/srv.crt" -days 2 \
    -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat "$D/srv.crt" "$D/srv.key" > "$D/fullchain.pem"; mv "$D/srv.key" "$D/privkey.pem"
}
free_ports() { for p in 21998 21999 19991 19999; do fuser -k ${p}/tcp 2>/dev/null; done; sleep 0.8; }
start_relay() { # $1 mode(relay|relay-credit) $2 server_qcap $3 client_qcap ; sets D SP FP SK
  local mode="$1" sq="$2" cq="$3"
  free_ports
  D="$(mktemp -d /tmp/opencode/p0s.XXXXXX)"; setup_certs "$D"
  python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!
  if [ "$mode" = "relay-credit" ]; then
    python3 "$FIX/echo_target.py" 19999 >/dev/null 2>&1 & TP=$!
    "$DIAG" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws --key "$D/srv" \
      --peer-spki "$D/cli.spki.der" --allow-cidr 127.0.0.1/32 \
      --relay-credit-window 2097152 --queue-capacity "$sq" >"$D/srv.log" 2>&1 & SP=$!
    "$DIAG" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key "$D/cli" --peer-spki "$D/srv.spki.der" --credits --relay-credit-window 2097152 \
      --queue-capacity "$cq" >"$D/front.log" 2>&1 & FP=$!
  else
    "$DIAG" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key "$D/srv" \
      --peer-spki "$D/cli.spki.der" --allow-cidr 127.0.0.1/32 --queue-capacity "$sq" >"$D/srv.log" 2>&1 & SP=$!
    "$DIAG" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key "$D/cli" --peer-spki "$D/srv.spki.der" --queue-capacity "$cq" >"$D/front.log" 2>&1 & FP=$!
  fi
  sleep 2
}
stop_all() { kill "$SP" "$FP" "$SK" "${TP:-}" 2>/dev/null; sleep 0.4; }
effqcap() { grep -oP 'queue_capacity=\K[0-9]+' "$D/srv.log" 2>/dev/null | head -1; }

echo "=== P0: --queue-capacity reflected on non-users server (effective == requested) ==="
for mode in relay relay-credit; do
  for sq in 64 256 1024 4096; do
    start_relay "$mode" "$sq" 256
    # Establish a session (tiny upload to sink) so the server logs its effective
    # queue_capacity (the DIAG line is per-session), then verify it == requested.
    timeout 10 python3 -u "$FIX/fd_async2.py" 21999 19991 1024 upload >/dev/null 2>&1
    sleep 0.5
    eff=$(effqcap)
    if [ "$eff" = "$sq" ]; then ok "$mode server qcap=$sq -> effective=$eff"
    else bad "$mode server qcap=$sq -> effective=$eff (expected $sq) [NOT REFLECTED]"; fi
    stop_all
  done
done

echo "=== P0: default (no flag) -> 256 ==="
start_relay relay 256 256 2>/dev/null
# default: restart without --queue-capacity
free_ports; D="$(mktemp -d /tmp/opencode/p0d.XXXXXX)"; setup_certs "$D"
python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.7
"$DIAG" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key "$D/srv" \
  --peer-spki "$D/cli.spki.der" --allow-cidr 127.0.0.1/32 >"$D/srv.log" 2>&1 & SP=$!
"$DIAG" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
  --key "$D/cli" --peer-spki "$D/srv.spki.der" >"$D/front.log" 2>&1 & FP=$!
sleep 2
timeout 10 python3 -u "$FIX/fd_async2.py" 21999 19991 1024 upload >/dev/null 2>&1  # establish session -> log effective qcap
sleep 0.5
eff=$(effqcap)
if [ "$eff" = "256" ]; then ok "default server qcap -> effective=256"; else bad "default server qcap -> effective=$eff (expected 256)"; fi
stop_all

echo "=== P0: out-of-range rejected (non-zero exit) ==="
for badq in 0 5000 notanumber; do
  "$DIAG" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key "$D/srv" \
    --peer-spki "$D/cli.spki.der" --allow-cidr 127.0.0.1/32 --queue-capacity "$badq" >/dev/null 2>&1 &
  bpid=$!; sleep 1.2
  if kill -0 "$bpid" 2>/dev/null; then kill "$bpid" 2>/dev/null; bad "queue-capacity=$badq accepted (should reject)"; 
  else ok "queue-capacity=$badq rejected (non-zero exit)"; fi
  wait "$bpid" 2>/dev/null
done

echo "=== P0: functional relay-credit full 32MiB at applied qcap 4096 (integrity) ==="
start_relay relay-credit 4096 256
timeout 60 python3 -u "$FIX/fd_async2.py" 21999 19999 33554432 full >"$D/full.out" 2>&1
if grep -q 'ok=True' "$D/full.out"; then ok "relay-credit full 32MiB at server qcap 4096 (integrity ok)"; else bad "relay-credit full 32MiB qcap4096 failed: $(tail -1 "$D/full.out")"; fi
stop_all

echo "==== P0 queue-capacity reflection: $([ $FAIL -eq 0 ] && echo PASS || echo FAIL) ===="
exit $FAIL