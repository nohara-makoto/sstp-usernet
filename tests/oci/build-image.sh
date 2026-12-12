#!/usr/bin/env bash
# Phase B: build/verify the product OCI image from the existing musl binary.
# Prefers the existing build artifact (the dev host is ~1 GiB RAM). Set
# SSTP_BUILD=1 to rebuild the release binary first (CARGO_BUILD_JOBS=1).
set -uo pipefail
SCRIPT_NAME=build-image
BUILD_LOG="$(mktemp)"
# shellcheck source=lib.sh
source "$(dirname "$0")/lib.sh"
trap oci_cleanup EXIT

GIT_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
echo "INFO: git_commit=$GIT_SHA"
oci_info "binary=$HOST_BIN"

if [ "${SSTP_BUILD:-0}" = "1" ]; then
    oci_info "SSTP_BUILD=1: building release musl binary (jobs=1)"
    if CARGO_BUILD_JOBS=1 timeout 1800 cargo build --locked --manifest-path "$REPO_ROOT/Cargo.toml" \
        --release --target x86_64-unknown-linux-musl >"$BUILD_LOG" 2>&1; then
        oci_pass "release musl build"
    else
        oci_fail "release musl build (see build log above)"
        oci_summary_exit
    fi
fi

if [ ! -x "$HOST_BIN" ]; then
    oci_blocked "static binary missing at $HOST_BIN (build with: cargo build --locked --release --target x86_64-unknown-linux-musl)"
    oci_summary_exit
fi

BIN_SHA="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
BIN_SIZE="$(stat -c %s "$HOST_BIN")"
echo "INFO: host_binary_sha256=$BIN_SHA size=$BIN_SIZE"
file "$HOST_BIN" | sed 's/^/INFO: /'
if readelf -lW "$HOST_BIN" | grep -q INTERP; then
    oci_fail "PT_INTERP present (not fully static)"
else
    oci_pass "no PT_INTERP"
fi
if readelf -dW "$HOST_BIN" | grep -q NEEDED; then
    oci_fail "DT_NEEDED present (dynamic dependency)"
else
    oci_pass "no DT_NEEDED"
fi
ldd "$HOST_BIN" 2>&1 | sed 's/^/INFO: ldd: /' || true

if ! oci_require_podman; then oci_summary_exit; fi

# Stage the binary where the repo Dockerfile expects it (dist/ is gitignored).
mkdir -p "$REPO_ROOT/dist"
cp "$HOST_BIN" "$REPO_ROOT/dist/sstp-usernet"
STAGED_SHA="$(sha256sum "$REPO_ROOT/dist/sstp-usernet" | awk '{print $1}')"
if [ "$STAGED_SHA" = "$BIN_SHA" ]; then
    oci_pass "staged dist/sstp-usernet sha256 matches host binary"
else
    oci_fail "staged binary sha256 mismatch"
fi

if timeout 600 podman build -t "$PRODUCT_IMAGE" "$REPO_ROOT" >"$BUILD_LOG" 2>&1; then
    oci_pass "podman build $PRODUCT_IMAGE"
else
    oci_fail "podman build failed (see build log above)"
    tail -20 "$BUILD_LOG" | sed 's/^/    /'
    oci_summary_exit
fi

IMG_ID="$(podman image inspect "$PRODUCT_IMAGE" --format '{{.Id}}' 2>/dev/null)"
IMG_SIZE="$(podman image inspect "$PRODUCT_IMAGE" --format '{{.Size}}' 2>/dev/null)"
IMG_USER="$(podman image inspect "$PRODUCT_IMAGE" --format '{{.Config.User}}' 2>/dev/null)"
IMG_ENTRY="$(podman image inspect "$PRODUCT_IMAGE" --format '{{.Config.Entrypoint}}' 2>/dev/null)"
IMG_CMD="$(podman image inspect "$PRODUCT_IMAGE" --format '{{.Config.Cmd}}' 2>/dev/null)"
echo "INFO: image_id=$IMG_ID size=$IMG_SIZE user=$IMG_USER entrypoint=$IMG_ENTRY cmd=$IMG_CMD"
echo "INFO: image_digest=$(oci_image_digest "$PRODUCT_IMAGE") git_commit=$GIT_SHA binary_sha256=$BIN_SHA"
if [ "$IMG_USER" = "$CONTAINER_UID:$CONTAINER_GID" ]; then
    oci_pass "image USER is $CONTAINER_UID:$CONTAINER_GID"
else
    oci_fail "image USER=$IMG_USER (expected $CONTAINER_UID:$CONTAINER_GID)"
fi

# Extract the binary from the image and compare hashes (FROM scratch: the
# image binary must be byte-identical to the host static binary).
TMPD="$(mktemp -d)"
oci_register_dir "$TMPD"
CTMP="sstp-oci-extract-$RUN_ID"
oci_register_container "$CTMP"
if timeout 120 podman create --name "$CTMP" "$PRODUCT_IMAGE" --version >/dev/null 2>&1 &&
    timeout 60 podman cp "$CTMP:/sstp-usernet" "$TMPD/sstp-usernet" >/dev/null 2>&1; then
    IMG_BIN_SHA="$(sha256sum "$TMPD/sstp-usernet" | awk '{print $1}')"
    echo "INFO: image_binary_sha256=$IMG_BIN_SHA"
    if [ "$IMG_BIN_SHA" = "$BIN_SHA" ]; then
        oci_pass "image binary sha256 == host binary sha256"
    else
        oci_fail "image binary sha256 differs from host binary"
    fi
    if readelf -lW "$TMPD/sstp-usernet" | grep -q INTERP; then
        oci_fail "image binary has PT_INTERP"
    else
        oci_pass "image binary: no PT_INTERP"
    fi
else
    oci_blocked "could not extract binary from image (podman create/cp)"
fi
timeout 30 podman rm -f "$CTMP" >/dev/null 2>&1 || true

oci_summary_exit
