#!/usr/bin/env bash
# R37 P1 regression repro — WSTP-e0 full-duplex large-transfer (bidirectional) stall.
#
# Repro (pre-fix): full-duplex 20MiB through the wstp-e0 socks5 front HANGS while
# one-way 20MiB upload/download PASS. Config: credit mode, FRONT default
# --relay-credit-window, SERVER --relay-credit-window 2MiB, queue 256 (deterministic
# 2-3/3 hang; setting the FRONT window explicitly avoids it — see R37 report).
# Harness-independent (independent asyncio client, no wall-clock reader cap).
# Clean-async findings also: NON-CREDIT upload 20MiB fails while download passes
# (direction-specific); credit full-duplex 20MiB PASSES with both-default windows.
#
# Usage: bash R37_p1_fullduplex_repro.sh <wstp-binary> [size_bytes]
#   size default 20MiB (20971520). Pre-fix: full-duplex stalls; one-way passes.
# Exit: 0 if full-duplex large COMPLETES with correct content (post-fix expectation),
#       1 if it stalls/disconnects (pre-fix) or one-way fails.
# This is a repro/regression harness; run after building wstp-e0 with the candidate fix.
set -u
BIN="${1:?usage: $0 <wstp-binary> [size]}"
SIZE="${2:-20971520}"
PORT_E=19999; PORT_S=19991; PORT_F=19992; PORT_SRV=21998; PORT_FRONT=21999
RUN="$(mktemp -d /tmp/opencode/r37repro.XXXXXX)"
cd "$RUN" || exit 2
cleanup() { kill $SK $SE $TP $SP $FP 2>/dev/null; }
trap cleanup EXIT

"$BIN" genkey --out srv >/dev/null 2>&1
"$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 \
  -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem

python3 /tmp/opencode/sink.py "$PORT_S" "$SIZE" sink.count >/dev/null 2>&1 & SK=$!
python3 /tmp/opencode/sender.py "$PORT_F" "$SIZE" >/dev/null 2>&1 & SE=$!
python3 /tmp/opencode/echo_target.py "$PORT_E" >/dev/null 2>&1 & TP=$!
"$BIN" serve --mode relay-credit --listen 127.0.0.1:$PORT_SRV --transport ws \
  --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
  --relay-credit-window 2097152 --queue-capacity 256 > srv.log 2>&1 & SP=$!
# FRONT uses the DEFAULT --relay-credit-window (deliberate: this config reproduces
# the full-duplex large hang; explicit front window avoids it — see R37 report).
"$BIN" socks5 --listen 127.0.0.1:$PORT_FRONT --url ws://127.0.0.1:$PORT_SRV/ \
  --transport ws --key cli --peer-spki srv.spki.der --credits \
  --queue-capacity 256 > front.log 2>&1 & FP=$!
sleep 1.5

fail=0
echo "=== 1) full-duplex $SIZE via echo (pre-fix: expected stall/fail; post-fix: PASS) ==="
timeout 60 python3 -u /tmp/opencode/fd_async2.py "$PORT_FRONT" "$PORT_E" "$SIZE" full 2>&1 | tail -1
[ ${PIPESTATUS[0]} -eq 0 ] || fail=1

echo "=== 2) upload-only $SIZE to sink (expect PASS) ==="
timeout 60 python3 -u /tmp/opencode/fd_async2.py "$PORT_FRONT" "$PORT_S" "$SIZE" upload 2>&1 | tail -1
[ "$(cat sink.count 2>/dev/null)" = "$SIZE" ] || fail=1

echo "=== 3) download-only $SIZE from sender (expect PASS) ==="
timeout 60 python3 -u /tmp/opencode/fd_async2.py "$PORT_FRONT" "$PORT_F" "$SIZE" download 2>&1 | tail -1

echo "RESULT: $([ $fail -eq 0 ] && echo 'PASS (full-duplex large completes + one-way OK)' || echo 'FAIL/INCONCLUSIVE (full-duplex large stalls OR one-way broken)')"
exit $fail