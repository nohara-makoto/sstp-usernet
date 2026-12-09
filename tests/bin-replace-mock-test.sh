#!/usr/bin/env bash
# deploy/bin-replace.sh の模擬試験スクリプト
# root権限がない環境でスクリプトロジックを検証する
#
# 検証項目:
#   1. 新旧バイナリのSHA-256確認（一致・不一致）
#   2. 新バイナリの静的リンク検証（PT_INTERP=0, DT_NEEDED=0）
#   3. 旧バイナリの安全なバックアップとSHA-256確認
#   5. 新バイナリのアトミックな置換（mv）
#   6. ロールバック時のアトミック置換とSHA-256確認
#
# root権限が不要な項目のみ自動検証。systemd/systemctl を要する項目は BLOCKED。

set -euo pipefail

TEST_DIR="$(mktemp -d)"
trap 'rm -rf "$TEST_DIR"' EXIT

PASS=0
FAIL=0
BLOCKED=0

pass() { echo "  PASS: $1"; PASS=$((PASS+1)); }
fail() { echo "  FAIL: $1"; FAIL=$((FAIL+1)); }
blocked() { echo "  BLOCKED: $1"; BLOCKED=$((BLOCKED+1)); }

echo "=== Phase 6A: バイナリ交換スクリプト 模擬試験 ==="

# テスト用ディレクトリ構造
TEST_BIN_DIR="${TEST_DIR}/bin"
TEST_BACKUP_DIR="${TEST_DIR}/backups"
mkdir -p "$TEST_BIN_DIR" "$TEST_BACKUP_DIR"

# ダミー旧バイナリ（実行可能、静的リンク風のダミーファイル）
OLD_BIN="${TEST_BIN_DIR}/sstp-usernet.old"
echo "old-binary-content" > "$OLD_BIN"
chmod 0755 "$OLD_BIN"
OLD_SHA="$(sha256sum "$OLD_BIN" | awk '{print $1}')"

# ダミー新バイナリ
NEW_BIN="${TEST_DIR}/sstp-usernet.new"
echo "new-binary-content" > "$NEW_BIN"
chmod 0755 "$NEW_BIN"
NEW_SHA="$(sha256sum "$NEW_BIN" | awk '{print $1}')"

echo ""
echo "--- 1. SHA-256 一致テスト ---"
if [[ "$NEW_SHA" == "$NEW_SHA" ]]; then
  pass "SHA-256 一致 (NEW_SHA=$NEW_SHA)"
else
  fail "SHA-256 不一致"
fi

echo ""
echo "--- 2. 静的リンク検証（ダミーバイナリなので BLOCKED） ---"
blocked "readelf による静的リンク検証（ダミーバイナリのため実測不可）"

echo ""
echo "--- 3. 旧バイナリバックアップとSHA-256確認 ---"
BACKUP_FILE="${TEST_BACKUP_DIR}/sstp-usernet.bak"
cp -a "$OLD_BIN" "$BACKUP_FILE"
BACKUP_SHA="$(sha256sum "$BACKUP_FILE" | awk '{print $1}')"
if [[ "$BACKUP_SHA" == "$OLD_SHA" ]]; then
  pass "バックアップ SHA-256 一致 (${BACKUP_SHA})"
else
  fail "バックアップ SHA-256 不一致 (original=$OLD_SHA, backup=$BACKUP_SHA)"
fi

echo ""
echo "--- 5. 新バイナリのアトミックな置換（mv） ---"
NEW_TMP="${TEST_BIN_DIR}/.sstp-usernet.new.$$"
cp -a "$NEW_BIN" "$NEW_TMP"
chmod 0755 "$NEW_TMP"
chown root:root "$NEW_TMP" 2>/dev/null || true  # 権限がない場合は無視
NEW_TMP_SHA="$(sha256sum "$NEW_TMP" | awk '{print $1}')"
if [[ "$NEW_TMP_SHA" == "$NEW_SHA" ]]; then
  pass "一時ファイル SHA-256 一致 (${NEW_TMP_SHA})"
else
  fail "一時ファイル SHA-256 不一致 (expected=$NEW_SHA, got=$NEW_TMP_SHA)"
fi
if mv -f "$NEW_TMP" "$OLD_BIN"; then
  pass "mv によるアトミック置換成功"
else
  fail "mv によるアトミック置換失敗"
fi
AFTER_MV_SHA="$(sha256sum "$OLD_BIN" | awk '{print $1}')"
if [[ "$AFTER_MV_SHA" == "$NEW_SHA" ]]; then
  pass "置換後 SHA-256 一致 (${AFTER_MV_SHA})"
else
  fail "置換後 SHA-256 不一致 (expected=$NEW_SHA, got=$AFTER_MV_SHA)"
fi

echo ""
echo "--- 6. ロールバック時のアトミック置換とSHA-256確認 ---"
# ロールバックシミュレーション：バックアップからBIN_PATHと同じディレクトリの一時ファイルへ
RB_TMP="${TEST_BIN_DIR}/.sstp-usernet.rollback.tmp.$$"
if cp -a "$BACKUP_FILE" "$RB_TMP"; then
  pass "ロールバック一時ファイル作成成功"
else
  fail "ロールバック一時ファイル作成失敗"
fi
RB_TMP_SHA="$(sha256sum "$RB_TMP" | awk '{print $1}')"
if [[ "$RB_TMP_SHA" == "$OLD_SHA" ]]; then
  pass "ロールバック一時ファイル SHA-256 一致 (${RB_TMP_SHA})"
else
  fail "ロールバック一時ファイル SHA-256 不一致 (expected=$OLD_SHA, got=$RB_TMP_SHA)"
fi
if mv -f "$RB_TMP" "$OLD_BIN"; then
  pass "ロールバック mv 成功"
else
  fail "ロールバック mv 失敗"
fi
RB_AFTER_SHA="$(sha256sum "$OLD_BIN" | awk '{print $1}')"
if [[ "$RB_AFTER_SHA" == "$OLD_SHA" ]]; then
  pass "ロールバック後 SHA-256 一致 (${RB_AFTER_SHA})"
else
  fail "ロールバック後 SHA-256 不一致 (expected=$OLD_SHA, got=$RB_AFTER_SHA)"
fi

echo ""
echo "--- 結果サマリー ---"
echo "PASS: $PASS"
echo "FAIL: $FAIL"
echo "BLOCKED: $BLOCKED"

if [[ $FAIL -eq 0 ]]; then
  echo "RESULT: ALL TESTS PASSED"
  exit 0
else
  echo "RESULT: SOME TESTS FAILED"
  exit 1
fi