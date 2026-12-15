#!/usr/bin/env bash
# Caddy reverse-proxy interop (manual evidence script; not in CI):
# Caddyfile handle /maint/eio* -> wstp serve (custom path), static
# response elsewhere on the same listener. Requires Caddy binary.
set -uo pipefail
BIN="${WSTP_BIN:-./target/debug/wstp-e0}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
CADDY="${CADDY_BIN:-caddy}"
command -v "$CADDY" >/dev/null 2>&1 || [ -x "$CADDY" ] || { echo "SKIP: caddy not found (CADDY_BIN)"; exit 2; }
[ -x "$BIN" ] || { echo "FATAL binary missing: $BIN" >&2; exit 1; }
WORK="$(mktemp -d)"
PIDS=()
cleanup() {
    for p in "${PIDS[@]:-}"; do kill "$p" >/dev/null 2>&1 || true; done
    "$CADDY" stop --config "$WORK/Caddyfile" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }
cd "$WORK"
"$BIN" genkey --out server >/dev/null
"$BIN" genkey --out client >/dev/null
cat > Caddyfile <<'EOF'
http://127.0.0.1:18283 {
	handle /maint/eio* {
		reverse_proxy 127.0.0.1:18083
	}
	handle {
		respond "static-caddy-ok" 200
	}
}
EOF
"$CADDY" start --config Caddyfile --adapter caddyfile >caddy.log 2>&1
"$BIN" serve --listen 127.0.0.1:18083 --transport both --path /maint/eio \
    --key server --peer-spki client.spki.der >serve.log 2>&1 & PIDS+=($!)
sleep 2
curl -s --max-time 10 http://127.0.0.1:18283/hello | grep -q static-caddy-ok \
    || fail "static coexistence"
echo "PASS static coexistence"
timeout 20 "$BIN" connect --url http://127.0.0.1:18283 --transport ws --path /maint/eio \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "ws via caddy"
echo "PASS ws via caddy"
timeout 20 "$BIN" connect --url http://127.0.0.1:18283 --transport polling --path /maint/eio \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "polling via caddy"
echo "PASS polling via caddy"
echo "CADDY_INTEROP_OK"
