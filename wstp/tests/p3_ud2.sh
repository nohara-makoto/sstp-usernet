#!/usr/bin/env bash
BIN=/home/makoto/sstp-client/target/debug/wstp-e0
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
FWIN="$1"; SWIN="$2"; MODE="$3"; SIZE="$4"; LOG="${5:-0}"
D=/tmp/opencode/p3ud2_$$; rm -rf "$D"; mkdir -p "$D"; cd "$D"
for p in 21998 21999 19991 19992; do fuser -k ${p}/tcp 2>/dev/null; done; sleep 0.5
"$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
python3 $FIX/sink.py 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!
python3 $FIX/sender.py 19992 "$SIZE" >/dev/null 2>&1 & SE=$!
sleep 0.5
"$BIN" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --relay-credit-window "$SWIN" --queue-capacity 256 > srv.log 2>&1 & SP=$!
"$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws --key cli --peer-spki srv.spki.der --credits --credit-window "$FWIN" --queue-capacity 256 > front.log 2>&1 & FP=$!
sleep 1.5
if [ "$MODE" = upload ]; then
  timeout 30 python3 -u $FIX/fd_async2.py 21999 19991 "$SIZE" upload >/dev/null 2>&1; RC=$?
  sleep 1; g=$(cut -d' ' -f1 "$D/sink.count" 2>/dev/null); g=${g:-0}
else
  timeout 30 python3 -u $FIX/fd_async2.py 21999 19992 "$SIZE" download >/dev/null 2>&1; RC=$?
fi
if [ $RC -eq 0 ] && { [ "$MODE" = download ] || [ "$g" = "$SIZE" ]; }; then R="PASS"; else R="FAIL(rc=$RC got=${g:-0})"; fi
echo "$R  [front=$FWIN server=$SWIN $MODE $SIZE]"
if [ "$LOG" = 1 ] && [ "$R" != PASS ]; then echo "  front.log:"; tail -4 front.log; echo "  srv.log:"; tail -4 srv.log; fi
kill $SP $FP $SK $SE 2>/dev/null; cd /tmp/opencode
