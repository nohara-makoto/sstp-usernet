# R3d fix — 24-bit key / single-map FDB (review 8252215435)

- 実報告: `8252148149` (`review=8250282744`)
- 今回レビュー: `8252215435` (`<!-- dot-review:v1 report=8252148149 -->`, `STATUS: CONTINUE`)
- 開始時点: worktree `/home/makoto/wstp-work/repo-r41`, branch `fix/r41-abnormal-close-reconnect`, HEAD `8e0e0e1e39909ca05c68f1a8b9708e1ce6bd51ec` == origin, clean.
- 範囲: CONTINUE の B（key/bucket 修正）+ D（doc/証跡/tracker）。C（`l2_core` への `Fdb` 配線）は未実施。B を完了して先に報告する。
- モデル: 無料のみ（upstage/solar-mini-4-5:free）。新規 dependency/ソケット/待ち受け/認証/ACL/既定値/ホスト設定/特権/実NIC/実VTEP/実OCI/負荷なし。PR #1/merge/tag/release/権限変更に非接触。

## 1. 不具合（B）

旧 `src/fdb.rs` の `fdb_key` は:

```rust
((segment.0 as u64) << 48) | u64::from_be_bytes(addr)
```

`segment.0` の上位16bit（neutral 32bit SegmentId の高位）が落ちる。`SegmentId(1)` と `SegmentId(65537)` に同一MACがあると同一keyになり、`map` は `Moved`、`resolve` は別segmentへ誤配送し得る。旧 `r3d_segments_are_independent` は 100/200 の小値のみで、この衝突を拾っていなかった。旧 `check_buckets` は1bucket 1keyしか許さず、同一bucketに正常な2keyがある状態を duplicate と誤判定し、逆方向の全key存在も検証していなかった。CのSMR/RBT二重索引は、単一所有Rustではlookupに使われない余剰だった。

## 2. 修正

- キーを neutral の `(SegmentId, Mac)` 組に変更し、`BTreeMap<(SegmentId, Mac), Entry>` のみで保持。16bitシフト/256バケット/`mix64`/bucket再構築/二重索引を削除。
- `check_buckets` を単一mapの `check_invariants` に置換（`entries.len() == num`、全keyが完全な組で存在、multicast/anyなし）。Expiryは時間依存でtable不変条件ではないため、fabricated `now` でのresolveはしない。
- 新規4 fixture（`r3d_key_full_*`）:
  - `r3d_key_full_32bit_segment_no_collapse`: 1/65537、0x000001/0xFF0001、0xFFFFFE/0xFFFFFF で同一MAC・異portが2 distinct entry。旧packingでは第2が `Moved` になる。
  - `r3d_key_full_operations_isolated_per_segment`: move/static/add/del/age/detach がfull segment id間で独立。若いentryと期限切れentryの分離。
  - `r3d_key_full_cap_count_and_reclaim`: cap=maxで新規Full、detach後に新規Created、`stats.entries == len`。
  - `r3d_invariants_many_keys_including_full_segment_ids`: 300 key（衝突ID含む）の混在操作、`check_invariants`、全ageで0。
- `docs/V0_2_0_FDB_PORT.md` §2/§3/§4/§5/§6/§7 を更新。Cの16bit vs 本projectの24bit/neutral32bit、キー適応が必須な理由、バケット/SMR-RBT二重索引を除去した理由、旧小値fixtureの取りこぼし、RED/GREEN、C未実施を明記。

## 3. 実測（debug, toolchain 1.100.1, commit 後に確定）

| コマンド | 実測 |
|---|---|
| `cargo test --locked -p sstp-usernet --lib fdb` | 39 passed / 0 failed / 0 ignored / 352 filtered out（fdb module 25 + 既存FDB関連14） |
| `cargo test --locked --lib` | 389 passed / 0 failed / 2 ignored（21.21 s） |
| `cargo clippy --locked --no-deps -p sstp-usernet --lib -- -D warnings` | exit 0、警告なし |
| `rustfmt --edition 2021 --check src/fdb.rs` | exit 0 |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0、警告なし |

RED: scratch worktree `/home/makoto/wstp-work/tmp/red-check-8252215435`（`8e0e0e1` の旧 `fdb.rs`、bugあり）に新規4 fixtureを追加して実行。4/4 FAIL: `r3d_key_full_32bit_segment_no_collapse` / `r3d_key_full_operations_isolated_per_segment` / `r3d_key_full_cap_count_and_reclaim` は第2のmapが `Moved`（expected `Created`）、`r3d_invariants_many_keys_including_full_segment_ids` は旧 `check_buckets` の duplicate 判定で panic（src/fdb.rs:214）。GREEN は fixed tree で fdb 39/39、全lib 389/0/2。

## 4. 未達/NOT RUN（PASSに含めない）

- C: `l2_core` への `crate::fdb::Fdb` 配線、port/generation/queue/policyとの契約再編、`l2_core` 既存FDB/カウントの削除は未実施。`l2_core` は独自FDBを保持したままで、新FDBを混在させていない。
- `if_veb` port policy（学習ON/OFF、unknown flood、任意source allow-list/学習上限、LOCKED/egress、link-local MAC、portキュー/順次送信、BC/MC filter、入力順序）は未実装。
- 実VXLAN/実VTEP/実NIC/実OCI/負荷/musl release再ビルド/fuzz/異常系/kill/perf は NOT RUN。
- 旧 `l2.rs` 静的MAC/FDB観測モデルと旧試験は履歴で、新設計の合格に数えない。

## 5. 成果物

- `src/fdb.rs`: key/type/test 修正（+4 fixture）
- `docs/V0_2_0_FDB_PORT.md`: §2–§7 更新
- `docs/V0_2_0_RELEASE_TRACKER.md`: R3d fix 行
- `docs/results/R42/R3d_FIX_KEY_8252215435_EVIDENCE.md`: 本ファイル
- commit: `08b6bfe166a157fd5cc645593f3c3138757b761c`