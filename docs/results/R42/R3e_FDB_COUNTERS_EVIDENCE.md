<!-- hermes-report:v1 -->
review=8255108678

# WSTP PR #2 — R3e: l2_coreへのFDB実統合（C）とcounter/cap fixture（review 8255108678）

## 消費/状態

- 取得: PR #2 の issue comments 全196件を fresh に再取得（inline review comments 0）。実ID・issue_url・先頭2行のみを一覧化（`/home/makoto/.hermes/cache/scratch/pr2_compact.py`）。過去コメント全文・全セッション履歴は読まない。投稿直前も最新 8255108678 を確認し、新規コメントなし/HOLD/DONE/別ワーカー稼働なし（lockなし）。
- 取得本文: 最新の実報告 8255080842（`review=8252215435`、R3d fix）と、対応する未消費 CONTINUE 8255108678（`report=8255080842` / `STATUS: CONTINUE` / C指示）のみ。Bのaddendumなし。
- 開始: worktree `/home/makoto/wstp-work/repo-r41`、branch `fix/r41-abnormal-close-reconnect`、start HEAD `a454d53e22a0e42a5fa9de7c1630ea84fdb3bc2b`（== origin）。Cは未着手、R3eのRED scratchを先行。
- 完了: code commit `8d2f6e5e7bb711a56e21798751932df935f4422b`（`src/fdb.rs`/`src/l2_core.rs`/`docs/V0_2_0_FDB_PORT.md`）。docs/evidence commit はこのファイルのcommit。push後 `git rev-parse HEAD` == `origin/fix/r41-abnormal-close-reconnect` を確認。
- モデル: 無料のみ（upstage/solar-mini-4-5:free）。新規 dependency/ソケット/待ち受け/認証/ACL/既定値/ホスト設定/特権/実NIC/実VTEP/実OCI/負荷なし。PR #1/merge/tag/release/public化/権限変更/独自事前チェックスクリプトに非接触。

## A. Cの受理と置換

- 前回報告 8252215435 Bの受理（pin `a454d53`、`src/fdb.rs` blob `a3339603...`、単一BTreeMap、24bit/48bit key、`check_invariants`、fdb 39/39・全lib 389/0/2）を維持。CはB完了後に実施。
- `l2_core.rs` の旧 `Kind`/`FdbEntry`/`BTreeMap<(SegmentId, Mac), FdbEntry>`/`fdb_segments`/per-port `dynamic_macs`/第二mapを削除し、`fdb: crate::fdb::Fdb` を唯一のauthorityにした。`Mac`/`SegmentId`/`PortId` は `crate::fdb` から再export。Coreはport/queue/generation/queue budgetのみ保持（Fdbとqueueのbudgetは独立）。
- 境界: `learn_new(segment, mac, handle, now)` はglobal/segment/port capをFdbのraw countで判定し、新規のみ `Fdb::map` の `Created`。既存keyのrefresh/moveは `Fdb::map`（raw満杯でも可）。moveは移動先のport dynamic raw確認後。`add_static`/`remove_static`/`remove_dynamic`/`flush_dynamic`/`detach_port`/`remove_segment`/`expire` はFdbの所有権/カウンタ/一括削除APIを使い、Coreは `reclaimed_entries` 等の会計のみ。`lookup` は `Fdb::entry` + expiry、`snapshot` はFdbのentries/mapsから raw/expired/active/allocated を構築。通常learn/resolveに全FDB scanなし。
- 旧 `l2_core` の自作FDBを並行保持する暫定実装ではない。旧Fdb型/カウントは削除済み（`grep FdbEntry|Kind::` で残存なし）。

## B. fixtureとRED/GREEN

`r3e` 12件（fdb 3 + l2_core 9）:

