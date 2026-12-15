#!/usr/bin/env bash
# sslh coexistence interop (manual/isolation evidence, not in CI):
# one TCP listener demultiplexes plain HTTP (-> wstp plain) and TLS
# (-> wstp outer-TLS). Requires sslh + openssl binaries.
# Env: WSTP_BIN, SSLH_BIN, OPENSSL_BIN, LD_LIBRARY_PATH for sslh deps.
set -uo pipefail
BIN="${WSTP_BIN:-./target/debug/wstp-e0}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
SSLH="${SSLH_BIN:-sslh}"
OPENSSL="${OPENSSL_BIN:-openssl}"
command -v "$SSLH" >/dev/null 2>&1 || [ -x "$SSLH" ] || { echo "SKIP: sslh not found (SSLH_BIN)"; exit 2; }
command -v "$OPENSSL" >/dev/null 2>&1 || [ -x "$OPENSSL" ] || { echo "SKIP: openssl not found (OPENSSL_BIN)"; exit 2; }
[ -x "$BIN" ] || { echo "FATAL binary missing: $BIN" >&2; exit 1; }
WORK="$(mktemp -d)"
PIDS=()
cleanup() {
    for p in "${PIDS[@]:-}"; do kill "$p" >/dev/null 2>&1 || true; done
    rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }
cd "$WORK"
"$BIN" genkey --out server >/dev/null
"$BIN" genkey --out client >/dev/null
"$OPENSSL" req -x509 -newkey rsa:2048 -keyout outer.key -out outer.crt -days 2 -nodes \
    -subj "/CN=127.0.0.1" -addext "subjectAltName=IP:127.0.0.1,DNS:localhost" \
    -addext "basicConstraints=critical,CA:FALSE" \
    -addext "keyUsage=critical,digitalSignature,keyEncipherment" \
    -addext "extendedKeyUsage=serverAuth" >/dev/null 2>&1
"$BIN" serve --listen 127.0.0.1:18083 --transport both --key server \
    --peer-spki client.spki.der >serve-plain.log 2>&1 & PIDS+=($!)
"$BIN" serve --listen 127.0.0.1:18084 --transport both --key server \
    --peer-spki client.spki.der --outer-tls-cert outer.crt --outer-tls-key outer.key \
    >serve-tls.log 2>&1 & PIDS+=($!)
"$SSLH" -p 127.0.0.1:18282 --http=127.0.0.1:18083 --tls=127.0.0.1:18084 >sslh.log 2>&1 & PIDS+=($!)
sleep 2

timeout 20 "$BIN" connect --url http://127.0.0.1:18282 --transport ws \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "ws via sslh http route"
echo "PASS ws via sslh (http)"
timeout 20 "$BIN" connect --url http://127.0.0.1:18282 --transport polling \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "polling via sslh http route"
echo "PASS polling via sslh (http)"
timeout 20 "$BIN" connect --url wss://127.0.0.1:18282 --transport ws \
    --outer-ca outer.crt --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "wss via sslh tls route"
echo "PASS wss via sslh (tls, pinned outer CA)"
timeout 20 "$BIN" connect --url https://127.0.0.1:18282 --transport polling \
    --outer-ca outer.crt --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "https polling via sslh tls route"
echo "PASS https polling via sslh (tls, pinned outer CA)"
echo "SSLH_INTEROP_OK"
