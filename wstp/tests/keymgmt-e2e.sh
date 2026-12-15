#!/usr/bin/env bash
# Key-management E2E: client-side genkey/pubkey export, admin
# registration via CLI, grant separation, revocation, key rotation.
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

# Client-side key generation (alice device 1, alice device 2, bob).
"$BIN" genkey --out alice >/dev/null
"$BIN" genkey --out alice2 >/dev/null
"$BIN" genkey --out bob >/dev/null
"$BIN" genkey --out server >/dev/null
[ "$(stat -c %a alice.pkcs8.der)" = "600" ] || fail "private key must be 0600 at creation"

# Public-key export: PEM + fingerprint verified independently with python.
PUB_OUT="$("$BIN" pubkey --key alice --user alice)"
echo "$PUB_OUT" | grep -q "BEGIN PUBLIC KEY" || fail "PEM export missing"
FP="$(echo "$PUB_OUT" | grep fingerprint-sha256 | awk '{print $2}')"
EXPECTED_FP="$(python3 -c "import hashlib;print(hashlib.sha256(open('alice.spki.der','rb').read()).hexdigest())")"
[ "$FP" = "$EXPECTED_FP" ] || fail "fingerprint mismatch: $FP != $EXPECTED_FP"
echo "$PUB_OUT" | grep -q "302a300506032b6570032100" || fail "spki-hex missing/wrong"
echo "PASS pubkey export + fingerprint"

# Admin registration via CLI (public keys only).
"$BIN" admin-add-user --users users.toml --user alice --key alice \
    --grant socks5-e1 --allow-cidr 127.0.0.0/8 >/dev/null || fail "admin add alice"
"$BIN" admin-add-user --users users.toml --user bob --key bob >/dev/null || fail "admin add bob"
# Duplicate key for another user must be rejected.
if "$BIN" admin-add-user --users users.toml --user mallory --key alice >/dev/null 2>&1; then
    fail "duplicate key across users must be rejected"
fi
echo "PASS admin registration + duplicate rejection"

echo "hello-keymgmt" > hello.txt
python3 -m http.server 18094 --bind 127.0.0.1 >http.log 2>&1 & PIDS+=($!)
"$BIN" serve --listen 127.0.0.1:18085 --transport ws --mode relay \
    --users users.toml --users-reload-sec 2 --key server >serve.log 2>&1 & PIDS+=($!)
"$BIN" socks5 --listen 127.0.0.1:1085 --url http://127.0.0.1:18085 \
    --transport ws --key alice --peer-spki server.spki.der >socks-a.log 2>&1 & PIDS+=($!)
"$BIN" socks5 --listen 127.0.0.1:1086 --url http://127.0.0.1:18085 \
    --transport ws --key bob --peer-spki server.spki.der >socks-b.log 2>&1 & PIDS+=($!)
sleep 2

env -u no_proxy -u NO_PROXY curl -s --max-time 15 --socks5-hostname 127.0.0.1:1085 \
    http://127.0.0.1:18094/hello.txt | grep -q hello-keymgmt || fail "alice fetch"
echo "PASS alice (device1) fetch"
if env -u no_proxy -u NO_PROXY curl -s --max-time 10 --socks5-hostname 127.0.0.1:1086 \
    http://127.0.0.1:18094/hello.txt >/dev/null 2>&1; then
    fail "bob (no grant) fetch unexpectedly succeeded"
fi
echo "PASS bob denied (no grant)"

# Revoke alice device-1 key via admin CLI; reload takes effect.
"$BIN" admin-revoke --users users.toml --user alice --key alice >/dev/null || fail "admin revoke"
sleep 4
if env -u no_proxy -u NO_PROXY curl -s --max-time 10 --socks5-hostname 127.0.0.1:1085 \
    http://127.0.0.1:18094/hello.txt >/dev/null 2>&1; then
    fail "revoked alice device1 fetch unexpectedly succeeded"
fi
echo "PASS revoked device1 denied"

# Rotate: register alice device-2 key; new socks client succeeds, old still fails.
"$BIN" admin-add-user --users users.toml --user alice --key alice2 >/dev/null || fail "admin add alice2"
sleep 3
"$BIN" socks5 --listen 127.0.0.1:1087 --url http://127.0.0.1:18085 \
    --transport ws --key alice2 --peer-spki server.spki.der >socks-a2.log 2>&1 & PIDS+=($!)
sleep 1
env -u no_proxy -u NO_PROXY curl -s --max-time 15 --socks5-hostname 127.0.0.1:1087 \
    http://127.0.0.1:18094/hello.txt | grep -q hello-keymgmt || fail "alice device2 fetch after rotation"
echo "PASS key rotation (device2 works)"

# Disable bob entirely (already no grant; verifies admin-disable path logs/no-ops safely).
"$BIN" admin-disable --users users.toml --user bob >/dev/null || fail "admin disable bob"
"$BIN" admin-list --users users.toml | grep -q "user bob disabled=true" || fail "admin-list bob disabled"

echo "KEYMGMT_E2E_OK"
