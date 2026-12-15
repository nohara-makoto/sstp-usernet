#!/usr/bin/env bash
# Reproducible non-privileged OCI proof for WSTP E1:
# server container (relay) + client container (SOCKS5, loopback bind)
# + target HTTP container, all FROM scratch / cap-drop ALL / read-only.
# The SOCKS5 fetch probe runs in a python container sharing the client
# container's network namespace (its loopback listener is reachable
# there). Requires podman and a musl wstp-e0 binary (SSTP_BIN-style
# WSTP_BIN env, default: target/x86_64-unknown-linux-musl/release/wstp-e0).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${WSTP_BIN:-$HERE/../target/x86_64-unknown-linux-musl/release/wstp-e0}"
[ -x "$BIN" ] || { echo "FATAL: binary missing at $BIN" >&2; exit 1; }
command -v podman >/dev/null || { echo "FATAL: podman required" >&2; exit 1; }

WORK="$(mktemp -d)"
NET="wstp-test-net-$$"
cleanup() {
    podman rm -f wstp-e0-srv wstp-e0-cli wstp-e0-target >/dev/null 2>&1 || true
    podman network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT

cd "$WORK"
"$BIN" genkey --out server >/dev/null
"$BIN" genkey --out client >/dev/null
cp "$BIN" wstp-e0
head -c 1048576 /dev/urandom > bulk.bin
echo "hello-oci-wstp" > hello.txt
cat > Dockerfile <<'EOF'
FROM scratch
COPY --chown=65532:65532 wstp-e0 /wstp-e0
COPY --chown=65532:65532 server.pkcs8.der /server.pkcs8.der
COPY --chown=65532:65532 server.spki.der /server.spki.der
COPY --chown=65532:65532 client.pkcs8.der /client.pkcs8.der
COPY --chown=65532:65532 client.spki.der /client.spki.der
USER 65532:65532
ENTRYPOINT ["/wstp-e0"]
EOF
cat > socks_fetch.py <<'PY'
import socket, hashlib, sys
target_ip, target_port, path = sys.argv[1], int(sys.argv[2]), sys.argv[3]
s = socket.create_connection(("127.0.0.1", 1080), timeout=15)
s.sendall(bytes([5,1,0])); assert s.recv(2) == b"\x05\x00"
octets = bytes(int(x) for x in target_ip.split("."))
s.sendall(bytes([5,1,0,1]) + octets + target_port.to_bytes(2,"big"))
rep = s.recv(10); assert rep[1] == 0, rep.hex()
s.sendall(f"GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".encode())
data = b""
while True:
    d = s.recv(65536)
    if not d: break
    data += d
head, _, body = data.partition(b"\r\n\r\n")
assert b"200" in head.split(b"\r\n")[0], head
print(hashlib.sha256(body).hexdigest())
print(body.decode(errors="replace")[:64])
PY
IMAGE="localhost/wstp-e0:oci-test-$$"
podman build -q -t "$IMAGE" . >/dev/null
podman network create "$NET" >/dev/null
# Determine the subnet for the relay ACL from a probe container IP pattern:
# podman default bridge subnet for a fresh network is 10.89.x.0/24; read the
# target container's IP at runtime and allow its /24.
podman run -d --name wstp-e0-target --network "$NET" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    -v "$WORK:/www:ro" docker.io/library/python:3.13-alpine \
    python3 -m http.server 18090 --bind 0.0.0.0 --directory /www >/dev/null
TIP="$(podman inspect wstp-e0-target | python3 -c "import json,sys; print(json.load(sys.stdin)[0]['NetworkSettings']['Networks']['$NET']['IPAddress'])")"
SUBNET="$(echo "$TIP" | cut -d. -f1-3).0/24"
echo "target=$TIP subnet=$SUBNET"
podman run -d --name wstp-e0-srv --network "$NET" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only "$IMAGE" \
    serve --listen 0.0.0.0:18081 --transport ws --mode relay \
    --allow-cidr "$SUBNET" --key /server --peer-spki /client.spki.der >/dev/null
podman run -d --name wstp-e0-cli --network "$NET" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only "$IMAGE" \
    socks5 --listen 127.0.0.1:1080 --url http://wstp-e0-srv:18081 \
    --transport ws --key /client --peer-spki /server.spki.der >/dev/null
sleep 3

OUT_HELLO="$(podman run --rm --network container:wstp-e0-cli -v "$WORK:/work:ro" \
    docker.io/library/python:3.13-alpine python3 /work/socks_fetch.py "$TIP" 18090 /hello.txt)"
echo "$OUT_HELLO" | grep -q "hello-oci-wstp" || { echo "FAIL hello fetch: $OUT_HELLO"; exit 1; }
echo "PASS hello fetch"

EXPECTED="$(sha256sum bulk.bin | awk '{print $1}')"
OUT_BULK="$(podman run --rm --network container:wstp-e0-cli -v "$WORK:/work:ro" \
    docker.io/library/python:3.13-alpine python3 /work/socks_fetch.py "$TIP" 18090 /bulk.bin)"
echo "$OUT_BULK" | grep -q "$EXPECTED" || { echo "FAIL bulk hash: $OUT_BULK"; exit 1; }
echo "PASS bulk sha256 match"
echo "WSTP_OCI_OK"
