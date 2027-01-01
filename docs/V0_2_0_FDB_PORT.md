# U4 R3d: OpenBSD `if_etherbridge` FDB コアのRust移植

- 状態: 実装・単体fixture 完了（`src/fdb.rs`）。review 8252215435 B の24bit key/bucket修正済み。`l2_core` への配線（C）とR3eの契約fixtureも完了（§7.1）。R4で `if_veb` の port policy を `src/veb_policy.rs`（純粋なpolicy helper）に実装し、port state/config/counters/学習/転送は `Core` に統合（§8.1）。別Veb本体・ports map・固定segment・別forwardは削除。
- 対応review: 8250282744（R3d CONTINUE、`report=8250246491`）/ addendum 8247587729・8247749429、および 8252215435（B修正CONTINUE、`report=8252148149`）。
- 対象: コネクタ非依存の独立FDB（学習/移動/静的pin/容量/削除/離脱/flush/aging）。
- 無料モデルのみ。新規依存なし。ソケット/待ち受け/認証/ACL/既定値/ホスト設定/特権/実NIC/実VTEP/実OCI/負荷/実VXLANは変更・未実施（NOT RUN）。

## 1. 移植元と許諾

固定blob（git blob SHA-1 で一致確認）:

| ファイル | blob | サイズ |
|---|---|---|
| `sys/net/if_etherbridge.c` | `8159e1acd50a476b1bd0c51a53d52b709eb78fa6` | 16,766 B |
| `sys/net/if_etherbridge.h` | `6002e72bcce654cdb5584b05a96467d285a09980` | 4,081 B |
| `sys/net/if_veb.c`（参照のみ、port policy は次unit） | `18124359ad8f1c69e42560c77c05dc89f0a062a0` | 80,686 B |

Copyright (c) 2018, 2021 David Gwynne <dlg@openbsd.org>。ISC許諾全文（`src/fdb.rs` ヘッダに保持）:

