#!/usr/bin/env bash
# One-shot Phase 6A/6B update for sstp-usernet (run ONCE as root via sudo).
#
# It:
#   1. verifies the staged binary (static ELF + SHA-256 via EXPECTED_SHA),
#   2. backs up the current binary, config.toml and systemd override,
#   3. installs the new binary (root:root 0755),
#   4. idempotently adds [network.gateway] to config.toml (no duplicate section)
#      while PRESERVING all existing settings,
#   5. idempotently sets RUST_LOG=info via a systemd drop-in,
#   6. runs check-config, reloads systemd and restarts the service ONCE,
#   7. verifies the service is active + LISTENing + a TLS handshake via HAProxy,
#   8. ROLLS BACK binary/config/override on any failure.
#
# It NEVER modifies users.toml, TLS certificates/keys, HAProxy, Certbot or
# Shellinabox.
#
# Environment (override to match your host):
#   SERVICE=sstp-usernet            systemd service name
#   BIN_PATH=/usr/local/bin/sstp-usernet
#   CONFIG_DIR=/etc/sstp-usernet
#   CONFIG=$CONFIG_DIR/config.toml
#   RUN_AS=sstp-usernet            user to run check-config as (empty = root)
#   BACKEND_PORT=8443              backend listen port (LISTEN check)
#   HAPROXY_PORT=443              local HAProxy TLS port (TLS check)
#   PUBLIC_HOST=vpn.example.com   SNI name for the TLS check (empty = skip SNI)
#   EXPECTED_SHA=<sha256>          required SHA-256 of the new binary
#   GW_TCP_PORTS="[22, 3389, 4200]"  gateway TCP ports to configure
#   GW_UDP_PORTS="[]"              gateway UDP ports to configure
#
# Usage:
#   sudo EXPECTED_SHA=<sha> deploy/apply-phase6b.sh /path/to/staged/sstp-usernet
set -euo pipefail

NEW_BIN="${1:-}"
if [[ -z "$NEW_BIN" || ! -f "$NEW_BIN" ]]; then
  echo "usage: sudo $0 /path/to/staged/sstp-usernet" >&2
  exit 2
fi
if [[ "$(id -u)" -ne 0 ]]; then
  echo "ERROR: must run as root (sudo)" >&2
  exit 2
fi

SERVICE="${SERVICE:-sstp-usernet}"
BIN_PATH="${BIN_PATH:-/usr/local/bin/sstp-usernet}"
CONFIG_DIR="${CONFIG_DIR:-/etc/sstp-usernet}"
CONFIG="${CONFIG:-$CONFIG_DIR/config.toml}"
RUN_AS="${RUN_AS:-sstp-usernet}"
BACKEND_PORT="${BACKEND_PORT:-8443}"
HAPROXY_PORT="${HAPROXY_PORT:-443}"
PUBLIC_HOST="${PUBLIC_HOST:-}"
EXPECTED_SHA="${EXPECTED_SHA:-}"
GW_TCP_PORTS="${GW_TCP_PORTS:-[22, 3389, 4200]}"
GW_UDP_PORTS="${GW_UDP_PORTS:-[]}"
OVERRIDE_DIR="/etc/systemd/system/${SERVICE}.service.d"
OVERRIDE_CONF="${OVERRIDE_DIR}/override.conf"

TS="$(date +%Y%m%d-%H%M%S)"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/sstp-usernet-$TS}"
NEW_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"

log()  { echo "[update] $*"; }
fail() { echo "[update][FAIL] $*" >&2; }

log "new binary:   $NEW_BIN"
log "new sha256:   $NEW_SHA"

# 1. verify staged binary -----------------------------------------------------
if [[ -n "$EXPECTED_SHA" && "$EXPECTED_SHA" != "$NEW_SHA" ]]; then
  fail "SHA-256 mismatch (expected $EXPECTED_SHA, got $NEW_SHA)"; exit 1
fi
if readelf -lW "$NEW_BIN" | grep -q 'INTERP'; then
  fail "new binary has PT_INTERP (not static)"; exit 1
fi
if readelf -dW "$NEW_BIN" | grep -q 'NEEDED'; then
  fail "new binary has DT_NEEDED (not static)"; exit 1
fi
log "static linkage + SHA OK"

# 2. backup -------------------------------------------------------------------
mkdir -p "$BACKUP_DIR"
[[ -f "$BIN_PATH" ]] && cp -a "$BIN_PATH" "$BACKUP_DIR/sstp-usernet.bak"
[[ -f "$CONFIG" ]] && cp -a "$CONFIG" "$BACKUP_DIR/config.toml.bak"
if [[ -d "$OVERRIDE_DIR" ]]; then
  cp -a "$OVERRIDE_DIR" "$BACKUP_DIR/override.d.bak"
fi
log "backed up binary/config/override -> $BACKUP_DIR"

