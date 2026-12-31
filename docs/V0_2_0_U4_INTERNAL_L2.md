# U4 内部L2 — メモリ内Ethernetポートモデル（第1〜第14単位）

> **2026-12-31 改定（旧証跡・非規範）:** 本書の第1〜第22単位は、静的MAC登録前提の旧L2モデルと旧試験の履歴である。新設計（[V0_2_0_L2SW_REDESIGN.md](V0_2_0_L2SW_REDESIGN.md) / [V0_2_0_DESIGN_POLICY_AUDIT.md](V0_2_0_DESIGN_POLICY_AUDIT.md) / このファイル冒頭の16:25〜16:30規範）では、ポートとMAC/FDB資源の独立、動的学習・移動・aging・フラッディング、ポート単位キュー、任意ポートポリシーが必須で、旧モデル/旧試験の維持や互換は受入条件ではない。旧証跡はGit履歴に保全し、新設計の合格には転用しない。本書の実測はその時点の旧モデルの記録として維持する。

- 第1単位 review: 8125499151 (dot-review report=8125484343 への CONTINUE)
- 第2単位 review: 8125870667 (dot-review report=8125853298 への CONTINUE。§8参照)
- 第3単位 review: 8126137613 (dot-review report=8126123860 への CONTINUE。§10参照。
  **ただし§10のBC既定動作は第4単位で訂正** — review 8126411735 が指摘した
  「既定動作変更」を明示選択へ限定・既定非配送を復元。§11参照)
- 第4単位 review: 8126411735 (dot-review report=8126398362 への CONTINUE。§11参照)
- 第5単位 review: 8126678292 (dot-review report=8126664590 への CONTINUE。§12参照)
- 第6単位 review: 8127613103 (dot-review report=8127595433 への CONTINUE。§13参照)
- 第7単位 review: 8133539586 (dot-review report=8133523286 への CONTINUE。§14参照)
- 第12単位 review: 8138638728 (dot-review report=8138615784 への CONTINUE。§19参照)
- 第12訂正 review: 8139196744 (dot-review report=8139196744 への CONTINUE。§20参照)
- 第13単位 review: 8139915064 (dot-review report=8140460041 への CONTINUE。§21参照)
- 第14単位 review: 8140481647 (dot-review report=8140481647 への CONTINUE。§22参照)
- 第16単位 review: 8141480242 (dot-review report=8141450329 への CONTINUE。§22.8参照)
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

## 8. 第2単位 (review 8125870667) — 有限資源契約 + 独立有限セグメント

review 8125870667 のCONTINUE指示に対応: ポート/FDB・キュー・フレーム資源の有限な
契約の明確化、複数フレームFIFOと独立した有限セグメントのモデル上の取り扱い、
通常配送・登録解放・順序・宛先・バイト一致の個別確認、学習/グループ配送は設計と
資源上限の整理のみ（挙動変更なし）。U2 PPP回帰は当該経路に変更がないため
再実行していない。

### 8.1 実装（src/l2.rs、純追加。git diff 242 insertions / 0 deletions）

有限資源契約（AGENTS.md §8.1 準拠。値はモデル段階の設計値で、統合単位で設定値と接続する）:

| 資源 | 上限 | 態度 |
| --- | --- | --- |
| ポートinbox（キュー） | 64 フレーム/ポート（第1単位から） | 超過は `DroppedInboxFull` で破棄 |
| ポート表/FDB（静的登録） | 64 ポート/セグメント | 超過の通常登録は `L2Error::PortTableFull` で拒否（キュー投入・黙破棄なし） |
| セグメント数 | 16 / `L2Network` | 超過は `L2Error::SegmentTableFull`、重複IDは `SegmentAlreadyExists` で拒否 |
| フレーム長 | 16,384 バイト/フレーム | 超過は `ForwardOutcome::DroppedOversize` で破棄。モデル段階の有限メモリ契約であり、実効上限制はVXLAN統合単位で underlay_mtu - 50 (AGENTS §15.3) から導出する |

`L2Network` — 有界な独立L2セグメントの集合:

- `add_segment(id)` / `remove_segment(id)` / `segment(id)` / `segment_count()`。
- セグメント間で何も共有しない: ポートID・MAC束縛はセグメント単位の名前空間で、
  同じ port/MAC 組が別セグメントに独立に登録できる。一方のセグメント内の配送が
  他方に届くことはない。
- セグメントIDはモデル上の平易な名前空間キーであり、VXLAN VNI対応づけでは
  ない。VNI別MAC学習/FDBは後続単位で、本単位の挙動はそれを先取りしない。

### 8.2 学習・グループ配送の設計整理（本単位は設計記録のみ、挙動変更なし）

review指示（既存の未知/グループ宛て非配送を無断で拡張しない）どおり、
`DroppedUnknown` / `DroppedGroup` は第1単位のまま変更していない。

- 動的MAC学習: 将来単位ではセグメント（最終的にはVNI）別の有限FDB
  （登録上限 + 期限つきエントリ）として追加する。それまで静的登録のみが
  所有者の唯一の真実源。学習1件あたりのコストはFDBエントリ1件で有限。
- 未知ユニキャスト flooding: 配送コストは「登録ポート数 × フレームバイト」で、
  現行の資源上限だけでは_ports×FRAME_CAP_桁の増幅になり得るため、転送範囲の
  設計判断（どのポートへ流すか・ per-port inbox上限との相互作用）を保留し
  継続 `DroppedUnknown`。
- ブロードキャスト/マルチキャスト: 範囲は明示的な購読境界（per-port受領上限込み）
  が必要。判断まで `DroppedGroup` を維持。
- PPP/TUN側へのEthernet BC流入禁止（仕様§2）: 配線がまだないため該当なし。
  統合単位で最初に検証する項目として明記しておく。

### 8.3 新規単体fixture（3件・メモリ内・固定フレーム・通常系のみ）

1. `l2_multi_frame_fifo_order_and_byte_match` — 8つの互いに異なる固定フレーム
   （ethertype/ペイロードバイトで一意）をA→Bへ一括送信: 全件 `Delivered{to:2}`、
   取り出しは送信順（FIFO）・1フレームずつバイト完全一致、inbox 排空、
   非宛先ポート・送信ポートは無受信。
2. `l2_segments_are_independent_namespaces` — 2セグメントに同一 port/MAC 組を
   独立登録（名前空間分離の実証）: セグメント10内の双方向配送はバイト一致、
   セグメント20は無受信（分離）、セグメント20内でも同一バイト列が独立に配送
   される。セグメント10の remove/re-add は空の名前空間から再開し、セグメント20
   の登録は影響を受けない（セグメント単位の通常登録・解放）。
3. `l2_finite_capacity_contract_normal_registrations` — 通常登録操作のみで
   有限契約を確認: セグメント16件追加OK・17件目は `SegmentTableFull`、重複IDは
   `SegmentAlreadyExists`。1セグメントに64ポート登録OK・65件目は
   `PortTableFull`。上限はセグメント単位（別セグメントは同一登録を受け付け）、
   ポート表満杯状態でも通常配送はバイト一致で動作。

### 8.4 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| 新規3 fixture、3回連続 (`cargo test --locked -p sstp-usernet --lib -- <3名> --exact`) | **各回 3/3 PASS**（3 passed; 0 failed、0.00s、exit 0） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/l2.rs` | clean（本コミットで本ファイル全体を適用整形済み） |

review指示により、既存l2第1単位4試験・全lib・router_integration・
fault-injection・fuzzは本ラウンド実施対象外（最終実測は ae4bfb5 時点:
lib 212/0/2、router_integration 1/1）。共有パスへの変更は「上限未満では
不活性な純追加」であり（register に容量検査追加・forward に過大長検査追加）、
既存試験の条件範囲（≤3ポート・60バイトフレーム）では挙動不変であることを
コンパイルとclippyで確認したが、既存試験の再実行は行っていない。

`DroppedOversize`・`DroppedInboxFull` は本ラウンドの通常fixtureでは到達
未実測（過大フレーム構築・過負荷はreview指示の対象外。定義・実装のみ。
`PortTableFull`/`SegmentTableFull`/`SegmentAlreadyExists` はfixture 3で通常
操作の範囲で実測済み）。

### 8.5 第2単位の未達・未測定（完了扱いにしない）

- モデルは依然どの製品経路からも実使用されていない（`lib.rs` の既存 `pub mod
  l2;` のみ。router/serve/vxlan への配線なし）。
- 動的MAC学習・FDB期限・flooding・グループ配送範囲は設計整理のみ（§8.2）で
  挙動変更なし。VNI対応づけなし。
- `DroppedOversize` / `DroppedInboxFull` は未到達実測。ARP・MTU境界・実VXLAN対向・
  戻り経路は未着手（U4全体としては引き続き部分）。
- U2実コネクター統合・U3/U5 NOT RUN・U1残要件は不変。PPP経路（router/ppp）に
  変更がないためU2 PPP回帰は再実行していない。
- 依存込みclippyの依存側既存失敗、R42 standing NOT PASS（クライアント起点正常EOF
  両transport、no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。

## 9. 証跡（第2単位分）

- 本ファイル §8（新規）
- src/l2.rs（有限契約 + `L2Network` + 正常fixture 3件）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行・内部L2行の更新）

秘密情報・認証情報・生ログ全文は含めていない。

## 10. 第3単位 (review 8126137613) — 通常ブロードキャスト配送

review 8126137613 のCONTINUE指示に対応: メモリ内静的ポートモデルにおける
**通常のブロードキャスト配送**（仕様§2「内部L2」で必要）の小規模な実装・fixture。
既定のgroup/unknown非配送（マルチキャスト・未知ユニキャストflooding）は変更なし。
外部接続・実VNI配線なし。L3 (`router.rs`)・認証・ACL・世代管理は無変更。

### 10.1 実装（src/l2.rs、製品コード約30行の追加）

- `BROADCAST_MAC` (`ff:ff:ff:ff:ff:ff`) 宛てフレームを、同一セグメントの
  登録済み全ポートのうち**入力ポートを除く全員**へバイト完全一致で配送。
  新規 `ForwardOutcome::Broadcasted { recipients }` が配送先数を返す
  （送信ポートのみのセグメントでは `recipients: 0`。黙破棄と区別可能）。
- 折返し防止: 送信ポート自身はブロードキャストの受信者にならない。
  登録MACは常にユニキャスト（registerがグループビットMACを拒否）のため、
  ブロードキャストはfoldback規則と衝突しない。
- all-or-nothing: 受信者のいずれかのinboxが上限 (64) に達している場合は
  部分配送をせず全体を `DroppedInboxFull` で破棄（有限資源契約 AGENTS §8.1）。
- マルチキャスト（グループビット設定・非broadcast）は `DroppedGroup` を維持。
  動学習・flooding・VNI対応づけは §8.2 の設計整理のまま本単位の対象外。

### 10.2 通常の登録解放時のモデル資源・キュー保有（仕様・記録の整合）

- 通常登録1件が保有するのは port entry（MAC束縛 + 空の有限inbox）のみ。
- 登録中のinboxは最大64フレーム、各フレーム最大16,384バイト（`FRAME_CAP`）。
  通常の小さいデータのみを想定し、本ラウンドのfixtureは60バイト固定フレーム。
- 通常離脱 (`unregister`)・セグメント除去 (`remove_segment`) で保有資源は直ちに
  全解放。再登録・再追加は空のinbox/名前空間から再開（第1・2単位と同じ）。
- モデル上の全体キューpayload理論上限は SEGMENT_CAP(16) × PORT_CAP(64) ×
  INBOX_CAP(64) × FRAME_CAP(16,384B) = 1,073,741,824B（約1 GiB、管理構造体別）。
  **有限だが実用上大きく、実測RSSとは別物**。試験での大量メモリ確保は不要・未実施。
  実効バイト予算は統合単位で設定値（underlay_mtu・ポート数等）から導出する方針
  （§8.1の記載を継承・明文化）。

### 10.3 新規・更新fixture（メモリ内・固定フレーム・通常系のみ）

1. 新規 `l2_broadcast_normal_delivery_three_ports` — 3ポート・正常固定
   フレーム1件: `Broadcasted { recipients: 2 }`、両受信ポートが同一バイト列を
   受領、重複なし、送信ポートは無受信（折返しなし）。
2. 更新 `l2_standing_drop_policies` — 第1単位の「broadcast → `DroppedGroup`」
   assertを本単位の挙動変更に合わせ、マルチキャストMAC (`01:00:5E:00:00:01`)
   に置換。マルチキャスト非配送・未知ユニキャスト非配送・折返し・未登録送信元・
   短フレームの定常ポリシassertは不変。
3. 他の第1・2単位fixtureはユニキャスト専用で本変更の影響外（新規分岐は
   dst == `ff:ff:ff:ff:ff:ff` のみ）。

### 10.4 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| l2モジュール全体 (`cargo test --locked -p sstp-usernet --lib -- l2::tests`) 3回連続 | **各回 8/8 PASS**（8 passed; 0 failed; 0 ignored、0.00s、exit 0。第1単位4 + 第2単位3 + 第3単位1） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/l2.rs` | clean |

review指示により、全lib・router_integration・fault-injection・fuzz・過負荷
（inbox満杯状態のブロードキャスト）は本ラウンド実施対象外。`DroppedInboxFull`
のブロードキャスト経路と `Broadcasted { recipients: 0 }` は実装・定義のみで
本ラウンド到達未実測。

### 10.5 第3単位の未達・未測定（完了扱いにしない）

- ブロードキャストはあくまでモデル内。実VXLAN/VTEP・WSTP/SSTP実配線なし。
  VNI別BC範囲、PPP/TUN側へのEthernet BC流入禁止（仕様§2）の検証は統合単位待ち。
- マルチキャスト配送・未知ユニキャストflooding・動的MAC学習・FDB期限は
  引き続き未実装（§8.2の設計整理どおり、挙動変更なし）。
- ARP等のプロトコル相互運用は未測定（別の未測定項目として保全）。
- U2実コネクター統合・U3/U5 NOT RUN・U1残要件は不変。U4全体は引き続き「部分」。
- 依存込みclippyの依存側既存失敗 (wstp-experimental type_complexity)、
  R42 standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB
  終端SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。

### 10.6 証跡（第3単位分）

- 本ファイル §10（新規）
- src/l2.rs（`BROADCAST_MAC` / `Broadcasted` outcome・fixture 1件新規・
  既存1件のbroadcast→マルチキャスト置換）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行・内部L2行の更新）

秘密情報・認証情報・生ログ全文は含めていない。

### 10.7 第3単位の訂正（review 8126411735、第4単位コミットで対応）

review 8126411735 の指摘どおり、第3単位 (29e77b4) には重要な修正点があった。
本節は §10 の歴史的記述を書き換えず、訂正として記録する。

- §10.1・§10.3の実装は **`EthernetSwitch::new()/default()` の全インスタンスで
  常時BC配送が有効** になる形で投入され、既存テストの「broadcast →
  `DroppedGroup`」assertをマルチキャストMACに置換していた。これは明示設定の
  実装ではなく**既定動作変更**であり、review指示（明示的に選択したモデル条件
  のみ・既定group非配送は変えない）に反していた。
- 対応: 第4単位でBC配送を `EthernetSwitch::with_broadcast()` の**明示選択のみ**
  に限定し、`new()`/`Default` の既定を第1・2単位の非配送（broadcast も
  `DroppedGroup`）へ復元した。`l2_standing_drop_policies` のbroadcast assertは
  マルチキャスト例の**置換ではなく復元**として元のbroadcast MACに戻し
  （マルチキャストassertも併存）、既定非配送は独立した通常fixture
  `l2_broadcast_default_non_delivery` でも実測した。§10.4の「8/8 PASS」は
  29e77b4 時点の旧コードに対する実測値であり、第4単位後のコードに対する
  ものではない（第4単位の実測は §11.4 参照）。

## 11. 第4単位 (review 8126411735) — BC明示選択化・既定復元 + 未受信キュー解放契約 + 最小内部資源計数

review 8126411735 のCONTINUE指示（第3単位は条件付き成果）に対応。3項目:
(1) BC動作の明示選択限定と既定非配送の復元、(2) 通常解放時に未受信フレームが
残るケースの解放・空キュー契約、(3) 総キューpayload理論上限と実測RSSの区別に
基づく実用総量予算の整理と最小限の内部資源計数。外部接続・実VNI配線・ソケット・
製品設定への接続は一切なし。L3 (`router.rs`)・認証・ACL・世代管理は無変更。

### 11.1 実装（src/l2.rs）

1. **BC配送の明示選択化（訂正の本体）**:
   - `EthernetSwitch` に私有权 `broadcast: bool` を追加。`new()`/`Default`
     （derive）は `false` — **既定は第1・2単位どおり全グループ宛て非配送**
     （broadcastも `DroppedGroup`）。`forward` のBC配送分岐は
     `dst == BROADCAST_MAC && self.broadcast` にgate。
   - 新規 `EthernetSwitch::with_broadcast()` のみがBC配送を選択する
     （`broadcast_enabled()` で選択状態を観測可能）。クレート内にこの
     コンストラクタを呼ぶ実経路は存在しない（実測はfixtureのみ）。設定経路・
     製品配線での選択方法はVXLAN統合単位で決定する（先取りなし）。
   - `L2Network::add_segment` は `EthernetSwitch::new()` のまま —
     セグメントはすべて既定非配送。
2. **未受信キュー解放契約の明文化**（`unregister` docコメント更新 + fixture）:
   離脱ポートがinboxに未受信フレームを保持している場合も、port entryごと
   （MAC束縛 + 有限inbox + 未受信フレーム）直ちに全解放。未受信フレームが
   再登録後のポートへ引き継がれることはない。他ポートの未受信フレームは
   離脱の影響を受けない（セグメント単位・ポート単位の解放）。
3. **最小内部資源計数**: `queued_frames()` / `queued_bytes()` —
   有界なポート表上の**計算和**（キャッシュ状態を持たないため整合が drift
   しない）。計算量は O(ports × inbox)、PORT_CAP(64) で有界。大規模な状態追加・
   メモリ確保なし。

### 11.2 総キューpayload理論上限と実用総量予算の整理（review指示3項目め）

- モデル上の理論上限は第3単位と同じく SEGMENT_CAP(16) × PORT_CAP(64) ×
  INBOX_CAP(64) × FRAME_CAP(16,384B) = 1,073,741,824B（約1 GiB、
  1フレームあたりの管理構造体は別）。**これはモデル上の上限であり実測RSS
  とは別物**。1 GiBは「有限だが実用上大きい」値で、これは現時点の設計意図
  （実測で制約するのではなく、後続の統合単位で実設定から導出する）。
- 実用総量予算の方針: 統合単位で underlay_mtu（AGENTS §15.3 の underlay_mtu
  − 50 による内側上限）・セグメント/ポート数・実RSS上限（AGENTS §17 の
  ディスク/メモリ監視と同じ運用枠）から導出し、モデル定数と設定を接続する。
  本単位は `queued_frames`/`queued_bytes` による**観測可能性の最小整備のみ**。
- review指示どおり、大量メモリ確保・負荷試験は本ラウンド不要・未実施。

### 11.3 fixture（メモリ内・固定フレーム・通常系のみ）

1. 新規 `l2_broadcast_default_non_delivery` — 既定switch（3ポート）で正常
   固定BCフレーム1件 → `DroppedGroup`、`queued_frames/bytes == 0`、全ポート
   （送信元含む）無受信。**復元された既定の通常入力実測**（異常系は含まず）。
