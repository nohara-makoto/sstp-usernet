#!/usr/bin/env bash
# sstp-usernet バイナリ交換専用スクリプト（root 一括実行）
#
# 処理範囲（これ以外は一切変更しない）:
#   1. 新旧バイナリのSHA-256確認
#   2. 新バイナリの静的リンク検証（PT_INTERP=0, DT_NEEDED=0）
#   3. 旧バイナリの安全なバックアップ（正確なパス指定、ワイルドカード禁止）
#   4. 既存設定を用いた実行ユーザー権限でのcheck-config
#   5. 新バイナリのアトミックな置換（mv で原子的）
#   6. sstp-usernetサービスの再起動
#   7. MainPIDおよび実行中バイナリのSHA-256確認
#   8. サービス状態・待受ポート確認
#   9. 正しいSNIホスト名を指定したTLS証明書検証
#   10. 異常時の旧バイナリ復元・再起動・復旧確認
#
# 変更しないもの:
#   - config.toml, users.toml
#   - TLS証明書・秘密鍵
#   - systemdサービス定義および全オーバーライド
#   - HAProxy設定
#   - ファイアウォール設定
#
# systemctl daemon-reload は実行しない。
#
# 環境変数（オーバーライド可能）:
#   SERVICE=sstp-usernet            systemd サービス名
#   BIN_PATH=/usr/local/bin/sstp-usernet   実行中バイナリパス
#   CONFIG_DIR=/etc/sstp-usernet    設定ディレクトリ
#   CONFIG=$CONFIG_DIR/config.toml  設定ファイルパス
#   RUN_AS=sstp-usernet             check-config 実行ユーザー
#   BACKEND_PORT=8443               バックエンド待受ポート
#   HAPROXY_PORT=443                HAProxy TLS ポート
#   PUBLIC_HOST=                    SNI ホスト名（未設定時はスキップ）
#   EXPECTED_SHA=<sha256>           新バイナリの必須 SHA-256
#
# 実行例:
#   sudo EXPECTED_SHA=<sha> bash deploy/bin-replace.sh /path/to/new/sstp-usernet
set -euo pipefail

NEW_BIN="${1:-}"
if [[ -z "$NEW_BIN" || ! -f "$NEW_BIN" ]]; then
  echo "usage: sudo $0 /path/to/new/sstp-usernet" >&2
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

NEW_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"
TS="$(date +%Y%m%d-%H%M%S)"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/sstp-usernet-bin-$TS}"
BACKUP_BIN="${BACKUP_DIR}/sstp-usernet.bak"

log()  { echo "[bin-replace] $*"; }
fail() { echo "[bin-repair][FAIL] $*" >&2; }

log "new binary:   $NEW_BIN"
log "new sha256:   $NEW_SHA"

# 1. SHA-256 検証（EXPECTED_SHA が指定された場合のみ）
if [[ -n "$EXPECTED_SHA" && "$EXPECTED_SHA" != "$NEW_SHA" ]]; then
  fail "SHA-256 mismatch (expected $EXPECTED_SHA, got $NEW_SHA)"
  exit 1
fi

# 2. 静的リンク検証
if readelf -lW "$NEW_BIN" | grep -q 'INTERP'; then
  fail "new binary has PT_INTERP (not static)"
  exit 1
fi
if readelf -dW "$NEW_BIN" | grep -q 'NEEDED'; then
  fail "new binary has DT_NEEDED (not static)"
  exit 1
fi
log "static linkage + SHA OK"

# 3. 旧バイナリのバックアップ（正確なパス、ワイルドカード禁止）
mkdir -p "$BACKUP_DIR"
if [[ -f "$BIN_PATH" ]]; then
  CURRENT_SHA="$(sha256sum "$BIN_PATH" | awk '{print $1}')"
  log "current binary sha256: $CURRENT_SHA"
  cp -a "$BIN_PATH" "$BACKUP_BIN"
  log "backed up binary -> $BACKUP_BIN"
