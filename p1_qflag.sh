#!/usr/bin/env bash
BIN=/home/makoto/sstp-client/target/debug/wstp-e0
SIZE=20971520
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
run() { # $1 qcap
  local QCAP="$1" D=/tmp/opencode/p1qf_$$; rm -rf "$D"; mkdir -p "$D"; cd "$D"
  "$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
  python3 $FIX/sink.py 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.8
  "$BIN" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --queue-capacity "$QCAP" > srv.log 2>&1 & SP=$!
  "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws --key cli --peer-spki srv.spki.der --queue-capacity "$QCAP" > front.log 2>&1 & FP=$!
  sleep 1.8
  timeout 40 python3 -u $FIX/fd_async2.py 21999 19991 "$SIZE" upload >/dev/null 2>&1
  sleep 0.4
  read g _ < "$D/sink.count" 2>/dev/null || g=0
  echo "non-credit upload 20MiB qcap=$QCAP (applied to server): sink got=$g/$SIZE $([ "$g" = "$SIZE" ] && echo PASS || echo TRUNCATED)"
  kill $SP $FP $SK 2>/dev/null; cd /tmp/opencode
}
run 256
run 4096
