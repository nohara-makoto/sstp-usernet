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