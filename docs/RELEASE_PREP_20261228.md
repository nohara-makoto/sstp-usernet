# リリース準備チェックリスト（2026-12-28、review 8123772780）

所有者指示「リリースに向けて、できることを進めて」に対する整理。対象は承認済みbranch
`fix/r41-abnormal-close-reconnect` HEAD `f710366`（製品コード `src/` は R40.10 base `7fbc7ad`
から不変、差分は `Cargo.lock` 1行と wstp/test/docs のみ）。本書は準備の整理と実測記録であり、
master merge・tag・正式release・publish・権限変更を含まない。バージョン値は変更していない。

## 1. リリース成果物の区分

| 成果物 | 実態 | 正式リリースの扱い |
| --- | --- | --- |
| `sstp-usernet`（SSTPサーバー単一バイナリ、musl静的） | version `0.1.0`。既定featureにWSTP sidecar統合（`wstp`）を含むが、runtimeは `[wstp] enabled = true` の明示設定なしでは無効・旧configと完全互換。READMEは「experimental pre-release (v0.1.0-alpha.1)」と明記 | 唯一の通常製品成果物。配布形式は既存Dockerfile（scratch・非root・cap-drop）と静的バイナリ直 |
| WSTP実験機能（`wstp-experimental` crate） | version `0.1.0`・`publish = false`・experimental。`wstp-client`（client-bin+engineio-client要）/ `wstp-e0` はPoCバイナリ。yamux-pocは既定無効（`--yamux` 明示必須） | 実験区分。本リリースサイクルでは配布対象外。READMEの「WSTP sidecar (integration branch, experimental)」の記述どおり |
| `client/`（`sstp-client` crate） | version `0.1.0`・「C1 isolated research PoC」。Windows x64 native CLIはAGENTS §0.1の承認例外だが正式配布は別承認 | 研究PoC区分。正式クライアント成果物ではない |

## 2. バージョンの実際（誤認防止）

- 両manifestとも `0.1.0`（`sstp-usernet`・`wstp-experimental`）。`0.2.0` はどこにも存在しない。
  READMEの記述は v0.1/v0.1.0-alpha.1 ベース。**バージョン番号の改定は今回行わない**
  （alpha.1 表記と Cargo.toml の 0.1.0 の関係の整合は所有者判断事項）。
- toolchain 1.100.1固定、`Cargo.lock` 固定ビルドのみ使用。

## 3. featureの区分（現manifestの実測値）

| feature | 区分 | 備考 |
| --- | --- | --- |
| `sstp-usernet: default=["wstp"` | 既定（実験統合） | `--no-default-features` でSSTP専用軽量ビルド可。runtime既定は無効・fail-closed |
| `sstp-usernet: fault-injection` | test-only | releaseビルドでは不使用。CIのfault-injectionジョブ専用 |
| `sstp-usernet: insecure-debug-pap` | debug限定 | release + pap_debug_plaintext 設定は実バイナリで拒否実証済み（T37、HANDOFF.md） |
| `wstp-experimental: engineio-client` | 実験（統合経由では有効） | root依存が features=["engineio-client"] で引く。R42回帰はこの構成で実施 |
| `client-bin` / `raw-echo` / `rust-engineio-repro` / `wstp-diagnostics` / `r39-layer-metrics` / `y2-bounded-receive` / `credits` / `relay-credits` / `adapter-split` / `engineio-fork` / `yamux-poc` | 実験・評価専用・既定off | 正式ビルドでは一切有効にしない（本ラウンドのビルドも無効） |

## 4. 正式公開前に必要な標準ビルド・試験（CI要件との照合）

`.github/workflows/ci.yml`（docs/CI.md）の要件と現状:

| 要件 | 現状 |
| --- | --- |
| `cargo build --locked --release --target x86_64-unknown-linux-musl` + 静的検証 | **今回実施・PASS**（§6参照） |
| tests host(gnu) / musl | 直近roundでhost回帰はPASS記録あり（R42標準回帰）。musl testはCI対象。正式前には現HEADでCI full runが必要 |
| clippy default + fault-injection | 直近round: default/engineio-client lib exit 0。fault-injection構成は正式前に要再実行 |
| rustfmt | 注意: workspace全体の `cargo fmt --check` は baseline から既存差分あり（無関係ファイル不変の方針）。CI運用との整合は所有者判断 |
| release-musl 後の非特権コンテナTLS smoke | CIに含む。正式前には現HEADでCI実行が必要 |
| `cargo audit` / `cargo deny` / SBOM | audit.yml。**今回実施・PASS（WARN 2件）**（§10参照）。ローカルadvisory DB（2026-12-16）+ `--no-fetch`/`--offline`、SBOM再生成済み。正式GO前にはCI側で最新DB再実行 |
| 独立クライアント結合（phase5-probe） | CI対象。正式前必要 |
| 24h Soak | 前回は INTERRUPTED（2026-12-17 ディスク枯渇、AGENTS §17.3）。**統合開発後の総合耐久試験として正式前の必須条件が未達** |

## 5. ライセンス・依存

