#!/usr/bin/env bash
# Phase D: independent communication test rig.
# (1) Named private bridge network: product-independent echo server +
#     client containers (deterministic, no internet).
# (2) Explicit pasta / slirp4netns backends: external confirmation and
#     host published-port reachability. These two are labelled separately
#     in the output; (1) never depends on the internet.
set -uo pipefail
SCRIPT_NAME=network-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
oci_ensure_image "$ALPINE_IMAGE" || true
oci_ensure_image "$PYTHON_IMAGE" || true

echo "== (1) named network: echo server + independent client =="
NET_NAME="sstp-oci-net-$RUN_ID"; oci_register_network "$NET_NAME"
ECHO_NAME="sstp-oci-echo-$RUN_ID"; oci_register_container "$ECHO_NAME"
if timeout 60 podman network create "$NET_NAME" >/dev/null 2>&1; then
    timeout 60 podman run -d --name "$ECHO_NAME" --network "$NET_NAME" \
        --dns-option ndots:0 --cap-drop=ALL --security-opt=no-new-privileges \
        --read-only --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
        -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
        "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1
    sleep 2
    ECHO_IP="$(podman inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$ECHO_NAME" 2>/dev/null)"
    echo "INFO: echo container $ECHO_NAME ip=$ECHO_IP network=$NET_NAME"
    CLIENT_OUT="$(timeout 180 podman run --rm --network "$NET_NAME" \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
        -v "$OCI_DIR/net_client.py:/net_client.py:ro" \
        "$PYTHON_IMAGE" python3 -B /net_client.py "$ECHO_IP" 2>&1)"
    CLIENT_RC=$?
    echo "$CLIENT_OUT" | sed 's/^/INFO: client: /'
    for c in tcp-echo+half-close tcp-refused tcp-simultaneous-x5 udp-echo \
        udp-no-response-timeout http dns-controlled; do
        if echo "$CLIENT_OUT" | grep -q "^PASS: $c"; then
            oci_pass "named-net/$c"
        else
            oci_fail "named-net/$c"
        fi
    done
    [ "$CLIENT_RC" = 0 ] || oci_fail "named-net client exit code $CLIENT_RC"

    # ICMP across the named bridge: with/without the per-netns range.
    for range in "$CONTAINER_UID $CONTAINER_GID" "1 0"; do
        OUT="$(timeout 60 podman run --rm --network "$NET_NAME" \
            --sysctl "net.ipv4.ping_group_range=$range" \
            --cap-drop=ALL --security-opt=no-new-privileges --read-only \
            --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
            "$ALPINE_IMAGE" ping -c1 -W3 "$ECHO_IP" 2>&1)"
        echo "$OUT" | head -3 | sed "s/^/INFO: [named ping range=$range] /"
        if [ "$range" = "$CONTAINER_UID $CONTAINER_GID" ]; then
            if echo "$OUT" | grep -q "64 bytes from $ECHO_IP"; then
                oci_pass "named-net ICMP allow range: Echo Reply across bridge"
            else
                oci_blocked "named-net ICMP allow range: no reply (bridge ICMP?)"
            fi
        else
            if echo "$OUT" | grep -q "permission denied"; then
                oci_pass "named-net ICMP deny range: Ping Socket denied"
            else
                oci_blocked "named-net ICMP deny range: inconclusive"
            fi
        fi
    done
    timeout 30 podman rm -f "$ECHO_NAME" >/dev/null 2>&1 || true
    timeout 30 podman network rm "$NET_NAME" >/dev/null 2>&1 || true
else
    oci_blocked "cannot create named test network"
fi

echo "== (2) explicit backends: pasta / slirp4netns (external confirmation) =="
for net in pasta slirp4netns; do
    OUT="$(timeout 90 podman run --rm --network="$net" \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
        "$ALPINE_IMAGE" sh -c '
        wget -qO- --timeout=10 https://example.com 2>/dev/null | head -c 20; echo
        nslookup example.com 2>/dev/null | grep -m1 "Address:" || true
    ' 2>&1)"
    if echo "$OUT" | grep -q doctype; then
        oci_pass "backend/$net TCP HTTPS (external)"
    else
        oci_blocked "backend/$net TCP HTTPS (external unreachable?)"
    fi
    if echo "$OUT" | grep -qE 'Address:[[:space:]]*[0-9]'; then
        oci_pass "backend/$net DNS UDP (external resolver)"
    else
        oci_blocked "backend/$net DNS UDP (external resolver unreachable?)"
    fi

    # Published port: echo HTTP container on this backend, host client.
    PUB_NAME="sstp-oci-pub-$RUN_ID"; oci_register_container "$PUB_NAME"
    timeout 60 podman run -d --name "$PUB_NAME" --network="$net" \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
        -p "127.0.0.1:$PUBLISH_PORT:8080" \
        -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
        "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1
    ok=""
    for _ in $(seq 1 20); do
        if python3 - "$PUBLISH_PORT" <<'PY' 2>/dev/null
import socket, sys
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=2)
s.sendall(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
sys.exit(0 if b"sstp-oci-http-ok" in s.recv(4096) else 1)
PY
        then ok=1; break; fi
        sleep 0.5
    done
    if [ -n "$ok" ]; then
        oci_pass "backend/$net published TCP port reachable from host"
    else
        oci_blocked "backend/$net published port unreachable"
    fi
    timeout 30 podman rm -f "$PUB_NAME" >/dev/null 2>&1 || true
done

oci_summary_exit
