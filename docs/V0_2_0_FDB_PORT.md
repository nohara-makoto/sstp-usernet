# U4 R3d: OpenBSD `if_etherbridge` FDB コアのRust移植

- 状態: 実装・単体fixture 完了（`src/fdb.rs`）。review 8252215435 B の24bit key/bucket修正済み。`l2_core` への配線（C）と `if_veb` の port policy は次unit。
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

`Fdb::map` は C と同じ順序:

1. multicast/anyなら `Ignored`（登録なし）。
2. 既存keyがあれば age を `now` に更新（値が変わる場合のみ）。動的でportが違うなら、bucketから外し同一keyでport/created/ageを更新してbucket尾へ戻す（`Moved`、件数不変）。静的でportが違えば `StaticKept`（非上書き）。静的で同一portなら ageのみ更新（`Refreshed`）。
3. 既存がなければ `num >= max` なら `Full`（何も変更しない）。新規動的を挿入し `num+1`、bucket尾へ（`Created`）。

不変条件（`check_invariants` で検証）:

- `entries.len() == num <= max`（public mutation後）。
- キーは `(SegmentId, Mac)` の完全な組。`BTreeMap` の単一キーが重複なし・全key一度を構造的に保証し、16/24bitへの切り詰めや二重索引は存在しない。
- 静的entryは `map` で移動・上書きされない。`detach_port`/`flush`/明示`del`でのみ消える。
- `resolve` のunknown境界は `>`、`age` の回収境界は `>=`（Cの差を維持）。
- `add_static` は同一静的+同一portの冪等再追加以外で既存keyを変更しない。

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

39/39（`fdb` フィルタ、うち `fdb` モジュール25件＝r3d 21件＋review 8252215435 Bの4件と、既存 l2/l2_core/l2_runtime のFDB関連14件）でPASS。全libは 389 passed / 0 failed / 2 ignored。clippy `--no-deps -- -D warnings`、`rustfmt --check src/fdb.rs`、`--no-default-features` check は exit 0。

## 6. 今回の範囲外（次unit）

- review 8252215435 B のkey/bucket修正は完了（本ファイル§7）。`l2_core` へのFDB差し替え/配線（C、未実施）と `if_veb` の port policy は次unit。
- `if_veb.c` の port policy: 学習ON/OFF、unknown flood、任意source allow-list/学習上限、LOCKED/egress protection、link-local MAC予約、port単位キュー/順次送信、BC/MCの対象port filter、veb_port_inputの順序。設計は [V0_2_0_L2SW_REDESIGN.md](V0_2_0_L2SW_REDESIGN.md) と C `if_veb.c` 1186–1429/1057-/936–1051 に従い次review。
- 実VXLAN/実VTEP/実NIC/実OCI/負荷/musl再ビルド/fuzz/異常系（NOT RUN）。

## 7. review 8252215435 B の修正（key/bucket）

- **不具合**: 旧 `fdb_key` は `((segment.0 as u64) << 48) | mac` で、16bitの `vp` しか保持しなかった。`SegmentId(1)` と `SegmentId(65537)` の同一MACが同一keyになり、学習/移動/resolveが別segmentへ誤配送し得た。旧 `r3d_segments_are_independent` は100/200の小値のみで取りこぼしていた。
- **修正**: キーを neutral の `(SegmentId, Mac)` 組（`BTreeMap`）へ変更し、16bitシフト/バケット/`mix64`/二重索引を削除。`check_buckets` は単一mapの `check_invariants`（`entries.len()==num`、全keyが完全な組で存在、multicast/anyなし）に置換。CのSMR/RBT二重構造は移植しない理由も§4に明記。
- **RED/GREEN**: 新規4 fixtureは旧packing実装では第2のmapが `Moved` になるためRED。本修正後 `cargo test --lib fdb` は 39/39、全lib 389/0/2。RED実行は別実装への一時差し替えでは行わず、旧コードのkey式と新規fixtureの対比で確認（必要なら次回、old blobでのRED実行を追加）。
- **配線（C）は未実施**: `l2_core` は独自のFDB/カウントを保持したままで、`crate::fdb::Fdb` への差し替えは次unit。Cを行うまで、新FDBをl2_coreに混在させない。