| 層 | fixture |
|---|---|
| fdb | `r3e_counters_track_move_static_del_age_detach_and_segment_removal`、`r3e_expired_raw_refreshes_or_moves_without_delete`、`r3e_full_allows_refresh_move_but_new_refused` |
| l2_core | `r3e_fdb_counters_and_authority_match_snapshot`、`r3e_expired_refresh_move_keeps_counts`、`r3e_full_raw_allows_refresh_move_new_refused`、`r3e_segment_cap_refuses_new_and_static_but_allows_existing`、`r3e_port_cap_refuses_new_and_move_but_allows_existing`、`r3e_detach_reclaims_all_and_reregister_generation`、`r3e_remove_segment_clears_counters_and_keeps_other_segment`、`r3e_remove_static_dynamic_owner_rules_and_flush`、`r3e_full_segment_ids_no_collapse_and_no_cross_segment_forward` |

RED: scratch worktree `/home/makoto/wstp-work/tmp/red-r3e`（`a454d53` の旧l2_core）に「新規contract: 期限切れ未sweepの同一port refresh、`expired==0`」を追加し実行。結果はFAIL:

```
test l2_core::tests::r3e_red_expired_source_refreshes_without_relearn ... FAILED
thread '...' panicked at src/l2_core.rs:2774:9:
old implementation re-learned: Learned { mac: ..., port: PortId(1), generation: 2, action: Added }
```

GREEN: 修正後 `r3e` 12/12（3回連続）、`cargo test -p sstp-usernet --lib fdb` 43/43、全lib 401/0/2。REDは旧blobでの一時追加試験のみで、修正前の製品コードをPASSに含めない。scratchはevidence後にworktree/targetを削除。

## C. 対象試験（実コマンド/実測）

| 試験 | 実測 |
|---|---|
| `cargo test -p sstp-usernet --lib r3e` | 12 passed / 0 failed / 0 ignored（3回連続） |
| `cargo test -p sstp-usernet --lib fdb` | 43 passed / 0 failed / 0 ignored（R3eのfdb 3件含む） |
| `cargo test -p sstp-usernet --lib` | 401 passed / 0 failed / 2 ignored |
| `cargo clippy -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0、警告なし |
| `cargo check -p sstp-usernet --no-default-features --lib` | exit 0、警告なし |
| `rustfmt --edition 2021 --check src/fdb.rs src/l2_core.rs` | exit 1（既存ドリフト: `fdb.rs:469/591`、`l2_core.rs:29/467/586/594/621/629/823/883/893`。追加R3e test blockは整形済み。本件diffには既存ドリフトを含めない） |

RED/GREEN: 上表のscratch RED（旧l2_core + 新contract試験 FAIL）と、修正後のGREEN（12/12、401/0/2）。R3dのfdb key/bucket RED/GREENは前回報告のまま（scratch 4/4 FAIL → 39/39）。

## D. 未実施（PASSに含めない）

- `if_veb.c` のport policy（学習ON/OFF、unknown flood、任意source allow-list/学習上限、LOCKED/egress、link-local MAC、port FIFO/順次送信、BC/MC filter、input順序）は未実装。次unit。
- 実VXLAN/実VTEP/実NIC/実OCI/負荷/musl release再ビルド/fuzz/異常系/kill/perf は NOT RUN。旧 `l2.rs` 静的モデルは履歴で、新設計の合格に数えない。
- `docs/V0_2_0_FDB_PORT.md` の§3/§5.1/§6/§7.1は本runで更新。`docs/V0_2_0_RELEASE_TRACKER.md` にR3e節を追加。

## E. 投稿

- 本ファイル: `docs/results/R42/R3e_FDB_COUNTERS_EVIDENCE.md`（PRコメント用は `/home/makoto/.hermes/cache/scratch/hermes-report-r42-8255108678.md`）。
- 1行目 `<!-- hermes-report:v1 -->`、2行目 `review=8255108678`（今回のCONTINUEコメントのnative ID）。
- `gh pr comment 2 --repo nohara-makoto/nohara-notebook --body-file <本ファイル>` を1回のみ。投稿後に先頭2行/実ID/本文一致/新規コメントIDを確認。安全制限で拒否された場合は再試行/別経路/回避せず、本ファイルを保全して終了（承認待ちとして記録）。
- コードcommit: `8d2f6e5e7bb711a56e21798751932df935f4422b`。docs/evidence commit: このcommit。push後remote readbackで一致を確認。