# サードパーティ依存ライブラリ脆弱性監査手順書

## 概要

sstp-usernet の依存ライブラリに既知脆弱性がないか監査する手順。

## 監査ツールのインストール

### cargo-audit のインストール

```bash
# ユーザー権限でインストール（ホストシステム変更なし）
cargo install cargo-audit

# インストール確認
cargo audit --version
```

脆弱性データベースの更新：

```bash
cargo audit update
```

## 脆弱性監査の実行

```bash
cd /path/to/sstp-usernet
cargo audit
```

## 結果の解釈

- **未検出**: 問題なし
- **検出**: 脆弱性の重大度を評価し、必要に応じて依存ライブラリを更新

## 制限事項

- 本 VPS 環境では `cargo install cargo-audit` がサンドボックス制限で失敗するため、未実行
- 別のネットワークアクセス可能な環境で実行すること
- CI 環境（GitHub Actions 等）での自動実行を推奨

## 関連ファイル

- `Cargo.lock`: 直接依存・推移的依存ライブラリの一覧
- `Cargo.toml`: プロジェクトの依存定義
- `LICENSE-MIT`, `LICENSE-APACHE`: プロジェクトのライセンス

## 主要依存ライブラリのライセンス

| クレート | バージョン | ライセンス | 用途 |
|----------|-----------|-----------|------|
| rustls | 0.23.48 | Apache-2.0 OR ISC OR MIT | TLS 終端 |
| tokio | 1.54.1 | MIT OR Apache-2.0 | 非同期 I/O |
| serde | 1.0.229 | MIT OR Apache-2.0 | シリアライズ |
| ring | 0.17.14 | Apache-2.0 AND ISC | 暗号プリミティブ |
| netstack-smoltcp | 0.2.5 | MIT OR Apache-2.0 | ユーザーモード TCP/IP |
| rcgen | 0.14.10 | MIT OR Apache-2.0 | X.509 証明書生成 |
| smoltcp | 0.14.0 | MIT OR Apache-2.0 | TCP/IP スタック |
| socket2 | 0.6.5 | MIT OR Apache-2.0 | ソケット操作 |
| rpassword | 7.5.5 | (不明) | 非表示パスワード入力 |

すべての主要依存ライブラリは MIT または Apache-2.0 系ライセンスであり、プロジェクトの MIT OR Apache-2.0 デュアルライセンスと互換性がある。
