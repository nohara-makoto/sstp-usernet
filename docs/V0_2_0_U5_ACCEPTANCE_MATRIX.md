# V0.2.0 U5 受入マトリクス — 現時点の立証範囲（モデル / 既存実コネクター / 未実装）

review 8133539586 の指示（U5 受入マトリクスはモデル/既存実コネクター/未実装を別列として、現時点の立証範囲を明確にする）に対応。U5 本体（全構成の統合・回帰・利用手順）は **NOT RUN**（実コネクター・Windows・OCI・Soak 未実施）。本書は「何がどこまで立証されているか」を方向/プロトコル別に記録するだけで、U5 の完了判定や PASS の代替ではない。

- 対象: branch `fix/r41-abnormal-close-reconnect`、HEAD は本ファイルと同一コミット
- 基準: `docs/V0_2_0_USERNET_INTEGRATION.md` §4/§5、`docs/V0_2_0_RELEASE_TRACKER.md`、`docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md`、`docs/V0_2_0_U4_INTERNAL_L2.md`
- 秘密情報・認証情報は含めない。実測は所有者管理のローカル隔離環境のみ（2026-12-28）。

## 読み方（列の意味と混同禁止）

| 列 | 意味 | PASS の意味 |
| --- | --- | --- |
| モデル（メモリ内） | `src/l2.rs` の Ethernet ポートモデル、または `src/router.rs` のメモリ内2端末ルーティング（`route`/`route_ipv4` の unit test） | モデル/データ経路の正常系のみ。実コネクター・実ネットワークの PASS ではない |
| 既存実コネクター | netstack-smoltcp 上の TCP 終端/UDP データグラム/非特権 Ping Socket（`src/usernet.rs`）や実 TLS/SSTP/PPP（`tests/router_integration.rs`）を通した実証 | 実ソケット/実スタック経由の通信 |
| 未実装 | コード・配線が存在しない/未接続 | NOT RUN。模擬で代替しない |
| 立証範囲 | 実行した試験・対象SHA・review ID・限界 | 列の意味を越えた主張をしない |

**重要**: メモリ内モデルの PASS（`l2_*`/`u2_*`）は、実コネクター・実NIC・実VTEP・実SSTP/PPP の PASS ではない。UDP/TCP/Echo のパケット表現の PASS も、実コネクター統合の PASS ではない。

## 1. 内部データ経路（Alice↔Bob、仮想IPv4）