ROLLBACK_ARMED=0
rollback() {
  if [[ "$ROLLBACK_ARMED" -ne 1 ]]; then return; fi
  echo "[update][rollback] restoring previous state" >&2
  [[ -f "$BACKUP_DIR/sstp-usernet.bak" ]] && install -m 0755 -o root -g root "$BACKUP_DIR/sstp-usernet.bak" "$BIN_PATH" || true
  [[ -f "$BACKUP_DIR/config.toml.bak" ]] && cp -a "$BACKUP_DIR/config.toml.bak" "$CONFIG" || true
  if [[ -d "$BACKUP_DIR/override.d.bak" ]]; then
    rm -rf "$OVERRIDE_DIR"; cp -a "$BACKUP_DIR/override.d.bak" "$OVERRIDE_DIR"
  else
    rm -rf "$OVERRIDE_DIR"
  fi
  systemctl daemon-reload >/dev/null 2>&1 || true
  systemctl restart "$SERVICE" >/dev/null 2>&1 || true
  echo "[update][rollback] previous state restored; service restarted" >&2
}
trap 'rc=$?; if [[ $rc -ne 0 ]]; then rollback; fi' EXIT

# 3. install new binary -------------------------------------------------------
ROLLBACK_ARMED=1
install -m 0755 -o root -g root "$NEW_BIN" "$BIN_PATH"
log "installed new binary -> $BIN_PATH"

# 4. idempotent [network.gateway] config patch --------------------------------
python3 - "$CONFIG" "$GW_TCP_PORTS" "$GW_UDP_PORTS" <<'PY'
import sys, re
path, tcp, udp = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path, "r", encoding="utf-8") as f:
    lines = f.read().splitlines()
# Locate an existing [network.gateway] section (exact header).
gw_idx = next((i for i, l in enumerate(lines) if l.strip() == "[network.gateway]"), None)
if gw_idx is None:
    # Append a new section (valid TOML: table order is free).
    if lines and lines[-1].strip() != "":
        lines.append("")
    lines += ["[network.gateway]", f"tcp_ports = {tcp}", f"udp_ports = {udp}"]
else:
    # Replace tcp_ports/udp_ports within the section; add if missing.
    end = len(lines)
    for j in range(gw_idx + 1, len(lines)):
        if lines[j].strip().startswith("["):
            end = j
            break
    have_tcp = have_udp = False
    for j in range(gw_idx + 1, end):
        s = lines[j].strip()
        if s.startswith("tcp_ports"):
            lines[j] = f"tcp_ports = {tcp}"; have_tcp = True
        elif s.startswith("udp_ports"):
            lines[j] = f"udp_ports = {udp}"; have_udp = True
    ins = []
    if not have_tcp:
        ins.append(f"tcp_ports = {tcp}")
    if not have_udp:
        ins.append(f"udp_ports = {udp}")
    if ins:
        lines[end:end] = ins
with open(path, "w", encoding="utf-8") as f:
    f.write("\n".join(lines) + "\n")
print("[update] config [network.gateway] set (no duplicate section)")
PY
log "config patched"

# 5. idempotent RUST_LOG=info systemd drop-in ---------------------------------
mkdir -p "$OVERRIDE_DIR"
cat > "$OVERRIDE_CONF" <<'EOF'
[Service]
Environment=RUST_LOG=info
EOF
log "systemd override set (RUST_LOG=info)"

# 6. check-config + single restart --------------------------------------------
if [[ -n "$RUN_AS" ]] && id "$RUN_AS" >/dev/null 2>&1; then
  sudo -u "$RUN_AS" "$BIN_PATH" check-config --config "$CONFIG" || { fail "check-config failed"; exit 1; }
else
  "$BIN_PATH" check-config --config "$CONFIG" || { fail "check-config failed"; exit 1; }
fi
log "check-config OK"

systemctl daemon-reload
systemctl restart "$SERVICE"
sleep 1
systemctl is-active --quiet "$SERVICE" || { fail "service not active"; exit 1; }
ss -ltn 2>/dev/null | grep -q ":$BACKEND_PORT " || { fail "nothing LISTENing on $BACKEND_PORT"; exit 1; }
log "service active and LISTENing on $BACKEND_PORT"

# 7. TLS handshake through HAProxy (SNI) --------------------------------------
if command -v openssl >/dev/null 2>&1; then
  SNI_OPT=(); [[ -n "$PUBLIC_HOST" ]] && SNI_OPT=(-servername "$PUBLIC_HOST")
  if echo | openssl s_client -connect "127.0.0.1:$HAPROXY_PORT" "${SNI_OPT[@]}" 2>/dev/null | grep -q 'BEGIN CERTIFICATE'; then
    log "TLS handshake through HAProxy :$HAPROXY_PORT OK"
  else
    fail "TLS handshake through HAProxy :$HAPROXY_PORT failed"; exit 1
  fi
fi

trap - EXIT
log "UPDATE COMPLETE"
log "  binary:  $BIN_PATH"
log "  sha256:  $NEW_SHA"
log "  config:  $CONFIG ([network.gateway] tcp=$GW_TCP_PORTS udp=$GW_UDP_PORTS)"
log "  log:     RUST_LOG=info (journalctl -u $SERVICE)"
log "  backup:  $BACKUP_DIR"
log "  rollback: sudo cp -a $BACKUP_DIR/sstp-usernet.bak $BIN_PATH && sudo cp -a $BACKUP_DIR/config.toml.bak $CONFIG && sudo rm -rf $OVERRIDE_DIR && sudo systemctl daemon-reload && sudo systemctl restart $SERVICE"