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
- U4 第10単位 (review 8136163527): 既存VXLANコーデック（`src/vxlan.rs`）とL2メモリ内モデル（`src/l2.rs`）を**テストfixture内でのみ**組み合わせた1件（`l2_vxlan_codec_roundtrip_and_normal_data_exchange`）。固定試験VNI（100）でコーデック往復→内側Ethernetの通常配送/受信/解放→再カプセル化一致・inbox0（残留/すり替えなし）を確認。test-only、非testの製品コード追加なし（docコメント1段落）。l2 22/22、lib 234/0/2、clippy/fmt clean、モデル/コーデック正常系のみ（RSS/実VXLAN/実対向VTEP/実NAT/実NIC/TUN/TAP/実SSTP/PPP/負荷は未測定、musl未再ビルド）。U4単体モデルは実配線されていない。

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
## 6. 利用者が誤解しやすい既知制限と利用手順（現行配布の最小記述／review 8136163527）

- 目的: 通常製品配布の利用者が「何が今動くか」「何がモデル/テストだけか」「何が未実装か」「正式リリースか」を混同しないための最小記述。R41〜R44 の未達を隠さない。新規試験成果のみを書き、完了済み作業の反復はしない。

### 6.1 この文書の位置づけ
- U5（全構成の統合・回帰・利用手順）は NOT RUN のまま（`V0_2_0_USERNET_INTEGRATION.md` §5 の合格条件未達）。本節は現時点の立証範囲と利用上の注意の記録であり、PASS や GO の記載ではない。master/tag/Release/本番配備は別承認。

### 6.2 現行で利用できるもの（正確に）
- SSTPサーバー本体（v0.1基準）: Windows標準SSTPクライアント向け MS-CHAPv2/Crypto Binding/IPCP/仮想IPv4/外部TCP・UDP中継/非特権ICMP Echo（Ping Socketが使える環境のみ）。v0.1の既存実装と既存証跡の範囲。
- モデル/単体試験: `src/l2.rs` のEthernetポートモデル、`src/router.rs` のメモリ内2端末ルーティング、`src/vxlan.rs` のVXLANコーデック。`l2_*`/`u2_*` テストで正常系が確認されているが、製品経路への配線は未完了（U2/U3/U4の統合は NOT RUN/部分）。
- 既存部品（未配線）: `src/vxlan.rs` はコーデックのみでUDPのVXLAN転送/ルーター統合（Phase 10b）を含まない。`src/l2.rs` の読み取り専用リソースAPI（`L2ResourceSnapshot`/`queued_payload_upper_bound`）はモデル/会計値。

### 6.3 モデル/テストのみ（実配線・実ネットワークの証明ではない）
- `l2_*`/`u2_*` のPASSはメモリ内モデル/パケット表現の正常系。実ソケット・実NIC・実VTEP・実NAT・実SSTP/PPPのPASSではない。
- 第10単位のVXLANコーデック＋モデルfixtureはテスト内のみ。VNIは固定の試験ラベル（100）で、VNI選択/信頼/アクセス判断・VNIスコープの学習/配送は未実装。
- 1 GiBの理論上限とリソーススナップショットはモデル上限/会計値で、RSS/実メモリではない。
- `src/l2.rs` の非test API（`add_segment_with` 等）は製品経路0（未参照/DCE）で、実配線の証明ではない。

### 6.4 未実装（実機では使えない）
- VXLANのアンダーレイUDP転送/ルーター統合（Phase 10b）、実対向VTEP/実ARP相互運用、VNIスコープの学習/FDB/配送、マルチキャスト/flooding、VXLANからの新規着信の明示許可運用。
- U3のサーバー側SOCKS5入口（仮想IP割当・配線）、U5の統合/回帰/利用手順。
- U2の実コネクター配線（`route_ipv4` の実使用経路、netstack-smoltcp TCP/UDP/Ping Socketの統合）。
- MPPE/データ暗号化、IPv6、EAP/CHAP-MD5/MS-CHAPv1、RADIUS/LDAP/PAM/AD/OTPの本体実装、TUN/TAP、カーネル設定/ルーティング/FW変更。
- PAP/Argon2id/saslauthd/VXLAN（第15章）は設計承認済みだが実装/検証待ち（別ブランチ）。通常ビルド/本番で平文PAPは不可。
- 外部pingはPing Socketが使える環境のみで、使えない場合は `auto` で外部pingのみ無効（TCP/UDP・内部pingは継続）。Raw Socket/sysctl変更/補助コマンドへの依存はしない。