| 方向/プロトコル | 表現 | モデル（メモリ内） | 既存実コネクター | 未実装 | 現時点の立証範囲 |
| --- | --- | --- | --- | --- | --- |
| 24. Alice↔Bob TCP | PPP 形式 / 一般 IPv4 | あり（`u2_common_ipv4_representation_tcp_and_echo_round_trip`: SYN/PSH-ACK、ポート/seq/ACK/フラグ/ペイロード/TTL 64→63/チェックサム、双方向、両表現バイト一致、通常解放） | なし（未接続） | `route_ipv4` の実使用経路、netstack-smoltcp TCP 終端経由の実通信、SSTP/PPP 実リンク | `src/router.rs` テスト（test-only）／U2 doc §14／review 8133539586（commit 837b1e8／試験 `u2_`／経路 `src/router.rs` test-only／実結果 4/4、lib 232/0/2） |
| 25. Alice↔Bob UDP | PPP 形式 / 一般 IPv4 | あり（`u2_common_ipv4_representation_valid_packet_round_trip`: 構築＋フィールド検証、双方向、両表現、受信/通常解放） | なし（未接続） | 同上 | `src/router.rs` テスト（test-only）／U2 doc §13（commit 94cf4e9／試験 `u2_`／経路 `src/router.rs` test-only／実結果 3/3、lib 232/0/2） |
| 26. Alice↔Bob Echo Request/Reply | PPP 形式 / 一般 IPv4 | あり（`u2_common_ipv4_representation_tcp_and_echo_round_trip`: 要求→Fixture 側で通常の Echo Reply 生成→返却、type/code/identifier/sequence/ペイロード、TTL/チェックサム） | なし（ルーターは ICMP を解釈せず転送。Reply 生成は Fixture の決定） | 実 Ping Socket/実コネクターの Echo 中継、SSTP/PPP 実リンク | `src/router.rs` テスト（test-only）／U2 doc §14（commit 837b1e8／試験 `u2_`／経路 `src/router.rs` test-only／実結果 4/4、lib 232/0/2） |
| 27. 内部 L2（Ethernet モデル、明示BC） | モデル内 | あり（`l2_network_two_explicit_bc_segments_arp_exchange_and_isolation`: 独立2セグメント、ARP 相当の要求/応答/データ、クロスリークなし、通常解放。`l2_network_construction_contract_leave_release_and_default_contract`: 生成契約/既定非配送/重複ID拒否/セグメント離脱解放） | なし | 実 VXLAN/ARP 実機、VNI スコープ、マルチキャスト/flooding | `src/l2.rs` テスト／U4 doc §14／review 8133539586（commit 837b1e8／試験 `l2_*`／経路 `src/l2.rs` test-only + non-test API／実結果 l2 20/20、lib 232/0/2） |
| 28. 内部 L2（FDB 寿命/観測） | モデル内 | あり（`l2_fdb_*` 5件: 観測/更新/期限/離脱・セグメント除去の解放/容量/学習源。配送には未使用） | なし | 実 VNI 別 FDB、配送利用 | `src/l2.rs` テスト／U4 doc §13（commit 221b88b／試験 `l2_fdb_*` 5/5 ×3／経路 `src/l2.rs` test-only／実結果 l2 18/18） |
| 外部 TCP/UDP/ICMP Echo（NAT 相当） | — | なし（モデル外） | 既存コードあり（`src/usernet.rs`、セッション別 netstack-smoltcp）だが本単位の試験では未使用/未測定 | 本単位の統合・実測（T07/T13/T17 側の既存証跡に依存） | 既存 T 試験の記録（本単位では NOT RUN） |
| 仮想GW / SOCKS5 入口（U3） | — | なし | 既存部品あり（`wstp/src/socks5.rs`、`relay.rs`、`Route::GatewayLocal`）だがサーバー側入口は未実装 | U3 統合本体 | U3 調査のみ（docs/V0_2_0_U3_SURVEY.md、review 8127281775） |
| WSTP/SOCKS5 入口（仮想IP側） | — | なし | なし | 実装/配線 | U2 実コネクター統合として未着手 |
| VXLAN 単一 VTEP L3 往復 | — | なし（L2 モデルは VNI 非対応） | 既存テストあり（mock VTEP: `tests/vxlan_integration.rs`, `vxlan_external.rs`） | 実対向 VTEP/underlay/MTU 境界/実配線 | 既存の mock 試験記録（本単位では追加なし） |

## 2. U5 本体の状態

| U5 項目 | 状態 | 根拠 |
| --- | --- | --- |
| 方向マトリクス（4端末/12方向、TCP/UDP/WS/Polling 別、Echo は IP 端末間のみ） | NOT RUN | 未実行（本マトリクスは現時点の立証範囲の記録） |
| 実コネクターでの TCP/UDP/Echo 双方向 | NOT RUN | 実コネクター統合未着手（`route_ipv4` 実使用経路なし） |
| 既存回帰（T01〜T31、R41/R42 項目） | 既存記録あり（T は TEST_MATRIX.md、R42 残課題は tracker） | 本単位で再実行しない（指示どおり） |
| 利用手順/設定例/制約 | 既存文書（README/docs、tracker）にあり。U5 としての統合手順書は未作成 | — |
| 非特権 OCI/scratch、musl、Windows native、24h 混在 Soak | NOT RUN/別候補 | 別証跡・別承認（Soak は INTERRUPTED、再開しない） |

## 3. 本単位で追加した立証（2026-12-28）