2. 改名・更新 `l2_broadcast_explicit_delivery_three_ports`
   （旧 `l2_broadcast_normal_delivery_three_ports`）— `with_broadcast()`
   明示選択下で第3単位と同じBC配送semantics（`Broadcasted{recipients:2}`・
   両受信ポートバイト一致・重複なし・折返しなし）を再実測。
3. 新規 `l2_unregister_pending_frames_resource_release` — 未受信フレーム
   3件（2件→port 2、1件→port 3）を残した通常状態から port 2 を離脱:
   未受信2件はentryとともに即解放（計数も減少）、port 3 の未受信1件は
   byte-exactで保持、同一 port/MAC 再登録は空inboxから、delivery再開後は
   通常どおりバイト一致。**review指示2項目めの契約実測**。
4. 新規 `l2_queued_resource_counts_normal_use` — 計数が配送フレーム長
   （60B固定 + 100B固定の2長）で正確に増減、受領で減、非配送
   （`DroppedUnknown`）は計数なし、未受信保持ポートの離脱で計数ゼロ。
   60/114/160バイト級の小さい固定フレームのみ（大規模資源試験なし）。
5. 復元 `l2_standing_drop_policies` — broadcast assertを元のbroadcast MACで
   **復元**（マルチキャストassertと併存）。本試験は異常系（短フレーム等）を
   含むため、本ラウンドの選択実行対象外（review指示）。コンパイル・clippyで
   整合のみ確認。

### 11.4 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| 対象通常fixture 5件（既知ユニキャスト1 + 新規3 + 明示BC1）3回連続 (`cargo test --locked -p sstp-usernet --lib -- --exact <5名>`) | **各回 5/5 PASS**（5 passed; 0 failed; 0 ignored; 216 filtered out、0.00s、exit 0。3回とも同一結果） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/l2.rs` | clean（本コミットで src/l2.rs 全体を rustfmt 適用済み） |

review指示により、l2モジュール全体（`l2_standing_drop_policies` 等の異常系
含有試験を含む）・全lib・router_integration・fault-injection・fuzz・
大量メモリ/負荷試験は本ラウンド実施対象外。全lib全体の最終実測は
ae4bfb5 時点 212/0/2 のままであり、それ以降の全体libは未再実測
（本単位の追加後に lib 全体は 221 テストとなる）。

### 11.5 第4単位の未達・未測定（完了扱いにしない）

- 明示BC選択 (`with_broadcast`) を呼ぶ実経路はまだ存在しない。VNI別BC範囲・
  実VXLAN/VTEP・WSTP/SSTP実配線なし。設定値との接続（統合単位）未実装。
- `DroppedInboxFull` のBC経路（all-or-nothing）・`DroppedOversize`・
  `Broadcasted { recipients: 0 }` は本ラウンド到達未実測（過負荷・過大入力は
  review指示対象外）。
- マルチキャスト配送・未知ユニキャストflooding・動的MAC学習・FDB期限は
  引き続き未実装（§8.2の設計整理どおり、挙動変更なし）。
- 実用総量予算の実設定からの導出（§11.2）は統合単位待ち。ARP等のプロトコル
  相互運用は未測定。
- U2実コネクター統合・U3/U5 NOT RUN・U1残要件は不変。U4全体は引き続き
  「部分」。依存込みclippyの依存側既存失敗 (wstp-experimental
  type_complexity)、R42 standing NOT PASS（クライアント起点正常EOF両transport、
  no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。

### 11.6 証跡（第4単位分）

- 本ファイル §10.7（訂正記録）+ §11（新規）
- src/l2.rs（`broadcast` flag + `with_broadcast()`/`broadcast_enabled()`・
  gate修正・`queued_frames`/`queued_bytes`・fixture 3件新規 + 1件復元改名）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行・内部L2行の更新）

秘密情報・認証情報・生ログ全文は含めていない。

## 12. 第5単位 (review 8126678292) — モデル上のARP相当通常利用 + ネットワーク全体キュー計数

review 8126678292 のCONTINUE指示に対応: 内蔵モデル上のARP相当の通常利用の確認。
既存 `src/vxlan.rs` の通常ARP/Ethernet表現（`ArpPacket`/`parse_arp`/
`build_arp_reply`、RFC 826 Ethernet/IPv4 6/4形式）を再利用し、
**モデルはARPを解釈しない**（review指示: 解釈不要なら新規ARPスタックを作らない。
ARP要求・応答の意味判断はfixture側の端末相当だけが行う）。外部ネットワークは
一切使用せず、実VTEP・実NIC/TUN・製品受入/検証処理への配線なし。本単位は
一般的な通常データ交換の確認であり **ARP実環境相互運用のPASSではない**。

### 12.1 実装（src/l2.rs）

1. ARP相当の通常利用にはモデル本体の変更が不要だった: 必要な素
   （明示BC選択 `with_broadcast`・既知ユニキャストのバイト一致配送・
   資源計数）は第1〜4単位で実装済みであり、**ARPスタック・ARP解釈は
   追加していない**（重複実装の排除）。
2. `L2Network::queued_frames()` / `queued_bytes()` — ネットワーク全体の
   キュー計数を review指示どおり **既存per-segment計算和の再利用** として追加
   （キャッシュ状態を持たないためdriftなし。計算量は
   O(SEGMENT_CAP × PORT_CAP × INBOX_CAP) で有界。モデル上の値であり
   実測RSSとは別物 — §11.2の区別を維持）。

### 12.2 fixture（メモリ内・固定フレーム・通常系のみ・2件）

1. `l2_arp_resolution_normal_exchange` — 3ポート（A/B/C、各固定IP
   10.20.0.10/20/30）を `with_broadcast()` セグメントへ静的登録。
   Aが「who-has B tell A」の固定ARP要求1件（RFC 826形式・28バイトペイロード、
   `vxlan::tests::arp_reply_roundtrip` と同一レイアウト）をETHERTYPE_ARP・
   broadcast宛てで送信 → `Broadcasted{recipients:2}`。B・Cとも要求フレームの
   バイト完全一致を受領、送信元Aは無受信（折返しなし）。fixture端末側で
   `parse_arp` により要求を確認（opcode 1・sender MAC/IP・target IP一致。
   ペイロードはEthernetヘッダ14バイトの後ろ）。B（要求IPの所有者）だけが
   既存 `build_arp_reply` で応答を構築し、AのMAC宛てユニキャストで送信 →
   `Delivered{to:1}`・他ポート無受信。A側で `parse_arp` により応答を確認
   （opcode 2・sender/targetのMAC/IP 4組完全一致）。その後、解決済みMACへの
   通常データ交換（固定IPv4 ethertypeフレームの双方向・バイト一致）を実施。
   転送バイト・受信先・通常解放（受領後の計数ゼロ）・資源計数（BC両コピー
   未受領時 2フレーム / 2×42バイト — ARP要求フレームは14+28バイト）を個別assert。
2. `l2_network_queue_counts_computed_sums` — 2つの独立セグメントに
   未受領フレーム1件ずつを通常配送で保留し、`L2Network` 全体計数が
   per-segment占有率の正確な和であること、通常受領解放で当該フレーム分だけ
   減ること、セグメント通常除去 (`remove_segment`) で当該セグメントの保留分が
   全体計数から解放されることを確認（60バイト固定フレーム2件のみ
   （Ethernet 14 + ペイロード 46）、負荷試験なし）。

### 12.3 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| 新規2 fixture 3回連続 (`cargo test --locked -p sstp-usernet --lib -- --exact l2::tests::l2_arp_resolution_normal_exchange l2::tests::l2_network_queue_counts_computed_sums`) | **各回 2/2 PASS**（2 passed; 0 failed; 0 ignored; 221 filtered out、0.00s、exit 0。3回とも同一結果） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/l2.rs` | clean |

review指示により、l2モジュール全体（`l2_standing_drop_policies` 等の異常系含有
試験を含む）・全lib・router_integration・fault-injection・fuzz・ARP異常入力
（偽造・過大・短絡・アクセス境界回避）・外部ホストへの試験は本ラウンド実施
対象外。U2 PPP回帰はppp/router経路に変更がないため再実行していない
（最終実測は 825495e 時点 router_integration 1/1 のまま）。

### 12.4 U4将来実統合に必要な機能と未測定の整理（review指示）

将来のVXLAN/WSTP実統合（統合単位）で必要と判明している機能・未測定:

- 実VTEP/VNI境界: セグメントID↔VNI対応づけ、VNI別MAC学習/FDB期限、受信側の
  対向VTEP固定・VNI一致検査の配線（現状はモデル内のみ）。
- ARP実運用: `vxlan.rs` の固定ゲートウェイARP応答（`build_arp_reply` 使用経路）
  と本モデルの接続方法。対向ゲートウェイからの自アドレス問い合わせ応答など
  必要最小限の範囲（AGENTS §15.3）。Proxy ARP・任意LAN端末の隣接学習は追加承認
  まで対象外。**ARP実機相互運用は未測定**（本単位はメモリ内fixtureのみ）。
- MTU境界・戻り経路（underlay_mtu − 50 による内側上限）、PPP/TUN側への
  Ethernet BC流入禁止（仕様§2）の検証。
- 実用総量予算の実設定からの導出（§11.2の方針を継続）。

未測定のものを達成扱いにしない。U2実コネクター統合・U3/U5 NOT RUN・U1残要件は
別行のまま不変。

### 12.5 第5単位の未達・未測定（完了扱いにしない）

- モデルは依然どの製品経路からも実使用されていない。明示BC選択
  (`with_broadcast`) を呼ぶ実経路はまだ存在しない。
- ARPプロトコルとしての実環境相互運用（実NIC・実VTEP・対向ゲートウェイ）は
  未測定。本単位はメモリ内fixtureのみでARP相互運用PASSとはしない。
- マルチキャスト配送・未知ユニキャストflooding・動的MAC学習・FDB期限は
  引き続き未実装（§8.2の設計整理どおり、挙動変更なし）。
- `DroppedInboxFull`（BC all-or-nothing経路含む）・`DroppedOversize`・
  `Broadcasted{recipients:0}` は引き続き到達未実測（過負荷・過大入力は
  review指示対象外）。
- U2実コネクター統合・U3/U5 NOT RUN・U1残要件は不変。U4全体は引き続き
  「部分」。依存込みclippyの依存側既存失敗 (wstp-experimental
  type_complexity)、R42 standing NOT PASS（クライアント起点正常EOF両transport、
  no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。

### 12.6 証跡（第5単位分）

- 本ファイル §12（新規）
- src/l2.rs（`L2Network::queued_frames`/`queued_bytes` + ARP相当通常fixture 2件）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行・内部L2行の更新）

秘密情報・認証情報・生ログ全文は含めていない。

## 13. 第6単位 (review 8127613103) — 有限FDBの通常の寿命管理（観測専用）

review 8127613103 のCONTINUE指示（仕様§2の内部L2の未実装のうち有限FDBの通常の寿命管理へ進む／既存のメモリ内静的登録モデルを保存／明示された独立セグメント内の登録済み通常端末からの通常フレームで、学習エントリの有限な観測・管理・通常の更新・期限切れを小さな内部モデルとして実装／既存静的登録自体を失わせず配送・所有者判断の既定動作を変えない／実ネットワーク入力・新たな信頼源・未登録端末の学習・実VNI配線に接続しない／登録済み通常端末2〜3個と制御されたテスト時刻で、記録・期限・通常離脱の資源解放を個別に確認／実時間の長い待機・異常入力・詐称やアクセス回避の試行は不要／既存の帳簿を再利用／学習情報の記録と実配送での利用を区別／未知宛先や既定アクセス範囲を広げない／U4の通常モデル機能・試験のまとまりとして進め同じ調査を繰り返さない）に対応。

### 13.1 スコープと設計判断

- 学習エントリ: `FdbEntry { port, last_seen, hits }`（`hits` は saturating）と `FdbTable`（`BTreeMap<Mac, FdbEntry>`、有限）。1エントリ1MAC。
- `FDB_CAP == PORT_CAP` (64)。エントリは登録済みポートのMACにのみ作られ、`register()` は `PORT_CAP` 超過を拒否するため、FDBはポート表を超えられない（構成上証明可能）。上限到達時の `observe` は `false` を返すが、既存エントリの追い出し・キュー投入・新規挿入は行わない（将来 CAP を分離する単位のための明示的ポリシー。現状は到達不能）。
- 送信元識別は入力ポートの登録MAC（既存のモデル契約。Ethernetの送信元フィールドは再解析しない）＝新たな信頼源を追加しない。学習対象は**通常ユニキャスト**フレームのみ（グループビット/ブロードキャストは学習源にしない。`l2_fdb_learning_source_selection` で固定）。明示BC配送の挙動は変えない。
- 配送判断は `mac_owners`（静的登録）のみで、FDBは参照しない。未知ユニキャストは `DroppedUnknown` のまま（学習済み送信元でも未登録宛先は落とす）。エントリは当該ポートの `unregister` で同時に削除（離脱時の資源解放）、セグメント除去でまとめて消える。
- 時間は実時間を使わない: `EthernetSwitch::now` は仮想秒で `advance_time(delta)` でのみ進む。期限は `last_seen + 60` 秒（`FDB_OBSERVE_WINDOW_SECS`、モデル設計値。統合単位で設定から導出）。境界は「経過 < ウィンドウ」で生存、ちょうど60で期限切れ。
- 観測用API: `advance_time -> 期限切れ件数`、`fdb_entry(mac) -> Option<FdbEntry>`、`fdb_entries() -> usize`、`L2Network::fdb_entries_total() -> usize`（per-segment `fdb_entries` の計算和、キャッシュなし）。`forward` の戻り値・配送先・inbox/キュー計数の意味は不変。`FdbEntry` の `Debug/Display` は秘密を含まない（MAC/ポート/時刻/回数のみ）。

### 13.2 実装（src/l2.rs）

- 新規: `FdbEntry`、`FdbTable`（`new/len/is_empty/get/remove/private observe/expire`）、`FDB_CAP`/`FDB_OBSERVE_WINDOW_SECS` 定数、`EthernetSwitch::advance_time` / `fdb_entry` / `fdb_entries`、`L2Network::fdb_entries_total`。
- 既存: `EthernetSwitch` に `now`（u64）と `fdb: FdbTable` を追加（`Default` で 0/空）。`unregister` に当該MACのエントリ削除1行。`forward` はグループ/ブロードキャスト判定を通過した通常ユニキャスト経路で `self.fdb.observe(sender_mac, from, self.now)` を1回呼ぶ（`DroppedGroup` 経路では呼ばない）。
- 既存の登録/配送/折返し/BC/資源計数/キュー計数のロジックは変更なし。既存13テストは無改変で通過。
- `l2` は `pub mod l2` のみで製品経路からの呼び出しは 0（`router.rs`/`serve.rs`/`vxlan.rs` 等に配線なし）。配線は将来の統合単位の担当。

### 13.3 新規単体fixture（5件・メモリ内・固定フレーム・通常系のみ）

1. `l2_fdb_records_updates_and_delivery_is_unchanged` — 3端末・4フレーム。学習は配送判断に使わないため、ON/OFF対照（両構成とも学習するので対照にならない）ではなく、通常ユニキャスト契約の明示的な期待値（フレーム順の outcome = 2,3,3,2）と、ポート別の受信順・バイト一致（port2=フレーム1,4／port3=フレーム2,3／port1=なし）で確認する。エントリ3件、A=(1,0,2)/B=(2,0,1)/C=(3,0,1)。t=10 でAを再観測 → (1,10,3) のまま1件（重複なし）。未登録MAC宛ては `DroppedUnknown` のまま、そのMACのエントリは作られず件数3のまま。受信はバイト一致・重複なし。
2. `l2_fdb_expiry_boundary_and_delivery_unchanged` — 最初の送受信は必ず受信し、inboxが空であることを確認してから時刻を進める（未消費フレームを再送と取り違えない）。t=59 で生存（期限切れ0）、t=60 で1件期限切れ（境界は経過<60で生存）。期限後は別の通常payloadの新しいフレームを送り、それ自身の受信と inbox 解放（残り・重複なし）を確認。再観測で (1,60,1) の新規エントリ（`hits` は登録ポートの観測数で配送成功数ではない。観測は配送判定に先行するため drop でも増える。古い窓は復活しない）。t=119 生存、t=120 期限切れ、期限後も inbox は空のまま。
3. `l2_fdb_released_on_normal_leave_and_segment_removal` — port2離脱でBのエントリのみ削除（3→2）、A/Cは残る。B宛ては `DroppedUnknown` のまま・エントリ増なし（学習は所有者を作らない）。再登録はエントリなしから開始し、Bの再観測で (port2) が復活して3件。`L2Network` で同一MACを2セグメントに登録 → `fdb_entries_total=2`、セグメント1のみ t=60 で期限切れ（1/0/1）と独立、`remove_segment(2)` で全体0。
4. `l2_fdb_capacity_bounded_by_port_table` — 64ポート登録・64フレームで `FDB_CAP=64` 件、先頭/末尾エントリが正しい。65番目の登録は `PortTableFull` で拒否され件数不変、未登録ポートからのフレームは `PortNotRegistered`（学習前に拒否）。退避・キューなし。
5. `l2_fdb_learning_source_selection` — 明示BCスイッチでブロードキャスト配送（recipients 1・バイト一致）はそのままだがエントリ0。デフォルトスイッチでマルチキャストは `DroppedGroup` のままエントリ0。同じ送信元の次のユニキャストで1件1ヒット（グループフレームが寄与していないこと）。

（5件。）

### 13.4 実測（すべて実コマンド）

