#!/usr/bin/env bash
# Phase E: SSTP regression inside rootless OCI.
# The product server runs in the scratch container on a named private
# network with a controlled echo/DNS server; the client side is the *same*
# scripted Rust harness as the native suite (tests/oci_client.rs reusing
# tests/common), pointed at the published port. No container-specific data
# path is added to the product. sstpc+pppd need TUN/CAP_NET_ADMIN and are
# therefore not used here (see docs/oci-test-results.md: NOT RUN/BLOCKED).
set -uo pipefail
SCRIPT_NAME=integration-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE" 2>/dev/null; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi
oci_ensure_image "$PYTHON_IMAGE" || true

echo "== topology: named network (product + controlled echo) =="
NET_NAME="sstp-oci-net-$RUN_ID"; oci_register_network "$NET_NAME"
ECHO_NAME="sstp-oci-echo-$RUN_ID"; oci_register_container "$ECHO_NAME"
SERVE_NAME="sstp-oci-serve-$RUN_ID"; oci_register_container "$SERVE_NAME"
if ! timeout 60 podman network create "$NET_NAME" >/dev/null 2>&1; then
    oci_blocked "cannot create named network"
    oci_summary_exit
fi
timeout 60 podman run -d --name "$ECHO_NAME" --network "$NET_NAME" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
    -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
    "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1
sleep 2
ECHO_IP="$(podman inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$ECHO_NAME" 2>/dev/null)"
if [ -z "$ECHO_IP" ]; then
    oci_blocked "echo container has no network IP"
    oci_summary_exit
fi
echo "INFO: echo_ip=$ECHO_IP network=$NET_NAME"

WORK="$(mktemp -d)"; oci_register_dir "$WORK"
if ! gen_config "$WORK/cfg" "$ECHO_IP/32" auto 0.0.0.0:8443; then
    oci_summary_exit
fi

timeout 60 podman run -d --name "$SERVE_NAME" --network "$NET_NAME" \
    --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
    -e RUST_LOG=info \
    -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
    -v "$GEN_CONFIG_DIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1
oci_evidence_proc "$SERVE_NAME" || true
if oci_wait_tls "$SERVE_NAME" "$PUBLISH_PORT" "$GEN_CA_PEM"; then
    oci_pass "serve: TLS verifies against published port"
else
    oci_fail "serve: TLS endpoint did not verify"
    timeout 30 podman logs "$SERVE_NAME" 2>&1 | tail -15 | sed 's/^/    /'
    oci_summary_exit
fi

echo "== SSTP scenarios (tests/oci_client.rs, same harness as native) =="
oci_client_run basic
oci_client_run auth-fail
oci_client_run two-client
oci_client_run external SSTP_OCI_EXT_IP="$ECHO_IP" SSTP_OCI_EXT_TCP_PORT=9999 \
    SSTP_OCI_EXT_UDP_PORT=9999 SSTP_OCI_DNS_IP="$ECHO_IP"
oci_client_run external-denied

echo "== teardown =="
timeout 30 podman logs "$SERVE_NAME" 2>&1 | grep -E "external ICMP|ERROR" | head -5 | sed 's/^/INFO: server: /' || true
if timeout 60 podman stop -t 10 "$SERVE_NAME" >/dev/null 2>&1; then
    oci_pass "serve container stops gracefully with finished sessions"
else
    oci_fail "serve container stop failed"
fi
timeout 30 podman rm -f "$SERVE_NAME" "$ECHO_NAME" >/dev/null 2>&1 || true
timeout 30 podman network rm "$NET_NAME" >/dev/null 2>&1 || true

oci_summary_exit