### 6.5 正式リリース未達
- 24h Soak は INTERRUPTED（2026-12-17、再開しない）。R42の client-initiated clean EOF は NOT PASS/実測。no-Yamux 64MiB 終端SHA不一致、Yamux接続間干渉、`fuzz_smoke` E0433（test-only/範囲外）は未達/範囲外。Windows/OCI/実クラスタ/物理VTEP/独立iperf3/24hは未検証（別承認）。
- したがって「正式リリース」「GO」とは書かない。U2/U3/U4の製品未統合とR41〜R44の未達は残る。

### 6.6 利用手順（現行で実際に使える範囲）
- ビルド/試験: `cargo test --locked -p sstp-usernet --lib` などでモデル/既存試験を実行できる。これらは実ネットワークの証明ではない。musl静的ビルド/scratch OCI/実機の受入は別証跡・別承認。
- サーバー: `./sstp-usernet init` → `check-config --config ./config/config.toml` → `serve --config ./config/config.toml`（v0.1手順）。`init` のテスト証明書は動作確認用で、Windowsの信頼登録（SHA-256確認後）とFQDN一致が必要。本番は既存の信頼済みCA証明書を使う。証明書の自動再読み込みはPEMペアの定期ポーリング（既定30秒）。
- ユーザー追加: `hash-password --user NAME` のTOML断片を `users.toml` に追加/置換（MS-CHAPv2互換モード、NTハッシュ）。Windowsには元のパスワードを入力する。PAP/Argon2id/saslauthdは第15章の実装後。
- 制約: TUN/TAP/raw socket/特権/カーネル設定変更なし。実VXLAN対向・U3 SOCKS5サーバー入口・U5統合は未提供。外部NATは通常ソケットの中継で、外部からの新規着信/ポートフォワーディングは対象外。
- 未実装の実機機能（VXLAN対向、U3 SOCKS5サーバー入口など）を使用できるとは書かない。設定例・文書の「対応」と「未実装」は本マトリクスの列（モデル/既存実コネクター/未実装/立証範囲）で区別する。

## 7. 残作業の区分（a/b/c）と着手条件（review 8136827052）

- 目的: 次の開発が小さなモデル追加や表記訂正の反復にならないよう、U0〜U5 と R41〜R44 の残りを (a) 既存の安全な製品処理の範囲で未完の実装（具体的なコード境界と受入条件）、(b) 新規の接続・権限・基本設計判断等が前提の実統合、(c) 独立した通常回帰・リリース準備 に分けて記録する。U4のモデルは新機能追加を止め、実配線未完を維持。U2/U3/U5は完了としない。R42の未達は維持。
- 本roundの承認範囲: 既存branchのみ、通常メモリ内fixture、局所回帰、文書/既存コード保全。新規の外部接続・実NIC/TUN/VTEP/NAT、新規権限/ホスト設定、既定終了設計・認証/暗号/検証/アクセス制御の条件変更、異常系/fuzz/脆弱性再現、merge/tag/release/public化は対象外。

### 7.1 区分