- `rustfmt --edition 2021 --check src/l2.rs`: 0（変更ファイルのみ。workspace全体のfmtは既存の未修正ブロックがあるため対象外）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps`: exit 0（依存側の既存 `type_complexity` は `--no-deps` で回避。stash比較による帰属確認は不要な範囲）
- `cargo test --locked -p sstp-usernet --lib l2::`: 18 passed / 0 failed（既存13 + 新規5）を3回連続: 各回 18/18、exit 0
- `cargo test --locked --workspace --lib`: sstp-usernet 228/0/2、wstp-experimental 36/0/0（exit 0）
- `cargo test --locked -p sstp-usernet --lib`: 228/0/2（+5。lib全体の最終実測。既存の 223 は 05f13cd 時点）
- `cargo test --locked -p sstp-usernet --features fault-injection --lib`: 228/0/2（exit 0）
- `cargo test --locked -p wstp-experimental --test gateway_relay`: 7/7（exit 0、約33s）
- `cargo build --locked --release --target x86_64-unknown-linux-musl`: exit 0（1m57s、増分）。成果物 13,049,232 B、SHA-256 `caf00d069c9afea6f5a8888172aecc5545c9519b5eb1c1ecb186d9041c5d22bc`、`file` static-pie/stripped、PT_INTERP 0 / DT_NEEDED 0、`--version` → `sstp-usernet 0.1.0`。
  - 注意: `l2` は製品経路から呼び出されないため（13.2）、LTO/死コード除去で最終バイナリに含まれず、サイズは 94c3536 のビルド（13,049,232 B）と同一。これは新コードが製品バイナリで動くことを意味しない（テストとモデル実装の確認に留まる）。
- 事前容量: /home 空き 71 G（AGENTS §17 の警告/停止しきい値内）。削除は一切なし。`builds/target` は既存共有targetへの増分更新のみ。
- review 8133215694 の証跡訂正後の再確認（対象fixtureのみ。lib全量・全ビルドの反復はしない）: `cargo test --locked -p sstp-usernet --lib l2_fdb` 5/5 PASS、`cargo clippy --locked -p sstp-usernet --lib --no-deps --tests` exit 0。

### 13.5 未達・未測定（完了扱いにしない）

- モデルは依然どの製品経路からも実使用されていない（`pub mod l2` のみ、配線なし）。本単位は「モデル内の通常寿命管理」であり、VXLAN/WSTP実配線・実対向VTEP・実NAT・実NIC・TUN/TAPは未実装・未測定。リリースバイナリに本コードはリンクされない（13.4）。
- 未知ユニキャストflooding・マルチキャスト配送・VNI別（VXLAN統合）学習/FDB期限・VNIスコープは引き続き未実装／設計整理のまま。学習はセグメント単位でVNI非対応。
- 60秒ウィンドウと64件のFDB上限はモデル設計値（統合単位で設定値から導出）。負荷・スループット・メモリ実測は未実施（小規模fixtureのみ）。
- ブロードキャスト/グループを学習源にしない選択は実ブリッジの一般挙動（通常BCの送信元も学習する）と異なり得る。統合単位で必要なら別判断（本単位では「通常ユニキャストのみ」を明示）。
- U1残要件・U2実コネクター統合・U3/U5 NOT RUN・R42 standing NOT PASS・Soak INTERRUPTED は不変。依存込みclippyの依存側既存失敗（wstp-experimental `type_complexity`）も不変（`--no-deps` でクリーン）。

### 13.6 訂正（過去記述の扱い）

§8.2（第2単位）、§11.5（第4単位）、§12.5（第5単位）、およびファイル冒頭の「Deliberately NOT」にあった「動的MAC学習・FDB caps/expiry」は、第6単位で**観測専用の有限FDB＋通常の更新＋期限＋離脱/セグメント除去時の解放**として実装済み。以下は引き続き未実装: 配送判断への利用、flooding、マルチキャスト、VNIスコープ。過去節は歴史として書き換えず、本節で訂正する（`DroppedUnknown`/`DroppedGroup` の既定動作は不変）。

- review 8133215694 の証跡訂正（fixture 1/2 の記述と `hits` の意味）: fixture 1 は ON/OFF 対照ではなく明示的な通常ユニキャスト期待値（outcome 2,3,3,2）とポート別の受信順・バイト一致で確認する形に、fixture 2 は未消費フレームの再送ではなく毎回の受信確認＋期限後の別payload・inbox 解放確認に修正。`hits` は登録ポートの観測数（配送成功数ではなく、観測が配送判定に先行するため drop でも増える）と明記。コード（FdbTable/observe/expire/unregister/forward）のロジック変更なし。

### 13.7 証跡

- 本ファイル §13/§13.6（新規）
- src/l2.rs（FdbEntry/FdbTable、`advance_time`/`fdb_entry`/`fdb_entries`、`unregister` の1行、`forward` の observe 1呼び出し、`L2Network::fdb_entries_total`、fixture 5件）
- docs/V0_2_0_RELEASE_TRACKER.md（U4行・内部L2行の更新）
- ビルド: `/home/makoto/wstp-work/builds/target/x86_64-unknown-linux-musl/release/sstp-usernet`（上記SHA・サイズ、参考。l2は未リンク）

秘密情報・認証情報・生ログ全文は含めていない。

## 14. 第7単位 (review 8133539586) — 明示BCセグメントの生成契約 + 通常離脱/既定契約

review 8133539586 のCONTINUE指示（L2Network が既定の EthernetSwitch しか生成できず、明示BC付きスイッチを複数独立セグメントのモデルに配置する構成経路がない／既存のデフォルト・静的登録・FDB観測・配送範囲は変えず、明示されたメモリ内モデルの利用者だけが既存BCモデルを選べる小さな生成契約を整える（既存生成処理・有限セグメント管理を再利用）／2つの独立した明示モデルセグメントの普通の登録済み端末で、既存ARP fixture相当の通常要求・応答/データと、もう一方の独立した通常受信、通常離脱時の資源解放を少数のfixtureで確認／既存既定非配送の動作を変えない／通常のモデル生成/機能を確認し、既存実測と新実測を区分、FDBは引き続き観測のみ／実コネクターやVNI境界の合格とはしない／独立してU2通常のデータ表現確認を整理し、TCPとEchoのパケット表現の確認状況を既存の通常テスト資産から特定、不足がある場合だけ既存APIで最小限の確認を追加／U5受入マトリクスをモデル/既存実コネクター/未実装の別列で現時点の立証範囲を明確化／同じ調査・全ビルドの反復は不要）に対応。作業branchのみ、無料モデル、通常メモリ内選択fixtureと通常の文書/コード保全のみ。新規外部転送、実NIC/TUN/VTEP/NAT、認証/暗号/検証/ACL変更、ホスト設定/権限変更、異常系/fuzz/脆弱性再現、公開/merge/tag/release は行っていない。

### 14.1 スコープと設計判断

- 生成契約（製品コード、`src/l2.rs` のみ）:
  - `L2Network::add_segment_with(id, switch) -> Result<(), L2Error>` — 既存 `add_segment` と**同一の重複ID/`SEGMENT_CAP` 検査**を再利用し、渡されたスイッチを**再構築せずそのまま**挿入する。呼び出し側が既存の生成（`EthernetSwitch::new()` / `EthernetSwitch::with_broadcast()`）を選ぶ契約。既定のみの `add_segment` は変更しない（既定非配送を維持）。
  - `L2Network::add_broadcast_segment(id)` — `EthernetSwitch::with_broadcast()` を作って `add_segment_with` に渡す便宜関数（同一の検査）。明示BCを選ぶ利用者向けの最小入口。
  - ソケット・VTEP/VXLAN・NIC/TUN・ネットワーク設定・外部接続・ACL/認証には接続しない。製品経路からの呼び出しは 0（`router.rs`/`serve.rs`/`vxlan.rs` 等に配線なし）。
- 配送判断は引き続き `mac_owners`（静的登録）のみ。FDB は観測専用で配送に使わない（単位6のまま）。BC/マルチキャスト/未知ユニキャストの扱いは不変。
- U2（`src/router.rs` のテストのみ、製品コード変更なし）: TCP と ICMP Echo のパケット表現を、U2第3単位の UDP と同じ「既存の smoltcp wire ビルダで構築 → 使用前にフィールド単位で検証 → PPP/一般IPv4 双方向 → 毎回の受信 → 通常解放」の形で追加。TCP はポート/シーケンス/ACK/SYN/ACK フラグ/ペイロード、Echo は type/code/identifier/sequence/ペイロードを検証。B 側は Fixture エンドポイントとして通常の Echo Reply を組み立てて返す（ルーターは ICMP を解釈せず転送するだけ）。TCP/UDP/Echo の**実コネクター**（netstack-smoltcp 上の TCP 終端・UDP・Ping Socket）経由の通信は測定しない。
- U5: `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md` を新規に追加し、方向/プロトコルごとに「モデル（メモリ内）」「既存実コネクター」「未実装」「現時点の立証範囲」を別列で記載（U5 本体は NOT RUN のまま）。

### 14.2 実装（src/l2.rs: 製品コード約50行の追加＋doc、src/router.rs: テストのみ）

- `L2Network`: `add_segment_with` / `add_broadcast_segment` を追加（doc に「既存の有限セグメント管理を再利用」「既定のみの `add_segment` は不変」「製品経路なし」を明記）。公開APIは `src/l2.rs` の**非test**コードに追加（製品経路0）。モジュールdocに第7単位を追記。
- `src/router.rs` テスト: `u2_common_ipv4_representation_tcp_and_echo_round_trip` 1件と、ビルダ/検証/転送検証ヘルパ（`ipv4_tcp`/`ipv4_echo`/`echo_reply_packet`/`TcpFields`/`EchoFields`/`valid_tcp_packet`/`assert_valid_ipv4_tcp`/`assert_forwarded_tcp`/`valid_echo_packet`/`assert_valid_ipv4_echo`/`assert_forwarded_echo`）。`TcpFields`/`EchoFields` はテスト専用パラメータ束で、clippy の引数上限（7）を守るため。既存の `ipv4_udp`/`ipv4_icmp_echo`/`valid_udp_packet`/`assert_forwarded_udp` は無改変。
- 既存の l2 18 テスト・router テスト・製品コード（`route_ipv4`/`route`/`deliver`/FDB/配送）のロジックは無改変。

### 14.3 新規fixture（2件・メモリ内・固定フレーム・通常系のみ）

1. `l2_network_two_explicit_bc_segments_arp_exchange_and_isolation` — 明示BCの独立2セグメント（1: 3端末、2: 2端末）。セグメント1で ARP 要求 broadcast（recipients 2、受信2はバイト一致、受信3もバイト一致、折返しなし、inbox 0）→ 所有者だけが既存 `build_arp_reply` でユニキャスト応答（受信1のみ、type/code/MAC/IP を `parse_arp` で確認）→ 解決後の双方向データ（バイト一致、各受信確認、inbox 0）。セグメント2は独自の通常受信（受信2でバイト一致、折返しなし）と逆方向（受信1でバイト一致）。**分離**: 要求配送直後と逆方向配送後に、セグメント2/1 の相手ポート inbox が空（クロスリークなし）、最後に `L2Network::queued_frames/queued_bytes == 0`。
2. `l2_network_construction_contract_leave_release_and_default_contract` — 生成契約: `add_broadcast_segment`（1/3）と `add_segment`（2、既定）と `add_segment_with(4, EthernetSwitch::new())`（明示的に既定を渡す）を使い、既定セグメントの broadcast が `DroppedGroup` のまま、`add_segment_with` が渡した既定を勝手にBCへ昇格しないこと、重複IDの `add_segment_with(1, ...)` が `SegmentAlreadyExists` で拒否され既存セグメント（BC有効・既存登録/配送）が再構築されないことを確認。通常離脱: セグメント1/2 に未受信フレームを1件ずつ置き（totals 2/bytes 合計）、`remove_segment(1)` で totals が1/セグメント2の分だけ残り、受信で 0、`segment(1)` は `None`。再追加した id 1 は空（inbox 0/FDB 0）で、旧登録は `DroppedUnknown`（FDB は送信元のみ1件観測＝単位6の既存挙動、宛先MACのエントリなし）。最後にセグメント2の残りを解放し totals 0。

### 14.4 実測（実コマンド、env.sh 適用、host debug ビルド）

- `rustfmt --edition 2021 --check src/l2.rs src/router.rs`: clean（適用後）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0（警告なし。初回は新規ヘルパの引数数で `too_many_arguments` が出たため、テスト専用の `TcpFields`/`EchoFields` に束ねて解消。`-D warnings` 相当をクリア）
- `cargo test --locked -p sstp-usernet --lib l2_`: **20 passed / 0 failed**（既存18 + 新規2）を1回（新規fixtureのみ1回実行の指示。lib全体の反復は不要）
- `cargo test --locked -p sstp-usernet --lib u2_`: **4 passed / 0 failed**（既存3 + 新規1）
- `cargo test --locked -p sstp-usernet --lib`: **232 passed / 0 failed / 2 ignored**（ベースライン 229/0/2 = 231 tests から +3 = 第7単位の l2 2 + U2 1）
- `cargo test --locked --workspace --lib`: sstp-usernet **232/0/2**、wstp-experimental **36/0/0**（exit 0）
- `cargo test --locked -p sstp-usernet --test router_integration`: **1/1 PASS**（0.71s、既存のTLS/SSTP/PPP回帰）
- `cargo build --locked --release --target x86_64-unknown-linux-musl`: exit 0。成果物 **13,049,232 B**、SHA-256 `caf00d069c9afea6f5a8888172aecc5545c9519b5eb1c1ecb186d9041c5d22bc`（= 221b88b 時点の既存ビルドと同一）。**製品ソースへのAPI追加（非test）だが製品経路0/未参照のため、リリースバイナリはビット同一（SHA同一はリンク/動作の証明ではない）**。`file` static-pie/stripped、PT_INTERP 0 / DT_NEEDED 0、`--version` → `sstp-usernet 0.1.0`（exit 0）。新コードが製品バイナリで動くこと・リンクされることを意味しない（テストとモデル/表現の確認に留まる）。
- 事前/事後容量: /home 空き 72 G 級（AGENTS §17 のしきい値内）。削除なし。`builds/target` は既存共有targetへの増分ビルドのみ。

### 14.5 未達・未測定（完了扱いにしない）

- モデルは依然どの製品経路からも実使用されていない（`pub mod l2` のみ、配線0）。API（`add_segment_with`/`add_broadcast_segment`）は `src/l2.rs` の非testコードに存在する。第8単位では private `insert_segment` への内部整理を行った（挙動/API不変）。本単位は「生成契約＋モデル内の通常機能/離脱解放」であり、VXLAN/WSTP 実配線・実対向VTEP・実NAT・実NIC・TUN/TAP は未実装/未測定。リリースバイナリに本コードはリンクされない（14.4）。
- TCP/UDP/Echo の**実コネクター**（TCP終端/UDPデータグラム/非特権Ping Socket）を経由した実通信、SSTP/PPP 実リンク、WSTP/SOCKS5 入口、VXLAN 実対向、負荷/スループット/メモリは未測定。IPv4/TCP/Echo パケットレベルの正常性は実コネクターの正常性を意味しない。
- `route_ipv4` の実使用経路は依然存在しない（テストのみ）。U2 実コネクター統合は未着手・未測定。
- 未知ユニキャストflooding・マルチキャスト配送・VNI別（VXLAN統合）学習/FDB期限・VNIスコープは引き続き未実装。FDB はセグメント単位で観測のみ。
- U1残要件（禁止宛先2端末fixture・旧応答破棄）、U3/U5 NOT RUN（本単位は U5 のマトリクス整備のみ）、R42 standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）、Soak INTERRUPTED は不変。依存込みclippyの依存側既存失敗（wstp-experimental `type_complexity`）も不変（`--no-deps` でクリーン）。
- 実測は所有者管理のローカル隔離環境のみ。master merge・tag・release・本番配備は別承認。

### 14.6 訂正（テスト記述の扱い）

- 第7単位のfixture 2 では、未知宛先への通常ユニキャストで FDB が**送信元**を1件観測する（単位6の既存挙動: 観測は配送判定に先行するため drop でも増える）。初版のアサーション「FDB 0件」はこの既存挙動と矛盾したため、`DroppedUnknown`（宛先は配送されない）＋送信元1件/宛先MACのエントリなし、という**実装挙動に合わせたアサーション**に訂正した（実装ロジックの変更なし）。FDB を配送に使う仕組みは追加していない。
- U2 第4単位は「TCP/Echo のパケット表現」の追加であり、TCP/UDP/Echo の実コネクター統合や `route_ipv4` の実使用経路の追加ではない。既存の UDP 第3単位の証跡は変更しない。

### 14.7 証跡

- `src/l2.rs`（`add_segment_with`/`add_broadcast_segment` と doc、`seg_mac` ヘルパ、fixture 2件、private `insert_segment`（第8単位））
- `src/router.rs`（テストのみ: `u2_common_ipv4_representation_tcp_and_echo_round_trip` とヘルパ/フィールド束）
- `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md`（新規: モデル/既存実コネクター/未実装/立証範囲の別列）
- `docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md`（§14: U2第4単位）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U2/U4 行と内部L2行の更新）
- ビルド: `/home/makoto/wstp-work/builds/target/x86_64-unknown-linux-musl/release/sstp-usernet`（14.4 の SHA・サイズ。第7単位は製品経路0/未参照で 221b88b と同一。第8単位の内部整理後は未再ビルド）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

## 15. 第8単位 (review 8135514056) — L2Network 挿入ヘルパ集約（製品コードの内部整理）

### 15.1 スコープと設計判断
- review 8135514056 の1項目目（L2モデルの生成API整理）に対応。`add_segment` と `add_segment_with` の重複した重複ID/`SEGMENT_CAP` 検査・挿入を、既存の生成処理へ集約できる場合だけ最小修正する。既定APIの意味を変えず、既定BC非配送・明示BC構成・通常離脱の既存fixtureを維持する。実ネットワーク配線/アクセス範囲変更はしない。実モデル未接続・未測定を明記。
- 実装: private `L2Network::insert_segment(id, switch)` を追加し、`add_segment` は `EthernetSwitch::new()` を、`add_segment_with` は渡された switch を同じ helper に渡す。判定順序（重複ID→`SegmentAlreadyExists`、`SEGMENT_CAP`→`SegmentTableFull`、挿入なし）と戻り値は従来と同一。`add_broadcast_segment` は `add_segment_with` 経由のまま。公開APIのシグネチャ/doc契約は不変。
- 追加fixtureなし。既存の l2 20 件（生成契約、既定非配送、明示BC、分離、FDB、離脱/セグメント除去、資源計数）を選択確認する。

### 15.2 実装（src/l2.rs、製品コードの内部整理＋adapter lint 整理）
- `src/l2.rs`: private helper のみ。`EthernetSwitch` の生成/選択、FDB観測、配送（`mac_owners`）、キュー計数、離脱処理のロジックは無改変。
- `wstp/src/adapter.rs`: module-private `DrainReceiver` alias を追加し、`PipeStream::drained` と `new_with_drained` の `Option<Pin<Box<oneshot::Receiver<Result<(), String>>>>>` を置換。挙動不変、`type_complexity` 2件を解消。
- 併せて `cargo fmt --all` による既存87ブロックの formatting-only cleanup を独立commit `9726c7e` として実施（16 wstp ファイル、ロジック無改変）。

### 15.3 実測（実コマンド、env.sh 適用、host debug）
- `rustfmt --edition 2021 --check src/l2.rs wstp/src/adapter.rs`: clean
- `cargo fmt --all -- --check`: exit 0（fmt cleanup commit を含む）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0（警告なし）
- `cargo clippy --locked -p wstp-experimental --lib`: exit 0 だが default ビルドの既存2警告（`drop_signal` 未読/`subscribe_drop` 未使用）のみ。`type_complexity` は 0（alias で解消）。`--lib --tests` は pre-existing `fuzz_smoke` E0433 でコンパイル不能（review 範囲外・未修正）
- `cargo test --locked -p sstp-usernet --lib l2_`: **20 passed / 0 failed**（0.00s）
- `cargo test --locked -p sstp-usernet --lib`: **232 passed / 0 failed / 2 ignored**（11.90s）
- `cargo test --locked --workspace --lib`: sstp-usernet **232/0/2**、wstp-experimental **36/0/0**（exit 0）
- `cargo test --locked -p wstp-experimental --lib`: **32/0/0**；`--features engineio-client --lib`: **36/0/0**
- `cargo test --locked -p wstp-experimental --test gateway_relay`: **7 passed / 0 failed**（33.26s）
- 既存の通常終端fixture 4件（adapter 2、relay 1、engine_client model 1）を `--exact` で選択実行し、各 1/1 PASS（0.00s）
- 容量: /home 空き 70G 級（AGENTS §17内）、削除なし、増分ビルドのみ
- musl release ビルド: 未達項目（client-initiated clean EOF 等）があるため今回繰り返さない（未測定）。前回 837b1e8 の 13,049,232 B / SHA `caf00d06…` は本ラウンドの製品コード変更（非test L2 内部整理）前の値で、参照/DCE が外れれば SHA は変化する。

### 15.4 未達・未測定（完了扱いにしない）
- モデルは製品経路0（`pub mod l2` のみ、配線0）。実VXLAN/WSTP/実対向VTEP/実NAT/実NIC/TUN/TAP は未実装/未測定。
- client-initiated transport clean EOF は引き続き NOT PASS / 実測（製品 pump 選択の所有者判断）。第8単位では新測定なし。既存fixtureの分類は `docs/results/R42/CLIENT_LIFECYCLE_NORMAL_TERMINATION.md` §6 を追加。
- no-Yamux 64MiB 終端SHA不一致、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変。
- 24h Soak/実クラスタ/物理VTEP/Windows は未実施（別承認）。
- clippy の `type_complexity` は解消したが、`wstp-experimental` default の既存2警告（未読フィールド/未使用メソッド）と `fuzz_smoke` E0433（test-only、範囲外）は不変。

### 15.5 訂正（製品コードの扱い）
- 第7単位の「製品コード変更なし＝テスト/docのみ」は不正確。`add_segment_with`/`add_broadcast_segment` は `src/l2.rs` の非testコードに追加された公開in-memory API（製品経路0）。musl release の SHA 同一は未参照/DCEによるもので、非testコード追加がない証明ではない。
- 第8単位は製品コード（`src/l2.rs` の private helper）と `wstp/src/adapter.rs`（type alias）を含む。挙動/API/BC既定/離脱契約は不変。追加fixtureなし。musl release バイナリは未再ビルド（未測定）。

### 15.6 証跡
- `src/l2.rs`（private `insert_segment`、doc）
- `wstp/src/adapter.rs`（private `DrainReceiver` alias）
- `docs/results/R42/CLIENT_LIFECYCLE_NORMAL_TERMINATION.md`（§6 追加）
- `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md`（§3 追加/訂正）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U4 行/内部L2 行）
- `docs/RELEASE_PREP_20261228.md`（§7 既知制限/整合）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

## 16. 第9単位 (review 8135928578) — 読み取り専用リソース契約/使用量の表示

### 16.1 スコープと設計判断
- review 8135928578 の2項目目（U4モデルの実用資源契約を一段進める）に対応。既存定数から算出される全体理論payload上限 1 GiB は製品の実測RSSでなく大きめのモデル値である前提を維持。現行既定動作/上限は変えない。
- メモリ内モデルの明示的な通常構成について、既存の有限セグメント/ポート/フレーム/受信キュー/観測FDBの契約値と現在の使用量を、一貫した読み取り専用APIで取得できるようにする。`L2ResourceSnapshot`（契約値5 + 使用量4: `segments`/`queued_frames`/`queued_bytes`/`fdb_entries`）、`L2Network::resource_snapshot()`、`L2Network::queued_payload_upper_bound() -> Option<usize>` を追加。
- 使用量は既存の `queued_frames`/`queued_bytes`/`fdb_entries_total` の計算和を再利用。新しいキャッシュカウンタ、デバイスアクセス、実デバイス依存は追加しない。`fdb_entries` は観測専用エントリ（配送キューではない）。
- 理論上限は既存定数の積（16×64×64×16,384 = 1 GiB）。`checked_mul` で `Option` を返し、panic しない。モデル値であり RSS ではない。
- 対象外: 上限変更、負荷試験、実ネットワーク配線、アクセス制御変更。契約定数は現状コンパイル時定数で、今後の実統合で設定由来になる可能性があることをdocに明記。モデル値と実メモリ測定/実統合を区別する。

### 16.2 実装（src/l2.rs、製品コードの読み取り専用API＋テスト）
- `L2ResourceSnapshot`（pub struct、`Debug`/`Clone`/`Copy`/`PartialEq`/`Eq`、9フィールド）
- `L2Network::resource_snapshot(&self) -> L2ResourceSnapshot`
- `L2Network::queued_payload_upper_bound() -> Option<usize>`
- テスト `l2_resource_snapshot_contract_and_normal_usage`（1件・通常系のみ）: 空スナップショットの契約/使用量、理論上限 1 GiB、登録→forward→receive→sender leave→segment removal での `segments`/`queued_frames`/`queued_bytes`/`fdb_entries` の推移、forward 後の `fdb_entries` 1（送信元観測）、receive 後も FDB 1（キューではない）、`unregister`/segment removal で 0。

### 16.3 実測（実コマンド、env.sh 適用、host debug）
- `rustfmt --edition 2021 --check src/l2.rs`: clean
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0（警告なし）
- 新規fixture `--exact`: 1/1 PASS（0.00s）
- `cargo test --locked -p sstp-usernet --lib l2_`: **21/21 PASS**（既存20 + 新規1）
- `cargo test --locked -p sstp-usernet --lib`: **233/0/2**（+1、11.93s）
- ワークスペース lib / gateway_relay は本ラウンドでは再実行しない（review 指示: 既存全lib/gateway relay の再実行は不要）。前回 6c246dc の workspace lib 232/0/2 + wstp 36/0/0、gateway_relay 7/0 (33.26s) は不変の対象だが、本ラウンドの再実行ではない。
- 容量: /home 空き 71G 級（AGENTS §17内）、削除なし、増分ビルドのみ
- musl release ビルド: 未達項目があるため未再ビルド（未測定）。前回 837b1e8 の 13,049,232 B / SHA `caf00d06…` は本ラウンドの製品コード追加前の値。参照/DCEが外れれば SHA は変化しうる。

### 16.4 未達・未測定（完了扱いにしない）
- スナップショットはモデル/会計値。RSS/実メモリ測定/実デバイス測定ではない。実統合（VXLAN/WSTP/実NAT/実NIC/TUN/TAP）や実コネクターの正常性は未測定。
- 契約定数は現状コンパイル時定数。将来の設定由来化は未実装/未測定。上限変更・負荷・実配線・ACL変更は対象外。
- client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変（未達/未測定）。
- 24h Soak/実クラスタ/物理VTEP/Windows/OCI は未実施（別承認）。

### 16.5 訂正/区別の明記
- 1 GiB は `SEGMENT_CAP×PORT_CAP×INBOX_CAP×FRAME_CAP` のモデル上限であり、実測RSSではない。`resource_snapshot()` の使用量もメモリ内モデルのカウントで、プロセスのRSS/確保メモリではない。
- `add_segment_with`/`add_broadcast_segment`/`insert_segment`/`L2ResourceSnapshot`/`resource_snapshot`/`queued_payload_upper_bound` は `src/l2.rs` の非testコード（製品経路0）。musl SHA 同一は未参照/DCEによるもので、非testコード追加がない証明ではない。
- U5 ではメモリ内パケット表現（`u2_*`、`src/router.rs` テスト）と実コネクターの正常終了（`src/usernet.rs`/`tests/router_integration.rs`）を別項目として扱う（U5 更新参照）。

### 16.6 証跡
- `src/l2.rs`（`L2ResourceSnapshot`/`resource_snapshot`/`queued_payload_upper_bound`、fixture 1件）
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節）
- `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md`（§3/§4/§5 更新）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U4/内部L2行）
- `docs/RELEASE_PREP_20261228.md`（§7）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

## 17. 第10単位 (review 8136163527) — 既存VXLANコーデックとL2メモリ内モデルのテストfixture内での組み合わせ

### 17.1 スコープと設計判断
- review 8136163527 の2項目目（U4: 既存VXLANコーデックとL2メモリ内モデルのfixture内組み合わせ）と3項目目（U5の既知制限・利用手順の最小更新）に対応。
- U4: 既存のVXLANコーデック（`src/vxlan.rs` の `build_packet`/`parse_packet`）とL2メモリ内モデル（`src/l2.rs` の `EthernetSwitch`/`L2Network`）を、**試験fixture内でのみ**組み合わせる。明示的な通常の試験セグメント1つ（id 7）で「正常フレームの既存コーデック往復→メモリ内の既登録ポート間の通常データ交換→受信・解放」がバイト単位で期待値と一致することを1件の選択fixtureで確認する。VNIは固定の試験用ラベル（100）のみ。ネットワーク入力・新規VNI選択・信頼/アクセス判断・VNIスコープの学習/配送には接続しない。正常送受信ごとに受領とキュー解放を確認し、別フレームへのすり替え・残留を検出する。既存コーデック/本番処理の変更は不要。U4単体モデルが実配線されていない状態のままである点は明記する。
- 設計判断: L2モデルが運ぶのは内側Ethernetフレーム（モデルはEthernet IIの宛先/送信元/MACを扱う）。VXLANカプセル化はその外側のunderlay表現なので、fixtureは内側フレームをモデルに渡し、外側フレームはコーデックで構築・逆構築して一致を確認する。VXLANヘッダをモデルのEthernetヘッダとして渡すと先頭6バイトがVXLANヘッダになり、転送先の宛先MACが誤る（fixture設計上の区別）。これは新規のパケット経路・配線・信頼源・VNI選択/アクセス判断の追加ではない。
- U5: 最終受入表を基に、現行の通常製品配布で利用者が誤解しない既知制限・利用手順の記述を最小更新（本マトリクス §6 を追加）。現行機能/モデルのみ/未実装/正式リリース未達を区別し、R41〜R44の未達を隠さない。未実装の実機機能を使用できるとは書かない。新規試験成果のみ報告し、全lib・gateway relay・全releaseビルドの反復は行わない（review指示）。

### 17.2 実装（test-only のみ、製品コードの非test変更なし）
- `src/l2.rs`: `#[cfg(test)]` のfixture 1件 `l2_vxlan_codec_roundtrip_and_normal_data_exchange` を追加。テスト定数 `PAYLOAD_2`/`PAYLOAD_3`（46B、異なる内容）とtest imports（`build_packet`/`parse_packet`）を追加。ファイルdocコメントにunit 10の1段落を追加（docのみ）。`#[cfg(test)]` 以外の `src/l2.rs`/`src/vxlan.rs` のコード変更なし（製品経路0）。既存コーデック・モデル・既定動作・APIは不変。
- テスト内容（1件・通常系のみ、異常系/fuzz/負荷なし）:
  - テストセグメント7にポート1（A）と2（B）を登録。
  - 3つの通常ステップ（A→B、B→A、A→B）を異なる46Bペイロードで実施。
  - 各ステップ: (1) コーデックで内側→外側を構築し、外側をparseして内側へ戻しバイト一致（コーデック往復）。VNI 100 以外ではparseが拒否されること（固定ラベルが実際に使われている確認）。(2) モデルに内側Ethernetフレームを `forward`（from は送信元ポート、宛先は登録済みMACのポート）。(3) 宛先ポートで `recv` し、内側フレームがバイト一致、再カプセル化した外側が元の外側とバイト一致、inboxが0（残留・すり替えなし）。(4) 3ステップ後にFDBは観測専用で2エントリ（Aはhits 2、Bはhits 1）で、配送は静的登録のまま（学習は配送に不使用）。
  - 最後にセグメント除去でポート/inbox/学習エントリが解放され、`queued_frames`/`queued_bytes`/`fdb_entries_total` が0。
