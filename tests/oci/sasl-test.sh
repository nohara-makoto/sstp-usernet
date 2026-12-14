#!/usr/bin/env bash
# Phase J (T43/saslauthd): PAP authentication delegated to a real Cyrus
# saslauthd sidecar over a shared UNIX socket, E2E from the scripted PAP
# client through IPCP + external UDP echo.
#
# Least-privilege socket pattern (also the production recommendation):
# the mux socket is group-owned by the product container's GID (65532)
# with mode 0660 -- never world-writable. The directory is traversable
# (0755). Peer UID is still verified by the product (sidecar runs its
# saslauthd as root in its own user namespace => peer uid 0).
set -uo pipefail
SCRIPT_NAME=sasl-test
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

WORK="$(mktemp -d)"
oci_register_dir "$WORK"
mkdir -p "$WORK/sidecar" "$WORK/saslrun"
# Least-privilege socket sharing: the shared dir is group-owned by the
# product container's GID (65532) with setgid, so the daemon-created mux
# socket inherits that group and 0660 group access suffices. (Production
# equivalent: socket dir group = product GID, mode 2770, socket 0660 --
# never world-writable.)
podman unshare chgrp 65532 "$WORK/saslrun" >/dev/null 2>&1 || true
podman unshare chmod 2770 "$WORK/saslrun" >/dev/null 2>&1 || true
ls -ld "$WORK/saslrun" | sed 's/^/INFO: saslrun /'
cat >"$WORK/sidecar/Containerfile" <<'EOF'
FROM ubuntu:24.04
RUN apt-get update \
 && apt-get install -y sasl2-bin \
 && useradd -m alice && echo 'alice:clientPass' | chpasswd \
 && useradd -m bob2 && echo 'bob2:bob2Pass' | chpasswd \
 && printf 'auth required pam_unix.so\naccount required pam_unix.so\n' > /etc/pam.d/sstp \
 && printf 'mech: pam\n' > /etc/saslauthd.conf \
 && mkdir -p /run/saslauthd
CMD ["sh", "-c", "saslauthd -a pam; sleep 2; chmod 0660 /run/saslauthd/mux || true; ls -l /run/saslauthd/mux; sleep infinity"]
EOF
if ! timeout 900 podman build -t "$PRODUCT_IMAGE-sasl-sidecar" "$WORK/sidecar" >"$WORK/sidecar-build.log" 2>&1; then
    oci_blocked "saslauthd sidecar image build failed (see log)"
    tail -8 "$WORK/sidecar-build.log" | sed 's/^/    /'
    oci_summary_exit
fi
oci_pass "saslauthd sidecar image built"

NET_NAME="sstp-oci-sasl-net-$RUN_ID"
oci_register_network "$NET_NAME"
timeout 60 podman network create "$NET_NAME" >/dev/null 2>&1 \
    || { oci_blocked "cannot create named network"; oci_summary_exit; }

ECHO_NAME="sstp-oci-sasl-echo-$RUN_ID"
oci_register_container "$ECHO_NAME"
timeout 60 podman run -d --name "$ECHO_NAME" --network "$NET_NAME" \
    --cap-drop=ALL --security-opt=no-new-privileges --read-only \
    -v "$OCI_DIR/echo_server.py:/echo_server.py:ro" \
    "$PYTHON_IMAGE" python3 -B /echo_server.py >/dev/null 2>&1
ECHO_IP="$(podman inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$ECHO_NAME" 2>/dev/null)"
echo "INFO: echo_ip=$ECHO_IP network=$NET_NAME"

SASL_NAME="sstp-oci-sasl-$RUN_ID"
oci_register_container "$SASL_NAME"
timeout 60 podman run -d --name "$SASL_NAME" --network "$NET_NAME" \
    --cap-drop=ALL --security-opt=no-new-privileges \
    -v "$WORK/saslrun:/run/saslauthd" \
    "$PRODUCT_IMAGE-sasl-sidecar" >/dev/null 2>&1
for _ in $(seq 1 20); do
    [ -S "$WORK/saslrun/mux" ] && break
    sleep 0.5
done
if [ -S "$WORK/saslrun/mux" ]; then
    oci_pass "saslauthd mux socket present in shared dir"
    ls -l "$WORK/saslrun/mux" | sed 's/^/INFO: /'
else
    oci_fail "saslauthd mux socket missing"
    podman logs "$SASL_NAME" 2>&1 | tail -8 | sed 's/^/    /'
    oci_summary_exit
fi

