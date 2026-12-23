#!/usr/bin/env bash
# Experimental X3 build for the LATEST wstp-experimental source in this
# repository (feature/unified-client).  The official default build stays on
# crates.io engineioxide 0.18.1 and never sees this script, the fork, or any
# local absolute path.
#
# X3 conditions: ws-control-priority ON, ws-metrics ON, ws-flush-batch OFF,
# per-PacketBuf flush path in the fork, experimental engineioxide fork,
# latest WSTP source, optional yamux-poc / y2-bounded-receive.
#
# The X3 feature definitions exist only in the fork, so they are injected
# into a throwaway copy of the current wstp manifest here; they are not part
# of the official manifest.  The experimental workspace is regenerated from
# the current repo source on every run (no stale source copies).
#
# socketio-next: official 0.2.1 by default.  Set SOCKETIO_FORK only after its
# diff has been reviewed (the task allows local engineioxide experiment work;
# socketio-next changes only on a measured problem).
set -euo pipefail

ENGINEIO_FORK="${ENGINEIO_FORK:-/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide}"
SOCKETIO_FORK="${SOCKETIO_FORK:-}"   # empty => official socketio-next 0.2.1
FEATURES="${FEATURES:-x3m,yamux-poc,client-bin}"
OUT="${OUT:-/home/makoto/wstp-work/builds/target/release/wstp-x3yamux-latest}"
EVID="${EVID:-/home/makoto/wstp-work/results/r39/x3-$(date -u +%Y%m%dT%H%M%SZ).txt}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

mkdir -p "$(dirname "$EVID")"

{
  echo "== X3 build evidence"
  echo "date_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "repo_head=$(git rev-parse HEAD)"
  echo "repo_branch=$(git rev-parse --abbrev-ref HEAD)"
  echo "repo_dirty_entries=$(git status --porcelain | wc -l)"
  echo "features=$FEATURES"
  echo "engineioxide_fork=$ENGINEIO_FORK"
  echo "socketio_fork=${SOCKETIO_FORK:-<official 0.2.1>}"
  echo
  echo "== repo working-tree status (should be clean for a reproducible build)"
  git status --porcelain
  echo
} > "$EVID"