- VNIは固定の試験ラベルで、VNI選択・VNI別配送/学習・実VNI境界・ARP実相互運用は追加しない（未実装のまま）。

### 17.3 実測（実コマンド、env.sh 適用、host debug）
- `rustfmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0（警告なし）
- 新規fixture `--exact`: 1/1 PASS（0.00s）
- `cargo test --locked -p sstp-usernet --lib l2_`: **22/22 PASS**（既存21 + 新規1、214 filtered out）
- `cargo test --locked -p sstp-usernet --lib`: **234/0/2**（+1、12.29s）
- 反復しない（review指示）: workspace lib、gateway relay、全release/muslビルド。前回 6c246dc/4793fd1 の workspace lib 232/0/2 + wstp 36/0/0、gateway_relay 7/0 (33.26s)、musl release 13,049,232B / SHA `caf00d06…` は不変の対象だが本ラウンドの再実行ではない（muslは製品コードの非test変更がないため未再ビルド＝未測定）。
- 容量: /home 空き 71G（AGENTS §17のしきい値内）、削除なし、増分ビルドのみ。

### 17.4 未達・未測定（完了扱いにしない）
- テストはメモリ内モデル/コーデックの正常系のみ。RSS/実メモリ/実デバイス測定ではない。VNIスコープの学習/FDB/配送、マルチキャスト/flooding、VXLANのアンダーレイUDP転送/ルーター統合（Phase 10b）、実対向VTEP/実ARP相互運用、実NAT/実NIC/TUN/TAP/実SSTP/PPP、TCP/UDP/Echo実コネクター、負荷/スループットは未測定・未実装。
- U3/U5統合本体は NOT RUN のまま。U4単体モデルは実配線されていない。
- client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変（未達/範囲外）。24h Soak/実クラスタ/物理VTEP/Windows/OCI は未実施（別承認）。
- musl release バイナリの再ビルド/静的検査は未実施（未測定）。非testの製品コード追加がないためSHAは同一と予想されるが、リンク/動作の証明ではない。

### 17.5 訂正/区別の明記
- 第10単位は `#[cfg(test)]` のfixtureのみで、非testの製品コード追加・変更なし（docコメント1段落を除く）。musl SHA の同一/未変更は「非test追加なし/DCE」によるもので、リンクや動作の証明ではない。非testの追加があればSHAは変化しうる（今回は未再ビルド）。
- モデルが運ぶのは内側Ethernetフレーム。VXLANヘッダをモデルに渡す設計ではない（17.1）。コーデックの往復とモデルの配送は別々に検証し、外側の一致は再カプセル化で確認する。
- 1 GiBの理論上限はモデル上限でRSSではない（不変）。`L2ResourceSnapshot`/`queued_payload_upper_bound` の位置づけも不変。

### 17.6 証跡
- `src/l2.rs`（test-only fixture 1件、テスト定数2つ、import、docコメント）
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節）
- `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md`（§3/§6）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U4行）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

## 18. 第11単位 (review 8137838783) — 1ポート背後の複数通常端末MACと動的FDBの初回配送利用

### 18.1 スコープと設計判断
- review 8137838783 の指示（1つのEthernet側ポートの背後に複数の通常端末MAC、静的登録所有権と動的な学習情報の区別、既存 `new()`/`Default` の静的契約の完全維持、明示的隔離モデル内の複数MAC・有限FDBの登録/更新/期限/通常離脱、動的FDBを通常の既知宛先配送に使う初回単位、複数端末の双方向送受信・FDB配送・受信バイト一致・同一ポート折返し防止・通常解放・静的既定契約不変の独立確認、未知宛先/グループの拡張なし、カウンタ追加でなく実配送、明示BC/上限/セグメント分離の維持、VNI接続は別単位）を対応。
- 設計: `EthernetSwitch` のポートを「1端末MAC+1 inbox」から「複数の静的端末MAC+端末別inbox」へ拡張。`register` は従来どおり1ポート1MAC（既存契約）で、`add_terminal` が明示的に端末を追加する。`terminal_count()` は総端末数で `PORT_CAP` 以下に制限し、FDBエントリ数と構成上一致する（FDB_CAP=PORT_CAP）。
- 動的配送は明示選択 `with_dynamic_delivery()` のみ。既定 `new()`/`Default` は static-only。`forward` は既定では `mac_owners` のみで配送し、動的選択では FDB を先に見て、静的所有者と一致する live エントリのポートを使用する。不一致（再登録や離脱反映前の stale）は静的所有者を優先し、FDB をその静的ポートへ更新する。未登録宛先は `DroppedUnknown` のまま。宛先が ingress ポートなら同一ポート折返し（マルチ端末では別端末も同様）。
- 送信元: 単一ポートは従来どおりポートMAC（Ethernet送信元を再解析しない）。マルチ端末ポートは Ethernet 送信元がそのポートの登録端末であることを検証し、そうでなければ `SenderNotRegistered`。新規の信頼源や未登録端末の学習はしない（レビューの「試験側で管理された通常の端末/ポートのみ」に沿う）。
- ブロードキャスト: 明示 `with_broadcast()` のまま。マルチ端末ポートでは受信ポートの各端末inboxへ配送する（単一端末ポートは従来と同じ受信者数/内容）。all-or-nothing は端末inbox上限で維持。グループ/未知の新しい範囲は追加しない。
- 解放: `unregister(port)` は全端末の owner/FDB/inbox（未受信フレーム含む）を同時解放し、再登録は空から。`recv(port)` は単一端末の従来ビューで、マルチ端末では `None`（端末混在防止）とし、`recv_terminal(port, mac)` を使う。
- 対象外: VNIスコープ/実VXLAN/VTEP、実NIC/TUN/外部、flooding、マルチキャストの新規範囲、異常入力/fuzz、製品経路への組み込み。実配線/実機PASSは主張しない。

### 18.2 実装（`src/l2.rs` の非test製品コード）
- `PortEntry` を `macs: Vec<Mac>` + `inboxes: BTreeMap<Mac, VecDeque<Vec<u8>>>` に拡張（単一端末は従来と同じ1件/1inbox）。
- `register`: 総端末数 `>= PORT_CAP` で `PortTableFull`（単一端末では従来のポート数条件と同値）。`add_terminal`: 既存ポートに1端末追加、unicast/未使用/総端末上限を検査し、端末別inboxを追加。
- `terminal_count`/`terminals`/`is_terminal`: 静的登録所有権の読み取りAPI。`dynamic_delivery_enabled`/`with_dynamic_delivery`: 明示選択。
- `unregister`: 全端末の `mac_owners`/`fdb` を削除し、ポートentryごと未受信inboxを解放。
- `recv`: 単一端末のみ従来動作、マルチ端末は `None`。`recv_terminal` を追加。
- `forward`: マルチ端末ポートの送信元を登録端末から選択（外部ソースは `SenderNotRegistered`）。単一ポートは従来どおり送信元再解析なし。動的選択では FDB 優先・一致時使用・stale は静的ポートへ更新・未登録は静的フォールバック。既定は static-only だが、マルチ端末ポートの同一ポート宛ては折返し。配送は宛先端末のinboxへ。
- `queued_frames`/`queued_bytes`: 全端末inboxの合計（総端末 <= PORT_CAP なので 1 GiB モデル上限は不変）。
- テスト5件（`#[cfg(test)]` のみ、正常系）: `l2_multi_mac_port_fdb_delivery_byte_exact_and_foldback`（A/B=port1, C=port2 の温情→双方向、FDB 3件、折返し、未知登録なし、foreign source 拒否、更新で非重複）、`l2_multi_mac_fdb_expiry_static_fallback_and_relearn`（59/60 境界、期限後の static 配送、再観測で新規エントリ、Bの期限切れ非復活）、`l2_multi_mac_release_and_static_default_contract`（port1離脱でA/Bのpending/FDB解放、port2のpending保持、再登録は空、既定は static-only・source非再解析・`register` の1MAC/ポート契約・`add_terminal` が明示マルチ）、`l2_multi_mac_terminal_capacity_and_register_contract`（63+1=64、65個目拒否、32x2=64、マルチ間配送/同一ポート折返し）、`l2_multi_terminal_broadcast_explicit_selection`（明示BCでマルチ端末の受信ポートへ全端末配送、ingress折返しなし、BCは非学習源）。

### 18.3 実測（実コマンド、env.sh 適用、host debug）
- `cargo fmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --all-targets -- -D warnings`: exit 0（警告なし）
- `cargo test --locked -p sstp-usernet --lib l2_`: **27/27 PASS**（既存22 + 新規5、214 filtered out）
- `cargo test --locked -p sstp-usernet --lib`: **239 passed / 0 failed / 2 ignored**（+5、12.34s。ignoreは既存）
- 反復しない（review指示）: workspace lib、gateway relay、musl release/静的検査、負荷/実配線。musl再ビルドは非test製品コード変更があるが、レビュー指示の「追加の静的ビルド不要」に従い未実施（未測定）。SHA/リンクの証明ではない。
- 容量: /home 空きはAGENTS §17のしきい値内。削除なし、増分ビルドのみ。

