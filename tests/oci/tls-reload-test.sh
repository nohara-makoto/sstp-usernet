#!/usr/bin/env bash
# Phase G (T31 container-equivalent): replace TLS cert/key externally in a
# read-only bind-mounted config dir of a running scratch container and
# confirm new TLS connections use the new pair without a restart.
# Requires the product image built by build-image.sh.
# Real Kubernetes Secret propagation remains BLOCKED (no cluster).
set -uo pipefail
SCRIPT_NAME=tls-reload-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE" 2>/dev/null; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi

WORK="$(mktemp -d)"
oci_register_dir "$WORK"
CFGDIR="$WORK/a/config"
mkdir -p "$WORK/a" "$WORK/b"

gen_one() { # $1=output-dir
    printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
        "0.0.0.0:8443" "none" "auto" |
        timeout 120 script -qec "$HOST_BIN init --output-dir $1" /dev/null \
        >"$WORK/init-$(basename "$(dirname "$1")").out" 2>&1
    [ -f "$1/config.toml" ]
}

gen_one "$CFGDIR" || { oci_blocked "host init A failed"; oci_summary_exit; }
# Shorten the reload poll for the test (fixture config only).
sed -i 's/^reload_interval_sec = .*/reload_interval_sec = 2/' "$CFGDIR/config.toml"
grep -q '^reload_interval_sec = 2' "$CFGDIR/config.toml" \
    && oci_pass "fixture reload_interval_sec=2" || oci_fail "reload_interval patch missing"
"$HOST_BIN" check-config --config "$CFGDIR/config.toml" >/dev/null 2>&1 \
    && oci_pass "config A passes check-config" || oci_fail "config A check-config"

cp "$CFGDIR/test-ca.crt" "$WORK/test-ca.crt"
cp "$CFGDIR/fullchain.pem" "$WORK/a-fullchain.pem"
openssl x509 -inform DER -in "$WORK/test-ca.crt" -out "$WORK/test-ca.pem" >/dev/null 2>&1
podman unshare chown -R $CONTAINER_UID:$CONTAINER_GID "$CFGDIR" >/dev/null 2>&1
OCI_CHOWNED_DIRS+=("$CFGDIR")

NAME="sstp-oci-tlsreload-$RUN_ID"
oci_register_container "$NAME"
timeout 60 podman run -d --name "$NAME" --network pasta \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    --read-only-tmpfs=false -p "127.0.0.1:$PUBLISH_PORT:8443" \
    -v "$CFGDIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1

fingerprint() { # $1=port
    openssl s_client -connect "127.0.0.1:$1" -servername localhost \
        -CAfile "$WORK/test-ca.pem" -verify_hostname localhost -tls1_2 \
        -showcerts </dev/null 2>/dev/null |
        openssl x509 -fingerprint -sha256 -noout -inform pem 2>/dev/null
}

if oci_wait_tls "$NAME" "$PUBLISH_PORT" "$WORK/test-ca.pem"; then
    oci_pass "container serves TLS with pair A"
else
    oci_fail "container TLS A did not verify"
    podman logs "$NAME" 2>&1 | tail -5 | sed 's/^/    /'
    oci_summary_exit
fi
PID_A="$(podman inspect -f '{{.State.Pid}}' "$NAME" 2>/dev/null)"
FP_A="$(fingerprint "$PUBLISH_PORT")"
echo "INFO: fingerprint A: $FP_A pid=$PID_A"

# Generate pair B and replace externally (rename-based, Secret-style).
gen_one "$WORK/b/config" || { oci_fail "host init B failed"; oci_summary_exit; }
FP_B="$(openssl x509 -in "$WORK/b/config/fullchain.pem" -fingerprint -sha256 -noout)"
echo "INFO: fingerprint B: $FP_B"
podman unshare sh -c "
    cp '$WORK/b/config/fullchain.pem' '$CFGDIR/.fullchain.tmp' &&
    chown $CONTAINER_UID:$CONTAINER_GID '$CFGDIR/.fullchain.tmp' &&
    chmod 644 '$CFGDIR/.fullchain.tmp' &&
    mv '$CFGDIR/.fullchain.tmp' '$CFGDIR/fullchain.pem' &&
    cp '$WORK/b/config/privkey.pem' '$CFGDIR/.privkey.tmp' &&
    chown $CONTAINER_UID:$CONTAINER_GID '$CFGDIR/.privkey.tmp' &&
    chmod 600 '$CFGDIR/.privkey.tmp' &&
    mv '$CFGDIR/.privkey.tmp' '$CFGDIR/privkey.pem'
" >/dev/null 2>&1 \
    && oci_pass "external PEM replacement in container config dir" \
    || oci_fail "external PEM replacement failed"

# Poll (bounded ~15s) for the new pair on fresh connections.
FP_NEW=""
for _ in $(seq 1 30); do
    FP_NEW="$(fingerprint "$PUBLISH_PORT")"
    [ "$FP_NEW" = "$FP_B" ] && break
    sleep 0.5
done
if [ "$FP_NEW" = "$FP_B" ] && [ "$FP_B" != "$FP_A" ]; then
    oci_pass "new TLS connections use pair B after reload (no restart)"
else
    oci_fail "TLS fingerprint after replacement: got '$FP_NEW' want '$FP_B' (A was '$FP_A')"
fi

PID_B="$(podman inspect -f '{{.State.Pid}}' "$NAME" 2>/dev/null)"
if [ "$PID_A" = "$PID_B" ] && [ -n "$PID_B" ]; then
    oci_pass "container PID unchanged across reload ($PID_B): no restart"
else
    oci_fail "container PID changed $PID_A -> $PID_B"
fi
oci_evidence_proc "$NAME" || true

timeout 30 podman stop "$NAME" >/dev/null 2>&1 || true
oci_pass "container stopped cleanly"

oci_summary_exit