# The X3 features are fork-only; inject them into the throwaway copy.
X3_FEATURES='
# R39 X3 experiment features (injected by x3_build.sh; fork-only).
x1 = ["engineio-client"]
x2 = ["engineio-client", "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m = ["x1", "engineioxide/ws-metrics"]
x2m = ["x2", "engineioxide/ws-metrics"]
x3m = ["x3", "engineioxide/ws-metrics", "engineio-fork"]
'

EXP="${EXP:-/home/makoto/wstp-work/x3-latest}"
rm -rf "$EXP/wstp"
mkdir -p "$EXP/wstp"
cp -f wstp/Cargo.toml "$EXP/wstp/Cargo.toml"
# current source, every run
rm -rf "$EXP/wstp/src"
cp -r wstp/src "$EXP/wstp/src"
python3 - "$EXP/wstp/Cargo.toml" "$X3_FEATURES" <<'PY'
import sys
path, feats = sys.argv[1], sys.argv[2]
s = open(path).read()
marker = "\n[dependencies]\n"
assert marker in s, "cannot find [dependencies] in copied manifest"
s = s.replace(marker, feats + marker, 1)
open(path, "w").write(s)
PY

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
# fresh lock: the experiment resolves the fork + official socketio-next, and
# must never inherit a stale lock from the official default build.
rm -f "$EXP/Cargo.lock"

CONFIG_ARGS=()
if [ -n "$SOCKETIO_FORK" ]; then
  CONFIG_ARGS+=(--config "patch.crates-io.socketio-next.path=\"$SOCKETIO_FORK\"")
fi

echo "== building X3 (current source, fork patch) features=$FEATURES" | tee -a "$EVID"
if ! cargo build --release --offline "${CONFIG_ARGS[@]}" \
      --features "$FEATURES" -p wstp-experimental \
      --manifest-path "$EXP/Cargo.toml" 2>&1 | tee -a "$EVID"; then
  echo "BUILD FAILED" | tee -a "$EVID"
  exit 1
fi

# Prefer the full CLI (serve/socks5/connect) for harness use.
SRC=""
TARGET_DIR="${CARGO_TARGET_DIR:-$EXP/target}"
for cand in wstp-e0 wstp-client wstp_client; do
  if [ -x "$TARGET_DIR/release/$cand" ]; then SRC="$TARGET_DIR/release/$cand"; break; fi
done
if [ -z "$SRC" ]; then echo "ERROR: no wstp binary in $EXP/target/release" >&2; exit 1; fi
mkdir -p "$(dirname "$OUT")"
cp -f "$SRC" "$OUT"
chmod +x "$OUT"

{
  echo
  echo "== effective feature trees"
  echo "--- engineioxide"
  cargo tree -e features -i engineioxide --features "$FEATURES" -p wstp-experimental \
      --manifest-path "$EXP/Cargo.toml" 2>&1 | head -40
  echo "--- socketio-next"
  if [ -n "$SOCKETIO_FORK" ]; then
    cargo tree -e features -i socketio-next --features "$FEATURES" -p wstp-experimental \
        --manifest-path "$EXP/Cargo.toml" 2>&1 | head -20
  else
    echo "official 0.2.1 (crates.io; no fork patch)"
  fi
  echo
  echo "== fork identities"
  echo "engineioxide_path=$ENGINEIO_FORK"
  echo "engineioxide_commit=$(git -C "$(dirname "$ENGINEIO_FORK")/.." rev-parse HEAD 2>/dev/null || echo UNKNOWN)"
  echo "engineioxide_describe=$(git -C "$(dirname "$ENGINEIO_FORK")/.." describe --always --dirty 2>/dev/null || echo UNKNOWN)"
  if [ -n "$SOCKETIO_FORK" ]; then
    echo "socketio_next_path=$SOCKETIO_FORK"
    echo "socketio_next_commit=$(git -C "$(dirname "$SOCKETIO_FORK")/.." rev-parse HEAD 2>/dev/null || echo UNKNOWN)"
  else
    echo "socketio_next=official 0.2.1 crates.io"
  fi
  echo
  echo "== condition checks"
  tree_out="$(cargo tree -e features -i engineioxide --features "$FEATURES" -p wstp-experimental \
      --manifest-path "$EXP/Cargo.toml" 2>&1 || true)"
  for feat in ws-control-priority ws-metrics ws-flush-batch; do
    if grep -q "feature \"$feat\"" <<<"$tree_out"; then state=ON; else state=OFF-or-absent; fi
    echo "engineioxide $feat: $state"
  done
  echo "yamux 0.14.1 enabled: $(cargo tree -i yamux --features "$FEATURES" -p wstp-experimental --manifest-path "$EXP/Cargo.toml" 2>/dev/null | grep -c 'yamux v0.14.1' || true)"
  echo "y2-bounded-receive enabled: $(cargo tree -e features -i y2-bounded-receive --features "$FEATURES" -p wstp-experimental --manifest-path "$EXP/Cargo.toml" 2>/dev/null | grep -c 'y2-bounded-receive' || true)"
  echo
  echo "== per-PacketBuf flush evidence (fork source)"
  FLUSH_FILE="$(dirname "$ENGINEIO_FORK")/src/transport/ws.rs"
  if [ -f "$FLUSH_FILE" ]; then
    echo "file=$FLUSH_FILE"
    grep -n "normal_since_flush\|flush()" "$FLUSH_FILE" | head -20 || true
    echo "note: ws-flush-batch is OFF by design; the x3 per-PacketBuf flush is the fork's write path, not the optional flush-batch feature."
  else
    echo "flush file not found: $FLUSH_FILE"
  fi
  echo
  echo "== binary"
  sha256sum "$OUT"
  stat -c 'size=%s path=%n' "$OUT"
  echo "run_command_example=$OUT serve --config <config.toml>"
  echo "run_command_example=$OUT socks5 --listen 127.0.0.1:PORT --url http://127.0.0.1:PORT --transport ws --key <key> --peer-spki <spki>"
} >> "$EVID"

echo "OUT=$OUT"
echo "EVIDENCE=$EVID"