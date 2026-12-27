# U4 内部L2 — メモリ内Ethernetポートモデル（第1〜第3単位）

- 第1単位 review: 8125499151 (dot-review report=8125484343 への CONTINUE)
- 第2単位 review: 8125870667 (dot-review report=8125853298 への CONTINUE。§8参照)
- 第3単位 review: 8126137613 (dot-review report=8126123860 への CONTINUE。§10参照)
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
