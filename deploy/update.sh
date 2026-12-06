#!/usr/bin/env bash
# sstp-usernet protected update with SHA-256 verification, backup and rollback.
#
# Run ONCE as root (via sudo). It:
#   1. verifies the staged binary (static ELF + optional SHA-256),
#   2. backs up the current binary and config.toml,
#   3. installs the new binary (root:root 0755),
#   4. runs check-config (as the service user if possible),
#   5. restarts the service and verifies it is active + LISTENing,
#   6. verifies a TLS handshake through the local HAProxy (SNI),
#   7. ROLLS BACK to the previous binary/config on any failure.
#
# It NEVER modifies users.toml, certificates or private keys.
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
#
# Usage:
#   sudo EXPECTED_SHA=<sha> deploy/update.sh /path/to/staged/sstp-usernet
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

TS="$(date +%Y%m%d-%H%M%S)"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/sstp-usernet-$TS}"
NEW_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"

log()  { echo "[update] $*"; }
fail() { echo "[update][FAIL] $*" >&2; }

log "new binary:   $NEW_BIN"
log "new sha256:   $NEW_SHA"

# 1. verify staged binary -----------------------------------------------------
if [[ -n "$EXPECTED_SHA" && "$EXPECTED_SHA" != "$NEW_SHA" ]]; then
  fail "SHA-256 mismatch (expected $EXPECTED_SHA, got $NEW_SHA)"
  exit 1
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
if [[ -f "$BIN_PATH" ]]; then
  cp -a "$BIN_PATH" "$BACKUP_DIR/sstp-usernet.bak"
  log "backed up binary -> $BACKUP_DIR/sstp-usernet.bak"
else
  log "no existing binary at $BIN_PATH (fresh install)"
fi
if [[ -f "$CONFIG" ]]; then
  cp -a "$CONFIG" "$BACKUP_DIR/config.toml.bak"
  log "backed up config -> $BACKUP_DIR/config.toml.bak"
fi

# Rollback is armed only after we start changing the live system.
ROLLBACK_ARMED=0
rollback() {
  if [[ "$ROLLBACK_ARMED" -ne 1 ]]; then return; fi
  echo "[update][rollback] restoring previous state" >&2
  if [[ -f "$BACKUP_DIR/sstp-usernet.bak" ]]; then
    install -m 0755 -o root -g root "$BACKUP_DIR/sstp-usernet.bak" "$BIN_PATH" || true
  fi
  if [[ -f "$BACKUP_DIR/config.toml.bak" ]]; then
    cp -a "$BACKUP_DIR/config.toml.bak" "$CONFIG" || true
  fi
  systemctl restart "$SERVICE" >/dev/null 2>&1 || true
  echo "[update][rollback] previous binary/config restored; service restarted" >&2
}
trap 'rc=$?; if [[ $rc -ne 0 ]]; then rollback; fi' EXIT

# 3. install new binary -------------------------------------------------------
ROLLBACK_ARMED=1
install -m 0755 -o root -g root "$NEW_BIN" "$BIN_PATH"
log "installed new binary -> $BIN_PATH"

# 4. check-config (no sockets opened) ----------------------------------------
if [[ -n "$RUN_AS" ]] && id "$RUN_AS" >/dev/null 2>&1; then
  if ! sudo -u "$RUN_AS" "$BIN_PATH" check-config --config "$CONFIG"; then
    fail "check-config failed"; exit 1
  fi
else
  if ! "$BIN_PATH" check-config --config "$CONFIG"; then
    fail "check-config failed"; exit 1
  fi
fi
log "check-config OK"

# 5. restart + verify active + LISTEN ----------------------------------------
systemctl restart "$SERVICE"
sleep 1
if ! systemctl is-active --quiet "$SERVICE"; then
  fail "service $SERVICE is not active after restart"; exit 1
fi
if ! ss -ltn 2>/dev/null | grep -q ":$BACKEND_PORT "; then
  fail "nothing LISTENing on port $BACKEND_PORT"; exit 1
fi
log "service active and LISTENing on $BACKEND_PORT"

# 6. TLS handshake through HAProxy (SNI) -------------------------------------
if command -v openssl >/dev/null 2>&1; then
  SNI_OPT=()
  [[ -n "$PUBLIC_HOST" ]] && SNI_OPT=(-servername "$PUBLIC_HOST")
  if echo | openssl s_client -connect "127.0.0.1:$HAPROXY_PORT" "${SNI_OPT[@]}" 2>/dev/null \
       | grep -q 'BEGIN CERTIFICATE'; then
    log "TLS handshake through HAProxy :$HAPROXY_PORT OK"
  else
    fail "TLS handshake through HAProxy :$HAPROXY_PORT failed"; exit 1
  fi
else
  log "openssl not found; skipping HAProxy TLS check"
fi

# success ---------------------------------------------------------------------
trap - EXIT
log "UPDATE COMPLETE"
log "  binary:  $BIN_PATH"
log "  sha256:  $NEW_SHA"
log "  backup:  $BACKUP_DIR"
log "  rollback: sudo cp -a $BACKUP_DIR/sstp-usernet.bak $BIN_PATH && sudo systemctl restart $SERVICE"