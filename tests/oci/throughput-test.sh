#!/usr/bin/env bash
# Phase H: TCP throughput comparison through the containerized product.
# Topology mirrors integration-test.sh: product + controlled echo server
# in one named network, product port published to the host. Runs the
# release-mode piggyback measurement (tests/phase7_measure.rs) externally.
# Note: from a pasta/slirp4netns guest, dialing the host's LAN IP is not
# routed (verified separately), so the echo peer is co-located instead of
# on the host; --network pasta/slirp4netns only affects the published-port
# path to the host client, not product->echo.
# Requires build-image.sh first. Lightweight (4 MiB) to run beside other
# host services.
set -uo pipefail
SCRIPT_NAME=throughput-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE"; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi
if ! podman image exists "$PYTHON_IMAGE"; then
    oci_ensure_image "$PYTHON_IMAGE" || oci_summary_exit
fi

NET_NAME="sstp-oci-thru-net-$RUN_ID"
oci_register_network "$NET_NAME"
timeout 60 podman network create "$NET_NAME" >/dev/null 2>&1 \
    || { oci_blocked "cannot create named network"; oci_summary_exit; }

ECHO_NAME="sstp-oci-thru-echo-$RUN_ID"
oci_register_container "$ECHO_NAME"
timeout 60 podman run -d --name "$ECHO_NAME" --network "$NET_NAME" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
    "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1
ECHO_IP="$(podman inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$ECHO_NAME" 2>/dev/null)"
if [ -z "$ECHO_IP" ]; then
    oci_blocked "echo container has no network IP"
    oci_summary_exit
fi
echo "INFO: echo_ip=$ECHO_IP network=$NET_NAME"

WORK="$(mktemp -d)"
oci_register_dir "$WORK"
if ! gen_config "$WORK/cfg" "$ECHO_IP/32" "disabled" "0.0.0.0:8443"; then
    oci_summary_exit
fi

NAME="sstp-oci-thru-$RUN_ID"
oci_register_container "$NAME"
timeout 60 podman run -d --name "$NAME" --network "$NET_NAME" \
    --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
    -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
    -v "$GEN_CONFIG_DIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1

if oci_wait_tls "$NAME" "$PUBLISH_PORT" "$GEN_CA_PEM"; then
    oci_pass "container TLS verifies"
else
    oci_fail "container TLS did not verify"
    podman logs "$NAME" 2>&1 | tail -5 | sed 's/^/    /'
    oci_summary_exit
fi
oci_evidence_proc "$NAME" || true

OUT="$WORK/measure.out"
if SSTP_MEASURE_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_MEASURE_CA="$GEN_CA_CRT" \
    SSTP_MEASURE_CERT="$GEN_LEAF_PEM" SSTP_MEASURE_ECHO_IP="$ECHO_IP" \
    SSTP_MEASURE_ECHO_PORT=9999 \
    timeout 600 cargo test --locked --release --manifest-path "$REPO_ROOT/Cargo.toml" \
    --test phase7_measure measure_tcp_bulk_piggyback -- --ignored --exact --nocapture \
    >"$OUT" 2>&1; then
    grep -E '^MEASURE_TCP_PIGGYBACK' "$OUT" | sed 's/^/INFO: /'
    if grep -q '^MEASURE_TCP_PIGGYBACK' "$OUT"; then
        oci_pass "throughput measurement via container completed"
    else
        oci_fail "measurement exited 0 but printed no MEASURE line"
        tail -15 "$OUT" | sed 's/^/    /'
    fi
else
    oci_fail "throughput measurement via container failed"
    grep -E 'MEASURE|panicked' "$OUT" | head -5 | sed 's/^/    /'
    podman logs "$NAME" 2>&1 | tail -5 | sed 's/^/    /'
fi

timeout 30 podman stop "$NAME" >/dev/null 2>&1 || true
oci_summary_exit
