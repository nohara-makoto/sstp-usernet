#!/usr/bin/env bash
# Phase F: non-privileged ICMP Echo matrix in rootless OCI.
#
#   OCI-ICMP-01 pasta        deny     OCI-ICMP-03 slirp4netns deny
#   OCI-ICMP-02 pasta        allow    OCI-ICMP-04 slirp4netns allow
#
# x icmp_echo modes auto/enabled/disabled (12 combinations).
# Socket *generation* and a real Echo *Reply* are distinguished: an Alpine
# probe in the identical netns+sysctl configuration calibrates whether a
# reply is obtainable at all; if Alpine cannot get one, a missing product
# reply is BLOCKED, not FAIL. If Alpine succeeds, the product must too.
# External target 1.1.1.1 is used for the reply cases (documented
# external dependency); the no-pseudo-reply cases are deterministic.
set -uo pipefail
SCRIPT_NAME=icmp-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE" 2>/dev/null; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi
oci_ensure_image "$ALPINE_IMAGE" || true

TARGET="${OCI_ICMP_TARGET:-1.1.1.1}"
echo "INFO: host ping_group_range=$(cat /proc/sys/net/ipv4/ping_group_range 2>/dev/null) (temporary host setting; this rig never changes it)"
echo "INFO: external ICMP target=$TARGET"

WORK="$(mktemp -d)"; oci_register_dir "$WORK"
declare -A CFG_DIR=() CFG_CA=() CFG_LEAF=()
for mode in auto enabled disabled; do
    if gen_config "$WORK/cfg-$mode" none "$mode" 0.0.0.0:8443; then
        CFG_DIR[$mode]="$GEN_CONFIG_DIR"; CFG_CA[$mode]="$GEN_CA_CRT"; CFG_LEAF[$mode]="$GEN_LEAF_PEM"
    fi
done
if [ "${#CFG_DIR[@]}" -lt 3 ]; then
    oci_blocked "could not generate all mode configs"
    oci_summary_exit
fi

# Alpine calibration probe: $1=net $2=range -> echoes socket|reply|none
alpine_calibrate() {
    local net="$1" range="$2" out
    out="$(timeout 60 podman run --rm --network="$net" \
        --sysctl "net.ipv4.ping_group_range=$range" \
        --cap-drop=ALL --security-opt=no-new-privileges --read-only \
        --read-only-tmpfs=false --user $CONTAINER_UID:$CONTAINER_GID \
        "$ALPINE_IMAGE" ping -c1 -W3 "$TARGET" 2>&1)"
    if echo "$out" | grep -q "64 bytes from $TARGET"; then echo reply
    elif echo "$out" | grep -q "permission denied"; then echo denied
    else echo none; fi
}

