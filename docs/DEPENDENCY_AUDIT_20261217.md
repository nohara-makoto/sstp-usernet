# 依存監査/SBOM 記録（2026-12-17）

- 対象: `feature/unified-usernet` コード `99c9606`（docs 追記）。`Cargo.lock`/toolchain 1.100.1。
- 目的: RustSec 脆弱性監査、依存ツリー/パッケージ記録、CycloneDX SBOM の開発用生成。正式リリース前のハッシュ付きSBOM/ライセンスポリシーは別途 tooling で再実行（下記 LIMITATIONS）。

## 実行結果

### cargo audit（RustSec）

- コマンド: `cargo audit`（`cargo audit` は `--locked` 非対応。`Cargo.lock` を対象に実行。`Cargo.lock` は `rust-toolchain.toml`/CI で固定）。
- 結果: **exit 0**。`Scanning Cargo.lock for vulnerabilities (316 crate dependencies)`、`Loaded 1651 security advisories`。
- `CVE-`/`RUSTSEC`/`vulnerab` の指摘マーカーなし（`/tmp/opencode/cargo-audit.log` を `docs/cargo-audit.log` に保存）。
- 環境警告: `rustls_platform_verifier` が `/usr/lib/ssl/certs/*` の一部（`5693f534.0`, `server.key`, `server.csr`, `server.crt`）を permission denied で読めなかった。これは監査対象の脆弱性ではなく、ホストのCA/証明書パーミッションに起因する警告。exit 0。
- 注意: advisory DB は `https://github.com/RustSec/advisory-db.git` から取得（2026-12-16/17）。ネットワークアクセスあり。秘密/認証情報は出力しない。

### 依存ツリー/パッケージ

- `cargo tree --locked` → `docs/dependency-tree.txt`（633 lines）。
- `cargo metadata --format-version 1 --locked` → packages **283**（workspace member 含む）。`cargo tree --depth 1` の direct dependencies は 27（argon2, des, engineioxide, futures-util, getrandom, hex, hmac, httparse, md4, netstack-smoltcp, rcgen, rpassword, rustls, rustls-pki-types, serde, sha1, sha2, socket2, subtle, tokio, tokio-rustls, toml, tracing, tracing-subscriber, wstp-experimental, x509-parser, zeroize）。
- `Cargo.lock` あり、`rust-toolchain.toml`（1.100.1、x86_64-unknown-linux-musl）、`LICENSE-APACHE`/`LICENSE-MIT` あり。

### SBOM（CycloneDX 1.5, metadata-derived）

- `docs/sbom.cdx.json`: CycloneDX 1.5、components/dependencies 各 **283**。`cargo metadata` の全パッケージ（name/version/license/依存辺）から生成。root `sstp-usernet` は application、他は library。purl は `pkg:cargo/<name>@<version>`。
- `metadata.properties` に生成日と hash limitation を記録。

## LIMITATIONS / tooling

- **archive/source hashes なし**: `cargo-cyclonedx`/`cargo sbom` が未インストールのため、`cargo metadata` 由来の SBOM は crate archive/source の SHA-256/URL を含まない。正式リリースSBOMは `cargo-cyclonedx` 等の公式ツールでハッシュ付きに再生成する（tooling pending）。
- **`cargo-deny` 未インストール**: ライセンスポリシー/bans/advisories の正式チェックは未実行（NOT RUN）。`cargo audit` は RustSec 脆弱性のみ。ライセンスは各 manifest の `license`/`license_file` を SBOM に記録するが、法的/社内ポリシー判断は別。
- 依存ツリー/SBOM は開発用証跡。再現ビルド/ベンダリング/署名の保証ではない。`Cargo.lock` と CI の locked ビルドが主な再現性担保。
- 再実行: `cargo audit`、`cargo tree --locked`、`cargo metadata --format-version 1 --locked` + 生成スクリプト。正式ツール導入後は `cargo deny check` / `cargo cyclonedx` で置換/補完。