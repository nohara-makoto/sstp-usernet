#!/usr/bin/env bash
set -u
BIN=/tmp/opencode/wstp-diag
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
SIZE=${1:-8388608}
run() { # $1=qcap_side($2=server|$3=qcap_value) -> use side-specific
  local SQAP="$1" CQAP="$2" D; D=$(mktemp -d /tmp/opencode/qs.XXXXXX); cd "$D"
  "$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
  openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
  openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
  cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
  python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.7
  "$BIN" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --queue-capacity "$SQAP" > srv.log 2>&1 & SP=$!
  "$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws --key cli --peer-spki srv.spki.der --queue-capacity "$CQAP" > front.log 2>&1 & FP=$!
  sleep 2
  timeout 40 python3 -u "$FIX/fd_async2.py" 21999 19991 "$SIZE" upload >/dev/null 2>&1
  sleep 0.4
  read g sh < "$D/sink.count" 2>/dev/null || g=0
  local eff; eff=$(grep -oP 'queue_capacity=\K[0-9]+' "$D/srv.log" | head -1)
  local fulls; fulls=$(grep -c 'on_binary.*FULL' "$D/srv.log" 2>/dev/null || echo 0)
  echo "server_qcap=$SQAP client_qcap=$CQAP -> effective_server_qcap=$eff sink_got=$g/$SIZE FULLs=$fulls $([ "$g" = "$SIZE" ] && echo PASS || echo FAIL)"
  kill $SP $FP $SK 2>/dev/null; cd /tmp/opencode; rm -rf "$D"
}
echo "--- server qcap sweep (client fixed 256), non-credit upload 8MiB ---"
for sq in 64 256 1024 4096; do run "$sq" 256; done
echo "--- client qcap sweep (server fixed 256), non-credit upload 8MiB ---"
for cq in 64 256 1024 4096; do run 256 "$cq"; done
