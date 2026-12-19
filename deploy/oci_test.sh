# OCIコンテナ実行試験スクリプト（sstp-usernet v0.1.0）

## 目的

sstp-usernet を非特権 OCI コンテナ（scratch ベース、musl 完全静的リンク、非root、cap-drop ALL、read-only rootfs、no-new-privileges、TUN/TAP なし、ホストネットワーク不要、証明書・設定の外部マウント）として動作させることを検証する。

## 前提

- ホストに Docker または Podman がインストールされていること。
- 対象アーキテクチャの musl 静的バイナリ `sstp-usernet` がビルド済みであること。
- 設定・認証・TLS ファイルがホストのディレクトリに存在すること。
- 現在の VPS ではコンテナランタイムが存在しないため、本スクリプトは **BLOCKED** 状態（実行不可）とし、別の Docker/Podman 環境で実行すること。

## 試験スクリプト

```bash
#!/usr/bin/env bash
# oci_test.sh: sstp-usernet OCI コンテナ実行試験
# 実行環境: Docker または Podman があるホスト
set -euo pipefail

CONTAINER_ENGINE="${CONTAINER_ENGINE:-docker}"  # docker または podman
IMAGE_NAME="sstp-usernet:test"
BIN_PATH="${BIN_PATH:-target/x86_64-unknown-linux-musl/release/sstp-usernet}"
CONFIG_DIR="${CONFIG_DIR:-$PWD/config}"
TEST_PORT="${TEST_PORT:-8443}"

echo "[oci-test] 1. binary static check"
if ! file "$BIN_PATH" | grep -q 'static-pie linked'; then
  echo "[oci-test][FAIL] not static-pie"; exit 1
fi
if readelf -lW "$BIN_PATH" | grep -q 'INTERP'; then
  echo "[oci-test][FAIL] has PT_INTERP"; exit 1
fi
if readelf -dW "$BIN_PATH" | grep -q 'NEEDED'; then
  echo "[oci-test][FAIL] has DT_NEEDED"; exit 1
fi
echo "[oci-test] static-pie OK"

echo "[oci-test] 2. build image"
cat > ${TMPDIR:-/home/makoto/build/tmp}/oci-test.Dockerfile <<'DOCKERFILE'
FROM scratch
COPY sstp-usernet /sstp-usernet
USER 65532:65532
EXPOSE 8443/tcp
ENTRYPOINT ["/sstp-usernet"]
CMD ["serve", "--config", "/config/config.toml"]
DOCKERFILE

cp "$BIN_PATH" ${TMPDIR:-/home/makoto/build/tmp}/sstp-usernet
$CONTAINER_ENGINE build -t "$IMAGE_NAME" -f ${TMPDIR:-/home/makoto/build/tmp}/oci-test.Dockerfile ${TMPDIR:-/home/makoto/build/tmp} \
  --build-arg BINARY=sstp-usernet

echo "[oci-test] 3. run non-privileged container"
CONTAINER_ID=$($CONTAINER_ENGINE run -d \
  --cap-drop=ALL \
  --security-opt=no-new-privileges \
  --read-only \
  -p "127.0.0.1:${TEST_PORT}:${TEST_PORT}/tcp" \
  -v "$CONFIG_DIR:/config:ro" \
  "$IMAGE_NAME")

echo "[oci-test] container started: $CONTAINER_ID"
sleep 2

echo "[oci-test] 4. check process state"
if ! $CONTAINER_ENGINE ps --filter "id=$CONTAINER_ID" --filter "status=running" | grep -q "$CONTAINER_ID"; then
  echo "[oci-test][FAIL] container not running"
  $CONTAINER_ENGINE logs "$CONTAINER_ID" || true
  exit 1
fi

echo "[oci-test] 5. check LISTEN on $TEST_PORT"
if ! ss -ltn 2>/dev/null | grep -q ":${TEST_PORT} "; then
  echo "[oci-test][FAIL] nothing LISTENing on $TEST_PORT"; exit 1
fi
echo "[oci-test] LISTEN OK"

echo "[oci-test] 6. TLS handshake via localhost"
if command -v openssl >/dev/null 2>&1; then
  if ! echo | openssl s_client -connect "127.0.0.1:${TEST_PORT}" -servername localhost </dev/null 2>/dev/null | grep -q 'BEGIN CERTIFICATE'; then
    echo "[oci-test][FAIL] TLS handshake failed"; exit 1
  fi
  echo "[oci-test] TLS handshake OK"
else
  echo "[oci-test] openssl not found; skipping TLS check"
fi

echo "[oci-test] 7. stop container"
$CONTAINER_ENGINE stop "$CONTAINER_ID" >/dev/null
$CONTAINER_ENGINE rm "$CONTAINER_ID" >/dev/null

echo "[oci-test] ALL PASS"
```

## 想定される実行環境での手順

```bash
# ホスト（Docker/Podman 環境）
chmod +x deploy/oci_test.sh
CONTAINER_ENGINE=podman ./deploy/oci_test.sh
# または
CONTAINER_ENGINE=docker ./deploy/oci_test.sh
```

## 結果記録

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| ビルド（scratch） | BLOCKED | コンテナランタイムなし |
| 非root / cap-drop ALL / read-only / no-new-privileges | BLOCKED | 同上 |
| 8443 LISTEN | BLOCKED | 同上 |
| TLS ハンドシェイク | BLOCKED | 同上 |

本 VPS では `docker`/`podman`/`nerdctl` いずれも存在しないため、上記は実行できず **BLOCKED** のまま。