### 18.4 未達・未測定（完了扱いにしない）
- テストはメモリ内モデル/固定フレームの正常系のみ。RSS/実メモリ/実デバイス測定ではない。VNIスコープの学習/FDB/配送、VXLANのアンダーレイUDP転送/ルーター統合（Phase 10b）、実対向VTEP/実ARP相互運用、実NAT/実NIC/TUN/TAP/実SSTP/PPP、TCP/UDP/Echo実コネクター、負荷/スループットは未測定・未実装。
- U3/U5統合本体は NOT RUN のまま。U4単体モデルは実配線されていない。マルチ端末モデルは試験fixture内の明示構成で、実VTEP/実NICへは未配線。
- client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変（未達/範囲外）。24h Soak/実クラスタ/物理VTEP/Windows/OCI は未実施（別承認）。
- 動的配送は明示選択の試験用モード。実製品のデータパス（`src/router.rs`/`src/usernet.rs`）には未組み込みで、VNI接続は別単位。設定デフォルト変更なし。

### 18.5 訂正/区別の明記
- FDBは新しい信頼源ではない。マルチ端末ポートの送信元は必ずそのポートの登録端末で、未登録ソースは拒否される。既定単一ポートの送信元非再解析はテストで固定。
- `recv(port)` のマルチ端末での `None` は端末混在防止の明示的な契約。単一端末の従来挙動は不変。
- ブロードキャストのマルチ端末展開（各端末inboxへ）は明示BC選択内の拡張で、単一端末ポートの受信者数/内容は不変。未知/グループの新しい配送範囲ではない。
- 1 GiB の理論上限はモデル上限でRSSではない（不変）。`L2ResourceSnapshot` の位置づけも不変。総端末 <= PORT_CAP のため端末inbox数も PORT_CAP 以下。
- 動的選択でも静的所有者が最終的な所有者/未知判定の真実源で、FDBは一致時のみ配送に使われる。stale FDBは静的ポートへ更新され、迂回しない。

### 18.6 証跡
- `src/l2.rs`（非test: `PortEntry`/capacity/`add_terminal`/accessors/`forward`/recv/queued、test-only fixture 5件、docコメント）
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節）
- `docs/V0_2_0_RELEASE_TRACKER.md`（内部L2行と本節の追記）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

## 19. 第12単位 (review 8138638728) — ポート単位の通常フレーム配送契約（1ポート1フレーム、学習/静的フォールバック）

### 19.1 スコープ・上流参照・ライセンス・独立実装判断
- review 8138638728 の指示（既存の明示的な隔離in-memoryモデルで、端末別inbox契約を壊さずにEthernetリンク側ポートを受けるポート単位の通常フレーム配送契約を作る。既に管理された通常MACと明示登録ポートのみ。学習ポートは通常の送信元を実際に観測したときだけFDBを更新し、宛先への送信だけで最終観測時刻を更新しない。明示選択の別モードで学習済み既知宛先にlive FDBを実際に使い、期限後は静的フォールバックで学習済み扱いにせず、未学習（従来どおり非配送）と再学習を区別する。静的所有権は既存制約のまま、未登録端末の受入/新規信頼判断なし。new()/Default と unit11 互換。明示BCと学習の組合せ、ポート単位の受信FIFOと1ポート1フレーム（背後の端末数によらない）、既知宛先への通常双方向データ、期限・再学習、解放、既定静的契約を少数の正常fixtureで確認。ポート単位配送と端末シミュレーションを区別し、既存の有限キュー上限を保つ。内部配線の基礎として実装し、同じ端末別モデルの試験を増やすだけにしない。完了後、可能な既存通常コーデック/データ面接続点を整理し次統合へ。実VNI/VTEP未接続を実機合格としない。）を対応。
- 上流参照（設計理解のみ。コード転用・新依存なし）:
  - Linux bridge: https://docs.kernel.org/networking/bridge.html — IEEE 802.1Q bridgeの宛先MACによるフィルタ/転送、学習/エージング、ポート単位の転送、ブロードキャスト/フラッディングの設計参照。Linux kernel は GPL-2.0-only。本体はコードをコピーせず、独立したRustのメモリ内モデル。
  - Linux VXLAN: https://docs.kernel.org/networking/vxlan.html — VXLANのカプセル化/VNI/UDP 4789/アンダーレイと、L2転送がブリッジに委譲される関係の参照。GPL-2.0-only。同上、コード転用なし。
  - VDE Switch: https://github.com/virtualsquare/vde-2 — 仮想Ethernetスイッチのポート配線/学習/転送の設計参照。VDE 2本体は COPYING が GPL-2.0、libvdeplug は COPYING.libvdeplug が LGPL-2.1。コードは転用せず、新依存も追加しない。
- 独立実装判断: 本モデルは `#![forbid(unsafe_code)]` のRustで、カーネル機能/TUN/raw socket/特権/外部コマンド/新規依存を一切使わない。上流の学習・ポート単位転送・キュー/期限の概念だけを参照し、GPL/LGPLのコード・ライブラリは取り込まない。VNI/VTEP/実NIC/TUN/実ネットワークへの配線は本単位の外。

### 19.2 実装（`src/l2.rs` の非test製品コード）
- `EthernetSwitch` に `port_queues: BTreeMap<u32, VecDeque<Vec<u8>>>`（ポート単位の受信FIFO）と `port_delivery: bool`（明示選択）を追加。`register` は空FIFOを同時に作成し、`unregister` はポートのFIFO/端末/FDBを同時解放。`recv_port` はFIFOから1フレーム取り出し、`port_queued_frames/bytes` はFIFOの会計。
- `with_port_delivery()` / `with_port_delivery_and_broadcast()` / `port_delivery_enabled()` を追加。既定 `new()`/`Default` は port_delivery=false で `ingress_port` を `PortDeliveryDisabled` で拒否。`forward`/`recv_terminal`/単一ポートの送信元非再解析などの既存契約は不変。
- `ingress_port(from, frame)`: リンク側として、Ethernet送信元が `from` の登録端末であることを検証（未登録/外部ソースは `SenderNotRegistered`）。長さゲートは既存の `FRAME_CAP`/`ETH_LEN`。ブロードキャストは明示 `with_port_delivery_and_broadcast()` のときだけ、他ポートへ1ポート1フレームで all-or-nothing 配布（`Broadcasted { recipients }`）し、学習源にしない。マルチキャストは `DroppedGroup`。通常ユニキャストは送信元のみ `fdb.observe`（宛先送信ではlast_seen/hitsを更新しない）。宛先は静的所有者を優先し、live FDBが一致すれば `DeliveredLearned { to }`、不在/staleなら `DeliveredStatic { to }`（FDBを更新しない）。同一ポート折返し・未知は従来どおり `DroppedFoldback`/`DroppedUnknown`。宛先FIFOが `INBOX_CAP` なら `DroppedInboxFull`（部分配送なし）。ポートあたり1フレームで、背後の端末数に依存しない。
- `PortForwardOutcome` を追加（`DeliveredLearned`/`DeliveredStatic`/`Broadcasted`/`DroppedGroup`/`DroppedUnknown`/`DroppedFoldback`/`DroppedInboxFull`/`DroppedOversize`/`DroppedMalformed`）。既存の `ForwardOutcome` は変更なし。
- `queued_frames`/`queued_bytes` は端末inboxとポートFIFOの合計（両経路）。`queued_payload_upper_bound` は既存の端末経路1 GiBのまま、`port_queued_payload_upper_bound` をポート経路1 GiBで追加、`total_queued_payload_upper_bound` を2 GiBで追加（モデル上の理論上限、RSSではない）。既存の1ポート64/フレーム16,384B/64ポート/16セグメントの有限上限は不変。
- テスト5件（`#[cfg(test)]` のみ、正常系）: `l2_port_delivery_one_frame_per_port_bidirectional_and_fifo`（マルチ端末ポート間の双方向、1ポート1フレーム、FIFO順、siblingの端末inbox不変、同一ポート折返し、port2離脱でqueue/terminal/FDB解放とport3のpending保持、再登録は空から再学習）、`l2_port_delivery_live_fdb_and_expiry_static_fallback_relearn`（live一致でDeliveredLearned、宛先送信でlast_seen/hits不変、59/60秒境界、期限後staticフォールバックでDeliveredStaticかつ非学習、再観測で再学習、未知は非配送）、`l2_port_delivery_broadcast_learning_combination`（明示BCで他ポートへ1ポート1フレーム、BCは非学習、後のユニキャストで学習/静的の通常配送）、`l2_port_delivery_release_and_default_static_contract`（FIFO解放と他port保持、同一switchで旧terminal pathが動く、defaultはPortDeliveryDisabled/1MAC/ポート/default BC非配送、明示combinationの選択）、`l2_port_delivery_fifo_bound_and_network_accounting`（64でFIFO満杯→65目DroppedInboxFull/部分配送なし、FIFO順、ドレインで再開、`L2Network`/snapshotのqueued_frames/bytesにport FIFOを算入、bound 1/1/2 GiB）。

### 19.3 実測（実コマンド、env.sh 適用、host debug、toolchain 1.100.1）
- `cargo fmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --all-targets -- -D warnings`: exit 0（警告なし）
- `cargo test --locked -p sstp-usernet --lib l2_port_delivery -- --test-threads=1`: **5/5 PASS**（新規5、241 filtered out）
- `cargo test --locked -p sstp-usernet --lib l2_ -- --test-threads=1`: **32/32 PASS**（既存27 + 新規5、214 filtered out）
- `cargo test --locked -p sstp-usernet --lib l2_register_leave_normal_lifecycle -- --test-threads=1`: 1/1 PASS（`register` の空FIFO追加の影響確認）
- `cargo test --locked -p sstp-usernet --lib l2_multi_mac_release_and_static_default_contract -- --test-threads=1`: 1/1 PASS（`unregister` のFIFO解放/既存契約の影響確認）
- review指示の範囲: 通常選択fixture・fmt/clippy。全lib/workspace/gateway relay/musl release/静的検査/負荷/実配線/実VNI/VTEP/実NIC/TUN/外部は未実施（未測定）。追加の静的ビルドなし。新規依存なし。
- 容量: ビルド前/後に /home 71G 空き、/ 77G、/tmp 1%（AGENTS §17のしきい値内）。削除なし、増分ビルドのみ。

### 19.4 未達・未測定（完了扱いにしない）
- テストはメモリ内モデル/固定フレームの正常系のみ。RSS/実メモリ/実デバイス測定ではない。VNIスコープの実学習/FDB/配送、VXLANのアンダーレイUDP転送/ルーター統合（Phase 10b）、実対向VTEP/実ARP相互運用、実NAT/実NIC/TUN/TAP/実SSTP/PPP、TCP/UDP/Echo実コネクター、負荷/スループットは未測定・未実装。
- U3/U5統合本体は NOT RUN のまま。U4単体モデルは実配線されていない。ポート単位配送は試験fixture内の明示構成で、実VTEP/実NICへは未配線。
- client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変（未達/範囲外）。24h Soak/実クラスタ/物理VTEP/Windows/OCI は未実施（別承認）。
- `with_port_delivery` は明示選択の試験用モード。実製品のデータパス（`src/router.rs`/`src/usernet.rs`）には未組み込みで、VNI接続は別単位。設定デフォルト変更なし。

### 19.5 訂正/区別の明記
- ポートFIFO（`recv_port`）と端末inbox（`recv_terminal`）は別契約。ポート単位配送は1ポート1フレーム、端末inboxは宛先端末ごとの従来契約。両者は同一スイッチ上で併存し、互いに混入しない（fixtureで確認）。
- `DeliveredLearned` はlive FDBが静的所有者と一致した場合のみ。`DeliveredStatic` は静的所有者で配送し、FDBを更新しない（期限後/stale/不在）。送信先を宛てること自体は学習ではない。FDBは新しい信頼源ではなく、未登録MACのownerを作らない。
- 明示BCはポート単位で1フレーム（端末数によらない）。既存の端末inboxへ複製する `with_broadcast()` の単一/マルチ端末挙動は不変で、別選択。未知/グループの新しい配送範囲は追加しない。
- `queued_frames/bytes` は両経路の合計。端末経路のみの既存fixtureは値が変わらない（port FIFOが空）。理論上限は端末1 GiB + ポート1 GiB + 併用時2 GiB（モデル上限、RSSではない）。既存の1ポート64等の上限は不変。
- `ingress_port` のリンク側は単一ポートでもEthernet送信元を検証する（standing `forward` の送信元非再解析とは別の明示契約）。未登録端末の受入や新規信頼判断は行わない。
- `register` が空FIFOを作るのは内部状態の追加で、公開API/挙動/既存カウント（端末経路のみ）は不変。`unregister` はFIFOも同時解放し、再登録は空から。

### 19.6 証跡
- `src/l2.rs`（非test: `port_queues`/`port_delivery`/constructors/`ingress_port`/`recv_port`/port FIFO accessors/`unregister`/queue accounting/bound APIs、test-only fixture 5件、docコメント）
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節）
- `docs/V0_2_0_RELEASE_TRACKER.md`（内部L2行に第12を追記）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

### 19.7 既存の通常コーデック/データ面接続点の整理（次統合の前提）
- `src/vxlan.rs`: Ethernet II/IPv4/ARP の既存ビルド/パースコーデック（`build_packet`/`parse_packet`/`build_arp_reply`/`parse_arp`、`ETH_LEN`/`ETHERTYPE_*`）。L2モデルはバイトをそのまま保持し解釈しないため、次に実VTEP/アンダーレイへ配線する場合はこの既存コーデックをエンドポイント側で再利用する想定（モデル自体にARP/IPv4スタックは追加しない）。
- `src/router.rs`: IPv4転送/ICMP/ARP相当のL3ロジック。l2はその下位のL2リンクモデルで、現状は製品経路から未呼び出し（製品経路0）。次統合はL2→L3の接続点を明示してから行う。
- `src/usernet`/NAT: 外部TCP/UDPのソケット中継。ポートFIFOはリンク側のモデルであり、NATデータパス/実ソケットとは未接続。実VXLAN/実対向VTEP/実NIC/TUN/実SSTP/PPPは未配線。
- 次統合単位（別レビュー/承認後）: このポート単位契約を既存の通常コーデック/データ面に最小接続し、VNI/アンダーレイ/実対向VTEPの相互運用とMTU/戻り経路を実測する。実VNI/VTEP未接続のまま実機合格とはしない。設定デフォルト/製品経路の同時変更はしない。

## 20. Review 8139196744: port-delivery correction and VXLAN adapter (unit 12 correction)

### 20.1 対応（review指摘→実装/試験）
- ポート単位配送の静的フォールバック廃止: `ingress_port` のport経路は、静的所有者がありFDBにlive一致がない場合 `DeliveredStatic` で配送せず `DroppedUnlearned`（学習も作らない）。`PortForwardOutcome::DeliveredStatic` を削除し `DroppedUnlearned` に改称（ポート経路のみ。端末inboxの `forward` の `ForwardOutcome` は不変）。既存の通常/異常fixtureの期待値を更新。
- ブロードキャスト学習: `with_port_delivery_and_broadcast()` のみ、ingressでbroadcast/グループ宛ての送信元をFDBに学習（1ポート1フレーム複製は従来どおり、端末数非依存）。`with_port_delivery()` のBCは `DroppedGroup` で非学習、`with_broadcast()` の端末inbox BCは非学習（standing契約）。
- FIFO/INBOX: 1ポート1フレームFIFO（`INBOX_CAP`）と`DroppedInboxFull`、ドレインで再開、`recv_port`は1フレーム。`queued_frames/bytes`は両経路合計。
- 共有バジェット: 端末inboxとport FIFOが同一セグメントの `switch_queue_payload_bound()`（64 MiB）を共有し、enqueue時に `shared_queue_room` で判定。`total_queued_payload_upper_bound()` は 1 GiB（旧2 GiB）。既存の per-path `queued_payload_upper_bound`/`port_queued_payload_upper_bound` は 1 GiB のまま（各経路単独の上限）。
- ARP相当往復/期限: `l2_port_delivery_arp_exchange_bidirectional_and_expiry`（3ポート、broadcast request/reply、データ双方向、60秒でA/C期限→最初のA→Cは `DroppedUnlearned`/キュー0、C→Aはdelivered、再A→C/C→Aで復元、FIFO/キュー計数）。
- 学習条件の明示: `l2_port_delivery_broadcast_learning_only_in_port_mode`（port+BCのみ学習、terminal BCは非学習、port-onlyはDroppedGroup/非学習）。
- VXLANアダプタ（test-only）: `VniPortAdapter` が `build_packet`/`parse_packet` で内側Ethernetをカプセル化/復号し、port-deliveryモデルで1ポート1フレーム配送、再カプセル化バイト一致。`l2_vxlan_adapter_port_delivery_roundtrip_and_vni_isolation` は2 VNI/2セグメント（100: A/B-C、200: D/E-F）でARP相当往復＋データ、クロスVNI/セグメント非配送、60秒後の100のみ `DroppedUnlearned`、200は継続、再warmで100復元。socket/VTEP/実NIC/TUNなし、製品経路0。
- テスト名/期待値: `l2_port_delivery_one_frame_per_port_bidirectional_and_fifo` → `l2_port_delivery_release_and_default_contract`（static期待を `DroppedUnlearned`/非キュー/解放に更新）、FIFOテストはwarm-upと3フレームFIFOを追加、`DeliveredStatic` 期待を `DeliveredLearned`（live FDB）に更新。`DroppedUnlearned` の追加/置換はこのポート経路とテストのみ。

### 20.2 実測（実コマンド、env.sh 適用、host debug、toolchain 1.100.1）
- `cargo fmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings`: exit 0（警告なし）
- `cargo test --locked -p sstp-usernet --lib l2_port_delivery -- --test-threads=1`: **7/7 PASS**（新規3、既存4）× 3回 各回 7/7
- `cargo test --locked -p sstp-usernet --lib l2_ -- --test-threads=1`: **35/35 PASS**（新規3、既存32、214 filtered out）
- `cargo test --locked -p sstp-usernet --lib`: **247/0/2 PASS**（2 ignored perf bench、23.48s）
- `cargo test --locked --workspace --lib`: 実測（下記）
- `cargo build --locked -p sstp-usernet --lib --release`（musl未再ビルドのため未実施。muslは従来SHA `caf00d06…` のままで、本変更のリンク/動作証明ではない）
- 容量: ビルド前/後に /home 71G 空き、/ 77G、/tmp 1%（AGENTS §17のしきい値内）。削除なし、増分ビルドのみ。

### 20.3 未達・未測定（完了扱いにしない）
- テストはメモリ内モデル/固定フレームの正常系のみ。RSS/実メモリ/実デバイス測定ではない。VNIスコープの実学習/FDB/配送、VXLANのアンダーレイUDP転送/ルーター統合（Phase 10b）、実対向VTEP/実ARP相互運用、実NAT/実NIC/TUN/TAP/実SSTP/PPP、TCP/UDP/Echo実コネクター、負荷/スループットは未測定・未実装。
- U3/U5統合本体は NOT RUN のまま。U4単体モデルは実配線されていない。ポート単位配送は試験fixture内の明示構成で、実VTEP/実NICへは未配線。
- client-initiated clean EOF、no-Yamux 64MiB、Yamux分離、fuzz_smoke E0433、Soak INTERRUPTED は不変（未達/範囲外）。24h Soak/実クラスタ/物理VTEP/Windows/OCI は未実施（別承認）。
- `with_port_delivery` は明示選択の試験用モード。実製品のデータパス（`src/router.rs`/`src/usernet.rs`）には未組み込みで、VNI接続は別単位。設定デフォルト変更なし。
- musl release/静的リンク/PT_INTERP/DT_NEEDED の再確認は未実施（既存のmusl成果物は本変更前のまま）。

