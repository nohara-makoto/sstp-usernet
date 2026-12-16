#!/usr/bin/env bash
# Windows-only WSTP transport matrix (run in Git Bash on windows-latest).
# Exercises ws/wss/polling/HTTPS-polling, HTTP CONNECT, SOCKS5 UDP
# ASSOCIATE, negative inner-auth/outer-CA/default-CA rejection, and
# post-negative server health plus process/port cleanup.
set -u

IS_WINDOWS=0
if uname -s 2>/dev/null | grep -qiE 'MINGW|MSYS|CYGWIN'; then IS_WINDOWS=1; fi

PRIVLOG=privilege.log
{
    echo "date=$(date -Is)"
    echo "whoami=$(whoami 2>&1)"
    if [ "$IS_WINDOWS" = "1" ]; then
        # MSYS2 path conversion rewrites bare /switches (e.g. /FI) as
        # Windows paths; disable it for the native commands below.
        echo "groups:"
        MSYS_NO_PATHCONV=1 cmd /c whoami /groups 2>&1 || true
        if MSYS_NO_PATHCONV=1 cmd /c whoami /groups 2>/dev/null | grep -q 'S-1-16-12288'; then
            echo "INTEGRITY=high"
        fi
        if MSYS_NO_PATHCONV=1 cmd /c net session >/dev/null 2>&1; then
            echo "PRIVILEGE=admin"
            echo "STANDARD_USER_EXECUTION=not-verified (runner has admin rights)"
        else
            echo "PRIVILEGE=standard-or-non-admin"
            echo "STANDARD_USER_EXECUTION=verified-by-net-session-check"
        fi
    else
        echo "PRIVILEGE=linux-unknown"
        echo "STANDARD_USER_EXECUTION=not-applicable-on-linux"
    fi
} > "$PRIVLOG" 2>&1
cat "$PRIVLOG"

BIN_DIR="${BIN_DIR:-target/release}"
SERVER="$BIN_DIR/wstp-e0.exe"
CLIENT="$BIN_DIR/wstp-client.exe"
FAIL=0
PIDS=""

cleanup() {
    for p in $PIDS; do kill "$p" 2>/dev/null || true; done
    sleep 1
    for p in $PIDS; do kill -9 "$p" 2>/dev/null || true; done
}
trap cleanup EXIT

check_port_free() {
    local p="$1" out
    local -a cmd
    local pattern="LISTENING"
    if [ "$IS_WINDOWS" = "1" ]; then
        cmd=(netstat -ano)
        pattern="LISTENING"
    else
        cmd=(ss -ltn)
        pattern="LISTEN"
    fi
    if ! command -v "${cmd[0]}" >/dev/null 2>&1; then
        echo "CHECK_COMMAND_FAILED ${cmd[0]}"
        return 2
    fi
    if ! out="$("${cmd[@]}" 2>&1)"; then
        echo "CHECK_COMMAND_FAILED ${cmd[0]}: $out"
        return 2
    fi
    if printf '%s\n' "$out" | grep -qE ":$p[[:space:]].*$pattern"; then
        echo "PORT_STILL_LISTENING $p"
        return 1
    fi
    return 0
}

process_check() {
    local image="$1" out
    if [ "$IS_WINDOWS" -ne 1 ]; then
        echo "PROCESS_CHECK_SKIPPED non-Windows ($image)"
        return 1
    fi
    if ! command -v tasklist >/dev/null 2>&1; then
        echo "PROCESS_CHECK_COMMAND_FAILED tasklist"
        return 2
    fi
    if ! out="$(MSYS_NO_PATHCONV=1 tasklist /FI "IMAGENAME eq $image" /NH 2>&1)"; then
        echo "PROCESS_CHECK_COMMAND_FAILED tasklist $image: $out"
        return 2
    fi
    if printf '%s\n' "$out" | grep -q "$image"; then
        return 0
    fi
    return 1
}

