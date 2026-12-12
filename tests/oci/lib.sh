# Shared helpers for the rootless OCI test rig (tests/oci/*.sh).
# Sourced, not executed. No sudo, no privileged flags, no sysctl writes on
# the host: the only sysctl ever set is the per-container netns
# net.ipv4.ping_group_range allowed by AGENTS.md for ICMP tests.
#
# Conventions:
# - Every resource name is unique to the calling script's PID.
# - Every container/network/dir created here is registered for cleanup and
#   removed by oci_cleanup on EXIT (normal or abnormal).
# - Results are counted as PASS / FAIL / BLOCKED. BLOCKED means the test
#   could not run in this environment; it is never silently a pass.

OCI_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$OCI_DIR/../.." && pwd)"
RUN_ID="$$"
PRODUCT_IMAGE="${PRODUCT_IMAGE:-localhost/sstp-usernet:test}"
ALPINE_IMAGE="${ALPINE_IMAGE:-docker.io/library/alpine:latest}"
PYTHON_IMAGE="${PYTHON_IMAGE:-docker.io/library/python:3-alpine}"
HOST_BIN="${SSTP_BIN:-$REPO_ROOT/target/x86_64-unknown-linux-musl/release/sstp-usernet}"
PUBLISH_PORT="${OCI_PUBLISH_PORT:-18443}"
CONTAINER_UID=65532
CONTAINER_GID=65532
# Host-level UID running this rig (container uid 0 in the rootless mapping).
HOST_UID="$(id -u)"
HOST_GID="$(id -g)"

PASS_COUNT=0
FAIL_COUNT=0
BLOCKED_COUNT=0
declare -a OCI_CONTAINERS=()
declare -a OCI_NETWORKS=()
declare -a OCI_DIRS=()
declare -a OCI_CHOWNED_DIRS=()

oci_pass() { PASS_COUNT=$((PASS_COUNT + 1)); echo "PASS: $*"; }
oci_fail() { FAIL_COUNT=$((FAIL_COUNT + 1)); echo "FAIL: $*"; }
oci_blocked() { BLOCKED_COUNT=$((BLOCKED_COUNT + 1)); echo "BLOCKED: $*"; }
oci_info() { echo "INFO: $*"; }

# Exit code contract: 0 = all pass, 1 = a failure, 2 = no failure but some
# tests BLOCKED (could not run here).
oci_summary_exit() {
    echo "SUMMARY: pass=$PASS_COUNT fail=$FAIL_COUNT blocked=$BLOCKED_COUNT script=${SCRIPT_NAME:-oci}"
    if [ "$FAIL_COUNT" -gt 0 ]; then exit 1; fi
    if [ "$BLOCKED_COUNT" -gt 0 ]; then exit 2; fi
    exit 0
}

oci_run() { # timeout-wrapped podman run --rm with the standard hardening
    timeout 120 podman run --rm --cap-drop=ALL --security-opt=no-new-privileges \
        --read-only --read-only-tmpfs=false "$@"
}

oci_register_container() { OCI_CONTAINERS+=("$1"); }
oci_register_network() { OCI_NETWORKS+=("$1"); }
oci_register_dir() { OCI_DIRS+=("$1"); }

# Remove a dir that may be owned by the mapped container uid (65532 ->
# host subuid range). Inside `podman unshare`, uid 0 is the host caller, so
# chowning back to 0:0 makes the tree removable by the host user again.
# File modes are never widened to achieve this.
oci_rm_chowned_dir() {
    local dir="$1"
    [ -e "$dir" ] || return 0
    podman unshare chown -R 0:0 "$dir" >/dev/null 2>&1 || true
    rm -rf "$dir" >/dev/null 2>&1 || rm -rf "$dir" 2>/dev/null || true
}

oci_cleanup() {
    local c n d
    for c in "${OCI_CONTAINERS[@]:-}"; do
        [ -n "$c" ] && timeout 30 podman rm -f "$c" >/dev/null 2>&1 || true
    done
    for n in "${OCI_NETWORKS[@]:-}"; do
        [ -n "$n" ] && timeout 30 podman network rm "$n" >/dev/null 2>&1 || true
    done
    for d in "${OCI_CHOWNED_DIRS[@]:-}"; do
        [ -n "$d" ] && oci_rm_chowned_dir "$d"
    done
    for d in "${OCI_DIRS[@]:-}"; do
        [ -n "$d" ] && rm -rf "$d" >/dev/null 2>&1 || true
    done
}

oci_require_podman() {
    if ! command -v podman >/dev/null 2>&1; then
        oci_blocked "podman not found (rootless Podman is required)"
        return 1
    fi
    return 0
}

# Ensure an external test image exists locally; pull only if missing.
# Records the digest so results are attributable.
oci_image_digest() { podman image inspect "$1" --format '{{.Digest}}' 2>/dev/null || echo "absent"; }

oci_ensure_image() { # $1=image ; returns 0 if present after optional pull
    local img="$1"
    if podman image exists "$img" 2>/dev/null; then
        oci_info "image present: $img digest=$(oci_image_digest "$img")"
        return 0
    fi
    oci_info "pulling missing test image: $img"
    if timeout 600 podman pull "$img" >/dev/null 2>&1; then
        oci_info "image pulled: $img digest=$(oci_image_digest "$img")"
        return 0
    fi
    oci_blocked "cannot pull test image $img (network/pull unavailable)"
    return 1
}