- U4 第7単位: `src/l2.rs` の生成契約（`add_segment_with`/`add_broadcast_segment`、**非testの公開in-memory API**、製品経路0）＋通常離脱/既定契約の fixture 2件。l2 20/20、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、clippy/fmt clean、musl release 13,049,232 B（SHA `caf00d06…`、製品経路0/未参照のDCEで 221b88b ビルドとビット同一。SHA同一は非testコード追加がない証明ではない）、`router_integration` 1/1。
- U4 第8単位 (review 8135514056): `src/l2.rs` の `insert_segment` private helper への集約（公開API/挙動/BC既定非配送/離脱解放は不変、fixture追加なし）。l2 20/20、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、`gateway_relay` 7/0 (33.26s)、clippy --lib --tests clean（adapter の `type_complexity` 2件を type alias で解消）、workspace fmt clean。musl release ビルドは未達項目があるため今回繰り返さない（未測定）。
- U2 第4単位: `src/router.rs` の TCP/Echo パケット表現 fixture 1件。`u2_` 4/4、lib 232/0/2、clippy/fmt clean。
- U4 第9単位 (review 8135928578): `L2ResourceSnapshot`/`L2Network::resource_snapshot`/`queued_payload_upper_bound` の読み取り専用API＋通常小構成fixture 1件。l2 21/21、lib 233/0/2、モデル/会計値（RSSではない）、musl未再ビルド。

### 3.1 メモリ内パケット表現と実コネクターの区別の明記

- 「モデル（メモリ内）」の PASS は `src/router.rs`/`src/l2.rs` のテスト（`u2_`、`l2_*`）のメモリ内パケット/モデル表現の正常系のみ。実コネクター（`src/usernet.rs` の TCP/UDP/Ping Socket、`tests/router_integration.rs` の実TLS/SSTP/PPP）の正常終了ではない。
- 実コネクターの正常性は別項目（本マトリクスの「既存実コネクター」列が「なし」の行）。U5 統合本体は NOT RUN。モデル/パケット表現の PASS を実コネクターの PASS に読み替えない。

訂正: 第7/8単位の L2 生成契約/挿入ヘルパは `src/l2.rs` の非testコード（製品経路0）で、U2第4単位はテストのみ。musl ビルド SHA の同一/未変更は「参照・DCEによる」のであり、非testコード変更がない証明ではない。第8単位は製品コードの内部整理を含むため、参照/DCEが外れれば SHA は変化する（今回は musl release ビルド未実施）。

## 4. 未達の扱い

- 本マトリクスの「あり（モデル）」は PASS ではなく「モデル範囲で立証済み」と読む。U5 の統合・回帰・利用手順の合格条件（`V0_2_0_USERNET_INTEGRATION.md` §5）は未達のまま。
- 実コネクター/実ネットワーク/Windows/OCI/Soak の列は未実施であり、模擬・同一実装のテストで代替 PASS にしない。実機/実環境が使えない場合は BLOCKED/NOT RUN として記録し、試験手順を提供する。
- master 統合・タグ・Release・本番配備は別承認。PR #1 には非接触。

## 5. リリース候補判定用の構成（未達を残す）
- 判定に必要な入力: 本マトリクス（モデル/実コネクター/未実装/立証範囲）、U0〜U5 の単位記録（R41〜R44）、R42 残課題、CI/依存/SBOM、Soak/実機/実クラスタの未実施区分。
- 現状の判定: U2/U3/U4 は製品未統合、R42 の client-initiated clean EOF 等は未達、Soak は INTERRUPTED。したがって現時点の正式リリース判定は未達（GO ではない）。本節は判定資料の枠組みであり、PASS の記載ではない。
- 次に必要な独立項目: 実コネクター統合（U2/U3/U5）、U3/U5 統合、U4 実対向VTEP/実NAT/実NIC、Soak/実機/実クラスタ（別承認）。追加の通常回帰は完了済み作業の再実行ではなく、未達項目の独立fixture/実測として実施。