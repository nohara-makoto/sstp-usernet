#!/usr/bin/env bash
# sstp-usernet バイナリ交換専用スクリプト（root 一括実行）
#
# 処理範囲（これ以外は一切変更しない）:
#   1. 新旧バイナリのSHA-256確認（EXPECTED_SHA は必須）
#   2. 新バイナリの静的リンク検証（PT_INTERP=0, DT_NEEDED=0、readelf 失敗は失敗扱い）
#   3. 旧バイナリの安全なバックアップ（正確なパス指定、ワイルドカード禁止、SHA-256 確認）
#   4. 既存設定を用いた実行ユーザー権限でのcheck-config（root へのフォールバック禁止）
#   5. 新バイナリのアトミックな置換（同一ディレクトリ内の一時ファイルへ書き込み → mv）
#   6. sstp-usernetサービスの再起動
#   7. MainPIDおよび実行中バイナリのSHA-256確認
#   8. サービス状態・待受ポート確認
#   9. 正しいSNIホスト名を指定したTLS証明書検証（openssl -verify_return_error -verify_hostname、タイムアウト付き）
#   10. 異常時の旧バイナリ復元・再起動・復旧確認（アトミック置換、|| true なし）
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
#   PUBLIC_HOST=                    SNI ホスト名（未設定時は TLS 検証をスキップ）
#   EXPECTED_SHA=<sha256>           新バイナリの必須 SHA-256（未指定時はエラー）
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

if [[ -z "$EXPECTED_SHA" ]]; then
  echo "ERROR: EXPECTED_SHA is required" >&2
  echo "usage: sudo EXPECTED_SHA=<sha> $0 /path/to/new/sstp-usernet" >&2
  exit 2
fi

NEW_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"

if [[ "$NEW_SHA" != "$EXPECTED_SHA" ]]; then
  echo "FAIL: new binary SHA-256 mismatch" >&2
  echo "  expected: $EXPECTED_SHA" >&2
  echo "  got:      $NEW_SHA" >&2
  exit 1
fi

TS="$(date +%Y%m%d-%H%M%S)"
BACKUP_DIR="${BACKUP_DIR:-/var/backups/sstp-usernet-bin-$TS}"
BACKUP_BIN="${BACKUP_DIR}/sstp-usernet.bak"

log()  { echo "[bin-replace] $*"; }
fail() { echo "[bin-replace][FAIL] $*" >&2; }

log "new binary:   $NEW_BIN"
log "new sha256:   $NEW_SHA (expected: $EXPECTED_SHA)"

# 2. 静的リンク検証（readelf の実行失敗は失敗扱い）
if ! readelf -lW "$NEW_BIN" >/dev/null 2>&1; then
  fail "readelf failed on new binary (not a valid ELF or file unreadable)"
  exit 1
fi
if readelf -lW "$NEW_BIN" | grep -q 'INTERP'; then
  fail "new binary has PT_INTERP (not static)"
  exit 1
fi
if readelf -dW "$NEW_BIN" | grep -q 'NEEDED'; then
  fail "new binary has DT_NEEDED (not static)"
  exit 1
fi
log "static linkage OK"

# 3. 旧バイナリのバックアップ（正確なパス、ワイルドカード禁止）
mkdir -p "$BACKUP_DIR"
if [[ -f "$BIN_PATH" ]]; then
  CURRENT_SHA="$(sha256sum "$BIN_PATH" | awk '{print $1}')"
  log "current binary: $BIN_PATH (sha256=$CURRENT_SHA)"
  if ! cp -a "$BIN_PATH" "$BACKUP_BIN"; then
    fail "failed to backup current binary to $BACKUP_BIN"
    exit 1
  fi
  BACKUP_SHA="$(sha256sum "$BACKUP_BIN" | awk '{print $1}')"
  if [[ "$BACKUP_SHA" != "$CURRENT_SHA" ]]; then
    fail "backup SHA-256 mismatch (original=$CURRENT_SHA, backup=$BACKUP_SHA)"
    exit 1
  fi
  log "backed up binary -> $BACKUP_BIN (sha256=$BACKUP_SHA)"