```
Permission to use, copy, modify, and distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

このファイルは移植・変更点の記録であり、元sourceの代替ではない。派生物はISC条件（著作権表示と許諾表示の保持）で配布する。GPLコードは含まない。

## 2. 関数対応（C行範囲 → Rust）

| C（`if_etherbridge.c`） | 処理・不変条件 | Rust（`src/fdb.rs`） |
|---|---|---|
| `etherbridge_list` 148–156 / `ebl_find` 158–169 / `ebt_cmp`・insert/find/replace/remove 183–223 | Cは16bit `vp` を48bitへ寄せた `u64` key と256バケット+木。key search、重複検出 | Rustはneutral 32bit `SegmentId` + 48bit `Mac` の組をそのまま `BTreeMap<(SegmentId, Mac), Entry>` に保持。16bitシフト/バケットは使わない（24bit VNI/neutral32bitの独立性）。key searchと重複検出は単一キーで保証 |
| `etherbridge_resolve_ea` 241–246 / `resolve` 248–258 / `resolve_entry` 260–282 | 動的は `now-age > max_age` でunknown、静的は常に有効 | `Fdb::resolve`（同じ `>` 境界、multipcast/anyはNone） |
| `etherbridge_map_ea` 284–289 / `etherbridge_map` 291–403 | multicast/any無視。既存はage更新、同一portなら新規なし。動的でport違いは移動（件数不変）。静的は非上書き。新規keyはcap判定、`eb_num+1 <= eb_max` で挿入、失敗時はold保持 | `Fdb::map` → `Created`/`Moved`/`Refreshed`/`StaticKept`/`Full`/`Ignored`。移動は同一keyの値をin-place更新（Cのバケット尾はhash内部詳細で、単一mapでは保持しない）、件数不変。静的同一portはage更新のみ |
| `etherbridge_add_addr` 405–466 | 静的pin追加。multipcast/anyは`EADDRNOTAVAIL`、key重複は`EADDRINUSE`、`num+1 >= max`は`ENOSPC` | `Fdb::add_static`。同一静的+同一portは冪等Ok、重複は`Eaddrinuse`、容量は`num >= max`で`Enospc`（意図的適応、後述） |
| `etherbridge_del_addr` 467–498 | key削除、無ければ`ESRCH`、`eb_num--` | `Fdb::del`（同じESRCH/件数） |
| `etherbridge_age` 500–543 | 100秒巡回、動的のみ `now-age >= max_age` を除去、`eb_num--`、staticは残す | `Fdb::age(now)`（同じ `>=`、staticスキップ、回収数返却）。タイマーは呼び出し側（Cのtimeout相当） |
| `etherbridge_filter` 545–586 / `detach_port_filter` 588–593 / `detach_port` 595–599 / `flush_filter` 601–612 / `flush` 614–620 | port一致の全entry削除（dynamic/static両方）、flush ALL/DYN、削除時に`eb_num--`と所有権回収 | `Fdb::detach_port`（戻り値=削除数）、`Fdb::flush`（`Flush::All`/`Dynamic`、戻り値=削除数） |
| `etherbridge_rtfind`/`vareq` 622–786 | ioctlでの参照・設定 | `Fdb::stats`/`entry`（読み取り専用の最小観測）。ioctl全体は移植対象外（Cの`ifbrparam`/SMR臨界区間はRustに存在しない） |

## 3. 処理順と不変条件

`Fdb::map` は C と同じ順序（単一map、バケットなし）:

1. multicast/anyなら `Ignored`（登録なし）。
2. 既存keyがあれば:
   - 動的でportが同じ: ageのみ `now` に更新（`Refreshed`、件数/所有者不変）。期限切れ未sweepでも同じで、削除して再学習しない。
   - 動的でportが違う: 移動先に動的MAC空きがあれば port/created/age を更新して `Moved`（件数・segment raw 不変、port dynamic カンバンのみ移動）。空きがなければ `MacLimitPerPort` で拒否し、old entry/時刻/会計を保持。
   - 静的でportが同じ: ageのみ更新（`Refreshed`）。静的でportが違う: `StaticKept`（非上書き）。
3. 既存がなければ global `num >= max` で `Full`、`max_fdb_per_segment` で segment raw >= limit なら `SegmentFdbFull`、`max_macs_per_port` で port dynamic raw >= limit なら `MacLimitPerPort`。どれも変更しない。新規は `Created`。

不変条件（`check_invariants` で検証）:

- `entries.len() == num <= max`（public mutation後）。segment/portのrawカウンタはentriesと一致し、加算・移動・削除・detach/flush/ageの各1回のmutationで同じ箇所を更新する（segment rawの合計 == num、port dynamic rawの合計 == 動的件数）。
- キーは `(SegmentId, Mac)` の完全な組。`BTreeMap` の単一キーが重複なし・全key一度を構造的に保証し、16/24bitへの切り詰めや二重索引は存在しない。通常learn/resolveは全FDB scanなし（`map`/`entry`/`segment_raw`/`port_dynamic_raw` はO(log n)）。
- 静的entryは `map` で移動・上書きされない。`detach_port`/`flush`/明示`del`でのみ消える。`detach_port` はそのportのstatic/dynamicを全て回収し、`flush_dynamic` はstaticを残す。`remove_segment` は当該segmentの全entryとカウンタを消す。
- `resolve` のunknown境界は `>`、`age` の回収境界は `>=`（Cの差を維持）。期限切れ動的はsweep前でも `resolve`/lookupでunknown、`map`ではrefresh/move対象。
- `add_static` は同一静的+同一portの冪等再追加以外で既存keyを変更しない。別port/動的keyは `Eaddrinuse`、multicast/anyは `Eaddrnotavail`、容量超過は `Enospc`。
- Core統合: `l2_core::Core` のFDBは本crateの `crate::fdb::Fdb` のみ。Coreは第二のentry map/per-entry generation/hitsを持たない。`PortHandle`のgenerationはCoreのport寿命管理で、detach時に全entryを回収するため再登録された同一port IDは旧entryを継承しない。`snapshot`のraw/expired/active/allocatedはFdbのカウンタ/entriesから作り、queue予算（frame/byte）はFDBと独立。

## 4. 意図的な環境差（理由と不変条件）

- **port参照**: Cは `eb_port_take`/`ebe_rele` でport参照を持ち、`map`/`add_addr` 失敗時に戻す。Rustはコア/呼び出し側が生きた `PortId` を保持し、FDBはポートの有効性・ACL・connectorを知らない。portの寿命管理はコア境界の責務（R3d本体では独立コア）。`detach_port` はport単位の全回収を保証する。
- **ハッシュ/バケット**: Cの `stoeplitz_h64` と256バケットは使用しない。単一の `BTreeMap` がkey searchを担うため、ハッシュ差もバケット分布差も存在しない。
- **データ構造とkey**: CのSMR tailq+RBTと256バケットを、単一の `BTreeMap<(SegmentId, Mac), Entry>` に統合した。Cの `u64` key は16bit `vp` を上位へ寄せるため、当projectの24bit VNI/neutral32bit SegmentIdでは高位が落ちる（review 8252215435 B）。元Cのpackingを盲目的に維持せず、キー表現だけRust環境に必須適応した。バケットはlookupに使われない二重索引で、同じbucketに2keysある正常状態をduplicateと誤判定する `check_buckets` の不具合もあったため、原則どおり除去した。SMR/RBTの二重構造も取り込まない（単一所有Rustで1つのmapが真実、管理操作はretain/rebuild不要）。
- **確保失敗**: Cは `pool_get(PR_NOWAIT)` 失敗で変更せず戻る。Rustのアロケータ失敗はプロセス中止で、公開APIに確保失敗を戻す設計はしない（単一スレッドのFDBでは観測可能な失敗経路にしない）。これは環境差として記録。
- **`add_addr` のcap**: Cは `num+1 >= max` でENOSPC（実質max-1件）。本移植は承認済みの有限cap（同一handle冪等）を優先し、`num >= max`でENOSPC、重複は容量より先に判定。off-by-oneを持ち込まない（fixtureで明示）。
- **agingのスケジュール**: Cは100秒timeout。FDBは `age(now)` を呼び出すだけで、周期/タイマーはコア・スケジューラの責務。境界は維持。
- **統計/ioctl**: `rtfind`/`vareq` のioctl形式・SMR臨界区間は移植しない。`stats`/`entry` は読み取り専用の最小観測。

## 5. 単体fixture（`src/fdb.rs` の `mod tests`）

| fixture | 確認するC対応/差分 |
|---|---|
| `r3d_map_new_refresh_and_count` | `map` 新規/同一port refresh、件数1 |
| `r3d_move_dynamic_keeps_count_and_updates_age` | 動的移動、件数不変、created/age更新 |
| `r3d_move_same_port_refreshes_only` | 同一portは移動しない |
| `r3d_new_key_refused_when_full` | 新規keyのFull、不変 |
| `r3d_full_table_still_allows_move` | 満杯でも既存動的の移動は可 |
| `r3d_static_pin_not_overwritten_by_map` | 静的pinの非上書き |
| `r3d_static_same_port_refreshes_only` | 静的同一portのageのみ |
| `r3d_add_static_duplicate_idempotent_for_same_port` | 同一静的handle冪等 |
| `r3d_add_static_duplicate_other_port_is_eaddrinuse` | 別portはEADDRINUSE |
| `r3d_add_static_duplicate_dynamic_is_eaddrinuse` | 動的keyへの静的追加はEADDRINUSE |
| `r3d_add_static_capacity_allows_max_and_adaptation` | cap=maxの適応、満杯時の冪等/別portの区別 |
| `r3d_add_static_rejects_multicast_and_any` | EADDRNOTAVAIL |
| `r3d_del_esrch_and_count` / `r3d_del_then_relearn_is_created` | ESRCH、件数、再学習はCreated |
| `r3d_detach_port_removes_dynamic_and_static` | port離脱で両方削除、件数 |
| `r3d_flush_all_and_dynamic_only` | ALL/DYNの差と件数 |
| `r3d_age_boundary_resolve_gt_sweep_ge` | `>` vs `>=` の境界 |
| `r3d_age_ignores_static_and_respects_refresh` | static不変、refreshで生存 |
| `r3d_multicast_and_any_ignored` | map/add/resolveの無視/拒否 |
| `r3d_segments_are_independent` | SegmentId独立（同じMACでも別） |
| `r3d_count_and_invariants_across_operations` | 混在操作の不変条件/aging |
| `r3d_key_full_32bit_segment_no_collapse` | 1/65537、0x000001/0xFF0001、0xFFFFFE/0xFFFFFF で同一MAC・異portが2 distinct entry。Cの16bit packingならMoved/衝突する組み合わせ |
| `r3d_key_full_operations_isolated_per_segment` | move/static/add/del/age/detach がfull segment id間で独立。若いentryと期限切れentryの分離 |
| `r3d_key_full_cap_count_and_reclaim` | cap=maxで新規Full、detach後に新規Created、`stats.entries == len` の一致 |
| `r3d_invariants_many_keys_including_full_segment_ids` | 300 key（衝突ID含む）の混在操作、`check_invariants`、全ageで0 |

44/44（`fdb` フィルタ、R3e/R3Bの境界fixture 4件を含む。うち `fdb` モジュール25件＝r3d 21件＋review 8252215435 Bの4件と、既存 l2/l2_core/l2_runtime のFDB関連14件）でPASS。全libは 402 passed / 0 failed / 2 ignored（R3eの12件とBの1件を含む）。clippy `--no-deps -- -D warnings`、`--no-default-features` check は exit 0。`rustfmt --edition 2021 --check src/fdb.rs src/l2_core.rs` は2ファイルを一度整形した後 exit 0（製品動作不変）。

### 5.1 `l2_core` R3e fixtures（C配線の契約）

| fixture | 確認する内容 |
|---|---|
| `r3e_counters_track_move_static_del_age_detach_and_segment_removal` | Fdb単体のcounter/所有権/detach/segment removal/age sweepの一致 |
| `r3e_expired_raw_refreshes_or_moves_without_delete` | 未sweepの期限切れrawをdelete/re-createせずrefresh/move |
| `r3e_full_allows_refresh_move_but_new_refused` | raw満杯で既存keyのrefresh/moveは可、新規はFullで不変 |
| `r3e_fdb_counters_and_authority_match_snapshot` | 学習/move/静的追加/削除/age後sweepで、`snapshot`のraw/segment/port/allocated/activeとFdbの`len`/`segment_raw`/`port_dynamic_raw`/invariantsが一致 |
| `r3e_expired_refresh_move_keeps_counts` | 未sweepの期限切れ動的を同一port refresh・別port moveしてもkey/件数/所有権が維持され、sweep後に0へ |
| `r3e_full_raw_allows_refresh_move_new_refused` | raw満杯でも既存keyのrefresh/moveは可、新規はFdbFullで不変、sweep後に回収 |
| `r3e_segment_cap_refuses_new_and_static_but_allows_existing` | segment capは新規/静的追加を拒否し、既存keyのrefresh/moveは可 |
| `r3e_port_cap_refuses_new_and_move_but_allows_existing` | portの動的MAC capは新規/移動先refusalで不変、空きportへの移動は可 |
| `r3e_detach_reclaims_all_and_reregister_generation` | detachでstatic/dynamic全回収、port ID再登録のgenerationが新旧で混同せず、old handleはStaleHandle |
| `r3e_remove_segment_clears_counters_and_keeps_other_segment` | segment除去で当該entry/counterだけ消え、他segment/portは維持 |
| `r3e_remove_static_dynamic_owner_rules_and_flush` | 静的/動的の所有者規則、別port・静的を動的に削除しない、flush_dynamicはstaticを残す |
| `r3e_full_segment_ids_no_collapse_and_no_cross_segment_forward` | 1/65537/0xFF0001で同一MACが独立entry、known unicastが別segmentへ転送されない |

RED: 旧 `l2_core`（`a454d53`）に「新規contract: 期限切れ未sweepの同一port refresh、`expired==0`」を追加したscratch試験は `Learned{Added}`/`expired=1` でFAIL。GREEN: 修正後 `r3e` 12/12、全lib 402/0/2（`cargo test -p sstp-usernet --lib`）。

## 6. 今回の範囲外（次unit）

> 文書ステータス: §5/§7 の 389/402 などの件数は R3e 時点の歴史値。R4 後は `cargo test -p sstp-usernet --lib` 418/0/2 に、`tests/r4_core_ingress_regressions.rs` の 4/0（multi-segment同一MAC隔離を含む）を加えた 422 件が対象（別 `CARGO_TARGET_DIR` で実測）。port policy のCore統合（R4 simplification）は §8.1 に記録。

- review 8252215435 B のkey/bucket修正は完了（§7）。`l2_core` へのFDB差し替え/配線（C）とR3eの契約fixtureも完了（§7.1）。R4で `if_veb` の port policy を `src/veb_policy.rs` に実装し、R4 simplification（§8.1）でport policyを `Core::PortState` へ移して `Core::ingress` の単一経路に統合。`Core::enqueue_to`/`Core::forward`/public `learn` のpolicy抜け道は削除。next unitは R5: runtime/adapter/VXLAN 実接続とVNI/neutral segmentの独立。
- `if_veb.c` の port policy のうち、学習ON/OFF、unknown flood、source allow-list、LOCKED/egress protection、link-local MAC予約、port単位queue、BC/MC対象port filter、veb_port_inputの順序は R4 で実装（§8）。VLAN/PVIDタグ変換、VID-aware FDB key、QINQ/802.1ad、802.1p PCP mapping、PF/BPF/vport/spans/kernel ifnet/mbuf/SMR/offload は今回の範囲外・延期（§8 C）。中断したタグ変換を本命に組み込まず、通常Ethernet IIとport policy/fwd中核に限定する。
- 実VXLAN/実VTEP/実NIC/実OCI/負荷/musl再ビルド/fuzz/異常系（NOT RUN）。

## 7. review 8252215435 B の修正（key/bucket）

- **不具合**: 旧 `fdb_key` は `((segment.0 as u64) << 48) | mac` で、16bitの `vp` しか保持しなかった。`SegmentId(1)` と `SegmentId(65537)` の同一MACが同一keyになり、学習/移動/resolveが別segmentへ誤配送し得た。旧 `r3d_segments_are_independent` は100/200の小値のみで取りこぼしていた。
- **修正**: キーを neutral の `(SegmentId, Mac)` 組（`BTreeMap`）へ変更し、16bitシフト/バケット/`mix64`/二重索引を削除。`check_buckets` は単一mapの `check_invariants`（`entries.len()==num`、全keyが完全な組で存在、multicast/anyなし）に置換。CのSMR/RBT二重構造は移植しない理由も§4に明記。
- **RED/GREEN**: 新規4 fixtureは旧packing実装では第2のmapが `Moved` になるためRED。本修正後 `cargo test --lib fdb` は 39/39、全lib 389/0/2。RED実行は別実装への一時差し替えでは行わず、旧コードのkey式と新規fixtureの対比で確認（必要なら次回、old blobでのRED実行を追加）。
- **配線（C）**: 本節Bの時点では未実施だったが、§7.1で `l2_core` を `crate::fdb::Fdb` に置換済み（CはR3eで完了）。

### 7.1 review 8255108678 C: `l2_core` へのFDB実統合

- **置換**: `l2_core.rs` の `Kind`/`FdbEntry`/`BTreeMap<(SegmentId, Mac), FdbEntry>`/`fdb_segments`/per-port `dynamic_macs`/第二のmapを削除し、`fdb: crate::fdb::Fdb` を唯一のauthorityにした。`Mac`/`SegmentId`/`PortId` は `crate::fdb` から再export。Coreはport/queue/generation/queue budgetのみ保持。
- **境界（現在）**: `learn_new(segment, mac, handle, now)` はglobal/segment/port capをFdbのraw countで判定し、新規のみ `Fdb::map` の `Created` を使う。既存keyのrefresh/moveは `Fdb::map` に委譲（raw満杯でも可）。moveは移動先のport dynamic rawを確認してから `Fdb::map`。`add_static`/`remove_static`/`remove_dynamic`/`flush_dynamic`/`detach_port`/`remove_segment`/`expire` はFdbの所有権/カウンタ/一括削除APIを使い、Coreは `reclaimed_entries` 等の会計だけ加算。`lookup`/`lookup_active`/`snapshot` は `Fdb::active_entry`（single judgment）を使い、通常learn/resolveに全FDB scanなし。Fdbとqueueのbudgetは独立。
- **RED/GREEN**: 旧 `a454d53` のl2_coreに新規contract（期限切れ未sweepの同一port refresh、`expired==0`）を追加したscratch試験は `Learned{Added}`/`expired=1` でFAIL。修正後 `r3e` 12/12、全lib 402/0/2（R3e時点。R4後は §8/文書ステータスの 418 lib + 3 integration）。
- **検証（R3e時点）**: `cargo test -p sstp-usernet --lib` 402/0/2、`cargo clippy -p sstp-usernet --lib --no-deps -- -D warnings` exit 0、`cargo check -p sstp-usernet --no-default-features --lib` exit 0、`rustfmt --edition 2021 --check src/fdb.rs src/l2_core.rs` exit 0（2ファイルを一度整形、製品動作不変）。`fdb` 44/44。R4の追加検証は §8。
- **証跡**: `docs/results/R42/R3e_FDB_COUNTERS_EVIDENCE.md`。



### 7.2 review 8260477648 B: 単一のactive-entry判定（exact timeout）

- **不整合**: 旧 `Core::entry_expired` は `now-age >= dynamic_timeout` だったが、`Fdb::resolve` は `now-age > max_age`。exact timeoutの未sweep entryがCoreではunknown、Fdbではknownという不一致があり、実フレーム転送の境界がCの `>` からずれていた。
- **修正**: `Fdb::active_entry(now, segment, mac)` を追加し、動的は `> max_age` のみunknown、staticは年齢非依存でknown。`Fdb::resolve` は `active_entry` に委譲。`Core::lookup`/`lookup_active`/`snapshot` はFdbの `active_entry` だけを使い、`Core::entry_expired`（`>=`）を削除。`snapshot`のexpired/active/allocatedも同じ判定。exact timeoutの未sweepはknown、同時刻の `age()`/sweep後はunknown。旧 `r3b_lookup_and_forward_treat_expired_as_unknown` の「exact timeoutで即unknown」を「known→`expire()`後にunknown」へ置換。`r3e_active_entry_matches_resolve_and_exact_timeout`（fdb）でresolve/active_entry一致とage後のunknownを固定。
- **検証**: `cargo test --lib` 402/0/2、`fdb` 44/44、clippy/`--no-default-features` exit 0、`rustfmt --check` 2ファイル exit 0（一度のrustfmt、製品動作不変）。RED/GREENはBの境界テスト置換前後で、既存の期限切れunknown試験が新contract（exactはknown、sweep後はunknown）に適合。
- **証跡**: 本ファイル§7.2、`docs/results/R42/R3e_FDB_COUNTERS_EVIDENCE.md` のB節（commit後に追記）。

## 8.1 review 8269499945: R4 simplification（Core を唯一の独立L2SWへ）

- **採用**: `Core` を唯一の独立L2SWとする。portのsegment/generation/config/countersは `Core::PortState` が所有し、PVLAN定義も `Core::pvlans` が所有。`src/veb_policy.rs` は `PortConfig`/`ParsedFrame`/parse/PVLAN/rule/DropCounter/PortCounters の純粋なpolicy helperと型のみ（`Veb` 本体・`ports` map・固定segment・`ingress`/`egress_check`/`forward` は削除）。`Core::ingress` が handle/generation → 検証 → ingress policy → learn（port設定に従う）→ 目的地解決 → egress policy → `send_egress`（1 frame/1 Arc、per-copy admission/accounting）までを一手に行う。learning off のportは `learning: None` で転送は継続、locked/source allow/rules/blocked reserved dst は従来通り学習前drop。
- **削除した別経路**: `Core::enqueue_to`（public policy抜け道）、`Core::forward`（segment-wide別forward）、public `Core::learn`（learn+enqueueの2段構え）、`forward_explicit`、dead `enqueue_frames`。`ingress_report`/`ingress_learn` は同じ `ingress` 決定のラッパーで、別policy/forwardを持たない。管理API（add_port_config/set_*/add_static/remove_static/remove_dynamic/flush_dynamic/expire/counters/lookup_port）はport identityを一つに保つ。
- **複数segment**: 1つのCoreに 1/65537 等の複数segmentと同一MACを保持でき、FDB/queue/port policyはsegment単位。`lookup_port(segment, mac)` でsegment明示し、全segment横断の `lookup_mac` は削除（旧試験はsegment明示lookupへ変更）。テスト `core_multi_segment_known_unicast_is_isolated` が同一MACのseg1/seg65537で既知ユニキャストを相互転送しないこと、MAC移動、detach/reuse後のstale handle拒否と新generationの動作を確認。
- **検証（この変更、実測）**: `cargo test -p sstp-usernet --lib` 418/0/2、`cargo test --test r4_core_ingress_regressions` 6/0（multi-segment、known deny/no-fallback、finite policy limits/stale setter）、`cargo clippy --locked --all-targets -- -D warnings` exit 0、`cargo fmt --all -- --check` exit 0、`cargo check --no-default-features --lib` exit 0。lib 418は既存のR3/R4 fixtureを含む。musl release/fuzz/OCI/real adapter/VXLAN/perfは NOT RUN。
- **証跡**: 本節、`docs/results/R42/` の当該run記録。code commit: `1bb3315564b49884b8b6b54ded9efb6da84121f8`（docs追記後のHEADは親）。push後 `origin/fix/r41-abnormal-close-reconnect` と一致を確認。

## 8. review 8264061416: R4 core acceptance（single Core enqueue path / port policy fixes）

- 位置づけ: R4本体受入は本節で完了。R5は runtime/adapter/VXLAN 実接続。R4 PASSの範囲は「Veb port policy + Core の単一 enqueue/accounting/管理/aging/静的add-del-detach/expire」で、adapter実接続、VXLAN/VNI実接続、OCI、fuzz、perf、musl releaseは NOT RUN。
- B: 唯一のCore ingress/forward delivery
  - `Veb::ingress`: neutral Ethernet II parse（802.1Q taggedはTaggedUnsupportedでfail-closed、tag strip/add/rewrite/VID-aware FDBなし）→ port policy（PVID/PVLAN/rules/LOCKED/learning/source allow/reserved dst/egress）→ egress候補list → `egress_check`（policy + queue admission per candidate）→ `Core::enqueue_to` → `Core::forward_explicit` → `Core::send_egress`（1 frame/1 Arc、per-copy queue admission/enqueue/accounting）。
  - `Core::ingress_report` は通常の単一入口として `ingress_ctx` → `learn_internal` → `forward` → `send_egress` を共有し、Veb policyをバイパスしない通常Core経路。`Core::forward` はsegment-wide forwarding/legacy caller用に残すが、deliveryは同じ `send_egress`。`enqueue_frames`（per-copy frame Vec、O(n²) dedup、事前Arc）はcallerなしのdead codeだったため削除。Veb/adapterは `handle+frame` で正規policy/明示egress経路を通る。
  - Core単体: 1つの `Fdb`、full-width neutral `SegmentId` の複数segment、port generation、`add_static/remove_static/remove_dynamic/flush_dynamic/detach/remove_segment/expire`、per-port/global queue budget。Vebは1 segmentのpolicy facadeで、multi-segment Veb一般化はR5。Coreのmulti-segment/one-FDB/aging/staticはr3d/r3eで既存カバレッジ。
- C: VLAN/PVLANの扱い（本命に不完全変換を入れない）
  - `veb_policy` はneutral Ethernet IIのみ。802.1Q taggedは拒否、PVIDはPVLAN/protected policyのみ、VIDをFDB keyにしない、QINQ/802.1ad/802.1p PCP mapping/tag strip/add/rewritingなし。Cのincomplete parse/with_vlan_tag相当は本unitに含めない（Git履歴に旧版が残る）。VLAN/PVID/VID-aware FDB/access-trunk/source-VLAN契約は将来独立unit。ARP/PF等の追加scopeも保留。VLAN/PVLAN tag conversionをPASSに数えない。
- D: 本体不具合の修正
  1. `Core::ingress_report`: ZeroSource/GroupSourceのNotLearnedはforwardせずinvalid-source drop（no_egress）。FDB/MAC capacity等のNotLearnedは従来通りforward。Veb ingressはpolicy前/学習前にinvalid sourceをdrop。
  2. `Veb::ingress`: policy/learning/egressの前にhandle generationを検証（learning offでも）。`Veb::remove_port`: ports mapのcurrent generationとCore entryを検証してからconfigをremove。stale handleで再利用port idのcurrent configを消さない。admin/queue/agingのgenerationもCoreで一貫。
  3. `is_8021_reserved`: 最後octet <=0x0fかつ 0x00/0x0b/0x0c/0x0d/0x0f のみreserved。0x10-0xffはreservedでなく通常flood/forward。
  4. `Core::send_egress`: invalid/explicit no-egressとqueue-full copyを1回だけaccounting。queue-fullはper-copyで他port配送を妨げない。dead `enqueue_frames`の重複accounting/O(n²)/事前Arcを削除。
  5. `Veb::add_static/remove_static/remove_dynamic/flush_dynamic/expire`を追加し、Core/FDB経由でtest。static pinとsource allow-listの独立、LOCKED pre-learning、DISCOVER=falseのunknown flood vs known配送、static+多MAC dynamic port共存、queue partialの他port配送/bytes/同一segment、exact timeout known→sweep unknown、stale detach/ingress（learning off）、invalid source queue0をfixture化。
- Fixtures: `r42_veb_static_plus_dynamic_multi_mac_port`, `..._locked_prelearning_static_learning_off`, `..._source_allow_vs_static_pin`, `..._unknown_flood_flag_known_still_delivers`, `..._queue_partial_other_port_delivers`, `..._static_and_expire_through_veb`, `..._reserved_last_octet_range`, `..._tagged_frame_refused_fail_closed`, `..._pvid_range_and_stale_handle`, integration `r4_core_ingress_regressions`（6 tests: invalid source / stale handle / reserved range / multi-segment known unicast isolation / known deny no-fallback / finite policy limits and stale setter）。
- RED/GREEN: 旧2dc10d0で `tests/r4_core_ingress_regressions.rs`（別CARGO_TARGET_DIR）: invalid source FAIL（forwarded 1 vs expected 0）、reserved :10 FAIL（0 vs 1）、stale handleは旧でもCore enqueue generationで拒否（old FAILではない）。新tree 3/3 PASS。旧FAILの2件が修正対象、staleは既にCore enqueueで拒否されていたがVeb ingressでも明示検証。
- 検証（実測、target `builds/target-r4-new`）:
  - `cargo test -p sstp-usernet --lib`: 418 passed/0 failed/2 ignored
  - `cargo test -p sstp-usernet --test r4_core_ingress_regressions`: 3/0
  - `cargo test -p wstp-experimental --lib`: 35/0
  - `cargo test -p wstp-experimental --test gateway_relay`: 7/0
  - `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings`: exit 0
  - `cargo clippy --locked -p wstp-experimental --lib`: exit 0（無関係なwstp-experimental側の既存warning 2件、exit 0）
  - `cargo check -p sstp-usernet --no-default-features --lib`: exit 0（`--lib` test buildのtcp_bridge feature-gated helperは既存E0405でcompile不可のためcheckで確認）
  - `rustfmt --edition 2021 --check src/l2_core.rs src/veb_policy.rs tests/r4_core_ingress_regressions.rs`: exit 0
  - musl release/fuzz/OCI/real adapter/VXLAN/perf: NOT RUN
- 証跡: `docs/results/R42/R4_CORE_ACCEPTANCE.md`。commit: `b5bc0504386538220a24ccffb447b4650f860373`（push後 `HEAD` == `origin/fix/r41-abnormal-close-reconnect`）。

## R4 follow-up (review 8272870575): per-copy dispatch, finite policy, stale setters

- **位置づけ**: R4の単一Core構造は維持し、前reviewの逐次候補/配列/clone/二重clock/古いmulti-segment fixtureと無制限policy管理の指摘だけを最小修正。新規機能・PVLAN/ARP/tag変換・実adapter/VXLANは追加しない。
- **修正（`src/l2_core.rs`）**:
  - `egress_allowed_cfg`（policy, pure）と `enqueue_copy`（queue admission + 1 Arc + immediate enqueue/account）を候補ごとに1回だけ呼ぶ。`candidates`/`egress` のVec、FDB lookup後のconfig clone、port listの`contains`スキャンは削除。knownは単一port、group/unknownは同一segmentのrunning portを一度だけ巡回し、`flood_unknown`/`running`/同一port/segmentで絞る。
  - 受信policy（locked/source allow/rules_in/block_nonip/reserved dst）はFDB学習後にimmutable config borrowで判定し、queue/stat/counterはfieldごとにmutable borrow。`now`はingress冒頭で1回だけ取得（LOCKED/learningのclock二重取得を解消）。
  - queue-full copyは他候補を止めず、全copy drop時も `stats.queue_drop_copies` を加算（以前の「全drop時にカウント0」を修正）。部分成功は `egress_ports`/accepted/dropped の既存契約を維持。
  - 有限policy: `Policy` の `max_rules_per_port`(8)/`max_source_macs_per_port`(16)/`max_protected_domains_per_port`(8) を `add_port_config` と各setter（rule in/out、source allow）で検証。0はInvalidPolicy。無制限pushは残さない。stale handleは `StaleHandle`（setter/ingress）。`lookup_mac`（全segment横断）は削除し、`lookup_port(segment, mac)`/FDBのsegment明示lookupのみ。
  - `ingress_learn` は `#[cfg(test)] pub(crate)` の明示的なtest用ラッパーに固定（製品adapterは `Core::ingress` のみ）。learning offのportは `learning: None` で転送継続。
