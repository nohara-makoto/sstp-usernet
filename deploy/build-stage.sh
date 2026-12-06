#!/usr/bin/env bash
# Phase 6A/6B staging build: produce a fully static musl release binary and
# record its SHA-256 for the update script. Run as the unprivileged build user
# (no root needed). Low-memory friendly (CARGO_BUILD_JOBS=1).
#
# Usage:
#   deploy/build-stage.sh [output-dir]      # default: deploy/stage
#
# Outputs (in <output-dir>):
#   sstp-usernet            static musl release binary
#   sstp-usernet.sha256     "<sha>  sstp-usernet"
#   BUILD-INFO.txt          size, sha, file/readelf summary, git commit
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

OUT_DIR="${1:-$REPO_ROOT/deploy/stage}"
TARGET="x86_64-unknown-linux-musl"
BIN_REL="target/$TARGET/release/sstp-usernet"

echo "==> repo:      $REPO_ROOT"
echo "==> target:    $TARGET"
echo "==> output:    $OUT_DIR"
mkdir -p "$OUT_DIR"

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
export CMAKE_BUILD_PARALLEL_LEVEL="${CMAKE_BUILD_PARALLEL_LEVEL:-1}"

echo "==> building (release, musl static, locked, offline if possible)"
OFFLINE="--offline"
if ! cargo build --locked $OFFLINE --release --target "$TARGET" 2>/dev/null; then
  echo "==> offline build failed; retrying without --offline"
  cargo build --locked --release --target "$TARGET"
fi

if [[ ! -x "$BIN_REL" ]]; then
  echo "ERROR: binary not produced: $BIN_REL" >&2
  exit 1
fi

echo "==> verifying static linkage"
if readelf -lW "$BIN_REL" | grep -q 'INTERP'; then
  echo "ERROR: PT_INTERP present (not fully static)" >&2
  exit 1
fi
if readelf -dW "$BIN_REL" | grep -q 'NEEDED'; then
  echo "ERROR: DT_NEEDED present (not fully static)" >&2
  exit 1
fi

SHA="$(sha256sum "$BIN_REL" | awk '{print $1}')"
SIZE="$(stat -c '%s' "$BIN_REL")"
COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"

cp -f "$BIN_REL" "$OUT_DIR/sstp-usernet"
chmod 0755 "$OUT_DIR/sstp-usernet"
printf '%s  sstp-usernet\n' "$SHA" > "$OUT_DIR/sstp-usernet.sha256"

{
  echo "built:        $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "git commit:   $COMMIT"
  echo "target:       $TARGET"
  echo "size bytes:   $SIZE"
  echo "sha256:       $SHA"
  echo "file:         $(file -b "$BIN_REL")"
  echo "PT_INTERP:    $(readelf -lW "$BIN_REL" | grep -c INTERP) (expect 0)"
  echo "DT_NEEDED:    $(readelf -dW "$BIN_REL" | grep -c NEEDED) (expect 0)"
} > "$OUT_DIR/BUILD-INFO.txt"

echo "==> staged:"
cat "$OUT_DIR/BUILD-INFO.txt"
echo
echo "    binary: $OUT_DIR/sstp-usernet"
echo "    sha256: $SHA"
echo
echo "Next (as root): EXPECTED_SHA=$SHA deploy/update.sh $OUT_DIR/sstp-usernet"