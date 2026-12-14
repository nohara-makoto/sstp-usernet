#!/usr/bin/env bash
# Phase K (T43/VXLAN): product in scratch container talks VXLAN to a real
# kernel VTEP in a peer container (peer needs NET_ADMIN in its own netns
# for the test vxlan device; the product stays cap-drop ALL, nonroot,
# read-only, no TUN/raw sockets). Client: tests/vxlan_external.rs.
# Static IPs on a dedicated subnet keep the topology deterministic:
#   product 10.89.0.10, peer/echo LAN gateway 10.89.0.5, LAN 10.20.0.5.
set -uo pipefail
SCRIPT_NAME=vxlan-test
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

if ! oci_require_podman; then oci_summary_exit; fi
if ! podman image exists "$PRODUCT_IMAGE"; then
    oci_blocked "product image $PRODUCT_IMAGE missing (run build-image.sh first)"
    oci_summary_exit
fi

WORK="$(mktemp -d)"
oci_register_dir "$WORK"
mkdir -p "$WORK/peer"
cat >"$WORK/peer/Containerfile" <<'EOF'
FROM alpine:3.20
RUN apk add --no-cache iproute2 python3
COPY vxlan_peer_entry.sh /vxlan_peer_entry.sh
COPY echo_lan.py /echo_lan.py
ENTRYPOINT ["sh", "/vxlan_peer_entry.sh"]
EOF
cp "$OCI_DIR/vxlan_peer_entry.sh" "$OCI_DIR/echo_lan.py" "$WORK/peer/"
if ! timeout 600 podman build -t "$PRODUCT_IMAGE-vxpeer" "$WORK/peer" >"$WORK/peer-build.log" 2>&1; then
    oci_blocked "peer VTEP image build failed"
    tail -8 "$WORK/peer-build.log" | sed 's/^/    /'
    oci_summary_exit
fi
oci_pass "peer VTEP image built"

NET_NAME="sstp-oci-vxnet-$RUN_ID"
oci_register_network "$NET_NAME"
timeout 60 podman network create --subnet 10.89.0.0/24 "$NET_NAME" >/dev/null 2>&1 \
    || { oci_blocked "cannot create named network"; oci_summary_exit; }

PEER_IP="10.89.0.5"
PROD_IP="10.89.0.10"
LAN_IP="10.20.0.5"

CFGDIR="$WORK/config"
printf '%s\n\n\n\n\n%s\n%s\nalice\nclientPass\nclientPass\nyes\n' \
    "0.0.0.0:8443" "10.20.0.0/16" "disabled" |
    timeout 120 script -qec "$HOST_BIN init --output-dir $CFGDIR" /dev/null \
    >"$WORK/init.out" 2>&1
if [ ! -f "$CFGDIR/config.toml" ]; then
    oci_blocked "host init failed (see init.out)"
    oci_summary_exit
fi
cat >>"$CFGDIR/config.toml" <<EOF

[network.vxlan]
enabled = true
bind = "0.0.0.0:4789"
peer = "$PEER_IP:4789"
vni = 100
link_cidr = "172.31.255.0/30"
local_ip = "172.31.255.1"
local_mac = "02:00:00:00:00:01"
gateway_ip = "172.31.255.2"
gateway_mac = "02:00:00:00:00:02"
routes = ["10.20.0.0/16"]
underlay_mtu = 1500
EOF
"$HOST_BIN" check-config --config "$CFGDIR/config.toml" >/dev/null 2>&1 \
    && oci_pass "vxlan product config passes check-config" || oci_fail "check-config vxlan"
cp "$CFGDIR/test-ca.crt" "$WORK/test-ca.crt"
cp "$CFGDIR/fullchain.pem" "$WORK/fullchain.pem"
openssl x509 -inform DER -in "$WORK/test-ca.crt" -out "$WORK/test-ca.pem" >/dev/null 2>&1
podman unshare chown -R $CONTAINER_UID:$CONTAINER_GID "$CFGDIR" >/dev/null 2>&1
OCI_CHOWNED_DIRS+=("$CFGDIR")

NAME="sstp-oci-vxprod-$RUN_ID"
oci_register_container "$NAME"
timeout 60 podman run -d --name "$NAME" --network "$NET_NAME" --ip "$PROD_IP" \
    --user $CONTAINER_UID:$CONTAINER_GID --cap-drop=ALL \
    --security-opt=no-new-privileges --read-only --read-only-tmpfs=false \
    -p "127.0.0.1:$PUBLISH_PORT:8443/tcp" \
    -v "$CFGDIR:/config:ro" "$PRODUCT_IMAGE" >/dev/null 2>&1

PEER_NAME="sstp-oci-vxpeer-$RUN_ID"
oci_register_container "$PEER_NAME"
timeout 60 podman run -d --name "$PEER_NAME" --network "$NET_NAME" --ip "$PEER_IP" \
    --cap-add NET_ADMIN \
    -e PEER_IP="$PEER_IP" -e PRODUCT_IP="$PROD_IP" \
    "$PRODUCT_IMAGE-vxpeer" >/dev/null 2>&1
sleep 3
podman logs "$PEER_NAME" 2>&1 | tail -4 | sed 's/^/INFO: peer: /'

if oci_wait_tls "$NAME" "$PUBLISH_PORT" "$WORK/test-ca.pem"; then
    oci_pass "vxlan product TLS verifies"
else
    oci_fail "vxlan product TLS did not verify"
    podman logs "$NAME" 2>&1 | tail -8 | sed 's/^/    /'
    oci_summary_exit
fi
oci_evidence_proc "$NAME" || true

OUT="$WORK/vxext.out"
export PATH="$HOME/.cargo/bin:$PATH"
if SSTP_VXLAN_EXT_ADDR="127.0.0.1:$PUBLISH_PORT" SSTP_VXLAN_EXT_CA="$WORK/test-ca.crt" \
    SSTP_VXLAN_EXT_CERT="$WORK/fullchain.pem" SSTP_VXLAN_EXT_IP="$LAN_IP" \
    timeout 300 cargo test --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
    --test vxlan_external vxlan_external_env -- --exact --nocapture >"$OUT" 2>&1; then
    grep -aE 'VXLAN_EXTERNAL' "$OUT" | sed 's/^/INFO: /'
    if grep -q 'VXLAN_EXTERNAL PASS' "$OUT"; then
        oci_pass "VXLAN OCI E2E (UDP+ICMP+TCP via kernel VTEP peer)"
    else
        oci_fail "vxlan_external exited 0 but printed no PASS"
        tail -15 "$OUT" | sed 's/^/    /'
    fi
else
    oci_fail "vxlan_external E2E failed"
    grep -aE 'VXLAN_EXTERNAL|panicked|assertion' "$OUT" | head -8 | sed 's/^/    /'
    podman logs "$NAME" 2>&1 | tail -8 | sed 's/^/    /'
    podman logs "$PEER_NAME" 2>&1 | tail -8 | sed 's/^/    /'
fi

timeout 30 podman stop "$NAME" >/dev/null 2>&1 || true
oci_summary_exit