- **テスト（既存fixtureの最小変更＋追加）**: `core_multi_segment_known_unicast_is_isolated` を既知mac9宛unicast（seg1 h2→h1、segB h4→h3、MAC移動、detach/reuse）に修正。`core_known_unicast_policy_deny_does_not_flood`（owner egress denyでfloodしない）を追加。`core_finite_policy_limits_and_stale_setter`（1上限でadd/updateがPolicyFull、stale setterがStaleHandle）を追加。integration 6/0。lib 418/0/2（既存fixture含む）。
- **検証（実測）**: `cargo test -p sstp-usernet --lib` 418/0/2、`cargo test -p sstp-usernet --test r4_core_ingress_regressions` 6/0、`cargo clippy --locked --all-targets -- -D warnings` exit 0、`cargo fmt --all -- --check` exit 0。musl release/fuzz/OCI/real adapter/VXLAN/perf/musl staticは NOT RUN（R5/別工程）。
- **証跡**: 本節、`docs/results/R42/`。commit `3db96ed70abf149ee2f2fabf9f212dbbf6ce1ba9`（push後 `origin/fix/r41-abnormal-close-reconnect` と一致）。docsは同一commitに含む。
- **Not claimed**: adapter/VXLAN実接続、musl release/fuzz/perf/異常系、PVLAN/ARP/tag変換、実NIC/VTEP/OCI、merge/tag/release/public化、PR #1。Free model only.