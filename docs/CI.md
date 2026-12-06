# CI 構成と実行環境

sstp-usernet の CI は GitHub Actions ワークフローで構成する。低メモリの開発 VPS では
重いコンパイルと全回帰を実行せず、CI に委譲する。ワークフローは GitHub-hosted と
Self-hosted の双方で再利用できる。

## ワークフロー一覧

| ファイル | 役割 | 実行タイミング |
| --- | --- | --- |
| `.github/workflows/ci.yml` | 短時間の全回帰（fmt / clippy×2 / test-host / test-musl / fault-injection / release musl 静的検証 / 非特権コンテナ TLS） | push / PR |
| `.github/workflows/audit.yml` | `cargo audit` / `cargo deny check` / SBOM 生成 | push / PR / dispatch |
| `.github/workflows/phase5-probe.yml` | 独立クライアント結合（TLS/CHAP/CB/IPCP・内部・外部TCP/UDP・2端末・非特権コンテナ実通信） | push / PR / dispatch |
| `.github/workflows/soak.yml` | 長時間 Soak（繰り返し接続・切断・資源リーク） | dispatch のみ |

短時間の回帰（`ci.yml`）と長時間の品質保証（`soak.yml`）を分離し、不要な CI 消費を抑える。

## ランナー選択（GitHub-hosted / Self-hosted）

各ジョブの `runs-on` は次式で評価する:

```yaml
runs-on: ${{ vars.CI_RUNNER || 'ubuntu-latest' }}
```

- 既定（`CI_RUNNER` 未設定）は GitHub-hosted `ubuntu-latest`。
- Self-hosted を使う場合は、リポジトリ変数 `CI_RUNNER` にランナーのラベル（例: `self-hosted`）を設定する。
- ランナーのラベルは Self-hosted ランナー登録時に指定した値と一致させる。

## 必要ツール（ランナー側）

| ツール | 用途 |
| --- | --- |
| Rust 1.100.1（`rust-toolchain.toml` 固定）＋ `x86_64-unknown-linux-musl` ターゲット | ビルド・試験 |
| `musl-gcc`（musl-tools） | musl 静的リンク |
| `docker`（＋ `alpine/socat`, `python:3-alpine` イメージ取得可） | 非特権コンテナ試験 |
| `sstp-client`（sstpc）＋ `ppp`（pppd） | Phase 5 独立クライアント |
| `tcpdump`, `openssl`, `python3`, `iproute2` | 試験・診断 |
| `cargo-audit`, `cargo-deny`, `cargo-sbom` | 依存監査・SBOM |

## Self-hosted ランナー構築手順（例: Ubuntu 24.04）

```bash
# Docker（rootless 可）
sudo apt-get update
sudo apt-get install -y docker.io musl-tools tcpdump openssl python3 iproute2
# Rust（rust-toolchain.toml により 1.100.1 + musl が自動導入される）
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
# SSTP クライアント（テスト専用）
sudo apt-get install -y sstp-client ppp
# GitHub Actions ランナー登録（ラベル: self-hosted）
#   Settings > Actions > Runners > New self-hosted runner の手順に従う
```

Self-hosted ランナーでも `--cap-drop=ALL` / `no-new-privileges` / `read-only` の
非特権コンテナ試験を実行する。特権や追加 Capability は要求しない。

## 秘密情報

CI に秘密情報・APIキー・トークンを設定・記録しない。テスト証明書・認証情報は
使い捨て（CI 内で生成）とし、リポジトリに埋め込まない。

## 現在の制限

GitHub Actions の課金・支出上限により GitHub-hosted 実行が停止している場合は、
Self-hosted ランナー（`CI_RUNNER` 設定）で同一ワークフローを実行できる。
課金設定・リポジトリ公開範囲・ホストのセキュリティ設定は無断で変更しない。

## Soak（長時間試験）

- `soak.yml` は **Self-hosted 専用ラベル `sstp-soak`**（`vars.SOAK_RUNNER` で上書き可）で実行する。24h は GitHub-hosted のジョブ上限を超えるため。
- GitHub Actions の**個別ステップの `timeout-minutes` 上限は 360 分**。24h のサーバー連続稼働は、**サーバーを再起動せず** 4 つの連続ステップ（4×360 分）に分割して維持する。サーバーは 1 回だけ起動し、全ステップで同一 PID を検証する。
- ジョブ `timeout-minutes: 1500`。各 Soak ステップ `timeout-minutes: 360`。
- `GITHUB_TOKEN` は `actions/checkout` と最終アップロードのみ使用。Soak ステップは API 非使用。Self-hosted のジョブトークンはジョブ期間有効。証跡は `if: always()` でアップロード（`retention-days: 7`）。
- 終了時・異常終了時に `if: always()` の Cleanup で、コンテナ・pppd/sstpc・ppp0・追加ルートを除去する。

## Artifact / キャッシュ保持

- `actions/upload-artifact@v4` に `retention-days: 7` を設定（musl バイナリ・SBOM）。
- キャッシュは `actions/cache` の既定の未使用期限（7日）で自動退避する。容量を抑えるため target ディレクトリはキャッシュしない。

## CI 再開後の全回帰

- CI 再開後、**同一コミット**に対して `ci.yml`・`audit.yml`・`phase5-probe.yml` を実行し、全回帰の PASS/FAIL を記録する。
- 最終変更後の全回帰は現状 **未実施**（CI 課金エラー）。未検証を PASS として扱わない。