echo "INFO: testsaslauthd probe:"
podman exec "$SASL_NAME" testsaslauthd -u alice -p clientPass -s sstp 2>&1 | sed 's/^/INFO: testsaslauthd: /' || true
SASL_UID="$(podman exec "$SASL_NAME" id -u saslauthd 2>/dev/null || echo 0)"
echo "INFO: saslauthd peer uid (sidecar view, product userns sees same offset) = $SASL_UID"

# Product config: generate (argon2 mode placeholder), then patch to
# pap_saslauthd + metadata-only alice (fixed IP) entry.
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "0.0.0.0:8443" "$ECHO_IP/32" "disabled" |
    timeout 120 script -qec "$HOST_BIN init --auth-mode pap_argon2id --output-dir $WORK/cfggen" /dev/null \
    >"$WORK/init.out" 2>&1
CFGDIR="$WORK/cfggen"
python3 - "$CFGDIR" "$SASL_UID" <<'PY'
import re, sys
cfgdir, sasl_uid = sys.argv[1], sys.argv[2]
cfg = open(f"{cfgdir}/config.toml").read()
cfg = cfg.replace('mode = "pap_argon2id"', 'mode = "pap_saslauthd"')
cfg += f'\n[auth.saslauthd]\nsocket_path = "/run/saslauthd/mux"\nservice = "sstp"\nrealm = ""\nexpected_peer_uid = {sasl_uid}\ntimeout_sec = 5\nmax_inflight = 4\nadmission = "backend_authorized"\n'
open(f"{cfgdir}/config.toml", "w").write(cfg)
open(f"{cfgdir}/users.toml", "w").write('[users.alice]\nenabled = true\nip = "10.100.0.10"\n')
PY
"$HOST_BIN" check-config --config "$CFGDIR/config.toml" >/dev/null 2>&1 \
    && oci_pass "saslauthd-mode config passes check-config" || oci_fail "check-config sasl"
cp "$CFGDIR/test-ca.crt" "$WORK/test-ca.crt"
cp "$CFGDIR/fullchain.pem" "$WORK/fullchain.pem"
openssl x509 -inform DER -in "$WORK/test-ca.crt" -out "$WORK/test-ca.pem" >/dev/null 2>&1
podman unshare chown -R $CONTAINER_UID:$CONTAINER_GID "$CFGDIR" >/dev/null 2>&1
OCI_CHOWNED_DIRS+=("$CFGDIR")

NAME="sstp-oci-saslprod-$RUN_ID"
oci_register_container "$NAME"
timeout 60 podman run -d --name "$NAME" --network "$NET_NAME" \
    --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
    -e RUST_LOG=debug \
    -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
    -v "$CFGDIR:/config:ro" -v "$WORK/saslrun:/run/saslauthd:ro" \
    "$PRODUCT_IMAGE" >/dev/null 2>&1

if oci_wait_tls "$NAME" "$PUBLISH_PORT" "$WORK/test-ca.pem"; then
    oci_pass "sasl product TLS verifies"
else
    oci_fail "sasl product TLS did not verify"
    podman logs "$NAME" 2>&1 | tail -8 | sed 's/^/    /'
    oci_summary_exit
fi
oci_evidence_proc "$NAME" || true

run_client() { # $1=user $2=pass $3=expect_assigned
    local user="$1" pass="$2" want="$3" tag="$4"
    local out="$WORK/client-$tag.out"
    if SSTP_PAP_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_PAP_CA="$WORK/test-ca.crt" \
        SSTP_PAP_CERT="$WORK/fullchain.pem" SSTP_PAP_USER="$user" SSTP_PAP_PASS="$pass" \
        SSTP_PAP_EXT_IP="$ECHO_IP" SSTP_PAP_EXT_PORT=9999 \
        timeout 300 cargo test --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
        --test pap_auth pap_external_env -- --exact --nocapture >"$out" 2>&1 \
        && grep -q 'PAP_EXTERNAL PASS' "$out" \
        && grep -q "assigned=$want" "$out"; then
        oci_pass "PAP via saslauthd E2E user=$user assigned=$want"
    else
        oci_fail "PAP via saslauthd E2E user=$user assigned=$want"
        grep -aE 'PAP_EXTERNAL|panicked|assertion' "$out" | head -6 | sed 's/^/    /'
        podman logs "$NAME" 2>&1 | tail -6 | sed 's/^/    /'
    fi
}
export PATH="$HOME/.cargo/bin:$PATH"
# Registered alice: backend_authorized + fixed IP metadata (10.100.0.10).
run_client alice clientPass 10.100.0.10 alice
# Unregistered bob2: backend_authorized dynamic allocation.
run_client bob2 bob2Pass 10.100.0.100 bob2

timeout 30 podman stop "$NAME" >/dev/null 2>&1 || true
oci_summary_exit