- ライセンス: `MIT OR Apache-2.0`（両crate、LICENSE-MIT/LICENSE-APACHEあり）。deny.toml の
  allowlistは保守的（MIT/Apache-2.0/BSD/ISC/Unicode-3.0等）。sourcesはcrates.io以外deny。
- 依存監査: `docs/AUDIT_v0.1.0-alpha.1.md`（CI cargo audit PASS・advisoryなし、当時）。
  統合用 `docs/INTEGRATION_SBOM.json`・`docs/DEPENDENCY_AUDIT_20261217.md` あり。
  現HEADの `Cargo.lock` での再監査・deny・SBOM再生成は実施済み（§10参照）。

## 6. 今回の標準releaseビルド実測（review優先2）

- 実行日時: 2026-12-28 00:30–00:33 JST。
- 環境: `source /home/makoto/wstp-work/env.sh`（TMPDIR=/home/makoto/wstp-work/tmp、
  CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target）。ディスク事前確認:
  /home 空き74G（警告50G・停止30Gのしきい値内）、/ 空き77G、/tmp 使用率1%（AGENTS §17準拠）。
- コマンド: `cargo build --locked --release --target x86_64-unknown-linux-musl`
  （既定featureのみ。実験・test専用featureは一切有効にせず）。完了: **3m18s、exit 0**。
- 成果物: `x86_64-unknown-linux-musl/release/sstp-usernet`
  - サイズ: 13,045,136 bytes（約12.4 MiB）
  - SHA-256: `064597c669a6fc56488bdfc3b98d9830e41b6957f5f3fbbeba0318456280ce11`
  - `file`: ELF 64-bit LSB **pie executable, x86-64, static-pie linked, stripped**
  - `readelf -lW` INTERP 行: **0**（PT_INTERPなし）
  - `readelf -dW` NEEDED 行: **0**（DT_NEEDEDなし）— 静的PIEは許容（AGENTS §10.2）
  - 起動確認: `--version` → `sstp-usernet 0.1.0`、exit 0（ローカル実行のみ。外部接続・実サービス起動・配布なし）
- 対象構成: HEAD `f710366`（branch `fix/r41-abnormal-close-reconnect`）。
  ビルド後 /home 空き74G（増分は既存target内約3–5GB、重複ビルドなし）。

## 7. 文書・既知制限の整備状況

- README英日: v0.1 既知制限（IPv4のみ・ICMP Echo限定・OCI未検証・実機未検証項目の一覧）・
  experimental pre-release 明記・セキュリティノート・実機検証状況（PASS基線 `4553ca4`、
  binary SHA `e8096b4e…`）あり。両READMEの内容同期は確認済み（同一構成）。
- WSTP既知制限: Yamux分離欠陥（FAIL/BLOCKED・層未特定・`--yamux` 明示必須）、
  client-initiated clean EOF 両transport未達（製品pump設計判断・所有者事項、
  `docs/results/R42/CLIENT_LIFECYCLE_NORMAL_TERMINATION.md` §6 で既存実証の区分を追加、
  新規テスト/測定なし）、
  no-Yamux 64MiB終端SHA不一致、`fuzz_smoke` E0433（test-only、範囲外）。
  → `docs/results/R42/` 参照。
- 2026-12-28 追加: U4 第8単位（`src/l2.rs` private `insert_segment` への内部整理、
  公開API/挙動/BC既定/離脱契約不変、fixture追加なし）を実装。l2 20/20、lib 232/0/2、
  workspace lib 232/0/2 + wstp 36/0/0、gateway_relay 7/0 (33.26s)、clippy --lib clean
  （adapter の type_complexity 2件を type alias で解消、wstp-experimental の既存2警告は不変）、
  workspace fmt clean（既存87ブロックの formatting-only cleanup を独立commit `9726c7e`）。
  `src/l2.rs` の `add_segment_with`/`add_broadcast_segment` は非testの公開in-memory API
  （製品経路0/未参照/DCE）で、第7単位の「テスト/docのみ＝製品コード変更なし」は訂正。
  musl release バイナリは未達項目があるため未再ビルド（未測定）。
- 2026-12-28 追加: U4 第9単位（review 8135928578）は `L2ResourceSnapshot`/`resource_snapshot`/`queued_payload_upper_bound` の読み取り専用API＋通常小構成fixture 1件。l2 21/21、lib 233/0/2、モデル/会計値（RSSではない）、musl未再ビルド。U5 受入表は24-28行に commit/試験名/経路/実結果を追記し、§3.1 でモデル/パケット表現と実コネクター正常終了の区別、§5 でリリース候補判定の構成を追加。未達（client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED）は不変。
- 実機未検証: 2端末相互通信、Windows reconnect、直接443 vs SNI比較、実Ping Socket環境、OCI実行。

## 8. 残る受入判断・未達（不変・本整理では解決しない）