# Generate a throwaway config (dummy alice/clientPass + bob/bobPass, test CA)
# with the *host* binary through a PTY (rpassword needs a TTY), then copy the
# two PUBLIC certificates out to host-readable files and chown the config
# tree to the mapped container uid 65532 via `podman unshare`. Secret files
# keep mode 0600 and the dir 0700: readability comes from ownership, never
# from widening permissions.
#   gen_config <workdir> <allow_cidrs|none> <icmp_mode> <listen>
# Sets: GEN_CONFIG_DIR GEN_CA_CRT GEN_CA_PEM GEN_LEAF_PEM
gen_config() {
    local work="$1" cidrs="$2" icmp_mode="$3" listen="$4"
    GEN_CONFIG_DIR="$work/config"
    GEN_CA_CRT="$work/test-ca.crt"
    GEN_CA_PEM="$work/test-ca.pem"
    GEN_LEAF_PEM="$work/fullchain.pem"
    mkdir -p "$work"
    printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
        "$listen" "$cidrs" "$icmp_mode" |
        timeout 120 script -qec "$HOST_BIN init --output-dir $GEN_CONFIG_DIR" /dev/null \
        >"$work/init.out" 2>&1
    if [ ! -f "$GEN_CONFIG_DIR/config.toml" ] || [ ! -f "$GEN_CONFIG_DIR/users.toml" ]; then
        oci_blocked "host init did not generate a config (see $work/init.out)"
        return 1
    fi
    # Add bob via the product hash-password CLI.
    printf 'bobPass\nbobPass\n' |
        timeout 120 script -qec "$HOST_BIN hash-password --user bob" /dev/null \
        >"$work/bob.raw" 2>"$work/bob.err"
    sed -n '/^\[users\.bob\]/,$p' "$work/bob.raw" | tr -d '\r' >>"$GEN_CONFIG_DIR/users.toml"
    # Public certs out (host-readable copies), secrets stay in the 0700 dir.
    cp "$GEN_CONFIG_DIR/test-ca.crt" "$GEN_CA_CRT"
    cp "$GEN_CONFIG_DIR/fullchain.pem" "$GEN_LEAF_PEM"
    openssl x509 -inform DER -in "$GEN_CA_CRT" -out "$GEN_CA_PEM" >/dev/null 2>&1
    if ! "$HOST_BIN" check-config --config "$GEN_CONFIG_DIR/config.toml" >/dev/null 2>&1; then
        oci_fail "generated config fails host check-config"
        return 1
    fi
    podman unshare chown -R $CONTAINER_UID:$CONTAINER_GID "$GEN_CONFIG_DIR" >/dev/null 2>&1
    OCI_CHOWNED_DIRS+=("$GEN_CONFIG_DIR")
    oci_register_dir "$work"
    return 0
}

# Wait (bounded) until the published TLS endpoint verifies, or the container
# exits. Returns 0 on verified TLS, 1 otherwise.
oci_wait_tls() { # $1=container $2=port $3=ca_pem ; attempts bounded ~15s
    local name="$1" port="$2" ca="$3" i
    for i in $(seq 1 30); do
        if ! podman container exists "$name" >/dev/null 2>&1; then return 1; fi
        if [ "$(podman inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" != "true" ]; then
            return 1
        fi
        if openssl s_client -connect "127.0.0.1:$port" -servername localhost \
            -CAfile "$ca" -verify_hostname localhost -tls1_2 </dev/null 2>/dev/null |
            grep -q 'Verify return code: 0'; then
            return 0
        fi
        sleep 0.5
    done
    return 1
}

# Evidence for a running product container: host-side /proc status of pid 1.
oci_evidence_proc() { # $1=container name
    local name="$1" pid
    pid="$(podman inspect -f '{{.State.Pid}}' "$name" 2>/dev/null || true)"
    [ -n "$pid" ] && [ -r "/proc/$pid/status" ] || return 1
    echo "INFO: container=$name host_pid=$pid $(
        grep -E '^(Uid|Gid|CapPrm|CapEff|CapBnd|NoNewPrivs):' "/proc/$pid/status" |
        tr '\n\t' ' ')"
}

# Run one oci_client scenario against a published product container.
#   oci_client_run <scenario> <extra env assignments...>
oci_client_run() {
    local scenario="$1"; shift
    local out
    out="$(mktemp)"
    oci_info "oci_client scenario=$scenario"
    if env SSTP_OCI_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_OCI_CA="$GEN_CA_CRT" \
        SSTP_OCI_CERT="$GEN_LEAF_PEM" SSTP_OCI_SCENARIO="$scenario" \
        CARGO_BUILD_JOBS=1 "$@" \
        timeout 300 cargo test --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
        --test oci_client -- --exact oci_client_scenario --nocapture \
        >"$out" 2>&1; then
        if grep -q "^PASS $scenario" "$out" || grep -q "PASS $scenario" "$out" || grep -q "test result: ok" "$out"; then
            oci_pass "oci_client/$scenario"
        else
            oci_fail "oci_client/$scenario exited 0 but printed no PASS"
            sed -n '1,40p' "$out" | sed 's/^/    /'
        fi
    else
        oci_fail "oci_client/$scenario failed"
        grep -E "panicked|assertion|FAILED|PASS" "$out" | head -10 | sed 's/^/    /'
    fi
    rm -f "$out"
}
