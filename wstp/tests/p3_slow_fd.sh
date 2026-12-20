#!/usr/bin/env bash
BIN=/home/makoto/sstp-client/target/debug/wstp-e0
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
FWIN="$1"; SWIN="$2"; SIZE="$3"; SDELAY="$4"
D=/tmp/opencode/p3sf_$$; rm -rf "$D"; mkdir -p "$D"; cd "$D"
for p in 21998 21999 19991; do fuser -k ${p}/tcp 2>/dev/null; done; sleep 0.5
"$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
python3 /tmp/opencode/slow_sink.py 19991 "$D/sink.count" "$SDELAY" >/dev/null 2>&1 & SK=$!
sleep 0.7
"$BIN" serve --mode relay-credit --listen 127.0.0.1:21998 --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --relay-credit-window "$SWIN" --queue-capacity 256 > srv.log 2>&1 & SP=$!
"$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws --key cli --peer-spki srv.spki.der --credits --credit-window "$FWIN" --queue-capacity 256 > front.log 2>&1 & FP=$!
sleep 1.5
timeout 90 python3 -u $FIX/fd_async2.py 21999 19991 "$SIZE" upload >/dev/null 2>&1; PRC=$?
# poll for sink to reach SIZE (slow sink takes time)
for i in $(seq 1 60); do g=$(cut -d' ' -f1 "$D/sink.count" 2>/dev/null); g=${g:-0}; [ "$g" = "$SIZE" ] && break; sleep 1; done
g=$(cut -d' ' -f1 "$D/sink.count" 2>/dev/null); g=${g:-0}
{ [ "$g" = "$SIZE" ] && echo "PASS" || echo "FAIL(fd_rc=$PRC got=$g/$SIZE)"; } | sed "s/^/F=$FWIN S=$SWIN slowsink=${SDELAY}s upload $SIZE: /"
kill $SP $FP $SK 2>/dev/null; cd /tmp/opencode