### 20.4 証跡
- `src/l2.rs`（非test: `DroppedUnlearned`/`shared_queue_room`/共有バジェット/docコメント、test-only fixture 3件とVNIアダプタ、docコメント）
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節、ヘッダに第12訂正を追加）
- `docs/V0_2_0_RELEASE_TRACKER.md`（内部L2行に第12訂正を追記）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

### 20.5 上流設計との差と未達
- 参照: Linux bridge（通常学習/ポート単位転送/フローティング）、Linux VXLAN（VNI/underlay/ARP）、VDE Switch（ユーザー空間ポート管理/通常転送）。本実装はこれらをコード転用せず、独立したメモリ内モデルのみ。上流のマルチキャスト/flooding/VNIスコープ/動的MAC学習の完全再現は対象外。
- 差: 本モデルは明示選択のポート単位配送のみ、静的所有者+FDB live一致で配送、未学習/期限は非配送、BC送信元はport+BCのみ学習、ポートFIFOと端末inboxは共有64MiB/セグメント予算で総1GiB（経路の完全排他ではなく共有予算で二重計上を防ぐ）。端末別inboxのマルチ端末はunit11の既存契約で、port経路は1ポート1フレーム。VXLANアダプタはtest-onlyで、アンダーレイUDP/VTEP/実NIC/TUN/実NAT/実SSTP/PPP/負荷は未実装/未測定。
- 未達: 実VNI/VTEP/アンダーレイ/ARP相互運用、VNIスコープの学習/FDB/配送、マルチキャスト/flooding、Phase 10bのUDP転送/ルーター統合、実対向VTEP/実NAT/実NIC/TUN/TAP/実SSTP/PPP、負荷/スループット/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査（未測定）。U4単体モデルは実配線されていない。

## 21. 第13単位 (review 8139915064) — 製品側の VXLAN/ポート配送データ境界（非test・非ソケット）

### 21.1 スコープと設計判断
- レビュー指摘: 既存の正常VXLANコーデックと修正後の明示ポート配送を、test-only fixture ではなく製品用の小さな非ソケットデータ境界でつなぐ。VNI/セグメント/リンク側ポートの対応を1つの明示設定から導出し、入力境界（外側フレーム→復号→内側Ethernet配送）と出力境界（キュー済み内側フレーム→再カプセル化）を分ける。実VNI/VTEP/アンダーレイ/新規ソケット/未登録端末/既定値/製品経路は変更しない。既存の静的/端末モード、学習、有限予算は維持。
- `src/vxlan_link.rs` を新設（非test、非ソケット）。`VniLinkSpec { vni, segment, link_ports: [u32;2] }` の明示テーブルから `VniLinkBridge` を構築し、VNIごとに1セグメントを `with_port_delivery_and_broadcast()` で生成。空設定、VNI/セグメント重複、同一ポートペアは構築時に拒否。
- 入力 `receive(vni, ingress_port, outer)`: 既存 `vxlan::parse_packet` で復号 → 内側Ethernet II を14バイトヘッダのみ再構成（ARP/IPv4スタックなし）→ `EthernetSwitch::ingress_port(ingress_port, ...)` → 出力ポートのキューを `peek_port` で参照（消費しない）。配送/ブロードキャストなら内側フレームを返し、ドロップなら `None`（成功を偽装しない）。セグメントにキューがある場合は `EgressBusy`（1ホップ1フレーム）。配送結果とキュー有無の不一致、他ポートにフレームがある場合は `Invariant`。
- 出力 `send(vni)`: リンクに1フレームだけある場合のみ `recv_port` で取り出し、同じVNIで `vxlan::build_packet` により再カプセル化して返す。0なら `None`、2以上は `EgressBusy`、リンク2ポート外なら `Invariant`。
- 登録/離脱: `register_port`/`add_terminal`/`detach_port`（既存の `register`/`add_terminal`/`unregister` を使用。端末・静的所有権・FDB・ポートFIFOを同時解放）と `remove_link`（セグメントと明示マッピングを削除、他リンクは不変）。
- 読み取り専用 `EthernetSwitch::peek_port` を追加（`recv_port` と同一バイトの先頭を消費しない。FIFO/上限/共有予算は不変、挙動変更なし）。
- 2ポート・ポイントツーポイントのリンクを対象とし、同一ポート内（intra-link）の配送は対象外（ポート単位契約はポート間のみ）。セグメントに他のポート/未処理フレームがある場合は1ホップ1フレーム契約と矛盾するため `EgressBusy`/`Invariant` で止める。`src/router.rs`/`src/usernet.rs` には未配線で、実VTEP/アンダーレイ入口から `receive`/`send` を呼ぶ境界として位置づける（実ソケット/実VNI/VTEPは未実装・未測定）。
- 既存の `with_port_delivery`（端末inbox）、既定非配送、`with_broadcast` の契約を変更しない。`VniLinkBridge` は明示選択の新しい境界で、既定セグメント生成や設定デフォルトに影響しない。

### 21.2 実装（非test製品コード + 通常fixture 1件）
- `src/vxlan_link.rs`: `VniLinkSpec`/`BridgeError`/`LinkIn`/`VniLinkBridge`（new, link_spec/link_count/segment_count/segment_queued_frames/advance, register_port/add_terminal/detach_port/remove_link, receive/send）と内側Ethernet再構成/再カプセル化のヘルパ。ソケット・VTEP・TUN・実NICなし。
- `src/l2.rs`: `EthernetSwitch::peek_port`（読み取り専用）を追加。テスト `l2_vxlan_link_bridge_product_boundary_and_disconnect` は製品APIを直接使い、既存の `eth_frame`/`arp_request_payload`/`build_arp_reply`/`parse_arp` と固定ペイロードを再利用（test-only adapter は置換せず残す）。
- fixture の内容: 2 VNI/2セグメント（100: port1 A/B, port2 C; 200: port1 D/E, port2 F）。ARP相当の要求ブロードキャスト（1ポート1コピー）→ 応答ユニキャスト → データ双方向で、内側バイト一致と再カプセル化の外側入力とのバイト一致を確認。VNI 100 の操作がセグメント200に漏れない（キュー0）ことも確認。`advance(100, 60)` で2エントリ期限 → 100は `DroppedUnlearned`/キュー0、200は継続 → 100を再warm（ARP/応答/データ）で復元し200と隔離。port2（C）を `detach_port` → 端末/FDB/FIFO解放、Cからのフレームは `PortNotRegistered`、A→Cは `DroppedUnknown`/非キュー → C再登録＋ARPで再学習し双方向が再びバイト一致。最後に `remove_link(200)` しても100が動作（link/segment 1/1）。

### 21.3 実測（実コマンド、env.sh 適用、host debug、toolchain 1.100.1）
- `cargo fmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --all-targets -- -D warnings`: exit 0（警告なし）
- `cargo test --locked -p sstp-usernet --lib l2_ -- --test-threads=1`: **36/36 PASS**（新規1、既存35、214 filtered）
- `cargo test --locked -p sstp-usernet --lib`: **248/0/2 PASS**（2 ignored perf bench、12.00s）
- `cargo test --locked --workspace --lib`: 248/0/2（sstp）+ 36/0/0（wstp-experimental）= 284/0/2
- `cargo build --locked`: 成功（debug、バイナリ含む）
- 新規 fixture は 0.00s、3回実行（全lib 1回 + 個別2回）すべて 1/1 PASS。`l2_port_delivery` 7/7 も再確認。
- 容量: /home 71G 空き、/ 77G、/tmp 12M/3.9G（約0.3%、AGENTS §17のしきい値内）。削除なし、増分ビルドのみ。

### 21.4 未達・未測定（完了扱いにしない）
- 実VXLAN/実VTEP/アンダーレイUDP/ARP相互運用、実NIC/TUN/TAP、実NAT/実SSTP/PPP、Phase 10bのUDP転送/ルーター統合、負荷/スループット/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査（PT_INTERP/DT_NEEDED）は未実施/未測定。`VniLinkBridge` は製品経路（`src/router.rs`/`src/usernet.rs`）に未配線。
- VNIスコープの学習/FDB/配送、マルチキャスト/flooding、VXLANのL3モードとの関係/実製品入口の特定は未実装/未測定（記録のみ: 将来のアンダーレイUDP受信→`receive`、送信→`send` の境界）。
- 既存の未達（Yamux接続間干渉、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。
- 上流（Linux bridge/VXLAN/VDE）は設計参照のみでコード転用/新依存なし。2ポート限定・intra-link対象外・セグメント他ポート非対応というモデル上の差を残す。

### 21.5 証跡
- `src/vxlan_link.rs`（新設、非test）、`src/lib.rs`（モジュール宣言）、`src/l2.rs`（`peek_port`、第13 fixture）、`docs/V0_2_0_U4_INTERNAL_L2.md`（本節）、`docs/V0_2_0_RELEASE_TRACKER.md`（内部L2行に第13を追記）
- 秘密情報・認証情報・生ログ全文は含めていない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

## 22. 第14単位 (review 8140481647) — 3ポート以上の有限セグメント、連続FIFO、出力ポート識別、通常離脱

### 22.1 スコープと設計判断
- レビュー指摘: 現在の `VniLinkBridge` は 1 VNI=2 port 固定、毎回セグメント全体のキュー0を要求し、`send(vni)` が出力ポートを識別しない。3つ以上のEthernet入出口/VTEPや連続フレームに使えない。既存2port正常fixtureを保ち、既に管理された明示ポートのみを収容する3port以上の有限セグメント対応を非testコードで実装する。VNI/segmentの一意対応、既存の登録所有権、FDB、FIFO、上限を再利用。通常受信→実際のポート単位キューへ配送し、送出境界はどのegress portかを識別して取り出す契約にする。1フレームごとの全ネットワークidleは要求せず、既存の有限ポートFIFOに従って連続フレームを受け取り、該当ポートに1回ずつ送る。明示BCは登録済みの他ポートにのみ1コピー（端末数で増えない）、通常既知ユニキャストはlive FDBの出力だけ。未学習非配送・静的所有制約・同一ポート折返し防止・既存既定を維持。APIの増殖より既存コンポーネントの発展を優先。実ソケットは追加しない。
- 実装判断:
  - `VniLinkSpec.link_ports` を `[u32;2]` から `Vec<u32>` に変更。各リンクは2ポート以上、リンク内で重複なし、**bridge-globalで一意**（1ポートは1リンク/1セグメントに属する。同じ物理ポートが別VNIで黙って再解釈されない）。既存2port fixtureのVNI200はポート3/4に変更し、2portのシナリオ/検証は維持。新規fixtureは100=1/2/3、200=4/5。
  - `receive` はセグメント全体のidleを要求しない。既存の `ingress_port` で注入し、結果からegress portを決定（ユニキャスト: 単一 `to`、BC: 登録済みの非ingressリンクポート全）。各egressポートのキュー長が1増加し、末尾フレームが入力内側フレームとバイト一致することを `peek_last_port`（新規読み取り専用API）で検証。既存キューがあってもよい（有限のポートFIFO/共有64MiB/セグメント予算が制約）。配送した場合は `inner`（このingressがキューしたフレーム）と `egress_ports` を返す。ドロップは `inner=None`、`egress_ports` 空で、成功を偽装しない。ドロップがキュー総数を増やした場合は `Invariant`。
  - `send(vni, egress_port)` は指定ポートから1フレームだけ `recv_port` で取り出し、同じVNIで再カプセル化。空なら `None`、未登録なら `PortNotRegistered`、リンク外なら `NotALinkPort`。FIFO順なので、連続受信したフレームをポートごとに1コピーずつ順に送れる。
  - `port_queued_frames(vni, port)` の読み取り専用アクセサを追加。`segment_queued_frames` は総数の観測のまま（idle要求ではない）。`EthernetSwitch::peek_port` は不変、`peek_last_port` は末尾を消費せず参照（FIFO/上限/共有予算は不変）。
  - `BridgeError` に `Decap`（VXLAN復号失敗。以前の `InnerTooShort` への誤分類を廃止）、`InvalidLinkPorts`（2ポート未満/リンク内重複）、`DuplicatePort`（リンク間ポート重複）を追加。
  - 2port fixtureは同一シナリオ（100/200、ARP/応答/データ/VNI分離/期限・再warm/port detach/再登録/remove 200）を維持し、VNI200を3/4、送信を明示egress（2port helperが他ポートを計算）に変更。期限後 `DroppedUnlearned`/キュー0、200継続、100再warm、port2 detach/再登録、remove 200後も100動作を再確認。
  - 新fixture: VNI100は3ポート（port1 A/B、port2 C、port3 D）、VNI200は2ポート（port4 E、port5 F）。ARP A→D broadcastはegress [2,3]で各1コピー（port1背後のBで増えない）、応答D→Aは[1]、データA→Dは[3]。A→Dの3フレームをport3にキューしてFIFOで1→2→3の順に送出（誤ポート送出はNone）。port1背後のB→D broadcastも[2,3]の2コピー。port3にキューが残った状態でdetach→キュー/端末/FDB同時解放（総0、A→DはDroppedUnknown、DからのフレームはPortNotRegistered）、再登録後DがARPを送って再学習→A→D復帰。port2も同様にdetach→再登録→C再ARP→A→C復帰。VNI200の独立交換、remove 200後も100動作、削除済みVNIのdetachはUnknownVni。
- 統合案（実接続の前提）は22.6に記録。実VTEP/実NIC/TUN/新規ソケット/未登録端末/新規信頼判断/設定デフォルト/認証・検証・ACL変更は対象外。実接続のPASSは主張しない。

### 22.2 実装（非test製品コード + 通常fixture）
- `src/vxlan_link.rs`（非test）: `VniLinkSpec`（`link_ports: Vec<u32>`）、`BridgeError`（`Decap`/`InvalidLinkPorts`/`DuplicatePort`追加）、`LinkIn`（`egress_ports`追加）、`VniLinkBridge`（構築時の2ポート以上/リンク内/リンク間ポート一意検査、`port_queued_frames`、`receive`の連続FIFO/egress_ports/末尾検証、`send(vni, egress_port)`）。ソケット/VTEP/TUN/実NICなし。`src/router.rs`/`src/usernet.rs` は未配線。
- `src/l2.rs`（非test）: `EthernetSwitch::peek_last_port`（読み取り専用、末尾、非消費）。第13 fixtureを `Vec`/明示egress/VNI200=3,4に更新（2portシナリオ維持）。第14 fixture新規（3port/2VNI、連続FIFO、出力port識別、detach/再学習、VNI分離/link除去）。
- `docs/V0_2_0_U4_INTERNAL_L2.md`（本節、ヘッダを第1〜第14に更新）、`docs/V0_2_0_RELEASE_TRACKER.md`（本節に相当する追記）。
- 秘密情報・認証情報・生ログ全文は含めていない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 22.3 実測（実コマンド、env.sh 適用、host debug、toolchain 1.100.1）
- `cargo fmt --all -- --check`: clean（exit 0）
- `cargo clippy --locked -p sstp-usernet --all-targets -- -D warnings`: exit 0（警告なし）
- `cargo test --locked -p sstp-usernet --lib l2_vxlan_link_bridge -- --test-threads=1`: **2/2 PASS**（新規1、既存1）
- `cargo test --locked -p sstp-usernet --lib`: **249/0/2 PASS**（2 ignored perf bench、11.88s。既存248 + 新規1）
- `cargo test --locked --workspace --lib`: 249/0/2（sstp）+ 36/0/0（wstp-experimental）= 285/0/2
- `cargo build --locked`: 成功（debug、バイナリ含む）。musl release/静的検査は未再ビルド・未測定（既存musl成果物は本変更前のまま）。
- 容量: ビルド前/後に /home 71G級、/ 77G、/tmp 1%級（AGENTS §17のしきい値内）。削除なし、増分ビルドのみ。
- 新fixtureは0.00s、2/2。`l2_port_delivery` 7/7も全lib実行で再確認（追加の選択実行なし）。

### 22.4 未達・未測定（完了扱いにしない）
- 実VXLAN/実VTEP/アンダーレイUDP/ARP相互運用、実NIC/TUN/TAP、実NAT/実SSTP/PPP、Phase 10bのUDP転送/ルーター統合、負荷/スループット/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査（PT_INTERP/DT_NEEDED）は未実施/未測定。`VniLinkBridge` は製品経路（`src/router.rs`/`src/usernet.rs`）に未配線で、実経路は0のまま。
- モデル上の限界: 2ポート以上/intra-link対象外/マルチキャスト・flooding対象外/セグメントごとのFDB（VNIスコープの実学習ではない）/ポートIDはbridge-global。実eth portとVNI/VTEPの対応表は未実装（22.6の前提）。
- 既存の未達（Yamux接続間干渉、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。24h Soak/実クラスタ/物理VTEP/Windows/OCIは未実施（別承認）。
- 22.6は設計/前提の記録であり、実装・実配線・実接続のPASSではない。

### 22.5 証跡
- `src/vxlan_link.rs`（非test、改修）、`src/l2.rs`（`peek_last_port`、第13 fixture更新、第14 fixture新設）、`docs/V0_2_0_U4_INTERNAL_L2.md`（本節）、`docs/V0_2_0_RELEASE_TRACKER.md`（追記）
- Unit 15（review 8140983062）: `src/vxlan_link.rs`（`PortRole`/`LinkBoundary`、port-table/port-cap 検査）、`src/l2.rs`（`pub(crate) PORT_CAP`、mixed-role fixture）、本節 §22.7、トラッカー追記。
- 秘密情報・認証情報・生ログ全文は含めていない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 22.6 既存製品入口への統合案（L3維持・実接続の前提）
- 現在の入口: `src/serve.rs` の `VxlanUplink::spawn` はUDPをbindし `recv_loop` を起動。`src/vxlan.rs` の `handle_frame` は固定peer IP/VNI、固定local/gateway MAC、ARP（固定gateway MAC/IP、ターゲットIP一致）またはIPv4（チェックサム/総長/MTU/TTL/フラグメント/ACL/flow）を検証し、IPv4はRouterへ。`src/router.rs` の `Route::Vxlan` は `VxlanUplink::send_from_vpn` で再カプセル化してpeerへ送る。**L3/ARP/ACL/flow/session所有権は `vxlan.rs` に残る**。`VniLinkBridge` はこの経路から呼ばれていない（実経路0）。
- 統合候補（今回は実装しない）:
  1. **L3を維持**: 既存のIPv4検証（TTL/チェックサム/総長/MTU/フラグメント）、ACL/flow/session/auth/IPCP/Crypto Bindingを変更しない。L2スイッチへの単純置換をしない。未知/期限後/折返し/未学習の既存の非配送判断を維持し、NATへの暗黙フォールバックをしない。
  2. **L2入口/出口を明示分離**: `(vni, segment)` と bridgeリンクポートの対応表を設定/初期化で1箇所に限定。実eth port IDはbridge-globalで一意、固定peer/VNI/VTEP（アドレス/ポート）とローカルポートの対応を明示。ARP/BCはbridgeの明示モデルのみで行い、`vxlan.rs` の固定gateway ARPと所有権を混在させない（多ポート化でlocal MAC/gatewayをどう持つかは別途明示決定。黙って変更しない）。
  3. **データパス**: アンダーレイRX→既存のpeer/VNI/MAC検証→`bridge.receive(vni, local_port, outer)`→egressごとに`send`/再カプセル化して既存UDP送信へ。L3-onlyで流す場合は、L2配送済みの内側IPv4を既存Routerへ渡し、既存のACL/flow/TTL/MTU検証を再度通す。TXは既存の`Route::Vxlan`/`send_from_vpn`側でL2入口に回す。ARP応答をbridgeに移す場合は、既存の固定gateway/IPとターゲットIPの判定を維持し、二重応答を防ぐ。
  4. **非特権/資源**: 通常のUDPソケットのみ。TUN/TAP/raw/packet socket/追加Capability/sysctl/FW変更なし。detach/remove/セッション終了でポート/FDB/FIFO/フローを解放し、IP再利用時に旧状態を新セッションへ持ち込まない。上限（ポート数/FDB/キュー/フロー）とMTU（underlay_mtu-50等の既存導出）を設定から検証。
  5. **検証の分け方**: 既存のin-memory 2port/3port fixtureでL2/配送/FIFO/detach/学習契約を確認（今回の範囲）。実UDP/実VTEP/実NICの統合は別途、隔離環境で固定peer/VNI/ポート対応とL3/ACLを含めて検証し、in-memory fixtureのPASSで実接続を主張しない。既存通常fixtureで確認できるのは境界/マッピング/契約まで。
  6. **前提/未了**: 実eth portとVNI/VTEPの明示対応、固定gateway/local MACの多ポート方針、ARP学習範囲とBCの扱い、フロー所有権/cleanup、MTU/オーバーヘッド、ACL/ingressの新旧互換、設定デフォルト非変更。これらが確定するまで `VniLinkBridge` は未配線の実データ境界として残す。

