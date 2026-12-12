#!/usr/bin/env bash
# Phase C: product-image basic behaviour in rootless OCI.
# Covers --version/--help, in-container PoC self-tests, check-config,
# hash-password (PTY), init (writable volume only) and serve+TLS.
set -uo pipefail
SCRIPT_NAME=smoke-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE" 2>/dev/null; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi

run_prod() { # run_prod [podman-run opts...] -- [product args...]
    local pre=()
    while [ "${1:-}" != "--" ]; do pre+=("$1"); shift; done
    shift
    timeout 180 podman run --rm --user $CONTAINER_UID:$CONTAINER_GID \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false "${pre[@]}" "$PRODUCT_IMAGE" "$@"
}

echo "== --version / --help =="
OUT="$(run_prod -- --version 2>&1)"; RC=$?
echo "$OUT" | sed 's/^/INFO: /'
[ "$RC" = 0 ] && echo "$OUT" | grep -q "sstp-usernet" && oci_pass "--version" || oci_fail "--version rc=$RC"
OUT="$(run_prod -- --help 2>&1)"; RC=$?
if [ "$RC" = 0 ] && echo "$OUT" | grep -q "hash-password"; then
    oci_pass "--help lists commands"
else
    oci_fail "--help rc=$RC"
fi

echo "== in-container PoC self-tests =="
for cmd in phase0-selftest phase1-poc; do
    OUT="$(run_prod -- "$cmd" 2>&1)"; RC=$?
    echo "$OUT" | tail -3 | sed 's/^/INFO: /'
    if [ "$RC" = 0 ] && echo "$OUT" | grep -q "PASS"; then
        oci_pass "$cmd in container"
    else
        oci_fail "$cmd rc=$RC"
    fi
done

echo "== generated config: host + container check-config =="
WORK="$(mktemp -d)"; oci_register_dir "$WORK"
if gen_config "$WORK/cfg" none auto 0.0.0.0:8443; then
    OUT="$(run_prod -v "$GEN_CONFIG_DIR:/config:ro" -- check-config --config /config/config.toml 2>&1)"; RC=$?
    echo "$OUT" | sed 's/^/INFO: /'
    if [ "$RC" = 0 ]; then oci_pass "check-config inside container"; else oci_fail "check-config in container rc=$RC"; fi
else
    oci_blocked "config generation (host init PTY)"
fi

echo "== hash-password inside container (PTY via script) =="
HASH_OUT="$(printf 'bobPass\nbobPass\n' | timeout 120 script -qec \
    "podman run --rm -it --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
     --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
     $PRODUCT_IMAGE hash-password --user bob" /dev/null 2>/dev/null | tr -d '\r')"
if echo "$HASH_OUT" | grep -q '^\[users\.bob\]' && echo "$HASH_OUT" | grep -qE 'nt_hash = "[0-9a-f]{32}"'; then
    EXPECTED="$("$HOST_BIN" hash-password --user __probe__ </dev/null 2>/dev/null || true)"
    oci_pass "hash-password in container emits TOML fragment"
else
    oci_fail "hash-password in container: no valid TOML fragment"
    echo "$HASH_OUT" | sed 's/^/    /' | head -10
fi
# Mismatched confirmation must fail and emit no fragment.
HASH_OUT2="$(printf 'bobPass\notherPass\n' | timeout 120 script -qec \
    "podman run --rm -it --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
     --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
     $PRODUCT_IMAGE hash-password --user bob" /dev/null 2>/dev/null | tr -d '\r')"
if echo "$HASH_OUT2" | grep -q 'nt_hash'; then
    oci_fail "hash-password mismatch leaked a fragment"
else
    oci_pass "hash-password mismatch fails without a fragment"
fi

echo "== init inside container (writable test volume only) =="
INIT_PARENT="$(mktemp -d)"; oci_register_dir "$INIT_PARENT"
mkdir -p "$INIT_PARENT/out"
podman unshare chown $CONTAINER_UID:$CONTAINER_GID "$INIT_PARENT/out" >/dev/null 2>&1
OCI_CHOWNED_DIRS+=("$INIT_PARENT/out")
printf '0.0.0.0:8443\n\n\n\n\n\n\ncarol\nclientPass\nclientPass\nyes\n' |
    timeout 180 script -qec \
    "podman run --rm -it --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
     --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
     -v $INIT_PARENT/out:/output $PRODUCT_IMAGE init --output-dir /output/config" \
    /dev/null >"$INIT_PARENT/init.out" 2>&1
GEN_IN_CONTAINER="$INIT_PARENT/out/config"
if podman unshare test -f "$GEN_IN_CONTAINER/config.toml" 2>/dev/null &&
    podman unshare test -f "$GEN_IN_CONTAINER/privkey.pem" 2>/dev/null; then
    oci_pass "init in container generated config tree"
    MODES="$(podman unshare stat -c '%a %n' "$GEN_IN_CONTAINER" \
        "$GEN_IN_CONTAINER/privkey.pem" "$GEN_IN_CONTAINER/users.toml" 2>/dev/null)"
    echo "$MODES" | sed 's/^/INFO: mode /'
    if echo "$MODES" | grep -q '^700 ' && [ "$(echo "$MODES" | grep -c '^600 ')" = 2 ]; then
        oci_pass "init in container: dir 0700, secrets 0600 (created, not chmod-widened)"
    else
        oci_fail "init in container: unexpected modes"
    fi
    OUT="$(run_prod -v "$GEN_IN_CONTAINER:/config:ro" -- check-config --config /config/config.toml 2>&1)"; RC=$?
    if [ "$RC" = 0 ]; then oci_pass "container-init config passes check-config in container"; else oci_fail "container-init check-config rc=$RC"; fi
else
    oci_blocked "init in container did not generate files"
fi

echo "== serve + TLS (default pasta network, no container sysctl) =="
if [ -f "$GEN_CA_PEM" ]; then
    SERVE_NAME="sstp-oci-serve-$RUN_ID"; oci_register_container "$SERVE_NAME"
    timeout 60 podman run -d --name "$SERVE_NAME" --user $CONTAINER_UID:$CONTAINER_GID \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
        -v "$GEN_CONFIG_DIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1
    oci_evidence_proc "$SERVE_NAME" || true
    INSPECT_RO="$(podman inspect -f '{{.HostConfig.ReadonlyRootfs}}' "$SERVE_NAME" 2>/dev/null)"
    oci_info "inspect ReadonlyRootfs=$INSPECT_RO"
    if oci_wait_tls "$SERVE_NAME" "$PUBLISH_PORT" "$GEN_CA_PEM"; then
        oci_pass "serve: real TLS handshake verifies (test CA, SNI localhost)"
    else
        oci_fail "serve: TLS endpoint did not verify"
        timeout 30 podman logs "$SERVE_NAME" 2>&1 | tail -10 | sed 's/^/    /'
    fi
    LOGLINE="$(timeout 30 podman logs "$SERVE_NAME" 2>&1 | grep -oE 'external ICMP Echo [a-z]+' | head -1)"
    oci_info "serve log (ICMP): ${LOGLINE:-<none at default log level>}"
    if timeout 60 podman stop -t 10 "$SERVE_NAME" >/dev/null 2>&1; then
        oci_pass "serve: graceful stop"
    else
        oci_fail "serve: podman stop failed"
    fi
    timeout 30 podman rm -f "$SERVE_NAME" >/dev/null 2>&1 || true
    if podman container exists "$SERVE_NAME" 2>/dev/null; then
        oci_fail "serve: container still exists after rm"
    else
        oci_pass "serve: container removed (resources reclaimed)"
    fi
fi

oci_summary_exit