wait_port() {
    local p="$1" i
    for i in $(seq 1 100); do
        if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then
            exec 3>&- 2>/dev/null || true
            return 0
        fi
        sleep 0.1
    done
    echo "PORT_NOT_READY $p"
    return 1
}

start_socks() {
    local name="$1" port="$2" url="$3" transport="$4" ca="$5"
    local extra=()
    if [ "$ca" != "-" ]; then extra=(--outer-ca "$ca"); fi
    "$CLIENT" socks5 --listen "127.0.0.1:$port" --url "$url" \
        --transport "$transport" --key alice --peer-spki server.spki.der \
        "${extra[@]}" > "$name.log" 2>&1 &
    PIDS="$PIDS $!"
    wait_port "$port" || return 1
    sleep 0.5
}

fetch_ok() {
    local port="$1" out="$2" i
    for i in $(seq 1 25); do
        if env -u no_proxy -u NO_PROXY curl -sf --max-time 15 \
            --socks5-hostname "127.0.0.1:$port" \
            http://127.0.0.1:18190/hello.txt > "$out" 2>/dev/null; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

fetch_fail() {
    local port="$1"
    env -u no_proxy -u NO_PROXY curl -sf --max-time 8 \
        --socks5-hostname "127.0.0.1:$port" \
        http://127.0.0.1:18190/hello.txt >/dev/null 2>&1
    [ $? -ne 0 ]
}

cd "${GITHUB_WORKSPACE:-$PWD}"

# Test assets: CA, server cert, users file, HTTP/UDP echo servers.
# Use explicit config files: the Windows openssl build mangles a leading
# slash in -subj (it prepends the Git install path), which breaks the
# common one-line subject form.
command -v openssl >/dev/null 2>&1 || { echo "OPENSSL_NOT_FOUND"; exit 1; }

cat > ca.cnf <<'EOF'
[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = WSTP Matrix CA
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
EOF

cat > server.cnf <<'EOF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = localhost
[v3_server]
basicConstraints = CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost,IP:127.0.0.1
EOF

cat > ca2.cnf <<'EOF'
[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = WSTP Wrong CA
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
EOF

openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem \
    -days 2 -config ca.cnf || { echo "CERT_GEN_FAILED ca"; exit 1; }
openssl req -newkey rsa:2048 -nodes -keyout server.key -out server.csr \
    -config server.cnf || { echo "CERT_GEN_FAILED server csr"; exit 1; }
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key \
    -CAcreateserial -out server.pem -days 2 \
    -extfile server.cnf -extensions v3_server || { echo "CERT_GEN_FAILED server cert"; exit 1; }
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca2.key -out ca2.pem \
    -days 2 -config ca2.cnf || { echo "CERT_GEN_FAILED ca2"; exit 1; }
for f in ca.pem server.key server.pem ca2.pem ca.cnf server.cnf ca2.cnf; do
    [ -s "$f" ] || { echo "MISSING_ASSET $f"; exit 1; }
done

"$CLIENT" genkey --out alice >/dev/null
"$CLIENT" genkey --out server >/dev/null
"$CLIENT" genkey --out bob >/dev/null
"$CLIENT" admin-add-user --users users.toml --user alice \
    --key alice --grant socks5-e1 --allow-cidr 127.0.0.0/8 >/dev/null

echo hello-transport-matrix > hello.txt
python -m http.server 18190 --bind 127.0.0.1 >http.log 2>&1 &
PIDS="$PIDS $!"
cat > udp_echo.py <<'PY'
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("127.0.0.1", 18191))
while True:
    data, addr = s.recvfrom(2048)
    s.sendto(data, addr)
PY
python udp_echo.py >udp.log 2>&1 &
PIDS="$PIDS $!"
"$SERVER" serve --listen 127.0.0.1:18181 --transport both \
    --mode relay --users users.toml --key server >serve-plain.log 2>&1 &
PIDS="$PIDS $!"
"$SERVER" serve --listen 127.0.0.1:18182 --transport both \
    --mode relay --users users.toml --key server \
    --outer-tls-cert server.pem --outer-tls-key server.key \
    >serve-tls.log 2>&1 &
PIDS="$PIDS $!"
wait_port 18181 || { echo "PLAIN_SERVER_NOT_READY"; exit 1; }
wait_port 18182 || { echo "TLS_SERVER_NOT_READY"; exit 1; }

# 1) plaintext WebSocket
start_socks t_ws 11101 "http://127.0.0.1:18181" ws - || exit 1
fetch_ok 11101 out_ws.txt || { echo "FAIL ws"; FAIL=1; }
grep -q hello-transport-matrix out_ws.txt || { echo "FAIL ws_body"; FAIL=1; }

# 2) TLS WebSocket (wss)
start_socks t_wss 11102 "wss://localhost:18182" ws ca.pem || exit 1
fetch_ok 11102 out_wss.txt || { echo "FAIL wss"; FAIL=1; }
grep -q hello-transport-matrix out_wss.txt || { echo "FAIL wss_body"; FAIL=1; }

# 3) plaintext HTTP long polling
start_socks t_poll 11103 "http://127.0.0.1:18181" polling - || exit 1
fetch_ok 11103 out_poll.txt || { echo "FAIL polling"; FAIL=1; }
grep -q hello-transport-matrix out_poll.txt || { echo "FAIL polling_body"; FAIL=1; }

# 4) HTTPS long polling
start_socks t_https 11104 "https://localhost:18182" polling ca.pem || exit 1
fetch_ok 11104 out_https.txt || { echo "FAIL https_polling"; FAIL=1; }
grep -q hello-transport-matrix out_https.txt || { echo "FAIL https_polling_body"; FAIL=1; }

# 5) HTTP CONNECT over HTTPS polling
"$CLIENT" http-connect --listen 127.0.0.1:11105 \
    --url https://localhost:18182 --transport polling \
    --key alice --peer-spki server.spki.der --outer-ca ca.pem \
    >httpc.log 2>&1 &
PIDS="$PIDS $!"
wait_port 11105 || { echo "HTTPC_NOT_READY"; FAIL=1; }
HTTPC_OK=0
for i in $(seq 1 25); do
    if env -u no_proxy -u NO_PROXY curl --proxytunnel -sf --max-time 15 \
        -x http://127.0.0.1:11105 http://127.0.0.1:18190/hello.txt \
        > out_httpc.txt 2>/dev/null && grep -q hello-transport-matrix out_httpc.txt; then
        HTTPC_OK=1
        break
    fi
    sleep 0.2
done
if [ "$HTTPC_OK" -ne 1 ]; then
    echo "FAIL http_connect"
    FAIL=1
fi

# 6) SOCKS5 UDP ASSOCIATE over TLS WebSocket
cat > socks5udp.py <<'PY'
import socket, struct, sys
socks = ("127.0.0.1", int(sys.argv[1]))
target = ("127.0.0.1", int(sys.argv[2]))
payload = sys.argv[3].encode()
c = socket.create_connection(socks, timeout=5)
c.settimeout(5)
c.sendall(b"\x05\x01\x00")
ver, method = c.recv(2)
assert (ver, method) == (5, 0), (ver, method)
c.sendall(b"\x05\x03\x00\x01\x00\x00\x00\x00\x00\x00")
resp = c.recv(10)
assert resp[0] == 5 and resp[1] == 0, resp
bnd_ip = socket.inet_ntoa(resp[4:8])
bnd_port = struct.unpack("!H", resp[8:10])[0]
u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
u.settimeout(5)
hdr = b"\x00\x00\x00\x01" + socket.inet_aton(target[0]) + struct.pack("!H", target[1])
u.sendto(hdr + payload, (bnd_ip, bnd_port))
try:
    data, _ = u.recvfrom(2048)
except socket.timeout:
    print("UDP_ASSOCIATE_TIMEOUT")
    sys.exit(2)
assert data[:3] == b"\x00\x00\x00", data[:3]
assert data[3] == 1, data[3]
got = data[10:]
assert got == payload, got
print("UDP_ASSOCIATE_OK", got.decode())
c.close()
PY
start_socks t_udp 11106 "wss://localhost:18182" ws ca.pem || exit 1
if ! python socks5udp.py 11106 18191 udp-hello > udp_out.txt 2>udp_err.txt; then
    echo "FAIL udp_associate"; cat udp_err.txt; FAIL=1
else
    grep -q UDP_ASSOCIATE_OK udp_out.txt || { echo "FAIL udp_body"; FAIL=1; }
fi

# 7) Negative: unregistered inner key must not fetch.
"$CLIENT" socks5 --listen 127.0.0.1:11107 \
    --url wss://localhost:18182 --transport ws \
    --key bob --peer-spki server.spki.der --outer-ca ca.pem \
    > neg_inner.log 2>&1 &
PIDS="$PIDS $!"
wait_port 11107 || { echo "NEG_INNER_NOT_READY"; FAIL=1; }
sleep 1
if fetch_fail 11107; then echo "PASS negative_inner_rejected"; else echo "FAIL negative_inner_rejected"; FAIL=1; fi

# 8) Negative: wrong outer CA must be rejected.
"$CLIENT" socks5 --listen 127.0.0.1:11108 \
    --url wss://localhost:18182 --transport ws \
    --key alice --peer-spki server.spki.der --outer-ca ca2.pem \
    > neg_outer.log 2>&1 &
PIDS="$PIDS $!"
wait_port 11108 || { echo "NEG_OUTER_NOT_READY"; FAIL=1; }
sleep 1
if fetch_fail 11108; then echo "PASS negative_outer_ca_rejected"; else echo "FAIL negative_outer_ca_rejected"; FAIL=1; fi

# 9) Negative: default roots must not trust the private test CA.
"$CLIENT" socks5 --listen 127.0.0.1:11109 \
    --url wss://localhost:18182 --transport ws \
    --key alice --peer-spki server.spki.der \
    > neg_defaultca.log 2>&1 &
PIDS="$PIDS $!"
wait_port 11109 || { echo "NEG_DEFAULTCA_NOT_READY"; FAIL=1; }
sleep 1
if fetch_fail 11109; then echo "PASS negative_default_ca_rejected"; else echo "FAIL negative_default_ca_rejected"; FAIL=1; fi

# 10) Server still healthy after negative attempts (fail-closed, no crash).
start_socks t_after 11110 "wss://localhost:18182" ws ca.pem || exit 1
fetch_ok 11110 out_after.txt || { echo "FAIL after_negatives"; FAIL=1; }
grep -q hello-transport-matrix out_after.txt || { echo "FAIL after_negatives_body"; FAIL=1; }

# Cleanup and port/process recovery checks.
cleanup
PIDS=""
sleep 1
for p in 18181 18182 18190 18191 11101 11102 11103 11104 11105 11106 11107 11108 11109 11110; do
    check_port_free "$p"
    rc=$?
    if [ "$rc" -eq 2 ]; then
        echo "CLEANUP_CHECK_COMMAND_FAILED port $p"; FAIL=1
    elif [ "$rc" -ne 0 ]; then
        echo "CLEANUP_FAIL port $p"; FAIL=1
    fi
done
for image in wstp-client.exe wstp-e0.exe; do
    process_check "$image"
    rc=$?
    if [ "$rc" -eq 0 ]; then
        echo "CLEANUP_FAIL $image process remains"; FAIL=1
    elif [ "$rc" -eq 2 ]; then
        echo "CLEANUP_CHECK_COMMAND_FAILED process-check $image"; FAIL=1
    fi
done

echo "TRANSPORT_MATRIX_FAIL=$FAIL"
exit "$FAIL"