1. client-initiated 方向のクライアント側 clean EOF（両transport）— 製品終了設計の採用判断は所有者。
2. 旧64MiB / Yamux分離の旧証拠は比較不能のまま。実輸送の大容量・長時間は未測定（R43 Soak延期）。
3. 24h Soak（前回INTERRUPTEDの再実施）は統合開発後の総合耐久試験として正式前必須。
4. alpha.1 表記と version 0.1.0 の整合、配布物命名、WSTP/クライアントの正式採用可否は所有者判断。
5. master merge・tag・GitHub release・publish・権限変更は本branchの範囲外（別承認）。

## 9. 次ラウンドの独立実施候補（review優先3。1・3は§10で実施済み）

- `fuzz_smoke` E0433 修復（test-only、次項目候補として継続中）。
- README/設定例と現feature実装の最終照合（`--i-am-a-crazy-fool…` フラグ等の記述整合）。
- 正式GOのためのCI full run計画（fault-injection clippy・musl test・コンテナsmoke・phase5-probe）の整備。

## 10. 依存・ライセンス機械的確認の実測（review 8123974453、2026-12-28）

方針: 既存のローカル管理済みadvisory DB・レジストリキャッシュ・導入済みツールのみ使用し、
新規外部アクセス・依存更新・権限変更なし（review指示どおり）。証跡: `docs/cargo-audit-20261228.log`。

- 対象lockfile: HEAD `43627d1` の `Cargo.lock`（SHA-256 `b684b04c…435b`、325依存、toolchain 1.100.1固定）。
- `cargo audit --no-fetch`（cargo-audit 0.23.0）: **exit 0**。`Loaded 1651 security advisories`
  （ローカルDB `~/.cargo/advisory-db` commit `6ec1da0`、最終更新2026-12-16）、
  `Scanning Cargo.lock for vulnerabilities (325 crate dependencies)`、脆弱性指摘なし。
  **WARN ①**: advisory DBが2026-12-16以降更新されていないため、それ以降の新規advisoryは
  未カバー（外部取得を行わない方針）。正式GO前にはCI audit.ymlでの最新DB再実行が必要。
- `cargo deny --offline check`（cargo-deny 0.22.3、`deny.toml`）: **advisories ok / bans ok /
  licenses ok / sources ok、exit 0**（収集271クレート、licenses 0 errors / 0 warnings / 271 notes）。
  **WARN ② / 未確認**: `redox_syscall v0.5.18` がローカルレジストリキャッシュに存在せず
  offlineで取得不可のため、該当1クレートのlicense/srcの機械的確認は未確認。依存元は
  `parking_lot_core` のRedox OS target限定dep（Cargo.lock全target記録のため残るもので、
  `cargo tree -i redox_syscall@0.5.18` はhost対象グラフで不一致、Linux/muslビルドに不含）。
  それ以外は全て許可list内。
- SBOM再生成: `cargo metadata --format-version 1 --locked --offline` から CycloneDX 1.5
  `docs/sbom.cdx.json` を再生成（旧99c9606版は commit `0c912d9` の履歴参照）。
  components/dependencies **各283**（root `sstp-usernet` = application、他282 = library）、
  `dependsOn`辺を193ノードに追加（旧版はrefのみ、辺なし）。JSON valid。
  metadata-derivedのためarchive/source hashなし、全283パッケージにlicenseフィールドあり
  （`license_file` crateはNOASSERTION、今回は該当なし）。limitationはpropertiesに記録済み。
- 判定: **PASS（WARN 2件）**。脆弱性0・許可外ライセンス0・許可外ソース0。
  依存更新・対処は不要。残るのは ①advisory DBの鮮度（CI再実行で解消）、
  ②redox_syscall 0.5.18 の1クレート未確認（ホスト対象外のため影響なしと観測、CIで自然解消見込み）。

## 11. 現行HEADでの標準musl静的ビルド再確認（review 8127281775、2026-12-28）

§6 と同一環境・設定（env.sh、toolchain 1.100.1、`--locked`・既定featureのみ、依存更新・版番号変更なし）
で現行HEADを再ビルドした。ディスク事前: /home 空き73G（しきい値内）。

- 対象: HEAD `94c3536`（branch `fix/r41-abnormal-close-reconnect`）。
- コマンド: `cargo build --locked --release --target x86_64-unknown-linux-musl`。
  完了: **2m23s、exit 0**（§6 の `f710366` ビルド以降の U0〜U4 ソース変更の増分ビルド）。
- 成果物: サイズ **13,049,232 bytes**、SHA-256
  `9f45cd70759606b67ceb4bdf6aa1d22061326f5b4c1ad12986c26de70df4b8cf`。
  `file`: static-pie linked, stripped。PT_INTERP **0** / DT_NEEDED **0**（静的PIEは許容）。
  `--version` → `sstp-usernet 0.1.0`、exit 0（ローカル実行のみ）。
- 保全: `builds/artifacts/u0-u4-musl-snapshot-20261228/sstp-usernet`（SHA-256一致確認済み）。
  §6 の旧成果物（`064597c6…`）と host ビルド（`1a88cd89…`）も既存保全のまま。
- 詳細な測定記録は [V0_2_0_U3_SURVEY.md](V0_2_0_U3_SURVEY.md) §4 を参照。
  musl test・OCI smoke は CI要件のまま未実施。
