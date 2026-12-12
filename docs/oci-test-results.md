# Rootless OCI test results (sstp-usernet)

- 実施日: 2026-12-12
- 作業開始時点 commit: `9348f5abdf794b02b664676a071fb62349440d9b`
- 実行環境: `docs/oci-test-environment.md`（rootless Podman 4.9.3 / pasta + slirp4netns）
- 再実行: `bash tests/oci/run-all.sh`

判定凡例: **PASS** 実施して成功 / **FAIL** 実施して失敗 / **BLOCKED** 環境要因で実施不可（成功扱いしない）/ **NOT RUN** 非特権条件では実施しない。

## 成果物識別子

| 項目 | 値 |
|---|---|
| Git commit（開始時） | `9348f5abdf794b02b664676a071fb62349440d9b` |
| ホスト静的バイナリ SHA-256 | `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`（7,504,448 bytes, static-pie, stripped） |
| OCI イメージ | `localhost/sstp-usernet:test` ID `cfe1e4ae1d2efb1fb4f0aa175aee54ba3c114a853d5c2b663021c90ea13d3420`（7,508,694 bytes） |
| イメージ digest | `sha256:74faa7c4ac7375bf3cb79e4f743ff12dd7a12d33da1e8a01b1d59082442a8e8e` |
| イメージ内バイナリ SHA-256 | ホストと一致（`e8096b…2c176`） |
| Alpine digest | `sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc` |
| python:3-alpine digest | `sha256:b46dfd4fb463bacd6f036b9d3aa7022cd407eefcee67e238ae25d8ce5817b4e3` |

## 静的リンク・非特権証跡

- `PT_INTERP` なし / `DT_NEEDED` なし（ホスト・イメージ内双方）: PASS、`ldd` は statically linked。
- イメージ USER `65532:65532`、ENTRYPOINT `/sstp-usernet`、CMD `serve --config /config/config.toml`。
- 製品コンテナ pid 1（ホスト `/proc` 実測）: `Uid/Gid 296603`（container 65532 のマップ先）、
  `CapPrm/CapEff/CapBnd 0000000000000000`、`NoNewPrivs: 1`、inspect `ReadonlyRootfs=true`。

## フェーズ別結果（個別実行）

| Phase | スクリプト | PASS | FAIL | BLOCKED |
|---|---|---:|---:|---:|
| A | `preflight.sh` | 15 | 0 | 0 |
| B | `build-image.sh` | 7 | 0 | 0 |
| C | `smoke-test.sh` | 13 | 0 | 0 |
| D | `network-test.sh` | 15 | 0 | 0 |
| E | `integration-test.sh` | 7 | 0 | 0 |
| F | `icmp-test.sh` | 16 | 0 | 0 |

合計 **73 PASS / 0 FAIL / 0 BLOCKED**。

### Phase A（環境再確認）

podman rootless、userns マッピング、ホスト Ping Socket 生成を確認。
pasta / slirp4netns 両方で非root・全Cap剥奪・NoNewPrivs・読取専用、
TCP(HTTPS)・DNS(UDP)・公開TCPポート到達を確認。
ICMP は両backendとも、許可rangeで **Ping Socket 生成＋実 Echo Reply**、
不許可range（指定 `1 0`、読戻し `65534 65534`）で **permission denied**。
生成可否と Reply 有無は区別して記録した。

### Phase B（製品イメージ）

既存 musl 成果物（再ビルドなし）から既存 `Dockerfile` でビルドし、
イメージ内バイナリ抽出して SHA-256 一致を確認。

### Phase C（基本動作.single image）

`--version` / `--help` / `phase0-selftest` / `phase1-poc` PASS。
`check-config`（コンテナ内）、`hash-password`（PTY、成功時TOML断片／
不一致時失敗・断片なし）、`init`（コンテナ内、0700/0600 を作成時モードで確認、
生成設定の `check-config` PASS）、`serve` + TLS検証、既定netnsでの
`external ICMP Echo disabled` 縮退ログ、graceful stop・資源回収を PASS。

### Phase D（独立通信基盤）

名前付きbridge: TCP echo+half-close、接続拒否、同時5接続、UDP echo、
UDP無応答タイムアウト、HTTP、制御DNS、ICMP許可/不許可を PASS
（決定的・インターネット非依存）。
pasta / slirp4netns 明示: HTTPS・DNS・公開ポートを両backend PASS
（外部確認として分離記録）。

