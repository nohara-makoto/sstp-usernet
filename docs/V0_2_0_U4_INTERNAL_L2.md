# U4 第1単位 — メモリ内Ethernetポートモデル（内部L2最小実装）

- review: 8125499151 (dot-review report=8125484343 への CONTINUE)
- 対象: branch `fix/r41-abnormal-close-reconnect`、HEAD は本ファイルと同一コミット
- 前提: docs/V0_2_0_USERNET_INTEGRATION.md §2（Linux bridge 参照の内部L2要件）、
  docs/V0_2_0_RELEASE_TRACKER.md「内部L2 未実装・必須」行
- 本単位の位置づけ: **メモリ内モデルのみ**。外部接続（VTEP・実NIC/TUN・ホスト
  ネットワーク操作）は一切持たない。L3 ルーター (`router.rs`) の動作は無変更。
  U2 実コネクター統合・U4 実統合（VXLAN接続・WSTP配線）は本単位に含まない。

## 0. review指示のうち本単位で対応した証跡訂正

`docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md` 第3節に「固定ベクタは境界変換用のバイト列
であり、IPv4 checksum・実通信上の有効性は検証していない」旨を review ID 付きで
追記した（本コミットに含む）。

## 1. 既存実装・既存ライブラリの確認（着手前）

| 確認対象 | 結果 | 判定 |
| --- | --- | --- |
| 既存の Ethernet II header 扱い | `src/vxlan.rs` がバイトレベルで dst/src/ethertype を構築・解析（`ETH_LEN=14`, `ETHERTYPE_IPV4/ARP` 定数込み） | **定数・方式を再利用** |
| upstream smoltcp `wire::EthernetFrame` | smoltcp 0.14 に存在するが `medium-ethernet` feature で gate されており、`netstack-smoltcp` 経由の本ビルドでは **利用不可** (`no EthernetFrame in wire`, configured out を実確認) | 不採用。feature/依存追加はしない |
| 既存の同一L2区間ポートモデル/FDB | 存在しない（`vxlan.rs` は固定ゲートウェイ1対向のL3往復専用で、複数Ethernetポートのモデルなし） | **新設**（本モジュール） |

結論: Ethernet II の扱いは既存 `vxlan.rs` と同一のバイトレベル方式・共有定数で
統一し、新規依存・新規feature・未使用の抽象化は追加していない。

## 2. 実装（src/l2.rs、新規・約130行の製品コード）

`EthernetSwitch` — 単一共有L2セグメントのメモリ内ポートモデル:

- `register(port, mac)` / `unregister(port)`: 端末の通常登録・離脱。1ポート1MAC・
  1MAC 1ポートを強制（ユニキャストMACのみ、グループビット設定MACは拒否）。
  離脱後の同一 port/MAC 再登録は空 inbox からやり直す（旧フレームの残存なし）。
- `forward(from, frame)`: 既知ユニキャストを登録所有ポートへ **バイト完全一致**
  で配送。L2 はヘッダの解釈も書換もせず、与えられたバイト列をそのまま格納。
  境界は次のとおり:
  - 入力ポートへの折返し防止（dst が送信ポート自身の MAC → `DroppedFoldback`）
  - 未知のユニキャスト → `DroppedUnknown`（flooding は本単位の対象外）
  - broadcast/multicast → `DroppedGroup`（グループ配送範囲は本単位の対象外）
  - inbox 上限 64（`DroppedInboxFull`）— AGENTS.md §8.1 の有限資源規則
  - Ethernet II ヘッダ長未満 → `DroppedMalformed`
- `recv(port)`: 宛先ポートから1フレーム取り出し（FIFO）。
- ソケットなし・asyncなし・VNIなし・`router.rs`/`serve.rs` への配線なし
  （`lib.rs` の `pub mod l2;` 追加のみ）。認証・ACL・世代管理には触れない。

## 3. 仕様 (§2「内部L2」) との対応整理