### 22.7 Ethernet/VXLAN 混在ロール境界（unit 15, review 8140983062）

- 範囲: `src/vxlan_link.rs`（非test、非ソケット）に `PortRole`（`Ethernet`/`Vxlans`）と `LinkBoundary<'a>` を追加。1つのVNI/リンクの**全ポートに1つずつ**の明示ロールを要求し、`receive_ethernet`/`send_ethernet` は通常のEthernetバイト、`receive_vxlans`/`send_vxlans` は既存のRFC 7348コーデックを使う。Ethernet ingress→Ethernet egress（プレーンテキスト）/VXLAN egress（再カプセル化）、VXLAN ingress→Ethernet egress（プレーンテキスト）/VXLAN egress（再カプセル化）の全組み合わせを1セグメントで扱う。新しい配送経路やコーデックは追加しない。
- ブリッジのport表契約: `VniLinkBridge::new` は1リンクのポート数が `l2::PORT_CAP`（64）を超えると `TooManyPorts` で拒否。`register_port`/`add_terminal`/`detach_port`/`receive`/`port_queued_frames`/`send` はリンクの明示port表にないポートを `NotALinkPort` で拒否（`send` は従来どおり、他は今回追加）。既存の2port/3port fixtureの挙動、既定の非ブロードキャスト/静的契約、設定デフォルトは変更しない。
- fixture `l2_vxlan_link_boundary_mixed_ethernet_and_vxlans_ports`: VNI100 は port1 Ethernet (A/B)、port2 Ethernet (C)、port3 VXLAN (D)、VNI200 は port4 VXLAN (E)、port5 Ethernet (F)。通常のARP相当交換と双方向データ、両方向の連続FIFOドレイン（セグメント全体の空き待ちなし）、ロールの網羅/不一致検査、非linkポートの拒否、VNI分離（100の交換中に200はキュー0、逆も）、VXLANポートとEthernetポートの両方でキュー付き離脱→再登録→再学習→配送復帰を確認。65ポートリンクがport capで拒否されることも確認。
- 実測: 新test 3回連続 PASS（1/1）。`cargo test --locked -p sstp-usernet --lib` 250/0/2（2 ignored perf bench）、workspace lib 250/0/2 + 36/0/0 = 286/0/2、`gateway_relay` 7/7、debug build OK、`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` 警告なし、変更ファイルの rustfmt clean。全libの249は新test追加により250へ置換（既存テストの削除・緩和なし）。
- 統合対応（未実装）: `VxlanUplink::spawn`/`recv_loop`（UDP bind/recv）と `vxlan.rs::handle_frame`（peer/VNI/MAC/ARP/IPv4検証）はL3/ARP/ACL/flow/sessionの境界として維持。`Route::Vxlan`/`send_from_vpn` は送信側のまま。`LinkBoundary` は将来のL2エッジ（固定peer/VNI/VTEPとeth port対応、明示ロール、detach/remove/セッション終了の解放、非特権UDPのみ、in-memory fixtureと実UDP/VTEPの検証分離）の候補であり、呼び出し配線は未実施（実経路0）。`router.rs`/`usernet.rs` への配線、L3モードの置換、未登録MACの受入/信頼判断/ACL/認証/検証の拡張は行わない。
- 未達/非主張: 実VXLAN/VTEP/アンダーレイUDP/ARP相互運用、実NIC/TUN/TAP、実NAT/SSTP/PPP、Phase 10bのルーター/UDP統合、負荷/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査は未実施/未測定。`VniLinkBridge`/`LinkBoundary` は製品経路に未配線で、U4完了や実接続PASSではない。既存の未達（Yamux分離、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。24h Soak/実クラスタ/物理VTEP/Windows/OCIは別承認。
- 証跡: `src/vxlan_link.rs`（`PortRole`/`LinkBoundary`、port-table/port-cap、`receive_inner`/`recv_inner` 分離）、`src/l2.rs`（`pub(crate) PORT_CAP`、mixed-role fixture）、`docs/V0_2_0_RELEASE_TRACKER.md`（unit 15行）。秘密鍵/パスワード/NTハッシュ/トークン/PEM内容/生ログ全文は含まない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 22.8 永続L2ライフサイクル所有者（unit 16, review 8141480242）

- 範囲: `src/l2_lifecycle.rs`（新規、非test、非ソケット）に `L2LifecycleSpec`（内部明示構成: VNI/segment/link_ports + port→role の完全表）、`L2Lifecycle`（bridge と role 表を1つの所有者が保持）、`L2Owner`（None=無効/Some=1所有者、invalid は fail closed）、`L2LifecycleRelease`（close 結果）を追加。`VniLinkBridge::link_specs`（読み取り専用スナップショット）を追加。`ResolvedConfig` に `pub(crate) l2_lifecycle_spec: Option<L2LifecycleSpec>`（unit23以降は `[l2_lifecycle]` から解決され、`init` は既定 None。`[network.vxlan]` はL3でこれを設定しない）を追加し、resolve は未指定時 None。`serve::run_on_managed` は `owner_for_run(cfg.l2_lifecycle_spec.clone())` で1つの `L2Owner` を `ServerHandle` が保持し、`shutdown`/Drop で先に close（detach→remove でキュー/端末/FDB/セグメントを既存経路で解放、`segments_remaining=0` を確認）。新規リスナー/ソケット/VTEP/TUN/NAT/外部通信なし。実データ経路（router/usernet）は未配線のまま（実経路0）。L3 VXLAN peer/VNI/MAC/IPv4/ACL/flow/session と既定値は無変更。
- 有効化は内部/test構成のみ。`[l2_lifecycle]` のTOMLキーはunit23で追加され、`init`は既定で生成しない（check-configはライフサイクル/監視も起動しない）。ただし unit23 の `check-config` は `ResolvedConfig::load` を通るため、明示的な `[l2_lifecycle]` 表は解釈し、空表は起動前に拒否する（§23 のCLI実測）。L3のVXLAN設定だけではL2所有者を作らない（fixtureで確認）。
- fixture（`src/l2_lifecycle.rs` tests 5件、通常系のみ/固定フレーム/メモリ内）:
  1. `..._default_disabled_and_l3_config_does_not_create_it`: `L2Owner::new(None)` は無効/close None。`[network.vxlan] enabled` の ResolvedConfig::load でも `l2_lifecycle_spec` は None で、owner は無効（L3→L2の暗黙変換なし）。
  2. `..._explicit_owner_mixed_roles_data_pass`: VNI100 port1 Ethernet (A/B)、port2 Ethernet (C)、port3 VXLAN (D)。まずブロードキャストでポートを学習（[2,3]、port2はプレーンテキスト、port3は再カプセル化してparse戻しバイト一致）、B→AユニキャストでBを学習、A→Bユニキャストはバイト一致、D→BのVXLAN ingress→port2プレーンegress、最後にセグメント/ポートキュー0。1コピー/ポート、FIFOドレイン、ロール不一致は境界が拒否。
  3. `..._detach_release_and_close_frees_queues`: キュー付きでport2をdetach→FIFO/端末/FDB解放、A→BはDroppedUnknown/inner None/キュー0、closeでlinks 1/segments 0/queued 0。別owner VNI300はキュー付きcloseで `queued_frames_released=1`/segments 0。close後は無効で二重closeはNone。
  4. `..._invalid_spec_fails_closed`: 空spec、ポートrole欠落、VNI重複（`BridgeError::DuplicateVni`）を拒否し、`L2Owner::new(Some(invalid))` は Err（既定/ブリッジのみへのフォールバックなし）。
  5. `..._run_owner_none_disabled_explicit_ok`: 実行経路ヘルパー `owner_for_run` が None で無効、explicit で1所有者を構築し、closeでsegments 0。
- 実測: 新test 5件×3連続 各回 5/5 PASS。`cargo test --locked -p sstp-usernet --lib` 255/0/2（2 ignored perf bench、12.00s）、workspace lib 255/0/2 + 36/0/0、`gateway_relay` 9/9、`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` 警告なし、debug build OK、変更ファイルの rustfmt clean。実行回数は正確に: 新規5 fixture の選択実行3回（各回5/5、計15 runs）、full lib 255/0/2 は1回、workspace lib 291/0/2 は1回、gateway_relay 9/9 は1回（full-suite の三重実行/全target/再ビルド/muslは実施せず、muslは未再ビルド・未測定）。
- 統合点/実I/O: 既存の `VxlanUplink::spawn`/`recv_loop` と `vxlan.rs::handle_frame` はL3/ARP/ACL/flow/sessionの境界として維持。実I/Oを同じ安全条件で接続できる既存入口は、既存UDP underlay受信→peer/VNI/MAC検証→（将来）`L2Lifecycle::receive_vxlans`→egress `send_vxlans`/`send_ethernet`、送信は `Route::Vxlan`/`send_from_vpn` 側から `receive_ethernet`/`send_*` の境界、という形。ただし現状は未配線（実経路0）で、固定peer/VNI/VTEPと実eth port ID、local/gateway MACの多ポート方針、ARP学習範囲/BC、フロー所有権/cleanup、MTU/オーバーヘッド、ACL/ingress互換の確定が必要。新規の特権/追加Capabilityは不要（非特権UDPのみ）だが、実VTEP/実NIC/TUN/実接続は別単位。L3モードの置換、NATフォールバック、未登録MAC受入/信頼判断/ACL/認証/検証の拡張は行わない。
- 未達/非主張: 実VXLAN/VTEP/アンダーレイUDP/ARP相互運用、実NIC/TUN/TAP、実NAT/SSTP/PPP、Phase 10bのルーター/UDP統合、負荷/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査（PT_INTERP/DT_NEEDED）は未実施/未測定。`L2Lifecycle`/`L2Owner` は製品データ経路に未配線（実経路0）。U4完了や実接続PASSではない。既存の未達（Yamux分離、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。24h Soak/実クラスタ/物理VTEP/Windows/OCIは別承認。
- U4 lifecycle の未達メモ（テスト/モデルのみ、製品配線0）: `L2Lifecycle::remove_link` は bridge のリンク/セグメントを消すが `self.roles` のエントリを削除しないため、除去後 VNI の `role(vni, port)` は古いロールを返し得る（`boundary` は `UnknownVni` で拒否）。`L2LifecycleSpec::new` は構築時に role 表と link 表の完全一致を検証するため未定義 VNI は作れないが、remove_link 後に role 表へリンク外 VNI が残る。pruning/事後検査（role map 全体に余剰 VNI がないかの検査を含む）は本単位では追加しない（U4完了扱い・実接続PASSではない）。同種の新規層は追加しない。
  → unit 23（review 8146130672、§23）でこの2点を修正: 余剰VNIは `L2LifecycleError::SurplusVni` で構築時拒否、`remove_link` は `self.roles.remove(&vni)` を実行。この未達メモは解消済み（実接続PASSではない）。
- 証跡: `src/l2_lifecycle.rs`（新規、非test + 5 fixture）、`src/vxlan_link.rs`（`link_specs`）、`src/config.rs`（pub(crate) field + resolve None）、`src/serve.rs`（`owner_for_run`、`ServerHandle` の l2 保持、shutdown/Drop の先行close）、`docs/V0_2_0_U4_INTERNAL_L2.md`（本節・ヘッダ）、`docs/V0_2_0_RELEASE_TRACKER.md`（unit 16追記）。秘密鍵/パスワード/NTハッシュ/トークン/PEM内容/生ログ全文は含まない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 23 内部L2の設定読み込みと役割表の整合（unit 23, review 8146130672）

- 範囲: 既存の `L2LifecycleSpec`/`L2Lifecycle`/`L2Owner` と `serve::run_on_managed` の `owner_for_run` をそのまま使い、同型モデルは追加しない。`src/config.rs` に実験的・内部・メモリ内の `[l2_lifecycle]` 表（`links` → `vni`/`segment`/`ports[{port, role}]`、role は `ethernet`/`vxlans`）を追加し、`resolve_l2_lifecycle` で既存 `L2LifecycleSpec::new` に渡して `ResolvedConfig::l2_lifecycle_spec` に載せる（無ければ `None`）。`init` の `Config` 構築には `l2_lifecycle: None` を明示（生成設定にキーを追加しない）。新規項目は内部メモリのVNI/segment/port/roleのみで、VTEP/NIC/TUN/ソケット/リスナー/ルーター/NAT/外部I/Oを意味しない。`[network.vxlan]` は従来どおりL3で、この表を設定しない（既存fixtureで不変を確認）。VNIは1..=16777215、segment非0、port非0、同一リンク内port重複を設定エラーにし、2port未満・port跨ぎ重複・PORT_CAP・role完全一致は既存のブリッジ/`L2LifecycleSpec::new` が拒否する（フォールバックなし）。
- 修正1: `L2LifecycleSpec::new` が、link 表の無いVNIのroleエントリ（余剰VNI）を `L2LifecycleError::SurplusVni` で拒否するようにした。従来は構築時検証をすり抜け、`L2Lifecycle` の role 表に永続していた（unit 16の未達メモ）。
- 修正2: `L2Lifecycle::remove_link` が bridge のリンク/セグメント削除後に `self.roles.remove(&vni)` を行い、除去VNIの `role`/`link_spec` が残らないようにした（unit 16の未達メモの2点目）。他VNIのroleとキューは不変。二重removeは `Bridge(UnknownVni)`。
- 設定解決の実経路: `check-config` は `ResolvedConfig::load` を通るため、この表を解釈し、明示的な空表は起動前に拒否する（下記CLI実測）。`serve` は既存の `owner_for_run(cfg.l2_lifecycle_spec.clone())` で1所有者を構築し、shutdown/Drop の先行closeはそのまま。
- fixture（`src/l2_lifecycle.rs` tests 7件、通常系のみ/固定フレーム/メモリ内）:
  1. `..._config_two_vni_round_trip_separation_remove_link_close`（新規）: 実 `ResolvedConfig::load` で2VNI/2segmentのspecが作られ、`owner_for_run` で1所有者。VNI100 port1 Ethernet (A) ↔ port2 Ethernet (B) は学習→ユニキャストでバイト一致、VNI200 port3 Ethernet (C) ↔ port4 VXLAN はEthernet→VXLANの再カプセル化を `parse_packet` で復号してバイト一致、VXLAN→Ethernetの逆方向もバイト一致。各セグメント/ポートキュー0、VNI間でフレーム混入なし。`remove_link(100)` 後に `link_count`/`segment_count` が1/1、`role(100, *)` が `None`、二重removeは `Bridge(UnknownVni)`、VNI200は新規ブロードキャストをport4のみへ送出して継続、`segment_queued_frames(100)` は `Bridge(UnknownVni)`、`segment_queued_frames(200)` は0。`close` で `links_removed=1`/`segments_remaining=0`、無効化と二重close None。
  2. `..._spec_rejects_surplus_vni_and_empty_table`（新規）: link 100 のみに対し role へ VNI200 を足したspecが `SurplusVni`。`[l2_lifecycle] links = []` の実configは `ResolvedConfig::load` がエラー（暗黙の無効化に落とさない）。
