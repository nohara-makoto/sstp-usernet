#!/usr/bin/env bash
# Linux client TUN PoC (research only): TUN -> tun2socks
# (HevSocks5Tunnel via the tun2socks crate) -> wstp SOCKS5 front ->
# inner TLS 1.3 RPK -> wstp relay -> TCP/UDP target, all in isolated
# podman containers. Server side stays unprivileged; only the client
# container gets NET_ADMIN + /dev/net/tun (device preparation).
# Requires: podman, network access for debian/package downloads on
# first build. Env overrides: TUN_POC_BIN (prebuilt musl example),
# WSTP_BIN (musl wstp-e0 for server+client fronts).
set -uo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
WORK="$(mktemp -d)"
NET="tun-poc-udp-net-$$"
cleanup() {
    podman rm -f tun-poc-srv tun-poc-target tun-poc-cli >/dev/null 2>&1 || true
    podman network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }

cargo build --release --target x86_64-unknown-linux-musl --example tun_poc \
    --manifest-path "$HERE/Cargo.toml" >/dev/null 2>&1 \
    || cargo build --release --target x86_64-unknown-linux-musl --example tun_poc \
        --manifest-path "$HERE/Cargo.toml"
POC_BIN="${TUN_POC_BIN:-$HERE/target/x86_64-unknown-linux-musl/release/examples/tun_poc}"
WSTP_BIN="${WSTP_BIN:-$HERE/target/x86_64-unknown-linux-musl/release/wstp-e0}"
[ -x "$POC_BIN" ] || fail "tun_poc musl binary missing: $POC_BIN"
[ -x "$WSTP_BIN" ] || fail "wstp-e0 musl binary missing: $WSTP_BIN (build first)"

cp "$POC_BIN" "$WORK/tun_poc"
cp "$WSTP_BIN" "$WORK/wstp-e0-musl"
"$WSTP_BIN" genkey --out "$WORK/server" >/dev/null
"$WSTP_BIN" genkey --out "$WORK/client" >/dev/null
echo "tun-poc-ok" > "$WORK/hello.txt"
cat > "$WORK/udp_echo.py" <<'PY'
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("0.0.0.0", 18091))
while True:
    data, addr = s.recvfrom(2048)
    s.sendto(data, addr)
PY
cat > "$WORK/Dockerfile" <<'EOF'
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends iproute2 curl ca-certificates python3 && rm -rf /var/lib/apt/lists/*
COPY tun_poc /usr/local/bin/tun_poc
COPY wstp-e0-musl /usr/local/bin/wstp-e0
COPY client.pkcs8.der client.spki.der server.spki.der /keys/
COPY entry.sh /entry.sh
ENTRYPOINT ["bash", "/entry.sh"]
EOF
cat > "$WORK/entry.sh" <<'EOS'
#!/bin/bash
set -x
/usr/local/bin/wstp-e0 socks5 --listen 127.0.0.1:1080 --url "http://$SRV_IP:18081" --transport ws --key /keys/client --peer-spki /keys/server.spki.der > /tmp/socks.log 2>&1 &
/usr/local/bin/tun_poc --tun wstp0 --addr 10.99.0.2 --socks 127.0.0.1:1080 > /tmp/tun.log 2>&1 &
sleep 3
ip route add "$TARGET_IP/32" dev wstp0
python3 - <<'PY'
import os, socket
target = (os.environ["TARGET_IP"], 18091)
msg = b"tun-udp-ok"
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(10)
s.sendto(msg, target)
data, addr = s.recvfrom(2048)
print("UDP_REPLY", data.decode())
assert data == msg, data
PY
echo "tun udp rc=$?"
curl -s --max-time 20 "http://$TARGET_IP:18090/hello.txt" > /tmp/out.txt; echo "tun curl rc=$?"
cat /tmp/out.txt
kill %1 %2 2>/dev/null
sleep 1
cat /tmp/tun.log
EOS
chmod +x "$WORK/entry.sh"
cp "$WORK/server.spki.der" "$WORK/client.pkcs8.der" "$WORK/client.spki.der" "$WORK/" 2>/dev/null || true

podman build -q -t localhost/tun-poc-udp:test "$WORK" >/dev/null || fail "client image build"
podman network create "$NET" >/dev/null
# Server image: scratch with the same musl binary + keys.
mkdir -p "$WORK/srvimg"
cp "$WSTP_BIN" "$WORK/srvimg/wstp-e0"
cp "$WORK/server.pkcs8.der" "$WORK/server.spki.der" "$WORK/client.spki.der" "$WORK/srvimg/"
cat > "$WORK/srvimg/Dockerfile" <<'EOF'
FROM scratch
COPY --chown=65532:65532 wstp-e0 /wstp-e0
COPY --chown=65532:65532 server.pkcs8.der /server.pkcs8.der
COPY --chown=65532:65532 server.spki.der /server.spki.der
COPY --chown=65532:65532 client.spki.der /client.spki.der
USER 65532:65532
ENTRYPOINT ["/wstp-e0"]
EOF
podman build -q -t localhost/tun-poc-srv-udp:test "$WORK/srvimg" >/dev/null || fail "server image build"

podman run -d --name tun-poc-srv --network "$NET" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    localhost/tun-poc-srv-udp:test serve --listen 0.0.0.0:18081 --transport ws \
    --mode relay --allow-cidr 10.0.0.0/8 --key /server --peer-spki /client.spki.der >/dev/null
podman run -d --name tun-poc-target --network "$NET" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    -v "$WORK:/www:ro" docker.io/library/python:3.13-alpine \
    sh -c 'python3 /www/udp_echo.py & exec python3 -m http.server 18090 --bind 0.0.0.0 --directory /www' >/dev/null
sleep 2
TIP="$(podman inspect tun-poc-target | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['NetworkSettings']['Networks']['$NET']['IPAddress'])")"
SID="$(podman inspect tun-poc-srv | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['NetworkSettings']['Networks']['$NET']['IPAddress'])")"
OUT="$(timeout 180 podman run --rm --name tun-poc-cli --network "$NET" \
    --cap-add NET_ADMIN --device /dev/net/tun \
    -e TARGET_IP="$TIP" -e SRV_IP="$SID" localhost/tun-poc-udp:test 2>&1)"
echo "$OUT" | tail -10
echo "$OUT" | grep -q "tun-poc-ok" || fail "tun TCP fetch did not return target content"
echo "$OUT" | grep -q "UDP_REPLY tun-udp-ok" || fail "tun UDP fetch did not return target content"
echo "TUN_UDP_POC_OK"