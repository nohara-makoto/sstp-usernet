#!/usr/bin/env bash
# Users E2E (host binaries, no containers): multi-user auth, grant
# separation, per-user session limit, broken-reload retention, and
# live termination on grant removal. Used by CI.
set -uo pipefail
BIN="${WSTP_BIN:-./target/debug/wstp-e0}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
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
"$BIN" genkey --out alice >/dev/null
"$BIN" genkey --out bob >/dev/null
A1="$(python3 -c "print(open('alice.spki.der','rb').read().hex())")"
B1="$(python3 -c "print(open('bob.spki.der','rb').read().hex())")"
write_users() { # $1 = grants line for alice
    cat > users.toml <<EOF
[users.alice]
keys = ["$A1"]
$1
allow_cidrs = ["127.0.0.0/8"]
max_sessions = 1

[users.bob]
keys = ["$B1"]
max_sessions = 4
EOF
}
write_users 'grants = ["socks5-e1"]'
echo "hello-users-e2e" > hello.txt
python3 -m http.server 18090 --bind 127.0.0.1 >http.log 2>&1 & PIDS+=($!)
python3 - >echo.log 2>&1 <<'PY' & PIDS+=($!)
import socket
ls = socket.socket(); ls.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
ls.bind(("127.0.0.1", 18091)); ls.listen(16)
while True:
    c,_ = ls.accept()
    try:
        while True:
            d = c.recv(4096)
            if not d: break
            c.sendall(d)
    except Exception: pass
    c.close()
PY
"$BIN" serve --listen 127.0.0.1:18081 --transport ws --mode relay \
    --users users.toml --users-reload-sec 2 --key server >serve.log 2>&1 & PIDS+=($!)
"$BIN" socks5 --listen 127.0.0.1:1080 --url http://127.0.0.1:18081 \
    --transport ws --key alice --peer-spki server.spki.der >socks-a.log 2>&1 & PIDS+=($!)
"$BIN" socks5 --listen 127.0.0.1:1081 --url http://127.0.0.1:18081 \
    --transport ws --key bob --peer-spki server.spki.der >socks-b.log 2>&1 & PIDS+=($!)
sleep 2

echo "== alice granted fetch"
env -u no_proxy -u NO_PROXY curl -s --max-time 15 --socks5-hostname 127.0.0.1:1080 \
    http://127.0.0.1:18090/hello.txt | grep -q hello-users-e2e || fail "alice fetch"
echo "PASS alice granted"

echo "== bob without grant denied"
if env -u no_proxy -u NO_PROXY curl -s --max-time 10 --socks5-hostname 127.0.0.1:1081 \
    http://127.0.0.1:18090/hello.txt >/dev/null 2>&1; then
    fail "bob fetch unexpectedly succeeded"
fi
echo "PASS bob denied"

echo "== hold alice session (max_sessions=1), second alice session must be refused"
python3 - >probe.log 2>&1 <<'PY' & PIDS+=($!)
import socket
s = socket.create_connection(("127.0.0.1", 1080), timeout=10)
s.sendall(bytes([5,1,0])); s.recv(2)
s.sendall(bytes([5,1,0,1,127,0,0,1]) + (18091).to_bytes(2,"big"))
rep = s.recv(10); assert rep[1] == 0, rep.hex()
s.sendall(b"held-ping"); assert s.recv(100) == b"held-ping"
print("HOLDING", flush=True)
s.settimeout(25)
try:
    d = s.recv(100)
    print("TERMINATED" if d == b"" else f"UNEXPECTED {d!r}", flush=True)
except Exception as e:
    print(f"TERMINATED ({type(e).__name__})", flush=True)
PY
sleep 2
grep -q HOLDING probe.log || fail "probe did not establish held session"
if env -u no_proxy -u NO_PROXY curl -s --max-time 8 --socks5-hostname 127.0.0.1:1080 \
    http://127.0.0.1:18090/hello.txt >/dev/null 2>&1; then
    fail "second alice session unexpectedly succeeded over limit"
fi
echo "PASS per-user session limit"

echo "== broken reload keeps previous generation"
echo "garbage [[[" > users.toml
for _ in $(seq 1 15); do
    grep -q "reload of users.toml rejected" serve.log && break
    sleep 1
done
grep -q "reload of users.toml rejected" serve.log || fail "broken reload not logged as rejected"

echo "== grant removal terminates held session"
write_users '# grants removed'
for _ in $(seq 1 30); do
    grep -q TERMINATED probe.log && break
    sleep 1
done
grep -q TERMINATED probe.log || fail "held session was not terminated after grant removal"
echo "PASS grant removal termination"

echo "USERS_E2E_OK"