else
  log "no existing binary at $BIN_PATH (fresh install)"
  CURRENT_SHA=""
fi

ROLLBACK_ARMED=0
rollback() {
  if [[ "$ROLLBACK_ARMED" -ne 1 ]]; then return; fi
  echo "[bin-replace][rollback] restoring previous binary" >&2
  if [[ -f "$BACKUP_BIN" ]]; then
    # アトミック置換：BIN_PATHと同じディレクトリ内の一時ファイルへ書き込み → mv
    RB_TMP="${BIN_DIR}/.sstp-usernet.rollback.tmp.$$"
    if ! cp -a "$BACKUP_BIN" "$RB_TMP"; then
      echo "[bin-replace][rollback] FAILED: cannot copy backup to temp" >&2
      return 1
    fi
    if ! mv -f "$RB_TMP" "$BIN_PATH"; then
      echo "[bin-replace][rollback] FAILED: cannot move temp to $BIN_PATH" >&2
      rm -f "$RB_TMP" || true
      return 1
    fi
    if ! chmod 0755 "$BIN_PATH"; then
      echo "[bin-replace][rollback] FAILED: cannot chmod $BIN_PATH" >&2
      return 1
    fi
    if ! chown root:root "$BIN_PATH"; then
      echo "[bin-replace][rollback] FAILED: cannot chown $BIN_PATH" >&2
      return 1
    fi
    if ! systemctl restart "$SERVICE"; then
      echo "[bin-replace][rollback] FAILED: systemctl restart failed" >&2
      return 1
    fi
    sleep 1
    if ! systemctl is-active --quiet "$SERVICE"; then
      echo "[bin-replace][rollback] FAILED: service not active after restart" >&2
      return 1
    fi
    RB_PID="$(systemctl show -p MainPID --value "$SERVICE" 2>/dev/null || echo "")"
    RB_SHA="$(sha256sum /proc/${RB_PID}/exe 2>/dev/null | awk '{print $1}' || echo "unavailable")"
    echo "[bin-replace][rollback] restored: PID=$RB_PID, sha256=$RB_SHA" >&2
    if [[ -n "$CURRENT_SHA" && "$RB_SHA" != "$CURRENT_SHA" ]]; then
      echo "[bin-replace][rollback] FAILED: restored binary SHA-256 ($RB_SHA) differs from original ($CURRENT_SHA)" >&2
      return 1
    fi
    if ! ss -ltn 2>/dev/null | grep -q ":${BACKEND_PORT} "; then
      echo "[bin-replace][rollback] FAILED: nothing LISTENing on port $BACKEND_PORT after rollback" >&2
      return 1
    fi
    echo "[bin-replace][rollback] previous binary restored; service restarted; LISTEN on port $BACKEND_PORT" >&2
    return 0
  else
    echo "[bin-replace][rollback] no backup binary found" >&2
    return 1
  fi
}
trap 'rc=$?; if [[ $rc -ne 0 ]]; then rollback; fi' EXIT

# 4. 実行ユーザー権限でのcheck-config（新バイナリで、フォールバック禁止）
log "running check-config as $RUN_AS ..."
if ! id "$RUN_AS" >/dev/null 2>&1; then
  fail "run-as user '$RUN_AS' does not exist"
  exit 1
fi

# ホームディレクトリのアクセス権が問題になる場合に備え、安全なステージング先を使用する
# check-config は設定ファイルとTLSファイルを読むだけなので、一時ディレクトリで実行可能
CHECK_TMPDIR="$(mktemp -d)"
trap 'rc=$?; rm -rf "$CHECK_TMPDIR"; if [[ $rc -ne 0 ]]; then rollback; fi' EXIT
if ! sudo -u "$RUN_AS" "$NEW_BIN" check-config --config "$CONFIG" >"$CHECK_TMPDIR/check-config.out" 2>&1; then
  cat "$CHECK_TMPDIR/check-config.out" >&2
  fail "check-config failed as $RUN_AS"
  exit 1
