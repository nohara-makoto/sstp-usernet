# OCI/Docker 実行環境での sstp-usernet 試験手順書

## 概要

sstp-usernet を非特権 OCI コンテナ（scratch ベース、musl 完全静的リンク、非root、cap-drop ALL、read-only root filesystem、no-new-privileges、TUN/TAP なし、ホストネットワーク不要、証明書・設定の外部マウント）として動作させるための試験手順。

## 前提条件

- ホストに Docker または Podman がインストールされていること
- 対象アーキテクチャの musl 静的バイナリ `sstp-usernet` がビルド済みであること
- 設定・認証・TLS ファイルがホストのディレクトリに存在すること
- 試験用の独立クライアント（sstpc+pppd または同等）が利用可能であること

## ステップ 1: 静的バイナリの検証

```bash
# ビルド済みバイナリのパス
BIN=target/x86_64-unknown-linux-musl/release/sstp-usernet

# 静的リンク確認
file "$BIN"
# 期待: ELF 64-bit LSB pie executable, x86-64, static-pie linked, stripped

readelf -lW "$BIN" | grep -i interp && echo "FAIL: PT_INTERP found" || echo "PASS: no PT_INTERP"
readelf -dW "$BIN" | grep -i needed && echo "FAIL: DT_NEEDED found" || echo "PASS: no DT_NEEDED"

sha256sum "$BIN"
# 期待値と一致すること
```

## ステップ 2: コンテナイメージのビルド

```bash
# ステップ用ディレクトリの作成
mkdir -p /tmp/sstp-oci-test
cp target/x86_64-unknown-linux-musl/release/sstp-usernet /tmp/sstp-oci-test/

cat > /tmp/sstp-oci-test/Dockerfile <<'EOF'
FROM scratch
COPY sstp-usernet /sstp-usernet
USER 65532:65532
EXPOSE 8443/tcp
ENTRYPOINT ["/sstp-usernet"]
CMD ["serve", "--config", "/config/config.toml"]
EOF

# イメージのビルド
docker build -t sstp-usernet:test /tmp/sstp-oci-test/
# または podman
# podman build -t sstp-usernet:test /tmp/sstp-oci-test/
```

## ステップ 3: コンテナの起動と基本確認

```bash
# 設定ディレクトリの準備（設定・認証・TLS ファイルを含む）
# config/ ディレクトリに config.toml, users.toml, fullchain.pem, privkey.pem を配置

docker run -d \
  --name sstp-usernet-test \
  --cap-drop=ALL \
  --security-opt=no-new-privileges \
  --read-only \
  -p 127.0.0.1:8443:8443/tcp \
  -v "$PWD/config:/config:ro" \
  sstp-usernet:test

# プロセス状態確認
docker ps --filter "name=sstp-usernet-test"

# LISTEN 確認
ss -ltn | grep 8443

# TLS ハンドシェイク確認（SNI）
openssl s_client -connect 127.0.0.1:8443 -servername localhost </dev/null 2>/dev/null | grep 'BEGIN CERTIFICATE'

# コンテナの停止
docker stop sstp-usernet-test
docker rm sstp-usernet-test
```

## ステップ 3: 独立クライアントからの接続確認

Windows 標準 SSTP クライアントまたは独立した sstpc+pppd クライアントを使用して、以下を確認する：

1. SSTP 接続確立（TLS 終端、MS-CHAPv2 認証、Crypto Binding、IPCP）
2. 仮想 IP アドレスの割り当て
3. 仮想ゲートウェイ（10.100.0.1）への ping
4. 内部 TCP/UDP 通信（2 台クライアント間）
5. 外部 TCP/UDP 通信（中継）
6. アイドル状態での接続維持（10 分以上）

## ステップ 4: 証明書ホットリロード試験

1. 証明書・秘密鍵ファイルを更新
2. コンテナの設定ディレクトリに反映
3. 新規 TLS 接続が更新された証明書を使用することを確認
4. 既存接続は影響を受けないことを確認

## 期待結果

| 項目 | 期待結果 |
|------|----------|
| イメージビルド | 成功（scratch ベース、サイズ数 MB） |
| コンテナ起動 | 非root ユーザーで起動、エラーなし |
| 8443 LISTEN | 127.0.0.1:8443 でリッスン |
| TLS ハンドシェイク | 証明書が返される、エラーなし |
| SSTP 接続 | Windows 標準クライアントで接続成功 |
| 仮想 IP | 10.100.0.0/24 プールから割り当て |
| 内部通信 | 2 台クライアント間で TCP/UDP/ping 成功 |
| 外部通信 | 外部サーバーへの TCP/UDP 中継成功 |
| 証明書ホットリロード | 新規接続に新証明書が反映、既存接続は維持 |

## 制限事項

- 本 VPS 環境では docker/podman/nerdctl が存在しないため、本手順は未実行
- 別の Docker/Podman 環境で実行すること
- 実クラスタ（Kubernetes）での試験は未実施

## 関連ファイル

- `deploy/oci_test.sh`: 自動化スクリプト（同様の手順）
- `deploy/apply-phase6b.sh`:  root 一括更新スクリプト
- `deploy/stage/sstp-usernet`: 訓練済み静的バイナリ
- `deploy/stage/sstp-usernet.sha256`: SHA-256 検証用