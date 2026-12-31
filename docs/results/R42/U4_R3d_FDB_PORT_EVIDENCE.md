<!-- hermes-evidence:v1 -->
# R3d OpenBSD FDB port — 実測/証跡（review 8250282744）

## 消費/状態

- 対象: dot-review CONTINUE 8250282744（`report=8250246491`、R3c 受理後の CONTINUE）。addendum 8247587729/8247749429 は重複レビューではないため本文を先に取得して適用。
- 作業ツリー: `/home/makoto/wstp-work/repo-r41`、branch `fix/r41-abnormal-close-reconnect`。
- コード/文書同期 commit: `d41302ac37c5c243391fd6249005b2bb5ff8946f`（push 済み、`HEAD == origin`、clean）。本証跡/トラッカー更新は次のcommit。
- モデル: 無料のみ（upstage/solar-mini-4-5:free）。新規 dependency/ソケット/待ち受け/認証/ACL/既定値/ホスト設定/特権/実NIC/実VTEP/実OCI/実VXLAN/負荷なし。PR #1/merge/tag/release/public化に非接触。

## 適用した文書同期（18ファイル + 開発固有2ファイル）

- `AGENTS.md` = spec pin `4f63298` の blob `da977992…`（§0.2 と §1/2/4/12/15 の改定、§16–18 も同一blob）。開発独自の追記はpin側に無いことを確認し、置換で失わない。
- 4f63298 の17ファイル（AGENDA/README/EXPERIMENTAL_WSTP_SPEC/REVIEW_USERNET_L2_VXLAN/UNIFIED_* 7/USERNET_L2_REFERENCE/V0_2_0_DESIGN_POLICY_AUDIT/L2SW_REDESIGN/ROADMAP）をpin本文へ。
- `V0_2_0_USERNET_INTEGRATION.md`: pinの5つの改定（U4方針段落、OpenBSD移植bullet、U4行、各段階文）を適用し、devが追記した U3/U4 の履歴節は保持（pin版で丸ごと置換しない）。
- `V0_2_0_RELEASE_TRACKER.md`: 16:30方針更新と R3d 行を先頭に追加。devの389行の実績/未達履歴は上書きしない（pinの旧trackerは転記しない）。
- `V0_2_0_U4_INTERNAL_L2.md`: 冒頭に旧証跡・非規範と新spec参照を追加（本文の実測は維持）。
- `docs/results/R42/U4_R0_R1_R2_DESIGN_AUDIT.md`: §4 を追加し、旧「reuse/R2保持/旧試験不変/最小差分」制約を撤回、移植元blob/範囲/差分/NOT RUNを更新。

## 移植元の実GET/検証

| ファイル | blob | 実サイズ | git blob SHA-1 |
|---|---|---|---|
| if_etherbridge.c | 8159e1acd50a476b1bd0c51a53d52b709eb78fa6 | 16,766 | 一致 |
| if_etherbridge.h | 6002e72bcce654cdb5584b05a96467d285a09980 | 4,081 | 一致 |
| if_veb.c（参照） | 18124359ad8f1c69e42560c77c05dc89f0a062a0 | 80,686 | 一致 |

## 実装

- `src/fdb.rs`（新規、`#![forbid(unsafe_code)]` クレート内、追加依存なし）: `Fdb` は `BTreeMap<u64, Entry>` + 256バケット。`map`/`resolve`/`add_static`/`del`/`detach_port`/`flush`/`age`。Cの処理順（既存→age更新→動的移動/静的非上書き→新規cap）、`num` 会計、ESRCH/EADDRINUSE/ENOSPC/EADDRNOTAVAIL、`resolve >` と `age >=` の境界を維持。
- 環境差: port参照はコア/呼び出し側の生きた `PortId`（FDBはACL/connectorを知らない）、ハッシュはSplitMix64（Cはstoeplitz）、SMR/RBTはBTreeMap/Vecバケット、確保失敗はRustアロケータ（公開失敗経路にしない）、`add_addr` の `num+1>=max` は承認済みcap `num>=max`＋冪等再追加へ意図的適応、agingタイマーは呼び出し側（100秒はC）。
- `src/lib.rs`: `pub mod fdb;`
- `docs/V0_2_0_FDB_PORT.md`: 対応表（C行範囲→Rust）、処理順/不変条件、環境差の理由、21 fixtureの対応、範囲外。
- `src/fdb.rs` の r3d fixture 21件（上記docの表）。既存のl2/l2_core FDB関連14件も同じフィルタでPASS。

## 実測（実コマンド、debug、toolchain 1.100.1、commit d41302a）

| 試験 | 実測 |
|---|---|
| `cargo test --locked -p sstp-usernet --lib fdb` | 35 passed / 0 failed / 0 ignored（r3d 21 + 既存FDB関連14）、0.01 s |
| `cargo test --locked --lib` | 385 passed / 0 failed / 2 ignored（20.99 s） |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0、警告なし |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0、警告なし |
| `cargo build --locked --release`（host gnu） | 未実行（musl再ビルドはNOT RUN） |

- RED/GREEN: 新fixtureは実装前の旧コードに存在しないためRED再現は未実施（対象が新規モジュール）。既存FDB関連試験の退行なし（lib 385/0/2）。
- 秘密/PEM/NTハッシュ/認証情報/生ログ全文は本証跡に含まない。

## 未達/未測定（PASSに含めない）

- `l2_core` へのFDB差し替え/配線（学習と転送の分離、port/queue/セグメント契約、既存r3a/r3b/r3cの回帰は配線後に再測）。
- `if_veb.c` のport policy: 学習ON/OFF、unknown flood、任意source allow-list/学習上限、LOCKED/egress protection、link-local MAC予約、port単位キュー/順次enqueue、BC/MCの対象port filter、veb_port_inputの順序（C 1186–1429/1057-/936–1051）。
- 実VXLAN/実VTEP/実NIC/実OCI/非特権OCI/負荷/musl静的再ビルド/fuzz/異常系/kill/perf。旧静的モデル/旧試験の合格を新L2SWに流用しない。
- `if_etherbridge` の ioctl `rtfind`/`vareq` 全体は未移植（`stats`/`entry` の最小観測のみ）。

## 次

1. `l2_core` のFDBを `src/fdb.rs` へ移し、r3a/r3b/r3c fixtureと新規コア契約で回帰（配線はR3d後段）。
2. `if_veb` のport policyを移植し、`if_veb.c` の関数対応表/差分/単体fixtureを次reviewで報告。
3. その後 R4/R5（adapter/統合）/R6（非特権OCI）。