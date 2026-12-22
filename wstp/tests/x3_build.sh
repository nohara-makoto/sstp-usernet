#!/usr/bin/env bash
# Experimental X3+Yamux build for the LATEST wstp-experimental source
# (/home/makoto/sstp-client, feature/unified-client).  Does not modify the
# official default build (the repo Cargo.toml stays engineioxide 0.18 crates.io
# unless this script is used).  Local paths are env-overridable.
#
# X3 conditions: ws-control-priority ON, ws-metrics ON, ws-flush-batch OFF,
# PacketBuf-per-message flush, experimental engineioxide 0.18.1 (fork),
# latest WSTP source, yamux-poc ON.
#
# socketio-next: the official 0.2.1 (crates.io) is the default baseline.
# Set SOCKETIO_FORK to the r39 fork only when its diff (measurement vs behavior)
# has been reviewed; the default build uses the official 0.2.1.
set -euo pipefail
ENGINEIO_FORK="${ENGINEIO_FORK:-/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide}"
SOCKETIO_FORK="${SOCKETIO_FORK:-}"   # empty => official socketio-next 0.2.1
FEATURES="${FEATURES:-x3m,yamux-poc,client-bin}"
OUT="${OUT:-/home/makoto/wstp-work/builds/target/release/wstp-x3yamux-latest}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

CONFIG_ARGS=()
if [ -n "$SOCKETIO_FORK" ]; then
  CONFIG_ARGS+=(--config "patch.crates-io.socketio-next.path=\"$SOCKETIO_FORK\"")
fi

# Experimental builds use a separate workspace so the committed Cargo.lock
# (official default: crates.io engineioxide 0.18) stays untouched.  The latest
# repo wstp source is copied into the experiment workspace each run.
EXP="${EXP:-/home/makoto/wstp-work/x3-latest}"
mkdir -p "$EXP/wstp"
cp -f wstp/Cargo.toml "$EXP/wstp/Cargo.toml"
rm -rf "$EXP/wstp/src"
cp -r wstp/src "$EXP/wstp/src"
cp -f wstp/Cargo.lock "$EXP/Cargo.lock" 2>/dev/null || true
cat > "$EXP/Cargo.toml" <<EOF
[workspace]
members = ["wstp"]
resolver = "2"

[patch.crates-io]
engineioxide = { path = "$ENGINEIO_FORK" }
EOF
if [ -n "$SOCKETIO_FORK" ]; then
  cat >> "$EXP/Cargo.toml" <<EOF
socketio-next = { path = "$SOCKETIO_FORK" }
EOF
fi

echo "== X3 build (latest source, experiment workspace) features=$FEATURES"
cargo build --release "${CONFIG_ARGS[@]}" --features "$FEATURES" -p wstp-experimental --manifest-path "$EXP/Cargo.toml"

# The binary name; copy to a distinct path so a running harness is not replaced.
SRC="$(ls -t "$EXP"/target/release/wstp-client "$EXP"/target/release/wstp-e0 "$EXP"/target/release/wstp_client 2>/dev/null | head -1 || true)"
if [ -z "$SRC" ]; then echo "ERROR: no wstp binary found in $EXP/target/release" >&2; exit 1; fi
mkdir -p "$(dirname "$OUT")"
cp "$SRC" "$OUT"
chmod +x "$OUT"

echo "== effective features"
cargo tree -e features -i engineioxide --features "$FEATURES" -p wstp-experimental --manifest-path "$EXP/Cargo.toml" 2>&1 | head -20
if [ -n "$SOCKETIO_FORK" ]; then
  cargo tree -e features -i socketio-next --features "$FEATURES" -p wstp-experimental --manifest-path "$EXP/Cargo.toml" 2>&1 | head -10
else
  echo "socketio-next: official 0.2.1 (crates.io; no fork patch)"
fi
echo "== binary"
sha256sum "$OUT"
echo "OUT=$OUT"