| 仕様項目 (V0_2_0_USERNET_INTEGRATION.md §2) | 本単位の実装 | 達成扱い |
| --- | --- | --- |
| 複数Ethernetポートの同一L2区間接続 | ポート登録・バイト一致配送で正常系のみ実測 | **実測済み（最小）** |
| 入力ポートへの折り返し防止 | `DroppedFoldback` として実装・実測 | **実測済み** |
| VNI別MAC学習 | 静的登録のみ。動学習なし・VNI軸なし | 未実装（VXLAN統合単位で対応） |
| FDB上限・期限 | inbox 上限のみ。MAC表の期限なし | 未実装 |
| 未知宛先の転送範囲 | `DroppedUnknown`（flooding しない） | 未実装（設計判断待ち） |
| ブロードキャスト/マルチキャスト転送範囲 | `DroppedGroup`（配送しない） | 未実装 |
| PPP/TUN側へのEthernet BC流入禁止 | モデルが配線を持たないため該当なし | 将来統合単位で検証 |

## 4. 単体fixture（メモリ内・固定フレーム・正常系）

`src/l2.rs` tests（固定60バイトEthernet IIフレーム、`0x5A` 固定ペイロード46バイト。
**L2モデルは内側パケットの妥当性を検証しない** — ペイロードは任意の固定バイト列）:

1. `l2_two_port_unicast_delivery_byte_exact` — 2ポート: 宛先1件のみへバイト一致
   配送、重複なし、送信ポートは無受信。
2. `l2_three_port_delivery_only_to_destination` — 3ポート: 関係ないポートは無受信、
   同一セグメントでの逆方向配送もバイト一致。
3. `l2_register_leave_normal_lifecycle` — 登録/重複拒否（ポート・MAC）/通常離脱後は
   未知宛先扱いで非配送/同一 port+MAC 再登録で空 inbox から再開/未登録ポートの
   離脱は no-op。
4. `l2_standing_drop_policies` — モデル定義の定常ポリシ（折返し・broadcast・未知
   ユニキャスト・未登録送信元・短フレーム）がすべて非配送で完了すること。

## 5. 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| 新規4 fixture (`cargo test --locked -p sstp-usernet --lib -- l2::tests`) 3回連続 | **3/3 PASS**（各回 4 passed; 0 failed、0.00s、exit 0） |
| `cargo test --locked -p sstp-usernet --lib`（全体） | **212 passed / 0 failed / 2 ignored**（11.98s、exit 0。前回 208 から +4） |
| `cargo test --locked -p sstp-usernet --test router_integration`（実TLS/SSTP/PPP回帰・1回） | **1/1 PASS**（0.71s、exit 0） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/l2.rs src/lib.rs` | clean |

異常系を含む包括的実行、fault-injection、fuzz は review 指示により本ラウンド
実施対象外。`DroppedInboxFull` は本ラウンドの通常fixtureでは到達未実測（実装・
定義のみ。過負荷試験は将来単位）。

## 6. 未達・未測定（完了扱いにしない）

- **U4全体として第1単位（メモリ内モデル）のみ完了**。実VXLAN対向との接続、VNI別
  MAC学習/FDB期限・上限、未知宛先/BC転送範囲の設計判断、WSTP/SSTP実配線、
  ARP・MTU境界・戻り経路の実測は未実装・未着手。実コネクター (U2) と実統合は
  review指示どおり未達として保全する。
- モデルは現時点でどこからも実使用されていない（次単位以降の配線待ち）。
- U1残要件（禁止宛先2端末fixture・旧応答破棄）、U3/U5 NOT RUN は不変。
- 依存込みclippyの依存側既存失敗 (wstp-experimental type_complexity)、
  R42 standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB
  終端SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。
- 実測は所有者管理のローカル隔離環境のみ。正式GO・master merge・tag・releaseは別承認。

## 7. 証跡

- 本ファイル (docs/V0_2_0_U4_INTERNAL_L2.md、新規)
- docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md（固定ベクタの位置づけ明記、§0参照）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行と内部L2行の更新）

秘密情報・認証情報・生ログ全文は含めていない。