| 対象 | 区分 | 具体的なコード境界/受入条件 | 現在の着手条件 |
| --- | --- | --- | --- |
| U1 禁止宛先・旧応答破棄の自動試験 | (c) | 既存 router のACL/所有者処理の既存境界。受入: 禁止宛先でソケット未生成、旧応答が新セッションへ混入しない、IP再利用で旧状態消去 | 既存ローカルfixtureのみ。外部対象/新規権限なし |
| U2 `route_ipv4` の実使用経路・netstack-smoltcp TCP/UDP/Ping統合 | (b) | `router::route_ipv4` → `usernet::spawn` の stack-input/output 境界。受入: 実TCP/UDP/Echoのデータ一致・通常終了・解放、既存 T06/T07/T13/T17 維持 | 実ソケット/新規接続と配線設計の判断が必要。今回の承認範囲外 |
| U3 サーバー側SOCKS5入口・GW許可/拒否 | (b) | 既存 `socks5.rs`/`relay.rs`/`Route::GatewayLocal` の入口境界。受入: Charlie発信/応答、複数CONNECT、GW許可/拒否、external_access無効時分離 | 新規入口・権限・設計判断。今回の承認範囲外 |
| U4 VXLAN Phase 10b/10c（underlay UDP、L3/ACL/フロー、対向VTEP） | (b) | 既存 `vxlan.rs` コーデックと `l2.rs` モデルの実配線境界。受入: 固定VNI/対向VTEP相互運用、ACL、MTU、フラグメント、クリーンアップ | 新規UDP接続・権限/設計判断。U4モデルの新機能追加はしない。実配線は未完のまま |
| U5 統合・回帰・利用手順 | (b) 統合 / (c) 文書・回帰 | `V0_2_0_USERNET_INTEGRATION.md` §5 の合否。受入: 方向マトリクス/回帰/利用手順の独立実測 | 統合は (b)。文書・通常回帰は (c) |
| R41.2 INVALID_TRIAL 再試験 / R41.3-B 部分データのバイト完全性 | (c) | 既存ハーネスの試験妥当性（中断時刻/対象/終端の同一時刻対応）。受入: INVALID_TRIALの原因切り分けとバイト単位の完全性 | 既存ローカルfixtureの選択実行。負荷/外部対象なし |
| R42 client-initiated clean EOF（Polling/WS） | (b) 設計+実装 | 既存 default pump の終了設計境界（`shutdown_notify`/`Drop` の合算）。受入: クライアント起点正常EOF/終了/解放の別立証。製品pump選択/終了設計の変更は所有者判断 | 設計判断と製品変更の承認待ち。本roundでは不変更 |
| R42 Yamux接続間干渉 | 調査(c)→修正(b) | 既存 yamux relay/teardown の層境界。受入: 1 CONNECT kill後の他接続の進捗/SHA/EOF/期限内完了の対照、原因層の特定 | まず管理下隔離fixtureの対照。修正は原因特定の後、最小変更+回帰 |
| R42 no-Yamux 64MiB 終端SHA不一致 / EOF伝播 | (c) | 既存fixture/契約の再確認と記録訂正。受入: 期待/受信SHA、EOF、fixture契約と中継の切り分け | 既存ローカルfixtureの対照。製品破損と先に断定しない |
| R42 GC残課題 / Soak INTERRUPTED / fuzz_smoke E0433 | (c)（範囲外含む） | 既存の記録/ハーネス。受入: 残課題の再現/限界の記録。fuzz_smokeはtest-onlyで現行承認範囲外 | 既存証跡の保全。Soakは再開しない（別承認） |
| リリース準備（U5利用手順/tracker/SBOM/README整合） | (c) | 既存文書の整合。受入: 未達を隠さず、現行で使えるもの/モデル/未実装/GOでないことを区別 | 文書のみ。全量試験/全ビルドの反復はしない |

### 7.2 本ラウンドの実測（review 8136827052、HEAD e54c5ed）

- musl release ビルド 1回（既存手順/既存増分領域、空き容量確認: /home 71G 級）: 13,049,232 B、SHA-256 `37501c6d5b617baab114aaea5374410193ade69551234ed2922cf972f7d3e5e7`、static-pie/stripped、PT_INTERP 0 / DT_NEEDED 0、`--version` → `sstp-usernet 0.1.0`、`--help` 提示。従来の `caf00d06…` は旧HEADのため流用しない（サイズ同一はリンク/動作の証明ではない）。
- 通常回帰1件: 既存 `tests/usernet_integration.rs::external_tcp_via_sstp`（`--exact`）1/1 PASS（0.24s）。`usernet.rs` の stack-output タスク（netstack-smoltcp出力→PPPキュー、`ppp::build_frame` 経路）を実際に通し、TCP SYN/SYN-ACK/ACKとエコーペイロードのデータ一致を確認。データ一致 PASS。終了/解放は本fixtureに明示アサーションがないため**本fixtureでは未確認**（別fixtureで測らない）。`icmp_echo_task` 側（外部Ping SocketのEcho Reply→PPPキュー）を実Echo Replyで通す既存承認fixtureは無いため未測定。
- 区分上の結論: 現承認範囲で新規に着手できる (a) 製品実装は特定できない（U1/U2/U3/U4の残は (b) か (c)）。優先候補の着手条件は 7.1 の U2（(b)）として明記。U4モデルは新機能追加をせず実配線未完を維持。R42未達は不変。