### Phase E（SSTP回帰）

製品コンテナ（名前付きNW）＋ネイティブ同一ハーネス
（`tests/oci_client.rs` → `tests/common`）:

- TLS→HTTP→SSTP→LCP→MS-CHAPv2→Crypto Binding→IPCP→仮想IP割当: PASS
- 基本（内部ping、切断後再接続）、認証失敗（誤PW・未知ユーザー拒否後に正規継続）: PASS
- 2端末間 ICMP Echo 往復: PASS
- 外部TCP/UDP往復・制御DNS応答（VPN経由）: PASS
- ACL: ループバック宛て非中継＋セッション維持: PASS
  （送信元詐称・不正checksum等はネイティブ `usernet_integration` が担保）
- 終了処理: graceful stop、コンテナ除去: PASS

`sstpc`+`pppd` 独立クライアントは **NOT RUN**（TUN・CAP_NET_ADMIN・
/dev/ppp が必要で、rootless 非特権では実行不可。特権追加はしない。
CI `phase5-probe.yml` の既存経路は不変）。

### Phase F（ICMP行列）

| ID | Network | Ping Socket | auto | enabled | disabled |
|---|---|---|---|---|---|
| OCI-ICMP-01 | pasta | 不許可 | 縮退ログ・擬似Replyなし | 起動失敗 | 擬似Replyなし |
| OCI-ICMP-02 | pasta | 許可 | 実Reply | 実Reply | 擬似Replyなし |
| OCI-ICMP-03 | slirp4netns | 不許可 | 同上 | 起動失敗 | 擬似Replyなし |
| OCI-ICMP-04 | slirp4netns | 許可 | 実Reply | 実Reply | 擬似Replyなし |

全ケースでVPN内部ping維持を確認。実Reply時は元の
Identifier/Sequence/ペイロード復元を検証。
「Socket生成成功・外部無応答」は Alpine 較正で BLOCKED 判定する仕組みを実装。
今回は両backendで較正Replyが得られたため未発動（自動判定に委ねる）。
ICMP不可時のTCP/UDP継続は Phase E で担保。

## run-all.sh 通し実行の記録（2026-12-12）

初回通し実行では `integration/two-client` が1回だけ失敗した
（Bob セッション登録前の送信ウィンドウで Echo が未割当として
破棄される競合を、ハーネス側の再送リトライで解消）。
製品側の欠陥ではなく試験ハーネスのタイミング問題であり、
個別実行では再現しなかった。修正後の再実行結果は最終報告に記載する。
その他の5フェーズは通し実行でも全て PASS。

## 変更内容（今回）

製品コード（`src/`）は無変更。追加は試験基盤のみ:

- `tests/oci_client.rs`
- `tests/oci/{lib,preflight,build-image,smoke-test,network-test,icmp-test,integration-test,run-all}.sh`
- `tests/oci/{echo_server.py,net_client.py,README.md}`
- `docs/oci-test-environment.md`, `docs/oci-test-results.md`（本書）

## 未検証・BLOCKED・NOT RUN

| 項目 | 区分 | 理由・代替 |
|---|---|---|
| Windows標準SSTP実機 | BLOCKED | 実機なし（従来どおり） |
| sstpc+pppd（OCI内） | NOT RUN | TUN/特権が必要。CI phase5-probe が代替 |
| Kubernetes実クラスタ | BLOCKED | ランタイムなし。ファイル置換で代替 |
| ホスト ping_group_range 恒常化 | BLOCKED | 一時設定。再起動で失われれば較正が自動で BLOCKED 化 |
| init `existing` モード（OCI） | NOT RUN | testモードを検証。existingはネイティブ試験が担保 |
| 証明書ホットリロード長期（OCI） | NOT RUN | ネイティブ `tls_generation` が担保。OCIはro読込まで |
| テストイメージ digest 固定 | NOT RUN | `latest` 使用しdigest記録。固定は推奨課題 |

## 再実行手順

```bash
bash tests/oci/run-all.sh
# 個別: preflight / build-image / smoke-test / network-test /
#       integration-test / icmp-test
# SSTP_BUILD=1 で再ビルド、OCI_PUBLISH_PORT / OCI_RESULTS_DIR で調整可
```
