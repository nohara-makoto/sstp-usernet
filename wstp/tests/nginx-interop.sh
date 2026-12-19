#!/usr/bin/env bash
# Reverse-proxy interop: nginx (stream TCP passthrough + http proxy for
# polling) in front of wstp serve. Requires nginx binary (NGINX_BIN) and
# a built wstp-e0 (WSTP_BIN). Isolated loopback ports only.
set -uo pipefail
NGINX_ROOT="${NGINX_ROOT:-/home/makoto/build/tmp/nginx}"
BIN="${WSTP_BIN:-./target/debug/wstp-e0}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
NGINX="${NGINX_BIN:-nginx}"
[ -x "$BIN" ] || { echo "FATAL wstp-e0 missing: $BIN" >&2; exit 1; }
command -v "$NGINX" >/dev/null 2>&1 || command -v "$(basename "$NGINX")" >/dev/null 2>&1 || [ -x "$NGINX" ] || { echo "FATAL nginx missing" >&2; exit 1; }
WORK="$(mktemp -d)"
PIDS=()
cleanup() {
    for p in "${PIDS[@]:-}"; do kill "$p" >/dev/null 2>&1 || true; done
    [ -f "$WORK/nginx.pid" ] && kill "$(cat "$WORK/nginx.pid")" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }
cd "$WORK"
mkdir -p www
echo "static-web-ok" > www/hello.txt
"$BIN" genkey --out server >/dev/null
"$BIN" genkey --out client >/dev/null
mkdir -p client_body_temp proxy_temp fastcgi_temp scgi_temp uwsgi_temp logs
STREAM_LINE=""
if [ -f "$NGINX_ROOT"/usr/lib/nginx/modules/ngx_stream_module.so ]; then
    STREAM_LINE="load_module "$NGINX_ROOT"/usr/lib/nginx/modules/ngx_stream_module.so;"
fi
cat > nginx.conf <<EOF
$STREAM_LINE
pid $WORK/nginx.pid;
error_log $WORK/nginx-error.log warn;
worker_processes 1;
daemon off;
events { worker_connections 64; }
stream {
    access_log off;
    server {
        listen 127.0.0.1:18280;
        proxy_pass 127.0.0.1:18083;
        proxy_connect_timeout 5s;
        proxy_timeout 1h;
    }
}
http {
    access_log off;
    client_body_temp_path $WORK/client_body_temp;
    proxy_temp_path $WORK/proxy_temp;
    fastcgi_temp_path $WORK/fastcgi_temp;
    scgi_temp_path $WORK/scgi_temp;
    uwsgi_temp_path $WORK/uwsgi_temp;
    server {
        listen 127.0.0.1:18281;
        root $WORK/www;
        location /maint/eio {
            proxy_pass http://127.0.0.1:18083;
            proxy_http_version 1.1;
            proxy_set_header Host \$host;
            proxy_set_header Upgrade \$http_upgrade;
            proxy_set_header Connection "upgrade";
            proxy_read_timeout 1h;
            proxy_send_timeout 1h;
        }
        location /engine.io/ {
            proxy_pass http://127.0.0.1:18083;
            proxy_http_version 1.1;
            proxy_set_header Host \$host;
            proxy_set_header Upgrade \$http_upgrade;
            proxy_set_header Connection "upgrade";
            proxy_read_timeout 1h;
            proxy_send_timeout 1h;
        }
    }
}
EOF
"$NGINX" -t -c "$WORK/nginx.conf" -p "$WORK" -g "daemon off;" >/dev/null 2>&1 || "$NGINX" -t -c "$WORK/nginx.conf"
"$NGINX" -c "$WORK/nginx.conf" -p "$WORK" >nginx.log 2>&1 & PIDS+=($!)
"$BIN" serve --listen 127.0.0.1:18083 --transport both --path /maint/eio --key server --peer-spki client.spki.der >serve.log 2>&1 & PIDS+=($!)
sleep 2

echo "== ws via nginx stream passthrough"
timeout 20 "$BIN" connect --url http://127.0.0.1:18280 --transport ws --path /maint/eio \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "ws passthrough"
echo "PASS ws passthrough"

echo "== polling via nginx http reverse proxy"
timeout 20 "$BIN" connect --url http://127.0.0.1:18281 --transport polling --path /maint/eio \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "polling http proxy"
echo "PASS polling http reverse proxy"

echo "== normal web service coexists on same nginx http listener"
curl -s --max-time 10 http://127.0.0.1:18281/hello.txt | grep -q static-web-ok \
    || fail "static web coexistence"
echo "PASS static web coexistence"

echo "== nginx restart: new connections succeed afterwards"
NGPID="$(cat nginx.pid)"
kill "$NGPID" >/dev/null 2>&1 || true
sleep 1
"$NGINX" -c "$WORK/nginx.conf" -p "$WORK" >>nginx.log 2>&1 & PIDS+=($!)
sleep 2
timeout 20 "$BIN" connect --url http://127.0.0.1:18280 --transport ws --path /maint/eio \
    --key client --peer-spki server.spki.der | grep -q WSTP_E0_CONNECT_OK \
    || fail "ws after nginx restart"
echo "PASS nginx restart recovery"

echo "NGINX_INTEROP_OK"