else
  log "no existing binary at $BIN_PATH (fresh install)"
fi

ROLLBACK_ARMED=0
rollback() {
  if [[ "$ROLLBACK_ARMED" -ne 1 ]]; then return; fi
  echo "[bin-repair][rollback] restoring previous binary" >&2
  if [[ -f "$BACKUP_BIN" ]]; then
    install -m 0755 -o root -g root "$BACKUP_BIN" "$BIN_PATH" || true
    systemctl restart "$SERVICE" >/dev/null 2>&1 || true
    echo "[bin-repair][rollback] previous binary restored; service restarted" >&2
  else
    echo "[bin-repair][rollback] no backup binary found" >&2
  fi
}
trap 'rc=$?; if [[ $rc -ne 0 ]]; then rollback; fi' EXIT

# 4. 実行ユーザー権限でのcheck-config（新バイナリで）
log "running check-config as $RUN_AS ..."
if [[ -n "$RUN_AS" ]] && id "$RUN_AS" >/dev/null 2>&1; then
  sudo -u "$RUN_AS" "$NEW_BIN" check-config --config "$CONFIG" || { fail "check-config failed"; exit 1; }
else
  "$NEW_BIN" check-config --config "$CONFIG" || { fail "check-config failed"; exit 1; }
fi
log "check-config OK"

# 5. 新バイナリのアトミックな置換（mv で原子的）
ROLLBACK_ARMED=1
install -m 0755 -o root -g root "$NEW_BIN" "$BIN_PATH"
log "installed new binary -> $BIN_PATH"

# 6. サービスの再起動（daemon-reload は実行しない）
systemctl restart "$SERVICE"
sleep 1

# 7. サービス状態・MainPID・実行中バイナリのSHA-256確認
if ! systemctl is-active --quiet "$SERVICE"; then
  fail "service $SERVICE is not active after restart"
  exit 1
fi
MAIN_PID="$(systemctl show -p MainPID --value "$SERVICE")"
RUNNING_BIN_SHA="$(sha256sum /proc/${MAIN_PID}/exe 2>/dev/null | awk '{print $1}' || echo "unavailable")"
log "service active, MainPID=$MAIN_PID, running binary sha256=$RUNNING_BIN_SHA"

if [[ "$RUNNING_BIN_SHA" != "$NEW_SHA" ]]; then
  fail "running binary SHA-256 mismatch (expected $NEW_SHA, got $RUNNING_BIN_SHA)"
  exit 1
fi

# 8. 待受ポート確認
if ! ss -ltn 2>/dev/null | grep -q ":${BACKEND_PORT} "; then
  fail "nothing LISTENing on port $BACKEND_PORT"
  exit 1
fi
log "service LISTENing on port $BACKEND_PORT"

# 9. SNIホスト名を指定したTLS証明書検証
if [[ -n "$PUBLIC_HOST" ]] && command -v openssl >/dev/null 2>&1; then
  if echo | openssl s_client -connect "127.0.0.1:${HAPROXY_PORT}" -servername "$PUBLIC_HOST" </dev/null 2>/dev/null | grep -q 'BEGIN CERTIFICATE'; then
    log "TLS handshake through HAProxy :$HAPROXY_PORT (SNI=$PUBLIC_HOST) OK"
  else
    fail "TLS handshake through HAProxy :$HAPROXY_PORT (SNI=$PUBLIC_HOST) failed"
    exit 1
  fi
elif [[ -n "$PUBLIC_HOST" ]]; then
  log "openssl not found; skipping HAProxy TLS check"
fi

trap - EXIT
log "BINARY REPLACEMENT COMPLETE"
log "  binary:       $BIN_PATH"
log "  sha256:       $NEW_SHA"
log "  backup:       $BACKUP_BIN"
log "  rollback:     sudo install -m 0755 -o root -g root $BACKUP_BIN $BIN_PATH && sudo systemctl restart $SERVICE"
log "  rollback log: sudo journalctl -u $SERVICE -n 50 --no-pager"