#!/usr/bin/env bash
# Compare idle close behavior across relay-credit / credit / non-credit relay.
set -u
BIN=/home/makoto/sstp-client/target/debug/wstp-e0
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
IDLE_SEC=5
D=$(mktemp -d /tmp/opencode/idlediag.XXXXXX); cd "$D"
"$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.8

run_mode() { # $1 mode, $2 extra server flags, $3 front credits flag
  for p in 21998 21999; do fuser -k ${p}/tcp 2>/dev/null; done; sleep 0.5
  if [ "$1" = "relay-credit" ]; then
    "$BIN" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws --key srv \
      --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --relay-credit-window 2097152 --relay-credit-idle-sec "$IDLE_SEC" --queue-capacity 256 > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key cli --peer-spki srv.spki.der --credits --relay-credit-window 2097152 --queue-capacity 256 > front.log 2>&1 & FP=$!
  elif [ "$1" = "credit" ]; then
    "$BIN" serve --mode credit --listen 127.0.0.1:21998 --transport ws --key srv \
      --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 \
      --credit-timeout-sec "$IDLE_SEC" --queue-capacity 256 > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key cli --peer-spki srv.spki.der --credits --queue-capacity 256 > front.log 2>&1 & FP=$!
  else
    "$BIN" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key srv \
      --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --queue-capacity 256 > srv.log 2>&1 & SP=$!
    "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws \
      --key cli --peer-spki srv.spki.der --queue-capacity 256 > front.log 2>&1 & FP=$!
  fi
  sleep 2.5
  echo "=== mode=$1 ==="
  timeout 30 python3 /tmp/opencode/idle_diag.py 21999 19991 "$IDLE_SEC" 2>&1
  kill $SP $FP $SK 2>/dev/null; sleep 0.5
}
run_mode relay-credit
run_mode credit
run_mode relay
cd /tmp/opencode