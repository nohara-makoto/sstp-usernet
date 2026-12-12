#!/usr/bin/env bash
# Phase A: re-confirm the rootless OCI host environment with evidence.
# External-network probes here are initial confirmation only; the standing
# regression rig (network-test.sh named-network part) is self-contained.
set -uo pipefail
SCRIPT_NAME=preflight
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

echo "== host =="
uname -a || true
id || true
nproc || true
free -h || true
df -h "$REPO_ROOT" | tail -1 || true
echo "host ping_group_range: $(cat /proc/sys/net/ipv4/ping_group_range 2>/dev/null || echo unknown)"

if ! oci_require_podman; then oci_summary_exit; fi
oci_pass "podman present: $(podman --version 2>/dev/null)"

ROOTLESS="$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null || echo unknown)"
if [ "$ROOTLESS" = "true" ]; then oci_pass "podman rootless=true"; else oci_blocked "podman rootless=$ROOTLESS (expected true)"; fi
oci_info "runtime: $(podman info --format '{{.Host.OCIRuntime.Name}} {{.Host.OCIRuntime.Version}}' 2>/dev/null | head -1 | tr '\n' ' ')"
oci_info "network backend: $(podman info --format '{{.Host.NetworkBackend}}' 2>/dev/null)"
oci_info "storage: $(podman info --format '{{.Store.GraphDriverName}}' 2>/dev/null)"
oci_info "podman unshare id: $(podman unshare id 2>/dev/null)"
podman unshare cat /proc/self/uid_map 2>/dev/null | sed 's/^/INFO: uid_map /'

# Host Ping Socket generation (distinct from an actual Echo Reply).
if python3 -c 'import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM, socket.IPPROTO_ICMP).close()' 2>/dev/null; then
    oci_pass "host: non-privileged Ping Socket generation succeeds"
else
    oci_blocked "host: Ping Socket generation denied (ping_group_range=$(cat /proc/sys/net/ipv4/ping_group_range 2>/dev/null))"
fi

if oci_ensure_image "$ALPINE_IMAGE"; then
    oci_pass "alpine test image available digest=$(oci_image_digest "$ALPINE_IMAGE")"
fi

# --- Alpine probes per network backend -------------------------------------
# $1=backend $2=sysctl-range-or-empty
alpine_probe() {
    local net="$1" range="$2" out rc
    local args=(--cap-drop=ALL --security-opt=no-new-privileges --read-only
        --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID)
    [ -n "$range" ] && args+=(--sysctl "net.ipv4.ping_group_range=$range")
    out="$(timeout 60 podman run --rm --network="$net" "${args[@]}" "$ALPINE_IMAGE" sh -c '
        id
        grep -E "CapEff|CapBnd|NoNewPrivs" /proc/self/status
        echo "ping_group_range=$(cat /proc/sys/net/ipv4/ping_group_range)"
        touch /rootfs-write-test 2>/dev/null && echo ROOTFS_WRITABLE || echo ROOTFS_READONLY
        ping -c1 -W3 1.1.1.1 2>&1 | head -4
    ' 2>&1)"
    rc=$?
    echo "$out" | sed "s/^/INFO: [$net range=${range:-default}] /"
    return $rc
}

for net in pasta slirp4netns; do
    echo "== alpine via --network $net =="
    if alpine_probe "$net" ""; then
        oci_pass "alpine/$net: runs non-root, caps dropped (see evidence above)"
    else
        oci_blocked "alpine/$net: probe run failed"
        continue
    fi
    # ICMP allowed (per-container netns sysctl only).
    out_allow="$(alpine_probe "$net" "$CONTAINER_UID $CONTAINER_GID" 2>&1)"
    echo "$out_allow" | sed 's/^/INFO: /'
    if echo "$out_allow" | grep -q "64 bytes from 1.1.1.1"; then
        oci_pass "alpine/$net ICMP allow: Ping Socket + real Echo Reply"
    elif echo "$out_allow" | grep -q "permission denied"; then
        oci_fail "alpine/$net ICMP allow: ping permission denied despite range (unexpected)"
    else
        oci_blocked "alpine/$net ICMP allow: no Echo Reply (external ICMP unreachable?)"
    fi
    # ICMP denied (range that excludes uid 65532).
    out_deny="$(alpine_probe "$net" "1 0" 2>&1)"
    echo "$out_deny" | sed 's/^/INFO: /'
    if echo "$out_deny" | grep -q "ping_group_range=$CONTAINER_UID $CONTAINER_GID"; then
        oci_fail "alpine/$net ICMP deny: readback still allows $CONTAINER_UID"
    elif echo "$out_deny" | grep -q "permission denied"; then
        oci_pass "alpine/$net ICMP deny: Ping Socket denied as configured"
    else
        oci_blocked "alpine/$net ICMP deny: inconclusive probe output"
    fi
    # TCP + DNS (external confirmation only).
    out_net="$(timeout 60 podman run --rm --network="$net" --cap-drop=ALL \
        --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
        --user $CONTAINER_UID:$CONTAINER_GID "$ALPINE_IMAGE" sh -c '
        wget -qO- --timeout=10 https://example.com 2>/dev/null | head -c 40; echo
        nslookup example.com 2>/dev/null | grep -m1 Address || true
    ' 2>&1)"
    echo "$out_net" | sed "s|^|INFO: [$net tcp+dns] |"
    if echo "$out_net" | grep -q "doctype"; then
        oci_pass "alpine/$net TCP: HTTPS fetch succeeds"
    else
        oci_blocked "alpine/$net TCP: HTTPS fetch failed (external network?)"
    fi
    if echo "$out_net" | grep -qE 'Address:[[:space:]]*[0-9]'; then
        oci_pass "alpine/$net DNS(UDP): resolution succeeds"
    else
        oci_blocked "alpine/$net DNS(UDP): resolution failed"
    fi
done

# --- Published TCP port (host -> container) via pasta ------------------------
echo "== published port via pasta =="
oci_ensure_image "$PYTHON_IMAGE" || true
PUBNAME="sstp-oci-pub-$RUN_ID"
oci_register_container "$PUBNAME"
timeout 60 podman run -d --name "$PUBNAME" --network pasta \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
    -p "127.0.0.1:$PUBLISH_PORT:8080" \
    -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
    "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1 || true
ok=""
for _ in $(seq 1 20); do
    if python3 - "$PUBLISH_PORT" <<'PY' 2>/dev/null
import socket, sys
s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=2)
s.sendall(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
data = s.recv(4096).decode("utf-8", "replace")
sys.exit(0 if "sstp-oci-http-ok" in data else 1)
PY
    then ok=1; break; fi
    sleep 0.5
done
if [ -n "$ok" ]; then
    oci_pass "pasta: published TCP port serves HTTP to host client"
else
    oci_blocked "pasta: published port not reachable from host"
fi
timeout 30 podman rm -f "$PUBNAME" >/dev/null 2>&1 || true

oci_summary_exit
