#!/usr/bin/env bash
# Phase I (T43/PAP): PAP+Argon2id E2E against the product in a scratch
# container (nonroot, read-only, cap-drop ALL, no host network, no TUN).
# Topology mirrors integration-test.sh: named network with the product
# and a controlled echo container; product port published to the host.
# The client is tests/pap_auth.rs::pap_external_env (env-gated).
set -uo pipefail
SCRIPT_NAME=pap-test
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

NET_NAME="sstp-oci-pap-net-$RUN_ID"
oci_register_network "$NET_NAME"
timeout 60 podman network create "$NET_NAME" >/dev/null 2>&1 \
    || { oci_blocked "cannot create named network"; oci_summary_exit; }

ECHO_NAME="sstp-oci-pap-echo-$RUN_ID"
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
CFGDIR="$WORK/config"
mkdir -p "$WORK"
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "0.0.0.0:8443" "$ECHO_IP/32" "disabled" |
    timeout 120 script -qec "$HOST_BIN init --auth-mode pap_argon2id --output-dir $CFGDIR" /dev/null \
    >"$WORK/init.out" 2>&1
if [ ! -f "$CFGDIR/config.toml" ]; then
    oci_blocked "host init (pap_argon2id) failed (see init.out)"
    oci_summary_exit
fi
grep -q 'mode = "pap_argon2id"' "$CFGDIR/config.toml" \
    && oci_pass "generated config selects pap_argon2id" \
    || oci_fail "generated config missing pap_argon2id mode"
"$HOST_BIN" check-config --config "$CFGDIR/config.toml" >/dev/null 2>&1 \
    && oci_pass "generated PAP config passes check-config" || oci_fail "check-config PAP"
cp "$CFGDIR/test-ca.crt" "$WORK/test-ca.crt"
cp "$CFGDIR/fullchain.pem" "$WORK/fullchain.pem"
openssl x509 -inform DER -in "$WORK/test-ca.crt" -out "$WORK/test-ca.pem" >/dev/null 2>&1
podman unshare chown -R $CONTAINER_UID:$CONTAINER_GID "$CFGDIR" >/dev/null 2>&1
OCI_CHOWNED_DIRS+=("$CFGDIR")

NAME="sstp-oci-pap-$RUN_ID"
oci_register_container "$NAME"
timeout 60 podman run -d --name "$NAME" --network "$NET_NAME" \
    --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
    -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
    -v "$CFGDIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1

if oci_wait_tls "$NAME" "$PUBLISH_PORT" "$WORK/test-ca.pem"; then
    oci_pass "PAP container TLS verifies"
else
    oci_fail "PAP container TLS did not verify"
    podman logs "$NAME" 2>&1 | tail -5 | sed 's/^/    /'
    oci_summary_exit
fi
oci_evidence_proc "$NAME" || true

OUT="$WORK/pap-ext.out"
export PATH="$HOME/.cargo/bin:$PATH"
if SSTP_PAP_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_PAP_CA="$WORK/test-ca.crt" \
    SSTP_PAP_CERT="$WORK/fullchain.pem" SSTP_PAP_EXT_IP="$ECHO_IP" SSTP_PAP_EXT_PORT=9999 \
    timeout 300 cargo test --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
    --test pap_auth pap_external_env -- --exact --nocapture >"$OUT" 2>&1; then
    grep -E 'PAP_EXTERNAL' "$OUT" | sed 's/^/INFO: /'
    if grep -q 'PAP_EXTERNAL PASS' "$OUT"; then
        oci_pass "PAP E2E in container (auth+CB+IPCP+internal ping+external UDP)"
    else
        oci_fail "pap_external exited 0 but printed no PASS"
        tail -15 "$OUT" | sed 's/^/    /'
    fi
else
    oci_fail "pap_external E2E failed"
    grep -E 'PAP_EXTERNAL|panicked|assertion' "$OUT" | head -8 | sed 's/^/    /'
    podman logs "$NAME" 2>&1 | tail -8 | sed 's/^/    /'
fi

timeout 30 podman stop "$NAME" >/dev/null 2>&1 || true
oci_summary_exit