- 実測（各1回・最終コード状態）: 新規2 fixture を含む `l2_lifecycle` 7/7 PASS。`cargo test --locked -p sstp-usernet --lib` 271/0/2（2 ignored perf bench、11.87s、unit23前は269/0/2）。`cargo test --locked -p wstp-experimental --test gateway_relay` 7/7 PASS（33.27s）。`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0。`rustfmt --edition 2021 --check` は変更3ファイル（`src/config.rs`, `src/l2_lifecycle.rs`, `src/init.rs`）で clean。CLI: `check-config` に2VNI実config（自己署名CN=localhost/SAN localhost/serverAuth EKU、ダミーusers.toml）→ `configuration OK` / exit 0、空明示表→ `l2_lifecycle: L2 lifecycle spec has no links` / exit 1（ソケット/リスナーは開かない）。実行回数は正確に: 選択実行1回、full lib 1回（整形後に最終状態で1回）、gateway_relay 1回、clippy 1回、fmt check 1回。full workspace/triple 反復、musl再ビルド、異常系/fuzz、負荷/RSS/FD、外部I/Oは未実施/未測定。
- 未達/非主張: 実VXLAN/VTEP/アンダーレイUDP/ARP相互運用、実NIC/TUN/TAP、実NAT/SSTP/PPP、Phase 10bのルーター/UDP統合、負荷/RSS/メモリ、異常入力/fuzz、musl再ビルド/静的検査（PT_INTERP/DT_NEEDED）は未実施/未測定。`L2Lifecycle`/`L2Owner` は製品データ経路（router/usernet）に未配線のまま（実経路0）。`[l2_lifecycle]` は実験的内部構成で、現行製品の設定例/既定には存在しない（有効化は明示的な実験設定のみ）。U4完了や実接続PASSではない。既存の未達（Yamux分離、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。24h Soak/実クラスタ/物理VTEP/Windows/OCIは別承認。
- 証跡: `src/config.rs`（`Config.l2_lifecycle`、`L2LifecycleCfg`/`L2LinkCfg`/`L2PortCfg`/`L2PortRole`、`resolve_l2_lifecycle`、`ResolvedConfig::load` の配線）、`src/init.rs`（`l2_lifecycle: None`）、`src/l2_lifecycle.rs`（`SurplusVni`、`remove_link` のrole削除、2 fixture）、`docs/V0_2_0_U4_INTERNAL_L2.md`（本節、22.8の未達メモ訂正）。秘密鍵/パスワード/NTハッシュ/トークン/PEM内容/生ログ全文は含まない（CLI実測の証明書は scratch の一時テスト用、repo外）。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 24 実行時L2アダプター（unit 24, review 8146796808）

- 範囲: `src/l2_runtime.rs`（新規、非test・非ソケット）に `L2Runtime` を追加。`serve::run_on_managed` は `[l2_lifecycle]` 明示時のみ `owner_for_run` → `L2Runtime::new` で runtime を作り `ServerHandle.l2` が所有。`ServerHandle::shutdown` は `L2Runtime::close()`（driver join + owner release 報告）を通常パス、`Drop` は best-effort `abort()`。
- 設計: 呼び出し元は既存ポートハンドル（`eth`/`vxlans`）のみ。`register_port`/`detach_port` は既存の明示的port/MAC所有契約を使う。フレームは driver がポート ingress channel から受信し既存 `receive_ethernet`/`receive_vxlans` へ渡し、結果 egress へ既存 `send_ethernet`/`send_vxlans` で再カプセル化してデバイス egress channel / 有界 pending buffer（`PENDING_CAP=256` は全 egress ポート合計、`INGRESS_CAP`/`EGRESS_CAP=64`）経由でハンドルへ返す。低速ポートの backlog は own path のみで driver を止めない。未接続ポートは既存の非配送。FDB/segment 期限は現行 `advance` を runtime では進めず、単調時刻ベースの明示処理は追加しない（fixture 仮想時間との区別を維持）。
- fixture: `l2_runtime_two_vni_fifo_loopback_detach_close`（実 config loader から生成、test-only）: 2VNI/複数ポート（VNI100 port1/2 Ethernet、VNI200 port3 Ethernet/port4 VXLANS）、VNI100 Ethernet↔Ethernet、VNI200 Ethernet→VXLAN と逆方向の FIFO バイト一致、入力ポート折返しなし、VNI分離、port (100,2) の通常離脱で当該ポートの残留0・他VNI継続、close で driver joined・release（links_removed=2、segments_remaining=0）。 加え total pending上限（`PENDING_CAP=256` は全 egress ポート合計）とflush/detach会計の単体試験 `push_egress_total_pending_cap_bounds_all_ports` / `flush_pending_reclaims_total_after_send`。
- 実測: `cargo test --locked -p sstp-usernet --lib l2_` → 48 passed / 0 failed。`cargo test --locked -p sstp-usernet --lib` → 274 passed / 0 failed / 2 ignored。`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0。`rustfmt --edition 2021 --check` は変更ファイル clean。
- 未達/非主張: 実VXLAN/VTEP/実NIC/実NAT/実SSTP/PPP、実コネクター受入、実I/O配線（runtime はメモリ内のみ）は未実施/未測定。RSS等も未測定。U4完了や実接続PASSではない。既存未達（Yamux接続間干渉、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、Soak INTERRUPTED 等）は不変。
- 証跡: `src/l2_runtime.rs`（非test + 3 fixture）、`src/l2_lifecycle.rs`（`link_specs` 追加）、`src/lib.rs`（`pub mod l2_runtime`）、`src/serve.rs`（runtime 生成/所有/終了経路）。秘密鍵/パスワード/NTハッシュ/認証情報/生ログ全文は含めない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

### 25 実行時アダプターのFIFO/公平性/回収（unit 25, review 8161157180）

- 範囲: 既存の `src/l2_runtime.rs` 経路のみ（`push_egress`/`flush_pending`/`forward`/`driver_loop`/`close`）を最小修正。`push_egress` は同一ポートの pending が非空なら device egress channel へ直接送らず pending 末尾へ追加し、低速ポートの古いフレームを新しいフレームが追い越さない。`driver_loop` の ingress 選択は BTreeMap 先頭固定ではなく、前回 served key の次から巡回する（低key port の連続送信で高key port を待たせない）。`forward` はフレームをキュー前に `crate::l2::FRAME_CAP`（16 KiB、既存モデル上限）で検査し、超過は drop/count。`Cmd::Detach` は detach 成功時のみ ingress/egress/pending を回収し `pending_total` を実数で減算する。`close` は cmd 送信失敗時も driver を join して実際の joined/release を返し、`driver.is_some()` を join 証明にしない。`src/l2.rs` は `FRAME_CAP` を pub 化（runtime から参照するため。値・意味は不変）。
- fixture（`src/l2_runtime.rs` tests、test-only/メモリ内/固定小フレーム）: 新規 4 件 — `push_egress_pending_keeps_fifo_before_new_frame`（channel → pending 後、device が空けた時点の追加 frame が pending を追い越さない）、`push_egress_two_egress_ports_share_pending_total`（2 ポートの queue 合計が `PENDING_CAP`、超過 1 件のみ drop）、`l2_runtime_two_port_simultaneous_frames_round_robin`（2 port/2 VNI で 8+8 frame を交互送信し各方向の順序/バイト一致、余分なコピー・他 VNI なし、close で joined/release）、`l2_runtime_detach_reclaims_pending_and_keeps_other_vni`（70 frame で egress 64 + pending を作り、未宣言 port の detach 失敗で何も回収しないこと、成功 detach で pending/channel/handle 回収・他 VNI 継続・close）。既存の `l2_runtime_two_vni_fifo_loopback_detach_close` と cap/flush 単体試験は不変で PASS。
- 実測（env.sh、toolchain 1.100.1、host debug、各 1 回）: `cargo test --locked -p sstp-usernet --lib` → 278 passed / 0 failed / 2 ignored（11.95s、unit24 の 274 から +4）。`l2_runtime_` 3/3 PASS。`push_egress` 3/3 PASS。`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0。`rustfmt --edition 2021 --check src/l2_runtime.rs src/l2.rs` clean。full workspace/triple 反復/異常系/fuzz/負荷/RSS/FD/実I/O は未実施/未測定。musl は再ビルドしていない（サイズ/リンクの証明ではない）。
- 未達/非主張: 実Ethernet/VXLAN/VTEP/NIC/実NAT/実SSTP/PPP、実I/O 配線（runtime はメモリ内のみ）、実時間FDB期限、複数MAC/実端末接続、負荷/RSS/FD、異常入力/fuzz、musl 再ビルドは未実施/未測定。U4 完了や実接続 PASS ではない。既存未達（Yamux 接続間干渉、client-initiated clean EOF、no-Yamux 64MiB SHA 不一致、fuzz_smoke E0433、Soak INTERRUPTED 等）は不変。
- 証跡: `src/l2_runtime.rs`（非test 修正 + 4 fixture）、`src/l2.rs`（`FRAME_CAP` pub のみ）、`docs/V0_2_0_U4_INTERNAL_L2.md`（§22.8 の TOML 記述と本 §25）。秘密鍵/パスワード/NTハッシュ/認証情報/生ログ全文は含まない。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。

- 訂正（unit27）: 上の「`forward` が `FRAME_CAP` 単一でキュー前検査」は現行契約ではない。Ethernetは `FRAME_CAP`（16 KiB、ヘッダ込み）、VXLANは `FRAME_CAP + VXLAN_LEN`（既存8バイトVXLANヘッダ込みのouter、innerは `FRAME_CAP` 以下）で、ingressハンドルがキュー前に `PortSendError::Oversized` として拒否（`Full`/`Closed` はフレームを保持し意味を偽らない）、driverもingress role capとegress/pendingのrole capでfail-closed検査する。payload式とqueue長は §27 に記載。

### 26 実行時L2アダプターの複数MAC・実経過FDB期限（unit 26, review 8168027036）

- 範囲: `src/l2_runtime.rs` のみ（`6e0c5e2` 実装、`45e073d` carry/no-double-add検証追加）。`L2Runtime::add_terminal` を `Cmd::AddTerminal` でruntimeから呼ぶ配線を追加（既存 `L2Lifecycle::add_terminal` の所有権/重複/PORT_CAP検査をそのまま使用、自動登録なし）。`MonotonicClock` シーム（production: `tokio::time::Instant::now`）を追加し、driver loopの各イベント前に `advance_fdb_time` で実経過の整数秒（ns carry保持、全VNIの既存 `advance`）を渡し、期限切れ件数を `RuntimeStats::fdb_expired` に加算。固定tick増分ではなく、遅延/アイドル後の次イベントで実経過を拾い、forward前に更新。
- fixture: `l2_runtime_multi_mac_same_port_and_vxlans_port`（port1 A+B、port2 C、VNI200 port3 E、port4 F1+F2; broadcast warm-up、one-copy送達、detach(100,1)後のVNI200継続、closeでlinks_removed=2/segments_remaining=0）、`l2_runtime_fdb_expiry_relearn_with_injected_clock`（1.9+0.2+58.4=60.5sのサブ秒分割時計で早期期限なし→3ステップ目で期限切れ→期限後C→A非配送→再学習でone-copy復帰、carryを直接アサート）、`l2_runtime_vxlans_multi_mac_unicast`（VXLAN port4のF1/F2とEthernet port3のunicast、one-copy）。
- 実測（env.sh、toolchain 1.100.1、host debug、最終 `45e073d`）: `cargo test --locked -p sstp-usernet --lib` → 281 passed / 0 failed / 2 ignored。`cargo test ... --lib l2_runtime_` → 6 passed（既存3+新規3）。`clippy --lib --no-deps -D warnings` exit 0、`rustfmt --check src/l2_runtime.rs` clean。新test 3回連続もPASS。
- 未達/非主張: 実時間FDB期限の壁時計動作、実Ethernet/VXLAN/VTEP/実NIC/実I/O、負荷/RSS/FD、異常入力/fuzz、musl再ビルドは未実施/未測定。U4完了や実接続PASSではない。unit25の残件（forwardのサイズ検査が外側egress channelのbyte上限を保証せず、VXLAN header分の区別も未完、現payload boundは未証明）はunit27で扱う。既存のstanding NOT PASSは不変。
- 証跡: commit `6e0c5e2`（実装）/ `45e073d`（carry/no-double-addの検証、HEAD、push済み、HEAD==origin、worktree clean）。

### 27 実行時L2アダプターのrole別フレームサイズ契約（unit 27, review 8169239646）

- 範囲: `src/l2_runtime.rs` のみ（非test + test）。`PortSendError`（`Oversized{len,cap}` / `Full(Vec<u8>)` / `Closed(Vec<u8>)`）と `frame_cap(role)` を追加し、`EthPortHandle::try_send`/`VxlansPortHandle::try_send` はキュー前にrole上限を検査して超過を `Oversized` で返す（`Full`/`Closed` はフレームを保持し、意味を偽らない）。`forward` はingressのrole capをmodelキュー前に再検査し、egressは出力role capをegress channel/shared pending前に検査して超過はdrop/count。既存の `INGRESS_CAP`/`EGRESS_CAP`=64/port、`PENDING_CAP`=256（全egressポート合計）は不変。新規外部I/O・ACL/VNI/登録/認証の変更なし。
- 契約: Ethernet = `FRAME_CAP`（16 KiB、ヘッダ込み）。VXLAN = `FRAME_CAP + VXLAN_LEN`（既存8バイトVXLANヘッダ込みのouter、innerは `FRAME_CAP` 以下）。最大Ethernetフレームと対応するVXLAN outer（16392）が不必要に欠落しないことを通常fixtureで確認。
- queue長のpayload式（frame countとrole別cap; bridge/inbox内の一時frame、Vec capacity/allocator、RSSとは別記）: 実行時が保持するframe数上限 = `sum_ports(INGRESS_CAP + EGRESS_CAP) + PENDING_CAP`、byte上限 = `sum_ports(128 * cap(role(port))) + 256 * max_cap`（`max_cap = FRAME_CAP + VXLAN_LEN`）。これはruntime-ownedのchannel/pendingのみで、l2 bridge/inbox内の一時frameや確保/アロケータの容量、RSSは含まない（モデル上の論理上限であり実測RSSではない）。
- fixture: `l2_runtime_frame_size_contract_and_round_trip`（test-only/メモリ内/固定小+最大フレーム、外部I/Oなし）: VNI200 port3 Ethernet(C)/port4 VXLAN(D)で、C→Dのsmall/最大(inner16384→outer16392)/smallとD→Cの同順をバイト一致（outer長・inner長・ヘッダ込み）でFIFO確認、oversized（Ethernet 16385、VXLAN 16393）が `Oversized` で拒否されキューに残らないこと、次の正常frameのみ配送されること、closeでlinks_removed=2/segments_remaining=0。既存の `l2_runtime_*`（6件）と `push_egress_*` 単体試験は回帰で維持。
- 実測（env.sh、toolchain 1.100.1、host debug、最終commit）: 新test 3/3 PASS（連続3回）、`cargo test --locked -p sstp-usernet --lib` → 282 passed / 0 failed / 2 ignored（11.92s）、`clippy --lib --no-deps -D warnings` exit 0、`rustfmt --edition 2021 --check src/l2_runtime.rs` clean。実行回数は新test 3回、full lib 1回、clippy 1回、fmt 1回。
- 未達/非主張: 実Ethernet/VXLAN/VTEP/実NIC/実I/O配線（runtimeはメモリ内のみ）、実時間FDB期限、複数MAC/実端末接続、負荷/RSS/FD、異常入力/fuzz、full workspace/triple/musl再ビルド/静的検査は未実施/未測定。U4完了や実接続PASSではない。unit26の未達（実時間FDBの壁時計動作等）は不変。既存のstanding NOT PASSは不変。
- 証跡: 本commit（unit27、review 8169239646）、push済み、HEAD==origin、worktree clean（実施後に更新）。

### 28 設定からowner生成時の明示許可端末MAC（unit 28, review 8169637488）

- 範囲: `src/config.rs`（`L2PortCfg.macs: Vec<String>`（default空）、`resolve_l2_lifecycle` で各MACを既存 `parse_mac` で検証し `(vni, port) -> Vec<Mac>` を構築して `L2LifecycleSpec::new_with_terminals` に渡す、`ResolvedConfig::l2_lifecycle_spec()` getter）、`src/l2_lifecycle.rs`（`terminals` フィールド、`new_with_terminals` でlink表に無いVNI/portを `UnknownTerminalPort` で拒否、`L2Owner::new` が登録順に最初のMACを `register_port`、残りを `add_terminal`、失敗はpartial lifecycleをdropしてErr（fail closed））、`src/main.rs`（check-config が同じowner経路をbuild/closeし、登録不能をTLS/起動前に報告）、`src/l2_runtime.rs`（3 fixture）、docs。新規依存/ソケット/VTEP/TUN/ルーター/NAT/外部I/Oなし。既存のL3 VXLAN設定/認証/ACL/VNI/デフォルトは無変更。
- 設定例（TOML、`[l2_lifecycle]` は実験的・明示opt-in）:
```toml
[[l2_lifecycle.links]]
vni = 100
segment = 100
[[l2_lifecycle.links.ports]]
port = 1
role = "ethernet"
macs = ["02:00:00:00:00:01", "02:00:00:00:00:02"]
[[l2_lifecycle.links.ports]]
port = 2
role = "ethernet"
macs = ["02:00:00:00:00:03"]
```
`macs` は管理者が明示した許可端末MAC（複数可、順序あり）。最初の1つが `register_port`、残りが `add_terminal`。`macs` なし/空は従来どおり未登録・非配送、`[l2_lifecycle]` 全体が無ければ従来どおり無効。MACの自動推測や受信元からの無条件登録はしない。
- 登録とFDB学習の区別: 明示MACはowner生成時の静的初期登録（端末/ポートの所有権・上限は既存ブリッジの検査）。配送は既存のlive FDBエントリを必要とする（unit26の規則）ため、明示登録だけでは学習済みでない宛先へは届かない。fixtureはseed/warm-upで通常に学習してからframeを往復させ（手動register/add_terminalは呼ばない）、明示MACと動的FDB学習は別物のまま。
- 整合/フェイルクローズ: 端末のVNI/portがlink表に無ければspec構築で `UnknownTerminalPort`。MAC形式/非ユニキャスト/所有重複/PORT_CAP等は既存の `register_port`/`add_terminal` が拒否し、`L2Owner::new` はErr（partial lifecycleをdrop、部分稼働なし）。`check-config` は同じowner経路をbuild/close（メモリ内、ソケットなし）して `L2 link table rejected: L2(MacAlreadyInUse)` / exit 1 をTLS検証より前に返す。`serve` はruntime/accept前に同じownerをbuildし、ErrならacceptせずErr（listenerは呼び出し元でdrop）。実測: 重複MAC configで `check-config: l2 lifecycle: L2 link table rejected: L2(MacAlreadyInUse)` exit 1、正常MAC configで `configuration OK` exit 0（一時scratchの自己署名CA/サーバー証明書、ダミーusers）。
- fixture（`src/l2_runtime.rs`、test-only/メモリ内/固定フレーム/外部I/Oなし）:
  1. `l2_runtime_config_initial_registers_terminals`: 実 `ResolvedConfig::load` → `owner_for_run`（serveと同じ）→ `L2Runtime::new`。VNI100 port1 A/B（2 MAC）、port2 C、VNI200 port3 D/port4 E。seed/warm-upでFDB学習後、A→C、B→C、C→Aがバイト一致・1コピー、VNI200 D/E交換とVNI100への漏れなし、close/joinでlinks_removed=2/segments_remaining=0。手動登録なし。
  2. `l2_runtime_config_port_without_macs_is_not_delivered`: VNI100 port2にmacsなし（未登録）でA→port2が500ms後も配送されない、VNI200 D/Eは明示MACでseed/warm-up後バイト一致、close/join。
  3. `l2_config_initial_registration_fail_closed_and_default_disabled`: 同一VNI/segmentでport1/port2に同じMAC→owner build Err、`[l2_lifecycle]` なしのconfigはowner無効（既定無効）。
- 実測: 新3 fixture は選択実行3回連続で runtime 2/2 と fail-closed 1/1 PASS。`cargo test --locked -p sstp-usernet --lib` → 285/0/2（2 ignored perf bench、11.95s）。`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0、`cargo fmt --all -- --check` clean、`cargo build --locked` 成功（debug）。実行回数は正確に: 新test 3回×（2+1）、full lib 1回、clippy 1回、fmt 1回、build 1回、check-config 2回（重複/正常）。full workspace/triple/musl再ビルド/静的検査/異常系/fuzz/負荷/RSS/FD/実I/Oは未実施/未測定。
- 未達/非主張: 実Ethernet/VXLAN/VTEP/実NIC/実I/O配線（runtimeはメモリ内のみ）、実時間FDB期限の壁時計、複数MACの実端末接続、負荷/RSS/FD、異常入力/fuzz、musl再ビルド/静的検査（PT_INTERP/DT_NEEDED）は未実施/未測定。U4完了や実接続PASSではない。`L2Owner`/`[l2_lifecycle]` は実験的内部構成で、製品データ経路（router/usernet）に未配線のまま（実経路0）。既存のstanding NOT PASS（Yamux分離、Soak INTERRUPTED、R41.2/R41.3-B、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、musl成果物の再確認なし）は不変。24h Soak/実クラスタ/物理VTEP/Windows/OCIは別承認。
- 証跡: 本commit（unit28、review 8169637488）、push済み、HEAD==origin、worktree clean（実施後に確認）。変更: `src/config.rs`、`src/l2_lifecycle.rs`、`src/main.rs`、`src/l2_runtime.rs`、`docs/V0_2_0_U4_INTERNAL_L2.md`（本節）。秘密鍵/パスワード/NTハッシュ/認証情報/トークン/PEM内容/生ログ全文は含まない（CLI実測の証明書はscratchの一時テスト用、repo外）。merge/tag/release/public化なし。既存branchへのcommit/pushのみ。