run_case() { # $1=id $2=net $3=range $4=mode $5=expect_start(ok|fail) $6=expect_echo(reply|none)
    local id="$1" net="$2" range="$3" mode="$4" expect_start="$5" expect_echo="$6"
    local name="sstp-oci-icmp-$RUN_ID"
    oci_register_container "$name"
    GEN_CA_CRT="${CFG_CA[$mode]}"; GEN_LEAF_PEM="${CFG_LEAF[$mode]}"
    timeout 60 podman run -d --name "$name" --network="$net" \
        --sysctl "net.ipv4.ping_group_range=$range" \
        --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
        --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
        -e RUST_LOG=info \
        -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
        -v "${CFG_DIR[$mode]}:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1
    sleep 1
    local running="false"
    [ "$(podman inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" = "true" ] && running="true"
    local logs; logs="$(timeout 30 podman logs "$name" 2>&1)"
    local icmp_line
    icmp_line="$(echo "$logs" | grep -oE 'external ICMP Echo [a-z]+|icmp_echo=enabled but Ping Socket unavailable' | head -1)"
    echo "INFO: [$id net=$net range='$range' mode=$mode] running=$running log='${icmp_line:-<none>}'"

    if [ "$expect_start" = "fail" ]; then
        if [ "$running" != "true" ] && echo "$logs" | grep -q "Ping Socket unavailable"; then
            oci_pass "$id mode=$mode: startup fails clearly without Ping Socket"
        else
            oci_fail "$id mode=$mode: expected startup failure (running=$running)"
        fi
        timeout 30 podman rm -f "$name" >/dev/null 2>&1 || true
        return
    fi

    if [ "$running" != "true" ]; then
        oci_fail "$id mode=$mode: server exited unexpectedly"
        echo "$logs" | tail -10 | sed 's/^/    /'
        timeout 30 podman rm -f "$name" >/dev/null 2>&1 || true
        return
    fi

    # Log expectation (info level enabled). disabled intentionally has no
    # probe/log line in the product; that is recorded, not guessed.
    case "$mode" in
        auto)
            if [ "$expect_echo" = "reply" ]; then
                echo "$logs" | grep -q "external ICMP Echo enabled" \
                    && oci_pass "$id mode=$mode: log says ICMP enabled" \
                    || oci_fail "$id mode=$mode: expected 'ICMP enabled' log line"
            else
                echo "$logs" | grep -q "external ICMP Echo disabled" \
                    && oci_pass "$id mode=$mode: log says ICMP disabled (degraded)" \
                    || oci_info "$id mode=$mode: no disabled log line (level?)"
            fi
            ;;
        # Product design (serve::resolve_icmp_echo): only `auto` logs its
        # probe outcome. `enabled` success and `disabled` emit no line;
        # socket availability is proven by startup + the echo result below.
        enabled) oci_info "$id mode=$mode: no probe log line on enabled success (by design)" ;;
        disabled) oci_info "$id mode=$mode: product emits no probe log for disabled (by design)" ;;
    esac

    if oci_wait_tls "$name" "$PUBLISH_PORT" "${CFG_CA[$mode]/test-ca.crt/test-ca.pem}"; then
        :
    else
        # GEN_CA_PEM was set by gen_config for the *last* config; rebuild path.
        local pem="${CFG_CA[$mode]%.crt}.pem"
        if oci_wait_tls "$name" "$PUBLISH_PORT" "$pem"; then :; else
            oci_fail "$id mode=$mode: TLS not reachable"
            timeout 30 podman rm -f "$name" >/dev/null 2>&1 || true
            return
        fi
    fi

    # Run the icmp scenario with this mode's public certs.
    local out; out="$(mktemp)"
    if env SSTP_OCI_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_OCI_CA="${CFG_CA[$mode]}" \
        SSTP_OCI_CERT="${CFG_LEAF[$mode]}" SSTP_OCI_SCENARIO=icmp \
        SSTP_OCI_ICMP_TARGET="$TARGET" SSTP_OCI_ICMP_EXPECT="$expect_echo" \
        CARGO_BUILD_JOBS=1 timeout 300 cargo test --locked \
        --manifest-path "$REPO_ROOT/Cargo.toml" --test oci_client -- \
        --exact oci_client_scenario --nocapture >"$out" 2>&1; then
        oci_pass "$id mode=$mode: VPN external ICMP expect=$expect_echo (internal ping intact)"
    else
        oci_fail "$id mode=$mode: VPN external ICMP expect=$expect_echo"
        grep -E "panicked|assertion|PASS icmp" "$out" | head -5 | sed 's/^/    /'
    fi
    rm -f "$out"

    timeout 60 podman stop -t 10 "$name" >/dev/null 2>&1 || true
    timeout 30 podman rm -f "$name" >/dev/null 2>&1 || true
}

for spec in "OCI-ICMP-01 pasta 1 0" "OCI-ICMP-02 pasta $CONTAINER_UID $CONTAINER_GID" \
    "OCI-ICMP-03 slirp4netns 1 0" "OCI-ICMP-04 slirp4netns $CONTAINER_UID $CONTAINER_GID"; do
    # shellcheck disable=SC2086
    set -- $spec
    id="$1"; net="$2"; lo="$3"; hi="$4"
    range="$lo $hi"
    calib="$(alpine_calibrate "$net" "$range")"
    echo "INFO: [$id net=$net range='$range'] alpine calibration=$calib target=$TARGET"
    for mode in auto enabled disabled; do
        if [ "$lo" = "1" ]; then
            # deny range
            if [ "$mode" = "enabled" ]; then
                run_case "$id" "$net" "$range" "$mode" fail none
            else
                run_case "$id" "$net" "$range" "$mode" ok none
            fi
        else
            # allow range
            if [ "$calib" = "reply" ]; then
                if [ "$mode" = "disabled" ]; then
                    run_case "$id" "$net" "$range" "$mode" ok none
                else
                    run_case "$id" "$net" "$range" "$mode" ok reply
                fi
            elif [ "$calib" = "denied" ]; then
                oci_fail "$id mode=$mode: Alpine denied despite allow range (sysctl not applied?)"
            else
                oci_blocked "$id mode=$mode: Alpine got no Echo Reply in allow range; product reply case BLOCKED (external ICMP unreachable)"
                # Still verify startup + the no-pseudo-reply property with an
                # expect-none run (socket generation is checked via the
                # enabled-mode startup result).
                run_case "$id" "$net" "$range" "$mode" ok none
            fi
        fi
    done
done

oci_summary_exit