fi
log "check-config OK (as $RUN_AS)"

# 5. 新バイナリのアトミックな置換（同一ディレクトリ内の一時ファイルへ書き込み → mv）
ROLLBACK_ARMED=1
BIN_DIR="$(dirname "$BIN_PATH")"
NEW_TMP="${BIN_DIR}/.sstp-usernet.new.$$"
if ! cp -a "$NEW_BIN" "$NEW_TMP"; then
  fail "failed to copy new binary to temp file $NEW_TMP"
  exit 1
fi
if ! chmod 0755 "$NEW_TMP"; then
  fail "failed to chmod $NEW_TMP"
  rm -f "$NEW_TMP" || true
  exit 1
fi
if ! chown root:root "$NEW_TMP"; then
  fail "failed to chown $NEW_TMP"
  rm -f "$NEW_TMP" || true
  exit 1
fi
NEW_TMP_SHA="$(sha256sum "$NEW_TMP" | awk '{print $1}')"
if [[ "$NEW_TMP_SHA" != "$NEW_SHA" ]]; then
  fail "temp file SHA-256 mismatch (expected $NEW_SHA, got $NEW_TMP_SHA)"
  rm -f "$NEW_TMP" || true
  exit 1
fi
if ! mv -f "$NEW_TMP" "$BIN_PATH"; then
  fail "failed to move new binary to $BIN_PATH"
  rm -f "$NEW_TMP" || true
  exit 1
fi
log "installed new binary -> $BIN_PATH (atomic move)"

# 6. サービスの再起動（daemon-reload は実行しない）
if ! systemctl restart "$SERVICE"; then
  fail "systemctl restart $SERVICE failed"
  exit 1
fi
sleep 1

# 7. サービス状態・MainPID・実行中バイナリのSHA-256確認
if ! systemctl is-active --quiet "$SERVICE"; then
  fail "service $SERVICE is not active after restart"
  exit 1
fi
MAIN_PID="$(systemctl show -p MainPID --value "$SERVICE")"
if [[ -z "$MAIN_PID" || "$MAIN_PID" == "0" ]]; then
  fail "failed to get MainPID for $SERVICE"
  exit 1
fi
RUNNING_BIN_SHA="$(sha256sum "/proc/${MAIN_PID}/exe" 2>/dev/null | awk '{print $1}' || echo "unavailable")"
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

# 9. SNIホスト名を指定したTLS証明書検証（verify_hostname + verify_return_error、外部timeoutコマンド、終了コード判定）
if [[ -n "$PUBLIC_HOST" ]]; then
  if ! command -v openssl >/dev/null 2>&1; then
    fail "openssl not found; cannot verify TLS handshake"
    exit 1
  fi
  if ! timeout 10 openssl s_client -connect "127.0.0.1:${HAPROXY_PORT}" -servername "$PUBLIC_HOST" -verify_return_error -verify_hostname "$PUBLIC_HOST" </dev/null 2>/dev/null | grep -q 'BEGIN CERTIFICATE'; then
    fail "TLS handshake through HAProxy :$HAPROXY_PORT (SNI=$PUBLIC_HOST) failed"
    exit 1
  fi
  log "TLS handshake through HAProxy :$HAPROXY_PORT (SNI=$PUBLIC_HOST) OK"
fi

trap - EXIT
log "BINARY REPLACEMENT COMPLETE"
log "  binary:       $BIN_PATH"
log "  sha256:       $NEW_SHA"
log "  backup:       $BACKUP_BIN"
log "  rollback:     sudo install -m 0755 -o root -g root $BACKUP_BIN $BIN_PATH && sudo systemctl restart $SERVICE"
log "  rollback log: sudo journalctl -u $SERVICE -n 50 --no-pager"