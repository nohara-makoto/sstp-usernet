#!/usr/bin/env bash
set -u
BIN=/home/makoto/sstp-client/target/debug/wstp-e0
FIX=/home/makoto/sstp-client/wstp/tests/fixtures
SIZE=${1:-20971520}; MODE=${2:-chunked}
D=$(mktemp -d /tmp/opencode/ut.XXXXXX); cd "$D"
"$BIN" genkey --out srv >/dev/null 2>&1; "$BIN" genkey --out cli >/dev/null 2>&1
openssl req -x509 -newkey rsa:2048 -keyout ca.key -out ca.crt -days 2 -nodes -subj "/CN=T" >/dev/null 2>&1
openssl req -newkey rsa:2048 -keyout srv.key -out srv.csr -nodes -subj "/CN=srv" >/dev/null 2>&1
openssl x509 -req -in srv.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out srv.crt -days 2 -extfile <(printf "subjectAltName=DNS:srv\nextendedKeyUsage=serverAuth\n") >/dev/null 2>&1
cat srv.crt srv.key > fullchain.pem; mv srv.key privkey.pem
python3 "$FIX/sink.py" 19991 "$D/sink.count" >/dev/null 2>&1 & SK=$!; sleep 0.8
"$BIN" serve --mode relay --listen 127.0.0.1:21998 --transport ws --key srv --peer-spki cli.spki.der --allow-cidr 127.0.0.1/32 --queue-capacity 256 > srv.log 2>&1 & SP=$!
"$BIN" socks5 --listen 127.0.0.1:21999 --url ws://127.0.0.1:21998/ --transport ws --key cli --peer-spki srv.spki.der --queue-capacity 256 > front.log 2>&1 & FP=$!
sleep 2
if [ "$MODE" = chunked ]; then
  timeout 40 python3 -u "$FIX/fd_async2.py" 21999 19991 "$SIZE" upload > out 2>&1
else
  # big-write upload (old style)
  timeout 40 python3 -c "
import socket,sys
size=$SIZE
x=0x9E3779B97F4A7C15; out=bytearray(size)
for i in range(size):
    x^=(x<<13)&0xFFFFFFFFFFFFFFFF; x^=x>>7; x^=(x<<17)&0xFFFFFFFFFFFFFFFF; out[i]=(x>>24)&0xFF
s=socket.create_connection(('127.0.0.1',21999),timeout=10)
s.sendall(b'\x05\x01\x00'); print(s.recv(2))
s.sendall(b'\x05\x01\x00\x01'+socket.inet_aton('127.0.0.1')+(19991).to_bytes(2,'big')); print(s.recv(10))
s.sendall(bytes(out)); s.shutdown(socket.SHUT_WR)
while s.recv(65536): pass
print('BIGWRITE DONE')
" > out 2>&1
fi
sleep 0.5
read g sh < "$D/sink.count" 2>/dev/null || g=0
echo "MODE=$MODE sink got=$g/$SIZE"
kill $SP $FP $SK 2>/dev/null; cd /tmp/opencode
