# V0.2.0 Release Tracker

## 現在のフェーズ

R42 (relay/transport termination + release prep) 完了 → v0.2.0 共通ユーザーモードネットワーク統合 (U0〜U5) へ移行。

旧記載「R40.10 完了 → R41へ移行」は陳腐化していた誤認: R41 (異常終了・再接続) と R42 は下方の節のとおり完了しており、現在の作業対象は
[V0_2_0_USERNET_INTEGRATION.md](V0_2_0_USERNET_INTEGRATION.md)（291f51cb の全文を収載）の U0〜U5 である。
現行機能（PPP入口の内部L3転送・仮想GW・外部NAT・単一VTEP VXLAN L3往復）だけで v0.2.0 をリリース完結とはしない。

## v0.2.0 U0〜U5 受入状態 (2026-12-28 追加)

受入条件の全文は V0_2_0_USERNET_INTEGRATION.md §4/§5。実測と模擬は別々に扱う。内部L2は必須要件。

| ID | 作業 | 受入条件 (出口) | 状態 |
|---|---|---|---|
| U0 | 対象SHA・経路表・既存内部転送fixture実測 | 経路表 + 内部転送試験の再現結果 | 完了 (review 8124263825 対応分。fixture 3/3 PASS、経路表 docs/V0_2_0_U0_SURVEY.md)。U1提案は未採決 |
| U1 | 共通宛先判定と所有者管理を既存ルーターへ接続 | メモリ内2端末で転送・禁止・切断後IP再利用・旧応答破棄の自動試験 | 部分: 第1+第2単位完了 (第1: review 8124526253 対応分。入口種別+所有者メタデータ最小実装、通常2端末fixture 3/3。証跡 docs/V0_2_0_U1_ENTRY_META.md。第2: review 8124951157 対応分。通常解放→解放済みIPの別端末再利用fixture 3/3、register呼び出し元/公開API約束の記録、無効化設定の文書・実装対応確認、U2データ面境界整理。lib 206/206、router_integration 1/1。証跡 docs/V0_2_0_U1_IP_REUSE_LIFECYCLE.md)。禁止宛先・旧応答破棄の自動試験は未実施 (通常系のみの指示継続) |
| U2 | SSTPとWSTPのIP経路を接続 (Alice↔Bob 双方向 TCP/UDP/Echo、WS/Polling個別記録) |  | 部分: 第1+第2単位完了 (第1: review 8125230185 対応分。PPP形式⇔一般IPv4表現の境界変換部品 `ppp::build_frame`/`ppp::split_ipv4`、既存3箇所の重複ビルダを集約・route() を等価再配線、固定データの双方向変換fixture 3/3、実PPP回帰 router_integration 1/1。第2: review 8126954446 対応分。`Router::route_ipv4()` 生IPv4受入口 (build_frame→route() 完全委譲、実使用経路なし) と `deliver()` 組立のバイト等価集約、両表現の同一内部データ契約・通常解放fixture 2件 × 3回 2/2、実PPP回帰 router_integration 1/1 (deliver() 変更経路の選択実行)、host通常リリースビルド exit 0 (SHA-256 1a88cd89…、builds/artifacts/u0-u4-snapshot-20261228/ に保全、musl静的検査は別途)。証跡 docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md §8〜§12)。第3: review 8133215694 対応分。通常有効IPv4/UDPパケット（既存smoltcp wireビルダで構築＋フィールド単位の事前検証、固定バイト列ではない）のPPP/一般IPv4双方向メモリ内往復fixture 1件（IPv4/UDPヘッダはTTLとチェックサムのみ変化＝それ以外の全バイト一致、ペイロード/チェックサム/受信/両チャネル排空/通常解放を確認。test-only、製品コード変更なし）。`cargo test --lib u2_` 3/3 PASS、clippy(--lib --no-deps --tests) exit 0、rustfmt clean。証跡 docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md §13。IPv4パケットレベルのみでTCP/UDP/Echo実コネクター統合・route_ipv4の実使用経路は未実装/未測定。第4: review 8133539586 対応分。TCP（SYN/PSH-ACK、ポート/seq/ACK/フラグ/ペイロード、TTL/チェックサム）と ICMP Echo（type/code/identifier/sequence/ペイロード）のパケット表現を、既存の smoltcp wire ビルダ＋フィールド単位の事前検証・PPP/一般IPv4 双方向・毎回の受信・通常解放で `src/router.rs` のテストのみ（製品コード変更なし）に追加。`u2_` 4/4、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、clippy/fmt clean、musl release 13,049,232B（SHA `caf00d06…`、221b88b ビルドとビット同一＝テスト/doc のみ）。第5: review 8142121352 対応分。`Router` の PPP/生IPv4 両入口を private `route_ipv4_inner` コアへ収束（`route_ipv4` は build_frame 再wrap/再parse を廃止して core へ直接、`serve::run_session` は split 済み payload を `route_ipv4` に渡す）。ACFC/生IPv4 収束 fixture 1件 ×3 1/1、`u2_` 5/5、lib 256/0/2、workspace lib 292/0/2、gateway_relay 9/9、router_integration 1/1（各1回、新規fixtureのみ3回）、clippy --lib --no-deps/fmt/build clean。実コネクター統合・WSTP hook（InternalResolver/ResolverContext, internal_resolver None）・実VXLAN/負荷/実配線は未実装/未測定。U4 lifecycle の remove_link 後の role map 残存/未定義VNI（事後検査なし）は未達メモ。第6: review 8142756035 対応分。`serve.rs` の Route 出口処理を private `RouteExit`/`dispatch_route_exit` へ共通関数化（既存 sid/仮想IP/gate/ACL/NAT/VXLAN 参照、入口 gate と各アームの条件/フォールバック/ICMP continue・gate 未 ready break は不変、実 run_session が呼ぶ）。router_integration 1/1、gateway_relay 正常3名（TCP/UDP/ローカルICMP）各1/1、clippy --lib --no-deps/fmt/build clean（各1回）。外部ICMP E2E、WSTP/TUN、SOCKS5内部、U4 実 VTEP/負荷/実配線は未実装/未測定。 | 実コネクター統合・WSTP↔仮想IPは未実装 |
| U3 | SOCKS5・仮想GW・外部NAT接続 (Charlie 発信/応答、複数CONNECT、GW許可/拒否、external_access無効時分離) |  | NOT RUN (サーバー側SOCKS5入口は未実装)。調査のみ完了 (review 8127281775 対応分: 既存部品〔socks5.rs E1 front・relay EgressPolicy・Route::GatewayLocal・usernet NAT〕と受入条件の対応づけ、既存ローカル正常fixture `socks5_connect_echo_and_half_close` 3回連続PASS で通常データ・正常終了基線を確認、現行HEAD 94c3536 のmusl静的ビルド検査済み・保全。証跡 docs/V0_2_0_U3_SURVEY.md。U3統合本体・実装は含まない)。 U3 unit20 (review 8143760817): 共有 active TcpStack を既存 Router に接続する内部TCP経路の最小部品 src/tcp_bridge.rs と unit fixture を追加（内部のみ、NAT/GW/VXLAN フォールバックなし）。A(active)/B(passive echo) 32KiB 分割書込み・全バイト一致・half-close EOF、非内部(.200/8.8.8.8)は不成功、shutdown で A 解除/B 残留。lib 264/0/2、new 3/3、tcp_active_shared 1/1（teardown 訂正）、router_integration 1/1、gateway_relay 9/9、clippy/fmt clean。実 WSTP resolver 配線は未実施。証跡 docs/u3/U20_INTERNAL_TCP_ROUTER_BRIDGE.md)。 U3 unit21 (review 8144381246): TcpRouterBridge を既存 Reservation/Registration 所有の管理部品へ変更し、sid/IP/owner/世代を予約から導出、gate を同一予約に固定（id/generation/alive flag の ptr 一致）、shutdown は gate→登録→input join→stack→output join→Reservation/IPAM 解放の順でタスク個別結果を返す。Drop/登録失敗時も RAII で IPAM 解放。fixture は A(active)/B(passive) の通常2予約で 32KiB 往復・全バイト・half-close EOF、非内部拒否、A 通常解放→IP 再利用で C が新世代（old 世代拒否、C→B 成功・C 解放）、B は input/output/accept/echo 各 NormalExited・外部 runner 結果を記録（clean と称さない）、登録/解放後観測。追加3テスト（gate 差し替え拒否、登録失敗 RAII、Drop 解放）。lib 267/0/2（新4件×3回 4/4）、tcp_active_shared 1/1、router_integration 1/1、gateway_relay 9/9、clippy --lib --no-deps と --test tcp_active_shared --no-deps exit 0、rustfmt 3ファイル clean。実 WSTP hook/実 SSTP/PPP/外部/TUN/VTEP/負荷/異常/fuzz/musl 再ビルドは未実施。証跡 docs/u3/U21_OWNED_ACTIVE_ENDPOINT_LIFECYCLE.md). U3 unit22 (review 8145141188): Router::subnet_cidr の prefix 算出を trailing_zeros 直使用（=32-prefix）から 32-trailing_zeros に修正し /0,/8,/16,/24,/30,/32 の等価性 fixture 追加、unit21 通常内部往復 1 回。SessionGate::for_reservation のコメントを fixture 限定に訂正し、実 SSTP の ppp_negotiate は gate_for_reservation で実予約の id/generation/alive flag を固定（ready 条件不変）。Reservation の公開 username/ip の可変は所有権契約の未達として記録（API 互換維持、変更なし）。通常 PPP 回帰 full_ppp_auth_to_ipcp 1/1。WSTP users-mode CONNECT を users_connect_relay に集約し、per-CONNECT ResolverCancelGuard で通常/早期終了時に resolver 側文脈の cancel を伝播（revocation の term_rx 明示処理は維持）。fixture 3 件（通常終了で自 CONNECT の cancel、CONNECT 間の独立、None の外部経路）3/3、wstp lib 35/0/0、sstp lib 269/0/2、ppp_auth 1/1、ppp_neg 5/5、tcp_active_shared 1/1、router_integration 1/1、clippy --all-targets -D warnings/fmt clean。実 WSTP resolver 配線/実 SSTP/PPP/外部/TUN/VTEP/負荷/異常/fuzz/musl 再ビルドは未実施。証跡 docs/u3/U22_ADDRESS_PLAN_AND_RESOLVER_LIFETIME.md) |
| U4 | 固定VXLAN対向接続 (Dave往復、ARP、MTU境界、戻り経路、別VNI非配送) |  | 部分: L3往復+mock VTEP試験あり (tests/vxlan_integration.rs, vxlan_external.rs)。実対向VTEP相互運用・MTU境界の全測定は未実施。内部L2第1〜第7単位＋第8（生成API整理）＋第9（resource snapshot）: メモリ内Ethernetポートモデル + 有限資源契約/独立有限セグメント + 通常ブロードキャスト配送〔第4単位で明示選択化・既定非配送を復元〕 + 未受信キュー解放契約/最小資源計数 + ARP相当通常利用fixture/ネットワーク全体キュー計数〔モデルはARPを解釈せず既存vxlan ARPコーデック再利用、ARP実機相互運用は未測定〕 + 有限FDBの通常の寿命管理（観測専用・第6単位。review 8133215694 の証跡訂正は docs/V0_2_0_U4_INTERNAL_L2.md §13.6、コード変更なし）+ 生成契約（`add_segment_with`/`add_broadcast_segment`）と明示BC独立2セグメントのARP相当/通常受信/分離/通常離脱解放・既定契約のfixture 2件（第7単位。review 8133539586、docs/V0_2_0_U4_INTERNAL_L2.md §14、`add_segment_with`/`add_broadcast_segment` は非testの公開in-memory API（製品経路0）、muslビルドSHAは未参照/DCEで221b88bと同一（リンク/動作の証明ではない）。第8単位（review 8135514056）は `src/l2.rs` の private `insert_segment` への内部整理（製品コード・挙動/API不変、fixture追加なし、l2 20/20、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、gateway_relay 7/0、clippy/fmt clean、musl未再ビルド）と 第9: review 8135928578 対応分。`L2ResourceSnapshot`/`L2Network::resource_snapshot`/`queued_payload_upper_bound` の読み取り専用API＋通常小構成fixture 1件（l2 21/21、lib 233/0/2、モデル/会計値でRSSではない、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §16）。§14.7/§15 参照)。第10: review 8136163527 対応分。テスト専用のfixture 1件（`l2_vxlan_codec_roundtrip_and_normal_data_exchange`）で、既存VXLANコーデックの往復とL2モデルの通常配送/受信/解放を1つの試験セグメントで組み合わせ、内側Ethernetバイト一致・再カプセル化一致・inbox0（残留/すり替えなし）を確認（test-only、l2 22/22、lib 234/0/2、clippy/fmt clean、モデル/コーデック正常系のみでRSS/実VXLAN/実対向VTEP/実NAT/実NIC/TUN/TAP/実SSTP/PPP/負荷は未測定、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §17）。第11: review 8137838783 対応分。`add_terminal` による明示的マルチ端末ポート（総端末 <= PORT_CAP、`register` の1MAC/ポート契約は不変）と、明示 `with_dynamic_delivery()` での FDB 優先/静的フォールバック配送（stale は静的ポートへ更新、未登録は `DroppedUnknown`、マルチ端末は端末別inbox、既定は static-only で送信元非再解析を維持）を、正常系5 fixture（l2 27/27、lib 239/0/2、clippy -D warnings/fmt clean、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §18）で確認。実VXLAN/VTEP/実NIC/実配線/負荷は未測定・未実装）。§14.7/§15 参照) — 下記内部L2行と docs/V0_2_0_U4_INTERNAL_L2.md 参照 — 第23: review 8146130672 対応分（config配線、`resolve_l2_lifecycle`、余剰VNI拒否、`remove_link` role除去、fixture2、check-config実測、docs 22.8訂正）。実serveデータ経路は未配線。 第24: review 8146796808 対応分（L2Runtime 実行時アダプター、fixture1、total pending上限 PENDING_CAP=256 実装と `push_egress_total_pending_cap_bounds_all_ports` / `flush_pending_reclaims_total_after_send` 単体試験）。 |
| U5 | 全構成の統合・回帰・利用手順 (方向マトリクス、既存未達判定、設定例、制約) |  | NOT RUN |

内部L2 (Ethernet複数ポート、VNI別MAC学習/FDB上限・期限、折返し防止、未知宛先/BC転送範囲): **部分: 第1〜第7単位完了＋第9（resource snapshot）＋第10（テスト専用VXLANコーデック/モデルfixture）＋第11（明示的マルチ端末ポートと動的FDBの初回配送、review 8137838783）** (第1: review 8125499151 対応分。メモリ内Ethernetポートモデル `src/l2.rs` — 通常登録・離脱・バイト一致既知ユニキャスト配送・折返し防止、固定フレームfixture 3/3、lib 212/0/2、router_integration 1/1。第2: review 8125870667 対応分。有限資源契約 (ポート表64/セグメント・セグメント16/ネットワーク・フレーム16,384B・inbox 64) と独立有限セグメント `L2Network`、複数フレームFIFO順序・バイト一致・セグメント間分離・上限契約の正常系fixture 3件 × 3回 3/3、clippy --no-deps exit 0。第3: review 8126137613 対応分。通常ブロードキャスト配送 (`BROADCAST_MAC`宛てを入力ポート除く登録済み全ポートへバイト一致・all-or-nothingでinbox上限、`Broadcasted { recipients }`)。l2モジュール全体 8/8 × 3回 3/3、clippy --no-deps exit 0。**ただし第3単位はBC配送が既定動作化しており、review 8126411735 がこれを指摘・第4単位で訂正**。第4: review 8126411735 対応分。BC配送を `with_broadcast()` 明示選択のみにgate し `new()`/`Default` の既定非配送 (broadcast も `DroppedGroup`) を復元、standing-dropのbroadcast assertを元のbroadcast MACで復元 (マルチキャストassertと併存・置換ではない)、既定非配送・明示3ポートBC・未受信フレーム残存時の解放契約 (entryごと即解放・他ポート影響なし・再登録は空から)・最小資源計数 `queued_frames`/`queued_bytes` (計算和、driftなし) の通常fixture 5件 × 3回 各回 5/5、clippy --no-deps exit 0。review指示によりl2全体 (異常系含有)・全lib・router_integration・過負荷は本ラウンド再実行せず (全体libの最終実測は ae4bfb5 時点 212/0/2、現lib全体は221テスト 〔216 filtered out + 5 selected で実測〕。全体lib再実測は次回以降)。モデル上のキューpayload理論上限 16×64×64×16,384B ≒ 1 GiB (実測RSSとは別物、統合単位で underlay_mtu - 50 等の設定値から導出)。証跡 docs/V0_2_0_U4_INTERNAL_L2.md §8/§10/§10.7/§11。第5: review 8126678292 対応分。ARP相当通常利用のfixture (3ポート明示BCセグメントでARP要求broadcast → 両ポートバイト一致受領・折返しなし → 所有者だけが既存 `build_arp_reply` でユニキャスト応答 → `parse_arp` で4組MAC/IP確認 → 解決済みMACへの通常双方向データ交換。**モデルはARPを解釈せず新規ARPスタックなし**、既存vxlan.rs ARPコーデック再利用・ARP実機相互運用は未測定) と `L2Network::queued_frames`/`queued_bytes` (ネットワーク全体計数・既存per-segment計算和の再利用、通常受領解放・セグメント通常除去で当該分だけ減少) の通常fixture 2件 × 3回 各回 2/2、clippy --no-deps exit 0、rustfmt clean。review指示によりl2全体・全lib・router_integration・ARP異常入力は本ラウンド対象外 (全体libは現223テスト、全体再実測は次回以降)。証跡 docs/V0_2_0_U4_INTERNAL_L2.md §12)。第6: review 8127613103 対応分。有限FDBの通常の寿命管理（観測専用）: `FdbEntry/FdbTable`（mac→port/last_seen/hits、`FDB_CAP=PORT_CAP=64`、上限到達時の `observe` は追加せず・退避なし・キューなし）、`EthernetSwitch::advance_time`（仮想秒、ウィンドウ60、境界は経過<60で生存）/ `fdb_entry` / `fdb_entries` / `L2Network::fdb_entries_total`（per-segment計算和の再利用、キャッシュなし）。`forward` は通常ユニキャスト経路でのみ学習（グループ/ブロードキャストは学習源にしない）、`unregister` は当該MACのエントリを同時解放。配送判断は `mac_owners` のみでFDBを参照せず、未知ユニキャストは `DroppedUnknown` のまま。新規fixture 5件（記録/更新/配送不変の対照比較、期限境界59/60と再観測、通常離脱・再登録・セグメント独立/除去、64ポートの有限契約、学習源選択）× 3回 各回 5/5。l2 全体 18/18 × 3回、lib 228/0/2（+5、既存223は05f13cd時点）、fault-injection 228/0/2、workspace lib 228/0/2 + wstp-experimental 36/0/0、gateway_relay 7/7、clippy --no-deps exit 0、rustfmt clean。musl release build 成功 13,049,232B・static-pie・PT_INTERP/DT_NEEDED 0/0（`l2` は製品経路から未呼び出しのためLTO/DCEでバイナリにリンクされず、サイズは 94c3536 ビルドと同一＝新コードのリンクを意味しない）。証跡 docs/V0_2_0_U4_INTERNAL_L2.md §13/§13.6。マルチキャスト配送・flooding・VNI別学習/FDB期限・VNIスコープは引き続き未実装・挙動変更なし（動学習/FDB期限は観測専用として実装、配送判断には不使用）。VXLAN/WSTP実配線・実対向VTEP・実NAT・実NIC/TUNは未実装・必須のまま。明示BC選択 (`with_broadcast`) を呼ぶ実経路はまだ存在しない。第7: review 8133539586 対応分。生成契約: `L2Network::add_segment_with`（既存の重複ID/`SEGMENT_CAP` 検査を再利用し、渡したスイッチを再構築せず挿入）と `add_broadcast_segment`（`EthernetSwitch::with_broadcast()` の便宜）。`add_segment` の既定のみ生成は不変（既定非配送 `DroppedGroup` 維持）。fixture 2件（メモリ内・通常系）: 独立2明示BCセグメントの ARP 相当要求/応答/データ・クロスリークなし・双方向の通常受信・通常解放、生成契約（既定スイッチの保持/重複ID拒否で既存セグメント非再構築/セグメント離脱で当該分のみ totals 減少・再追加は空）・既定非配送。l2 20/20（+2）、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、router_integration 1/1、clippy/fmt clean、musl release 13,049,232B（SHA `caf00d06…`、製品経路0/未参照・DCEで221b88b とビット同一＝リンク/動作の証明ではない。`add_segment_with`/`add_broadcast_segment` は非testの公開in-memory API）。FDB は観測専用（未知宛先でも送信元は1件観測＝単位6の既存挙動をfixtureで明記）。U2第4: review 8133539586 対応分として TCP/ICMP Echo のパケット表現 fixture を `src/router.rs` のテストのみ（製品コード変更なし）に追加（`u2_` 4/4）。VXLAN/WSTP実配線・実対向VTEP・実NAT・実NIC/TUNは未実装・必須のまま。明示BC選択 (`with_broadcast`) を呼ぶ実経路はまだ存在しない。単一VTEPのL3往復や直通TCPのみでL2統合合格としない。第8: review 8135514056 対応分。`src/l2.rs` の private `insert_segment` への検査/挿入集約（製品コードの内部整理、公開API/挙動/BC既定/離脱契約不変、fixture追加なし）。l2 20/20、lib 232/0/2、workspace lib 232/0/2 + wstp 36/0/0、gateway_relay 7/0 (33.26s)、clippy --lib clean（adapter の type_complexity 2件を alias で解消、wstp-experimental の既存2警告は不変。fuzz_smoke E0433 は範囲外）、workspace fmt clean、musl 未再ビルド（未測定）。docs/V0_2_0_U4_INTERNAL_L2.md §14.7/§15。第9: review 8135928578 対応分。`L2ResourceSnapshot`/`resource_snapshot`/`queued_payload_upper_bound` の読み取り専用API＋通常小構成fixture 1件（l2 21/21、lib 233/0/2、モデル/会計値でRSSではない、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §16）。第12: review 8138638728 対応分。`with_port_delivery()`/`with_port_delivery_and_broadcast()` のポート単位配送（リンクingressは登録端末のみ受信、送信元のみFDB学習、宛先送信でlast_seen更新なし、live一致時DeliveredLearned/不在・stale・期限後はDeliveredStaticかつ非学習、ポートあたり1フレームのFIFO、INBOX_CAP、折返し/未知/グループ/BC、unregisterでFIFO/terminal/FDB同時解放、queued_frames/bytesに両経路を算入、端末1GiB+ポート1GiB+併用2GiBのbounded API追加）を正常系5 fixture（l2 32/32、対象既存2件 1/1、clippy -D warnings/fmt clean、musl未再ビルド、全lib/workspace/負荷/実配線はreview指示により未実施、docs/V0_2_0_U4_INTERNAL_L2.md §19、上流はLinux bridge/VXLAN/VDEの設計参照のみでコード転用・新依存なし）。実VXLAN/VTEP/実NIC/実配線/負荷は未測定・未実装）。 第12訂正 (review 8139196744): `with_port_delivery()`/`with_port_delivery_and_broadcast()` のARP相当往復/再学習/期限後 `DroppedUnlearned`/再学習、ブロードキャスト学習条件（port+BCのみ）、共有64MiB/セグメントバジェット（`total_queued_payload_upper_bound` 1 GiB）、VXLANコーデック＋port-deliveryの1VNI/1VTEP/1ポート往復とVNI分離（2 VNI/2セグメント、60秒後片系期限と他系継続）をtest-only fixture 3件（l2 35/35、lib 247/0/2、clippy/fmt clean、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §20）で確認。実VXLAN/VTEP/実NIC/実配線/負荷は未測定・未実装。 第13: review 8139915064 対応分。`src/vxlan_link.rs` の非test製品側 VNI→segment→2ポートlink 境界（明示spec、input/output境界分離、既存VXLANコーデック/port-delivery再利用、読み取り専用 `peek_port` 追加、detach/remove、EgressBusy/Invariant、未配線）を実装し、2 VNI/ARP往復/双方向データ/VNI分離/期限・再warm/通常離脱・再登録/link除去の fixture 1件（l2 36/36、lib 248/0/2、workspace lib 284/0/2、clippy/fmt clean、build OK、musl未再ビルド、docs/V0_2_0_U4_INTERNAL_L2.md §21）。実VXLAN/VTEP/実NIC/実配線/負荷は未測定・未実装。

### U3 最新スナップショット (2026-12-29, unit31/unit32 / reviews 8171115602, 8171712526)

- unit31: `InternalFlowResolver`（`src/tcp_bridge.rs`、cfg `wstp`）— 既存 `Arc<TcpRouterBridge>` と事前宣言した内部IPv4/portのみを保持し、`resolve` で既存 `connect_internal` により毎回新しい `Flow` を1本生成、`InternalFlow` 薄いadapter（id/epochの非機密Debug）で `BoxedStream` 化し、既存 `connect_egress_with_internal → relay_bidirectional` の実呼出順に載せる。非許可宛先は Err で fail closed（外部フォールバックなし）、キャッシュ/再利用なし。新規ソケット/中継ループ/コピーキュー/TCP stack/新規ポリシー/認証/権限/既定値/ACL/認証方式の変更なし。実 `serve` の `internal_resolver` は `None` のまま。
- unit32: 信頼済み内部生成境界に、接続ごとの承認済み `EgressPolicy`（`ResolverContext.policy`）と明示的な `SessionBinding`（WSTP CONNECT sid、principal、authz generation、IPAM reservation id/generation、spawn時のowner/IP）を渡すよう `ResolverContext` を拡張。`InternalFlowResolver::resolve` は (1) 宛先が事前宣言のIPv4/port、(2) bindingのreservation id/generation/owner/IPが `TcpRouterBridge` のspawn時不変 `ReservationBinding` と一致、(3) bindingのWSTP sid/principal/authz generationがcontextの接続時値と一致、(4) 既存 `EgressPolicy::is_allowed(target)` を再利用、をすべて満たす場合のみ `connect_internal` する。WSTP sid=CONNECTとIPAM id/generationは混同せず、共有bridgeの2接続はそれぞれのbindingで照合。`Reservation`の公開可変username/ipではなくspawn時スナップショットを使う。`serve` は `internal_resolver=None` のまま、contextには `SessionBinding::unbound()`（fail-closed）を渡す。ACL回帰テストのcontextも新規フィールドに更新（resolverなしのためunbound）。
- 実測（本branch、debug、toolchain 1.100.1）: unit31 3/3（許可先に2接続、別flow ID/同一epoch、payload byte一致、片側EOF後のclient側EOF=0と他方継続、両relay join、A/Bの登録/IPAM正常回収）、unit32 3/3（policy deny、owner/reservation/WSTP sid/authz generation mismatch、非事前宣言宛てをすべてconnect前に拒否し、`observed` が0件）、`cargo test --lib` 290/0/2（既存288 + unit31/unit32の2）、`acl_deny_over_allow` 2/2、`cargo clippy --all-targets -- -D warnings` exit 0、fmt clean、`--no-default-features` check/test compile exit 0（wstp限定fixtureはcfgで除去され警告なし）。unit30の同一試験は再実行しない（lib全体に含まれる）。
- 未実施/未測定: 実WSTP inner-TLS/relay配線、serveのresolver配線（Noneのまま）、実SSTP/PPP/認証/ACL/実ネットワーク/TUN/VTEP/負荷/異常系/fuzz/musl再ビルド。fixtureのprincipal/session/authzはテスト専用で実WSTP認証合格ではない。Flowの寿命はbridge依存（flow自身がreservationを所有しない）。実serverの向き（client/upstream）とidentity mapping/認可は未達。
- 証跡: `docs/results/R42/UNIT31_INTERNAL_RESOLVER_EVIDENCE.md`（unit31）と `docs/results/R42/UNIT32_INTERNAL_RESOLVER_BINDING_EVIDENCE.md`（unit32）。コード commit `1ff65e1`、doc commit は実施後。push/HEAD==origin/worktree cleanは実施後に確認。
|- unit36 (review 8183061204): `InternalSocks5EntryOwner` を `JoinSet` + 固定タスク予算 `max_flows+1`（handshake/拒否用の1枠）に変更し、spawn 時に完了 task を reap。統計は `spawned`/`completed`/`tracked_tasks` と shutdown の `tracked_at_shutdown`/`exited`/`panicked`/`timed_out_aborted`（`all_clean` は `exited==spawned` 必須）。admission permit はタスク全体（handshake+relay）で保持し、cap超過は 0x05 のまま（第3ハンドシェイクは予算内、4本目は `AtLimit` で spawn 拒否）。`with_max_flows` を廃止し `new_limited`（cap は構築時固定、clone間で不変）。shutdown は join/abort（5s 期限、残り abort+drain、未joinなら release しない）→close→bridge shutdown。close を先にすると in-flight タスクが closed を見て clean Ok になり I/O error/リークを隠すため、join 後に close する順序に訂正。Ok(Ok)/Ok(Err) を completed_ok/io_errors で別計し、`all_clean`（exited==spawned の資源回収）と `all_ok`（I/O error/panic なしの通信成功）を分離。config に `[local_entry]`（既定無効、bind 127.0.0.1+1024..=65535、principal ASCII 1..=64、max_flows 1..=1024、allow は VPN subnet 内の明示 IPv4:port、server_ip/network/broadcast/egress.deny を除外、enabled は principal/allow 必須）を追加し check-config の静的検証に組み込み（ソケットを開かない）。実listener/配線/実認可は未実装。LocalBinding 発行の設計（(a)既存予約+entry固有gate、(b)専用issuer+capability token）を `docs/u3/U36_LOCAL_ENTRY_OWNER_CONFIG_AND_ISSUANCE.md` に整理。コード commit `15d039e`、doc/tracker commit `2ca7bc7`（doc/tracker）と `c138835`（tracker 追記/訂正）、最終 HEAD `d894528`。実測: unit36 2件×3回 PASS、unit35 PASS、sstp lib 304/0/2（unit37 3件を含む）、socks5_relay 4/4、gateway_relay 7/7、clippy(--lib --no-deps -D warnings)/fmt/workspace check/no-default check exit 0、check-config 実測で有効設定OK・external allow/ワイルドカードbind拒否・sectionなしOK。実OCI/実listener/配線/実SSTP/PPP/外部/TUN/VTEP/負荷/異常/fuzz/musl再ビルドは未実施。unit37 (review 8188701918 対応): `InternalSocks5MultiEntryOwner`（1 owner/reservation/principal/binding/1 共有 cap、固定 IPv4 宛先リスト）で、①2宛先並行2フロー＋片方終了後の継続＋正常回収、②2宛先シーケンシャル、③1宛先で2並行＋3本目 0x05 拒否＋再利用/非干渉、を fixture 確認（3/3、lib 304/0/2、socks5_relay 4/4、gateway_relay 7/7、clippy/fmt clean）。単一宛先 API と既存認可/内部経路は保全、外部ルート/DNS/NAT/GW fallback/新規認証/実listener/実OCI/SSTP/PPP/負荷/異常/fuzz は未実施。shutdown 順序訂正と unit36 の注入 I/O error/ドロップ中 handshake の io_error 1 件計上もこの範囲。
|- unit35 (review 8177398788): registry-derived `ReservationIdentity` (session_id/generation/owner/ip/alive Arc) built once in `SessionRegistry::reserve` and stored in the live map; `Reservation` public mutable fields removed, read-only accessors + `identity()`; `TcpRouterBridge` spawns its `ReservationBinding` from the reservation identity, `LocalBinding` from the bridge binding + principal (foreign principal rejected), and only the dedicated local resolver is used (`Ok(None)`/Err stop, no external fallback). Fixture: cap 2, 2 concurrent CONNECTs, third 0x05 with no flow, active/peak 2, c1 close → active 1 → slot reuse c4 success → active 2/peak 2, c2/c4 close → 0, owner shutdown clean/`exited==tasks`/`panicked=0`/`timed_out=0`, A/B `router.entry` and IPAM release, B echo 3 tasks `NormalExited`; separate one-direction EOF → post-EOF reply → read EOF once, `got == payload+reply`, clean shutdown, A/B reclaim, B echo 1 task `NormalExited` (memory fixture, not generalized to real connectors). lib 297/0/2, wstp 39/0/0, front 4/4, workspace check, sstp clippy/fmt/no-default OK; wstp clippy pre-existing 2 dead_code not fixed. Real listener/OCI/SSTP/PPP/ACL/network/TUN/VTEP/load/abnormal/fuzz NOT RUN; serve `internal_resolver=None`; reservation from the PPP true gate, not a real local authorization.
|- pre-release API record (0d5facd): `Reservation`'s public mutable `username`/`ip`/`generation` were replaced by `ReservationIdentity` (session_id/generation/owner/ip/alive Arc) captured in `SessionRegistry::reserve`, stored in the live map, and exposed via read-only `Reservation::username()/ip()/generation()/identity()` plus `SessionRegistry::live_identity(id)`; `SessionGate::tied_to_reservation` uses the identity's alive flag/sid/generation. `sstp-usernet` is a private, unpublished crate with no stable API promise (`docs/V0_2_0_U1_IP_REUSE_LIFECYCLE.md` §1); in-tree callers updated (`src/serve.rs`, `src/session.rs`, `src/tcp_bridge.rs`, unit tests), `wstp/src/relay.rs` only captures the fields in comments, `client/` unaffected, no external users. No PPP/SSTP/WSTP behavior change; the reservation still comes from the PPP-ready gate (not a real local authorization).
|- U3 SOCKS5方向メモ（次期独立作業の前提、調査のみで実装しない）: OCI内アプリ→SOCKS5入口→共通仮想IPv4ルーター→SSTP/WSTP/IP端末およびL2/VXLAN側IP端末、の方向。SOCKS5はTCP/UDPの出入口でL2フレーム直接入力ではない（CONNECTはTCP、UDP ASSOCIATEはUDP）。既定無効・明示設定・コンテナ内localhost想定。既存認可・非特権・仮想IP所有の扱い、same pod/network namespaceの意味、CONNECTとUDP ASSOCIATEの違いを短く明記する。`wstp/src/socks5.rs` の既存loopback front/connect/UDP関連処理と共有Router/TcpRouterBridgeの接続境界を参照し、次は通常内部呼出境界としての入口部品を実装できるよう既存プロトコルparser等の再利用候補を特定する（調査のみでU3完了ではない）。待受有効化・新規socket・権限/アクセス範囲変更は今回しない。

### U3 LOC-01〜09 追跡（unit33 / review 8172298798）

- 追加仕様: `docs/OCI_LOCAL_SOCKS5.md`（pin 87590c3c7ee01b6759df81a6ddb8093be25b9866 の docs/V0_2_0_OCI_LOCAL_SOCKS5.md をバイト一致で取り込み、sha256 a8db4467739e2822f3b7e5d96d4e00b4ff0ebec769eba185891f28b4cbc6da0b／59行。原文・pin・旧実績は変更せず、2026-12-29 に docs/ 直下の正本へ移動し親仕様から相互参照。LOC-01〜09 は実測前 NOT RUN（unit33/34 はメモリ内の通常 post-auth CONNECT 部品＋複数フロー/owner 停止まで。待受・実OCI・実経路は未実施）。LOC-07 の「front 回帰未実施」は実測 3/3（現 4/4）と区別して訂正。
- LOC-01 既定無効・明示有効・非特権・loopback限定: **設定/静的検証のみ実装**（unit36, review 8183061204, commit 15d039e）。`[local_entry]` は既定無効、bind 127.0.0.1 + 1024..=65535（0/0.0.0.0 拒否）、principal ASCII 1..=64、max_flows 1..=1024、allow は VPN subnet 内の明示 IPv4:port（server_ip/network/broadcast/egress.deny 除外、enabled は principal/allow 必須）。check-config は静的検証のみでソケットを開かない。実測: 有効設定 OK、external allow と wildcard/privileged/ephemeral bind 拒否、section なし OK（自己署名テスト証明書＋ダミーusersのfixture）。**待受/配線/実OCI/実認可は NOT RUN**（入口部品は listen しない）。
- LOC-02 ローカル SOCKS5 → SSTP/PPP: **NOT RUN**（実SSTP/PPP配線なし。fixtureは内部TCP往復のみ）。
- LOC-03 ローカル SOCKS5 → WSTP/TUN: **NOT RUN**。
- LOC-04 ローカル SOCKS5 → 固定VXLAN対向先のIP端末: **NOT RUN**。
- LOC-05 同一入口の複数CONNECT: **メモリfixture実装/確認**（review 8188701918 対応。`InternalSocks5MultiEntryOwner` で1予約/1 principal/1 binding/1共有上限に2宛先を束ね、並行2フロー・個別終了後の継続・3本目 0x05 拒否・正常回収を確認。単一宛先 API は保全。review 8195258326 では固定リスト全体の重複を `HashSet` で検出（隣接限定の `windows(2)` を置換、commit 47b0939）し、非隣接duplicate（位置0/2）の拒否を `unit38_multi_duplicate_anywhere_rejected` で確認。有効リストの順序/判定契約は不変。実listener/配線/実OCI/SSTP/PPP/外部ルート/負荷/異常/fuzzは未実施）。 unit40 (a0e0328) は1 reservation/1 registration/1 sid/client IP で TCP stack と UDP dispatcher を共有し、TCP/UDP 双方が同じ IP、片方の通常終了後に他方が動くこと、owner shutdown で一度だけ回収することをメモリfixtureで確認（socks5 複数CONNECT とは別境界）。 unit41 (review 8208591734) は SOCKS5 CONNECT を共通ownerへ接続する最小アダプタ/ownerを実装し、TCP CONNECT/UDP 関連付け/個別終了/owner shutdown をメモリfixtureで確認（socks5 複数CONNECT とは別経路）。
- LOC-06 UDP ASSOCIATE: **メモリ内最小コンポーネント/複数関連付け実装・確認**（unit38 commit 47b0939 / report 8199672905、unit39 review 8200729260）。`InternalUdpAssociation` は固定宛先UDPのメモリコンポーネント（app/endpointチャネル、pump、有限会計、shutdownでendpoint/reservationを異常pump終了時も解放）。登録前検証（gate/reservation/binding対応、VPNサブネット内の宛先、policy許可、非ゼロポート、失敗時に部分endpointを作らない）、round trip/release/independence、非隣接duplicate拒否、policy deny/binding不一致/外部宛先拒否（endpoint未作成）。`udp_internal` を wstp feature で export。unit39 では `InternalUdpOwner`（`udp_owner.rs`）が1 reservation/1 registration/IPAMに複数の固定許可宛先・個別local port関連付けを持ち、inbox dispatcherがlocal portでdemux、個別shutdownはその関連付けのみ削除、owner shutdownでのみ共有endpoint/IPAMを解放。2関連付け（B:12345/12346、local 40000/40001）の往復/独立/個別終了/owner shutdownを実測（送信/応答/ドロップ3/3/0）。実UDP listener/SOCKS5 UDP ASSOCIATE socket/OS UDP/実端末/VXLAN/外部OS UDP/NAT/GW/DNS fallback/実経路は NOT RUN のまま。CONNECTの0x07従来挙動は維持。 unit40 では同一 owner の UDP が TCP と共有され、UDP owner shutdown の release_order/all_clean を追加、unit39 の owner shutdown にも order/all_clean の assert。実UDP listener/SOCKS5 UDP ASSOCIATE socket/OS UDP は NOT RUN のまま。 unit41 では同一 common owner の UDP 関連付けが TCP CONNECT と同一仮想IPで動作し、個別終了/owner shutdown を確認（SOCKS5 UDP ASSOCIATE は未実装/0x07）。 unit42 (28d77c7, review 8211424417) は common owner の UDP ASSOCIATE を実装し、control TCP EOF でその per-destination 関連付けのみ回収、TCP 並存/2nd control/owner shutdown の once-only 解放をメモリfixtureで確認（実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket は NOT RUN のまま） unit43 (e7175f2, review 8215012317) は UDP reply を RFC 1928 §7 の 10 バイト（REP/BND なし）に訂正し、非許可 datagram を応答せず破棄、direct attach_udp の close 後に拒否する契約を追加（fixed literal RED→GREEN と close 後の attach/spawn 拒否/既存 assoc 継続/shutdown 1 回回収の fixture）。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket は NOT RUN のまま。
- LOC-07 既存アクセス制御と方向の独立性: **一部**（既存 `EgressPolicy`/`SessionBinding` を再利用し、未許可/未割当/binding不一致は0x02でfail closed＝fixtureで確認。仮想GW公開・外部迂回なしの全体確認と既存front回帰は別途/未実施）。
- LOC-08 正常停止と資源回収: **一部〜fixture**（join/abort→close→bridge の順で、in-flight の実終了（Ok/Err）を先に観測してから登録/IPAM を解放。unit37 の2宛先/共有上限/3本目拒否fixtureで通常終了→bridge shutdown→登録/IPAM 解放を確認。unit39 では UDP owner の個別関連付け shutdown（assoc1のみ削除、assoc2と共有A registration/IPAM継続）と owner shutdown（A endpoint/IPAM解放、B生存、dispatcher正常終了、totals 3/3/0）をメモリfixtureで確認。unit40 の owner shutdown（release_order/all_clean、A endpoint/IPAM 解放、B 生存）と unit39 の order/all_clean を確認。入口全体の実listener停止時回収は待受がないため未試験のまま）。 unit41 の adapter shutdown はタスク正常終了後の owner 順序/all_clean/all_ok と A endpoint/IPAM 解放を確認（実listener停止時回収は NOT RUN のまま）。 unit42 は UDP ASSOCIATE control の EOF でその関連付けのみ解放し、2nd control/TCP 並存/owner shutdown の once-only 回収と A 解放・B 維持をメモリfixtureで確認（実listener停止時回収は NOT RUN のまま） unit43 (e7175f2, review 8215012317) は close() 後の新規 attach_udp/spawn を拒否し、既存 assoc は close 後も継続、shutdown で 1 回だけ回収（before/removed=1、A 解放/B 維持、all_clean/all_ok）を fixture で確認。実listener停止時回収は NOT RUN のまま。
- LOC-09 OCI内実行: **NOT RUN**（実OCI/同一netns/port非公開/非特権実行の確認なし）。
- 制約: 新規待受/ソケット/権限/ホスト設定/sysctl/FW/認証/暗号/ACL/既定値の変更なし。既存client frontの回帰を維持。PR #1/merge/tag/release/public化に非接触。実測前の NOT RUN を PASS として扱わない。
- 証跡/コミット: 仕様 import/追跡行 `59de2bd`、コード `0bd8e83`、証跡 `93161ad`。push/HEAD==origin/worktree clean は実施後に確認。

### R42 unit37 follow-up / unit38 (review 8195258326)

- 対象: review 8195258326（report 8195209101 の CONTINUE）。unit38 は 47b0939 で実装済み・報告済み（8199672905）のため再実装せず、unit37 の小修正と文書/トラッカー更新を対象。
- unit37 重複判定: 150bac8 の `allowed.windows(2)`（隣接のみ）を 47b0939 で `HashSet` による全リスト検出へ置換。`unit38_multi_duplicate_anywhere_rejected` が非隣接duplicate（位置0/2）を拒否し、一意リストの順序保持と有効リストの受理を確認。既存順序/判定契約は維持。
- U36文書訂正: admission permit は事前greeting/request中は保持せず、destination/principal検証後にinternal connect+relayを通して保持（全終了経路でdrop）。shutdown は `shutdown(self)` で exclusive、join/abort/drain（5s normal + 別5s abort drain、drain期限切れはErrでbridge/reservation未解放）→closed→bridge の順。TaskTracker は `exited = completed_ok + io_errors + panicked + timed_out_aborted`、`all_clean` は資源回収（I/O errorはexitedだがall_okはfalse）、`all_ok` は `all_clean && io_errors == 0`。単一entryのclone/直接serveはownerのJoinSet/task予算/shutdown権限を迂回するため実listenerに直接渡さない契約を明記（fixtureのみ）。
- 実local_entry発行(a): `LocalBinding`/`ReservationBinding` は reservation-only（id/generation/owner/ip）で、WSTP session/authz/entry scope を持たない。`local_binding(principal)` は principal==reservation owner のみで、既存のroot of trustは entry scope を表現しない。したがって(a)は新たなentry-scoped issuance boundaryが前提、(b)専用issuer+単発capability tokenがスコープを明示する設計。無条件loopback認可は作らない。`enabled` は check-config 静的検証のみで機能しない（NOT RUN）ことを明記。
- 実測（review 8195258326）: `cargo test --locked -p sstp-usernet --lib unit3` 16/16 PASS ×3（unit35-38、293 filtered、8.62s/run）。`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0。`rustfmt --edition 2021 --check src/socks5_internal.rs src/tcp_bridge.rs` exit 0。`cargo test --locked -p wstp-experimental --test socks5_relay` 4/4、`--test gateway_relay` 7/7。`cargo check --locked --workspace --all-targets` exit 0（既存 unused_mut 警告のみ、本変更外）。レビュー指示どおり全テスト反復/fuzz_smoke/異常系/過大反復は未実施。新規依存/ソケット/権限/ホスト設定/sysctl/FW/認証/暗号/ACL/既定値の変更なし。実listener/実OCI/実SSTP/PPP/実UDP ASSOCIATE/実端末/VXLAN/外部/TUN/負荷/実サービスは未実施。PR #1/merge/tag/release/public化に非接触。

### R42 unit39 (review 8200729260)

- 対象: review 8200729260（report 8200705320 の CONTINUE）。unit38 の部分受理を受け、1 owner/1 reservation/1 registration に複数UDP関連付けを持つメモリ内最小componentを実装。
- 実装: `src/udp_owner.rs` の `InternalUdpOwner`（`#[cfg(feature = "wstp")]`、`lib.rs` で export）。1 reservation/1 registration/IPAM、固定の重複なしIPv4許可リスト（VPNサブネット内、client/server除外、非ゼロport、policy許可）、max 1..=64。`attach(destination, local_port)` は許可リスト内・local port非ゼロ/未使用・上限内のみ受理し、64枠のreply queueを持つ。inbox dispatcherが `dst_port` でdemuxし、その関連付けの許可SocketAddrからの応答かつUDPチェックサム有効のみ配送。`send` は `MAX_UDP_PAYLOAD=1400-28=1372` をbuilder/queue前に拒否し、既存 `build_udp_packet` と `Router::route_ipv4`（client sid）で内部転送、Dropped/Gateway/VXLAN/Externalはfallbackなしでdropped計上。個別 `shutdown` はその関連付けだけ削除（`removed`/`owner_closed`/counts）、共有registration/IPAMと他関連付けは維持。owner `shutdown` は全関連付け削除→registration drop（unregister/inbound close）→reservation drop（IPAM解放）→dispatcher join/abort（2s）の順で、resource lifecycleとsent/replied/droppedを別報告。`InternalUdpAssociation` の単独APIは維持し、`send` に同じ1372上限を適用。
- `src/tcp_bridge.rs`: `unit39_udp_owner_multi_association_release_and_owner_shutdown` 追加（TCP owner変更なし）。fixtureはA=owner client / B=echo peer（UDP 12345/12346）のメモリ内のみ。
- 実測: `cargo test --locked -p sstp-usernet --lib unit39` ×3 1/1 PASS、`--lib unit3` 17/17 PASS（unit35-39、293 filtered、8.62s）、`cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` exit 0、`rustfmt --edition 2021 --check`（変更4ファイル）exit 0、`cargo check --locked -p sstp-usernet --lib --no-default-features` exit 0、`cargo check --locked --workspace --all-targets` exit 0（既存 unused_mut 警告のみ、本変更外）。2関連付けの往復/独立/個別終了/owner shutdown、dup local port/未許可宛先/上限到達の部分状態なし、1373バイトの送信前拒否、owner totals 3/3/0、dispatcher正常終了、A endpoint/IPAM解放・B生存を確認。新規targetedのみで、全unit3反復/fuzz_smoke/異常/負荷/kill再現/過去ログ再実行は指示どおり未実施。
- LOC-06: メモリ内最小コンポーネント（unit38）から、1 owner/1 registrationの複数関連付け（unit39、2関連付け実測）へ更新。実UDP listener/SOCKS5 UDP ASSOCIATE socket/OS UDP/実端末/VXLAN/外部OS UDP/NAT/GW/DNS fallback/実経路は NOT RUN のまま。CONNECTの0x07従来挙動は維持。
- LOC-08: 個別関連付け終了（assoc1→assoc2/共有IPAM継続）とowner shutdown（A endpoint/IPAM解放、B生存、dispatcher正常終了）をメモリfixtureで確認。入口全体の実listener停止時回収は待受がないため未試験（NOT RUNのまま）。
- U36報告の誤記訂正: 8200705320 の「I/O errorはall_okも偽にしない」は誤り。`all_ok = all_clean && io_errors == 0` なので、I/O errorはall_clean（資源回収）を偽にしない場合でもall_okを偽にする。U36文書は既にこの意味で正しく、誤記訂正のみで再commit/再試験はしない。
- 実local_entry発行(a)の既存scopeなし調査は保全（再実行しない）。新規の認可/token/実listenerは所有者判断まで作らない。
- 未達: 実listener/SOCKS5 UDP socket/OS UDP/実端末/VXLAN/TUN/外部/NAT/GW/DNS/負荷/異常/fuzz/musl再ビルド/実OCI/SSTP/PPP/実クラスタ/物理/独立性能。全unit3反復/fuzz_smoke/異常/負荷は未実施。新規依存/ソケット/権限/ホスト設定/sysctl/FW/認証/暗号/ACL/既定値の変更なし。PR #1/merge/tag/release/public化に非接触。

### R42 unit40 (review 8203208596)

- 対象: review 8203208596（report 8203181785 の CONTINUE）。unit39 の部分受理を受け、1 reservation/1 registration/1 sid/client IP で TCP stack と UDP dispatcher を共有する `InternalCommonOwner`（`src/common_owner.rs`）と unit40 fixture を実装。C の UDP owner shutdown 会計/順序（`UdpOwnerReleaseStep`/`all_clean`）も更新。
- 実装: 共通入力demuxはTCPをIP-onlyでTCP stackへ、UDPをfull PPP frameでUDP dispatcherへ（dispatcherは `ppp::split_ipv4` 前提）。これがunit40の最初のUDP echoを成立させた。UDP owner shutdown は association clear→gate close→registration drop（router entry 消失確認）→dispatcher join→reservation drop の順で `release_order`/`all_clean` を返し、通信カウントと資源回収を分離。unit39 の owner shutdown にも order/all_clean の assert を追加。既存の単独TCP/UDP APIは維持。
- 実測: `cargo test --lib unit39` 1/1、`--lib unit40` 1/1、`--lib` 309/0/2、clippy --all-targets -D warnings exit 0、release build exit 0。unit40 はA=owner client / B_tcp/B_udp=echo peers のメモリ内のみで、TCP echo、UDP echo（送信元 A_ip:40000）、個別UDP終了後のTCP継続、個別TCP終了後のUDP2継続、owner shutdown の一度だけ回収/順序/all_clean、A endpoint/IPAM 解放・B 生存を確認。実listener/OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/kill/fuzzは未実施（指示どおり）。
- LOC-05/06/08 に unit40 と C の実測を追記。LOC-05 は socks5 複数CONNECT との別境界、LOC-06 は共有UDP/order、LOC-08 は shutdown order/all_clean を明記。
- commit a0e0328（parent fb071dc）、push 済み、HEAD==origin、worktree clean。PR #1/merge/tag/release/public化に非接触。

### R42 unit41 (review 8208591734)

- 対象: review 8208591734（report 8208566080 の CONTINUE）。unit40 の部分受理を受け、既存SOCKS5 CONNECT処理（greeting/request parser、固定許可宛先、principal/binding、有限 admission、TaskTracker、relay）を `InternalCommonOwner` に接続する最小アダプタ/ownerを製品コードに実装。UDP ASSOCIATE は次の独立単位のまま（0x07 従来挙動）。新規 listener/ソケット/認証/ACL/issuer/外部fallback/既定値の変更なし。
- 実装: `src/socks5_internal.rs` に `InternalSocks5CommonOwner`（1 common owner = 1 reservation/1 registration/1 TCP stack/1 UDP dispatcher、TCP CONNECT と UDP 関連付けが同一仮想IP/sid）と `CommonSocks5Config`/`CommonEntryShutdownReport` を追加。`ServeContext` を resolver factory 化し、既存 `serve_allowed_list`（parser/relay/admission/TaskTracker）を bridge 経路と common-owner 経路で共有。`CommonOwnerResolver`（`src/common_owner.rs`）は接続ごとの binding/policy が owner の信頼値と一致し、宛先が固定 CONNECT 宛先と一致し、policy 許可のときだけ `owner.connect_tcp` を呼ぶ（二重登録/別IP/二重実装なし）。`udp_owner.rs` の宛先検証を `validate_allowed_destinations` に抽出し、UDP と TCP CONNECT の両方で同じ既存チェックを再利用。`InternalCommonOwner` は binding/policy/allowed/max_flows/effective_mtu を公開し、TCP stack MTU を `min(config.mtu, 1400)` にクランプ（router registration/UDP は固定1400の既存契約、1401..=1500 は実効1400、576..=1400 は設定値）。
- 試験: `unit41_socks5_connect_on_common_owner_with_udp_and_clean_shutdown`（TCP CONNECT #1 → UDP 関連付け → TCP 正常EOF 後も UDP 継続 → UDP 終了後に別 TCP CONNECT → 両タスク正常終了後 owner shutdown のタスク/順序/all_clean/all_ok、A endpoint/IPAM 解放、B 生存）と `unit41_common_socks5_mtu_effective_cap_1400`（576/1200/1400/1401/1500 で effective = min(mtu,1400)）。fixture はメモリ内の duplex/passive TCP/UDP echo のみで、実listener/実OCI/SSTP/PPP/実UDP ASSOCIATE socket/外部/TUN/VXLAN/負荷/異常/kill/fuzz は未実施。
- 実測: `cargo test --lib unit41` 2/2、`--lib` 311/0/2（既存309 + 新2）、clippy --all-targets -D warnings exit 0、fmt --check exit 0、release build exit 0。
- LOC-05/06/08 に unit41 を追記。entry-scoped root-of-trust 不足（local binding は reservation-only で entry scope/WSTP authz を持たない）は維持し、fixture の予約を実利用認証済みとは扱わない。UDP ASSOCIATE の正式 SOCKS5 UDP 成功としては扱わない。
- commit 865769d（parent 1cdcf24）、push 済み、HEAD==origin、worktree clean（実施後に確認）。PR #1/merge/tag/release/public化に非接触。

### R42 unit42 (review 8211424417)

- 対象: review 8211424417（report 8211403836 の CONTINUE）。unit41 の部分受理確認と、common owner の既存 UDP 関連付けを SOCKS5 UDP ASSOCIATE の通常プロトコル境界へ接続する unit42。メモリ内の trusted fixture のみ。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/fuzz は未実施。
- 実装: `src/socks5_internal.rs` に `UdpAssociateTransportFactory`/`UdpAssociateTransport`/`UdpAssociateSupport`（呼び出し側が供給する信頼済み datagram transport。BND は試験用アドレスで実 socket/本番待受ではない）と `InternalSocks5CommonOwner::with_udp_associate`（タスク開始前のみ設定可）を追加。`serve_udp_associate` は CMD 0x03 のみ、IPv4 かつ `src_ip == binding.ip`/port != 0 を要求（不一致 0x07）、control 寿命で admission permit を保持し、注入 transport の BND を返す。`UdpAssociateRelay` は control TCP EOF でその control の per-destination `InternalUdpOwnerHandle` のみ shutdown（共有 owner/registration/IPAM と他 control/TCP は維持）。datagram は RFC 1928 §7 の 10 バイトヘッダーと DATA を分離し、FRAG != 0/非IPv4/port 0/1372 超を破棄、宛先は owner の UDP 許可リスト＋既存 `EgressPolicy`＋client IP 除外を毎回再確認、宛先ごと 1 関連付け/40100+ の有限 local port 割当。TCP CONNECT と UDP ASSOCIATE は同じ owner/IP/sid/admission/task 予算（`max_flows+1`）を共有。未設定/standalone は 0x07 維持。新規 OS socket/待受/認証/issuer/ACL/fallback/既定値変更なし。
- 試験: `unit42_udp_associate_control_and_data_on_common_owner`（A=owner/B_tcp/B_udp echo peers）。control #1 → BND `a_ip:40000` → :12345/:12346 へ `assoc-1`/`assoc-2` の往復（REP 0/BND=宛先/payload 一致、関連付け 1→2）→ TCP CONNECT #1 並存・双方向一致 → control #1 EOF で 2 関連付けのみ解放（0）・TCP 継続 → control #2 で :12345 `assoc-3` → control #2 EOF で 1 解放・TCP 継続 → TCP #1 close 後 3 タスク正常終了を確認して owner shutdown（all_clean/all_ok、spawned/completed_ok=3、io_errors/panicked/timed_out_aborted=0、shutdown 時 UDP 0/removed 0、A entry/IPAM 解放、B 登録/peer 維持）。UDP reply ヘッダーは RFC 1928 §7 の 10 バイト（RSV 2/FRAG 1/ATYP 1 + ADDR 4 + PORT 2、REP/BND なし）。unit42 の 3 バイト prefix/offset は unit43 で固定 literal 期待値により訂正、debug 出力を削除、clippy の `io::Error::other`/`HashMap::entry` 指摘を修正。
- 実測: `cargo test --locked --lib unit4` 4/4（unit40、unit41 ×2、unit42）、`--lib` 312/0/2（311 + unit42）、clippy --all-targets -D warnings exit 0、fmt --check exit 0、`cargo check --locked --workspace --all-targets` exit 0、release build exit 0。unit41 部分受理: HEAD `1dc2d06...`==origin、`865769d` は 6 ファイル/parent `1cdcf24`、unit41 2/2、MTU 576/1200/1400/1401/1500 で effective=min(config,1400)、TCP 1400 以下/UDP・registration MRU 1400 固定の契約を維持。
- LOC-06/08 に unit42 を追記（下記）。実 listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。認証 scope 未解決で no-auth fixture を本番認証根拠にしない。
- commit `28d77c787f331cf26d4d7c632884e9f8f05d142e`（parent `1dc2d069dbd8c6cb55aeeebca43fca5e848b5a86`）、push 済み、HEAD==origin、worktree clean（実施後に確認）。PR #1/merge/tag/release/public化に非接触。証跡 `docs/results/R42/UNIT42_UDP_ASSOCIATE_EVIDENCE.md`。

### R42 unit43 (review 8215012317)

- 対象: review 8215012317（report 8214984432 の CONTINUE）。unit42 の部分受理を受け、UDP wire を RFC 1928 §7 の独立 literal 期待値で RED→GREEN、非許可 datagram の UDP 応答送出を廃止（破棄）、direct attach_udp の close 契約を spawn と同一に修正。メモリ内 trusted fixture のみ。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/fuzz は未実施（host release build は実施、musl 再ビルドは未実施）。
- 実装: `src/socks5_internal.rs` の `udp_reply_frame` を 4 バイト prefix（RSV 2=0/FRAG 1=0/ATYP 1=1）+ IPv4 4 + PORT 2 + DATA の 10 バイトヘッダーに修正（3 バイト prefix を削除）。`udp_error_reply` と拒否時の応答送出を削除し、§7 に従い非許可転送は UDP 応答を送らず破棄（fail closed。TCP ASSOCIATE の応答は別）。`parse_udp_reply`（`src/tcp_bridge.rs` のテストヘルパー）を 4 バイト prefix/offset 10/10 バイト以降 DATA に修正し REP を返さない。`InternalSocks5CommonOwner::attach_udp` は `shared.closed` を確認して拒否（`spawn` と同一 admission 契約。`close` は既存 assoc に影響せず、`shutdown` で 1 回だけ回収）。固定 literal テスト `udp_wire_tests::udp_reply_frame_matches_rfc1928_section7`（192.0.2.20:5353/"hello"）と `unit43_attach_udp_after_close_is_refused`（close 前 attach/echo → close 後の attach/spawn 拒否 → 既存 assoc 継続 → shutdown で before/removed=1、A 解放、B 維持、all_clean/all_ok）を追加。UDP ASSOCIATE の 5 秒同期 `recv_reply` 待ちと 1 flow 1 datagram の制約は次 unit の通常機能課題として明記（wire 修正を先行）。
- 実測: RED は `left: [0,0,1,192,0,2,20,20,233,104,101,108,108,111]` / `right: [0,0,0,1,192,0,2,20,20,233,104,101,108,108,111]`（9 vs 10 バイト）。GREEN 後: `cargo test --locked --lib unit4` 4/4 PASS、`--lib` 314 passed/0 failed/2 ignored ×3 連続（約17.1 s/run、unit43/wire とも各回 PASS）、`cargo clippy --locked --all-targets -- -D warnings` exit 0、`rustfmt --edition 2021 --check`（変更2ファイル）exit 0、`cargo check --locked --workspace --all-targets` exit 0、`cargo build --locked --release` exit 0。
- LOC-06/08: LOC-06 に unit43 の wire 修正/拒否時破棄/次 unit の同期待ち制約を、LOC-08 に close 後の新規 attach 拒否と既存 assoc の shutdown 1 回回収を追記。実 listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。認証 scope 未解決で no-auth fixture を本番認証根拠にしない。
- commit `e7175f2263c4911e2227e297d879f4dfcc4512c2`（parent `c4b6a671d3a9ef0c3a8255ac7878625377391b6c`）、push 済み、HEAD==origin、worktree clean（実施後に確認）。PR #1/merge/tag/release/public化に非接触。証跡 `docs/results/R42/UNIT43_UDP_WIRE_AND_CLOSE_EVIDENCE.md`。

### R42 unit44 (review 8217070654)

- 対象: review 8217070654（report 8217051382 の CONTINUE）。unit43 の部分受理を受け、UDP ASSOCIATE の 1:1/5 秒待ち設計を、宛先ごとの受信タスク + 共有の有限イベントチャネル（64）へ変更。送信は応答を待たず、1 方向 flow・複数 datagram・複数応答（burst）・制御 EOF の回収を実装。unit43 の close 後 attach を許可済み 12345 + 別 local port 40001 に修正（拒否理由が close であることを明確化）。
- 実装: `src/udp_owner.rs` に `InternalUdpOwnerSender`/`InternalUdpOwnerReceiver` と `insert_udp_association`（単一 handle と split 形が同じ挿入結果から構築）、`max_associations()`。`src/common_owner.rs` に `attach_udp_split`/`max_udp_associations()`。`src/socks5_internal.rs` の `UdpAssociateRelay` を per-flow sender + 受信タスク + 共有イベントへ変更（cap 到達/port 枯渇は datagram 破棄で制御継続、EOF で各 association を 1 回だけ削除して owner shutdown に委譲、`UDP_ASSOCIATE_REPLY_TIMEOUT` 削除）。`src/tcp_bridge.rs` に `UdpPeerMode`（Echo/Silent/EchoBurst）と `spawn_udp_peer_mode`、unit44a/b/c と reply ヘルパーを追加。
- 試験: `unit44a`（silent flow 後も echo 応答、1 flow 3 datagram → 3 応答、burst 1 受領 → 2 応答、3 assoc + TCP 共存、EOF で 3 assoc 解放、owner shutdown all_clean/all_ok）、`unit44b`（one-way flow を持つ control の EOF で即解放 + TCP 継続、control2 が同じ宛先を再利用、3 タスク正常終了後に shutdown で A 解放/B 維持）、`unit44c`（max_associations=2 で 3 宛先は破棄され制御は生存、EOF/shutdown 清掃）。
- 実測: RED（`git checkout -- src/socks5_internal.rs` の旧 1:1 relay）で unit44a/b/c 3 件 FAIL（silent 後の echo 応答が 2 秒 deadline、44c は cap 前提が再現せず active 0）。GREEN で `cargo test --locked --lib unit44` 3/3、`unit4` 8/8、`--lib` 317/0/2、clippy --all-targets -D warnings exit 0、fmt --check exit 0、`cargo build --locked --release` exit 0（host gnu、musl ではない）。
- LOC-06/08: LOC-06 に unit44 の非同期 datagram relay（1:1/5 秒待ち撤去、複数 datagram/複数応答、cap 到達は破棄で制御継続）を、LOC-08 に制御 EOF ごとの association 1 回削除と owner shutdown の once-only 解放（assoc 0/removed 0、A endpoint/IPAM 解放、B 維持）を追記。実 listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。認証 scope 未解決で no-auth fixture を本番認証根拠にしない。
- commit `5893047`（parent `1431405043f5932ec32ff27bbd729a23b63f6c0b`）、docs 別 commit、push 済み、HEAD==origin、worktree clean（実施後に確認）。PR #1/merge/tag/release/public 化に非接触。無料モデルのみ。

### R42 unit45 (review 8222483979)

- 対象: review 8222483979（report 8222448950 の CONTINUE）。unit44 の部分受理を受け、UDP ASSOCIATE の通常終了で、有限キュー・複数関連付けでも終了通知の配送可否に依存せず全タスクを join し clean/normal を明示する。あわせて split sender の local port だけの所有権を association generation に結び、ポート再利用後に古い sender が新関連付けへ混ざらないことを確認する。
- 実装: `src/udp_owner.rs` に `UdpAssoc.generation` と `next_generation`、sender/receiver/handle の generation 保持、send/recv/shutdown/Drop の generation 一致検査（不一致は Err/None/削除せず）。`src/socks5_internal.rs` の `shutdown_flows` は event channel を先に閉じ、1 つの shared absolute deadline（2 秒）で全 flow を join、超過分は abort 後に完了を観測（1 秒）し、abort/panic/unobserved があれば clean にしない。通常 EOF で clean でない場合は `Err` を伝播。`event_park` と `with_event_cap` は `#[cfg(test)]` の fixture 専用（production 64 枠/通常 pump）。`src/tcp_bridge.rs` に unit45a/b/c（8 flow + 4 枠の未配送 reply + 正常 EOF、TCP sibling と 2 本目 control の再利用/owner 清掃、同一 local port 再利用後の旧 sender 拒否と B 通常通信、shutdown を無視する fake join の abort が clean でないこと）を追加。unit45c は `UdpFlow`/`shutdown_flows` を `pub(crate)` にした test seam を使う（production の公開 API/挙動は不変）。
- 実測: `cargo test --locked --lib unit45` 3 連続 3/3 PASS（2.36/2.34/2.37 s、a/b/c）、`unit45c` 単体 1/1（2.03 s）、`unit44` 3/3 PASS、`--lib` 320/0/2（約19.0 s）、`clippy --lib --tests -D warnings` exit 0、`rustfmt --check`（変更3ファイル）exit 0、`cargo build --locked --release` exit 0（host gnu、musl ではない）。RED/GREEN の旧実装再現は未実施（旧問題はコード差分とレビュー指摘に基づく）。
- LOC-06/08: LOC-06 に unit45 の generation による sender/receiver/handle の同一性検査とポート再利用時の旧 sender 拒否を、LOC-08 に event channel 閉鎖 + shared 2 秒 deadline + abort 完了観測 + clean でない場合の明示 Err（8 flow/4 枠の pending reply fixture、TCP sibling/2 本目 control/owner 清掃、shutdown を無視する fake join の abort が clean でないこと）を追記。実 listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。認証 scope 未解決で no-auth fixture を本番認証根拠にしない。
- commit `a562a51`（base）/ `18824dd`（abort fixture、parent `10baf90`）、docs/tracker 本 commit、push 済み、HEAD==origin、worktree clean（実施後に確認）。PR #1/merge/tag/release/public 化/権限変更に非接触。無料モデルのみ。

### U4 最新スナップショット (2026-12-29, unit29 / review 8170049012)

- unit29: `ServerHandle::l2_port` で実run境界から排他的な in-process port handle を渡し、`L2PortHandle::release` で detach + キュー回収。`L2Runtime::take_port` はレジストリから外し二重takeを拒否。ドライバの Detach は detach 前に対象portの ingress キューを drain（release の Detach がコマンドチャネル経由でデータフレームより先に poll され、直前の reply が落ちる問題を修正）。
- 実測（本branch、debug、toolchain 1.100.1）: 新 unit29 fixture 2件 PASS、統合 `tests/l2_port_handle.rs` 1/1 ×3、lib 287/0/2（既存285 + 新2）、clippy --all-targets -D warnings exit 0、fmt clean。U4 内部L2 第1〜第28単位（unit24 runtime adapter、unit28 明示MAC含む）+ 今回の範囲。
- 未実施/未測定: 実I/O配線・実NIC/TUN/VTEP/実NAT/負荷/実SSTP/PPP（内部L2はメモリ内のみ）。U2/U3/U5 の実統合未達は保持。release の queue 再利用/後続接続への流用なしは API 契約（handle consume + registry 除去）とfixtureで確認。
- unit29 doc corrections (review 8171115602): `tests/l2_port_handle.rs` のヘッダを訂正（loopback `TcpListener` は実run境界の SSTP listen socket のみで、L2データ面はメモリ内・外部I/Oなし）。`ReleaseGuard::drop`/`L2Runtime::drop` は best-effort で、コマンドキューが Full/Closed でも失敗/エラーを返さず、detach が送られない場合は port が driver exit/owner drop まで残り得る（明示 `release`/`close` が回収の awaited path）。unit28 の明示MAC登録（`[l2_lifecycle]` の `macs`、先頭 `register_port` + 残り `add_terminal`、自動推測なし）は変更なし・U4 doc §28 の記載を維持。docs 全 .md の相対リンク検査（ファイル/アンカー）で破損0、`AGENDA.md#101-ユーザーモードvxlan` の2件はアンカー依存を避けるため plain ファイルリンクに変更。

## R41〜R44 残課題 (2026-12-28 集約)

- R41 未達: R41.2 INVALID_TRIAL 再試験の残、R41.3-B 部分データのバイト完全性 (tracker旧記載のOPEN維持)。
- R42 未達: クライアント起点の正常EOF (Polling/WS両transportで実測NOT PASS; 所有者の終了設計採用判断待ち)、Yamux接続間干渉 (killで他接続がstall/reset、FAIL/BLOCKED、層未特定)、no-Yamux 64MiB WS relayのConnectionReset、EOF/graceful close伝播、GC残課題 (GC成功率70%、SendAfterClosing、CLOSE_INCOMPLETE_OR_ERROR、GC_TAIL_START、GC_UNRESOLVED 2件)。
- R43 (反復), R44 (SOCKS5受入): 仕様§5から参照されるが本branchの記録上まだ定義されていない。U相の進行に合わせて個別に定義・追跡する。
- 依存・ライセンス/SBOM: 326f6bf時点の機械的確認は保全済み (PR #2 report 8124242595)。最新DBでの全面監査PASS・正式GOとは別扱い。

### 2026-12-28 残作業の区分（a/b/c）の要約と本ラウンド実測（review 8136827052）

- 区分の詳細は `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md` §7（U0〜U5/R41〜R44 を (a) 既存安全処理内の未完実装、(b) 新規接続・権限・設計判断が前提の実統合、(c) 独立した通常回帰・リリース準備 に分類）。
- 結論: U1 の禁止宛先/旧応答破棄は (c)。U2 の route_ipv4→usernet 配線、U3 SOCKS5 入口、U4 実VXLAN 配線、U5 統合は (b)。R41.2/R41.3-B・no-Yamux 64MiB/EOF・GC/Soak/文書整合は (c)。R42 client-initiated clean EOF は設計+実装 (b)、Yamux 干渉は 調査(c)→修正(b)。
- 現承認範囲で新規に着手できる (a) 製品実装は特定できない。優先候補の着手条件は U2（(b)）: `router::route_ipv4` → `usernet::spawn` の stack-input/output 境界、受入は実TCP/UDP/Echoのデータ一致・通常終了・解放と既存 T06/T07/T13/T17 維持。実ソケット/新規接続と配線設計の判断が必要なため今回は着手しない。U4 モデルは新機能追加をせず実配線未完を維持。
- 本ラウンド実測（HEAD e54c5ed）: musl release 13,049,232 B / SHA-256 `37501c6d5b617baab114aaea5374410193ade69551234ed2922cf972f7d3e5e7`（`caf00d06…` は旧HEADのため流用しない）、static-pie、PT_INTERP 0 / DT_NEEDED 0、`--version`/`--help` 確認。既存 `usernet_integration::external_tcp_via_sstp` 1/1 PASS（0.24s）で stack-output 経路のデータ一致を確認（終了/解放は本fixtureに明示アサーションなし、icmp_echo_task の実Echo Reply 経路は未測定）。

### 2026-12-28 追加 (review 8137122373)

- 通常回帰: `tests/usernet_integration.rs::external_tcp_via_sstp` を拡張（テストのみ、製品コード変更なし）。既存のSSTP TCP echo経路で、(1) 外部接続1本の観測、(2) `CallDisconnect` 後の外部TCP EOFとechoタスク終了、(3) 仮想IPの解放とbobへの同一IP再割当、(4) `ServerHandle::shutdown` の完了（bob接続中）を個別アサート。3回連続PASS、`usernet_integration` 4/4 PASS、clippy/fmt clean。`setup`/`setup_ext` は `ServerHandle` を返すよう変更し、各テストは終了時に明示shutdown（fixture構成/設定/認証/ACLは不変）。
- 経路の明確化: これはスクリプトPPPクライアントの `CallDisconnect` 経路。R42の transport client-initiated clean EOF（client write shutdown先行の `ConnectionLost`/`CleanEof`）とは別経路で、R42の該当未達はNOT PASSのまま。no-Yamux 64MiB SHA不一致も未達のまま。U2/U3/U4/U5は完了としない。
- R43 (反復): 定義未確定。必要な定義/環境は、yamux分離層の原因特定（未特定）に先立つ管理下小規模対照fixtureと回帰、対象payload/接続数/pause/反復回数の範囲決定、大規模Soak環境。R43本体は未実行。
- R44 (SOCKS5受入): 定義未確定。必要な定義/環境は、受入範囲（既存のどのSOCKS5前段/relay経路を正式受入とするか、Charlie発信/応答・複数CONNECT・GW許可/拒否・external_access無効時分離のどこまでか）とharness/環境。R44本体は未実行。

## 完了済みフェーズ

| フェーズ | ブランチ | コミット | 状態 |
|---------|---------|---------|------|
| R40.2 | fix/r40-2-measured-retry | 11cf9ba | 完了 |
| R40.3 | fix/r40-3-writer-lifecycle-measured | 36f7aba | 完了 |
| R40.4 | fix/r40-4-close-cancellation-measured | 155d69f | 完了 |
| R40.5 | fix/r40-5-client-close-measured | fe78fe8 | 完了 |
| R40.6 | fix/r40-6-client-disconnect-measured | 9428cc1 | 完了 |
| R40.7 | fix/r40-7-ws-handshake-measured | 8b08f63 | 完了 |
| R40.8 | fix/r40-8-peer-close-measured | ab59f8d | 完了 |
| R40.9 | fix/r40-9-close-outcomes-measured | 082cc68 | 完了 |
| R40.10 | fix/r40-10-close-lifecycle-validation | (pending) | 完了 |

## 実行中の試験

なし (R40.10 soak完了)

## PASS / FAIL / BLOCKED / NOT RUN

- R40.9 PAUSE=0: PASS (50/50 transfer, 35/50 GC, BOTH 50/50)
- R40.9 PAUSE=20: PASS (12/12 transfer, 10/12 GC, BOTH 12/12)
- R40.9 1GiB: PASS
- R40.9 2GiB: PASS
- R40.9 PAUSE=660: PASS
- R40.9 Half-close: 10/10 PASS
- R40.9 EIO_FIRST: 1/1 PASS
- R40.9 Close omission: 10/10 PASS
- R40.9 Soak: 1000/1000 PASS
- R40.10 Soak: 1000/1000 PASS, BOTH 1000/1000, idle stable

## 未解決事項

1. GC成功率70% (35/50)。残り30%はWriterTerminated/TransportCancelled/Closed/PUMP_CLOSED。
2. SendAfterClosing 7件 (PAUSE=0), 1件 (PAUSE=20)。
3. GC_UNRESOLVED 2件 (PUMP_CLOSED)。
4. CLOSE_INCOMPLETE_OR_ERROR 7件 (PAUSE=0) + 1件 (PAUSE=20)。
5. GC_TAIL_START 4件 (Peer Close後の追加Close受信試行)。
6. Front Tokio task +1 (51 vs 2-3) — bounded retention, not leak.

## 対応するコミット

- R40.9: 082cc68f458703ebe288697eb326183561597bf6
- R40.10: (pending)

## 証跡ディレクトリ

- R40.9: docs/results/R40_9_GC/
- R40.10: docs/results/R40_10_GC/

## 次に実行すべき具体的作業

R41: 異常終了・再接続・リソース解放試験
- 転送途中の通信路切断
- Client/Serverプロセス停止
- 片方向通信停止
- 下位通信路の一時的な停止と復旧
- 複数ストリーム通信中のセッション終了
- 切断後の新規接続

## 再開に必要な情報

- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-9
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-8
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-9 (SHA256: 2d6e7717...)
- Worktree: /home/makoto/wstp-work/repo-r40-10
- Branch: fix/r40-10-close-lifecycle-validation
- R40.9 evidence: docs/results/R40_9_GC/
- R40.10 evidence: docs/results/R40_10_GC/
- Soak results: 1000/1000 verified, both 1000/1000, STABLE
- Idle sampling: RSS/FD/threads stable at 0-120s

## R41 Status (final)

- R41.1 PASS, R41.2 partial (abnormal harness; some INVALID_TRIAL due to kill timing), R41.3-A PASS, R41.3-B conditional PASS (now with receiver-side partial measurement, 12/12), R41.4 app-receive-stop PASS (12/12), R41.5 parallel independence PASS (N=2/4/8/16, 16/16), R41.6 soak PASS (1000x3, 3000/3000, FD 7/tokio 5 stable), R41.7 HOLD pending R42.
- Branch fix/r41-abnormal-close-reconnect. Commits include receiver-side partial, parallel, soak, consistency checks.
- R42: Long Polling current-state assessment + baseline tests (in progress).

## R42 Long Polling baseline (少数試行)

- R42 Long Polling no-Yamux 64MiB (`t64.json`/`t_recon.json`/`ws64.json`): full bytes received but terminal SHA MISMATCH (match:false, first_mismatch:0). Data integrity for these runs is **NOT PASS / UNVERIFIED**, not PASS. Do not conflate with Yamux results.
- Yamux path: 1MiB polling/ws via --yamux (`t_poll_yamux`/`t_ws_yamux`) and 64MiB (`yamux/t64.json`) show match:true / full_eof. The `t_direct` 1MiB entry is a plain direct TCP baseline and is NOT via Yamux; separate paths/sizes.
- Abnormal server kill mid-64MiB: client ECONNRESET (correct). Reconnect with DIFFERENT payload (p1): full 64MiB both sides claimed, SHA match and data separation from p0, but the claimed SHA PASS is UNVERIFIED (no terminal NDJSON cited; `t_recon.json` itself mismatches). See docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md.
- Parallel 4x64MiB: all 64/64 (independence at this scale, byte-count only; content SHA not verified per-connection). Runtime /proc/net/tcp: 12 distinct ESTABLISHED to server (per-CONNECT HTTP pools, not one shared TCP).
- R41.5-style isolation (kill one client mid-transfer): conn0 partial (~45/36 MiB), conns 1-3 full 64/64 -> isolation PASS.
- OPEN: EOF/graceful close propagation (echo PoC server does not close -> full_eof_timeout; data OK). Yamux flow control not yet exercised with --yamux.
- R41.2 INVALID_TRIAL retest + R41.3-B partial-data byte-level completeness remain OPEN (tracker).

## R42 64MiB no-Yamux comparison (direct vs polling/WS relay) + direct 64MiB evidence

- Direct 64MiB (payload p0, existing run): bytes=67108864, SHA match, FULL_EOF received=true. Recorded: docs/results/R42/EVIDENCE_DIRECT_64M.md.
- no-Yamux 64MiB comparison (payload p1; p0 on-disk files regenerated, so p1 is used for equal terms): direct preserves full 64MiB content + EOF propagation; polling relay preserves full 64MiB content but no EOF within the window (full_eof_timeout ~4.53s); WS relay fails (client ConnectionResetError / relay crypto error). Recorded: docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md.
- Yamux iso7/9/10 terminal data static check (no new runs): recorded docs/results/R42/YAMUX_ISOLATION_STATIC_CHECK.md.
- Old t64/t_recon re-classification: old baseline (cb68b2e) used serve echo + SOCKS front (different contract from the normal relay); t64→p0, t_recon→p1 verified; terminal data shows first-byte mismatch; classified INVALID/統合不 applicable for the normal relay path. Recorded: docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md (Old run re-classification).

## R42 Yamux 有効（yamux-poc + --yamux, Long Polling）— 初期
- 64MiB full polling+yamux: SENT/RECV 64MiB, SHA 一致, ok=True（eof False=echo_target 非 close, データOK）
- 4 parallel 64MiB: 全て 64/64。runtime TCP: 29302 に12（distinct local port）、29200 に4（CONNECT/ごと）
- Isolation（conn0 kill 64MiB）: 150s で conn1/2/3 全て 64/64 完了。90s では一部遅延→完成。**kill 中に他が遅延（yamux relay teardown/backpressure）、恒久ブロックは未観測**（要特性化）
- OPEN: Yamux teardown 遅延の特性化/修正、close するフィクスチャで half-close/graceful close 確定、Yamux フロー制御/Heartbeat の個別検証

## R42 Yamux isolation — DEFECT (R42 review point)
- Yamux relay (socks5 --yamux + server relay-yamux, polling/ws, closing_echo): killing one CONNECT causes ≥1 other connection to stall/reset non-deterministically (iso7: conn3 timeout; iso9: conn1 timeout; iso10 ws: conn2/3 failed). FAIL / BLOCKED. Root-cause layer not pinned (front yamux teardown vs server relay-yamux). Clean data path (64MiB SHA, 4 parallel, EOF via closing_echo) PASS.
- See docs/results/R42/yamux/ISOLATION_DEFECT.md (iso7/iso9/iso10).

## R42/R43 unit 14 (review 8140481647) — 3+ port finite segment, continuous FIFO, output port ID, normal detach

- `src/vxlan_link.rs`: `VniLinkSpec.link_ports` is now `Vec<u32>`; each link needs >=2 distinct ports and port ids are unique bridge-global (a port belongs to one link/segment). `LinkIn` carries `egress_ports`; `receive` no longer requires a whole-segment idle, verifies one increment + tail frame per egress port (new read-only `EthernetSwitch::peek_last_port`), and returns the frame this ingress queued; drops are `None`/empty with no fabrication. `send(vni, egress_port)` pops exactly one named-port frame; `port_queued_frames` is a read-only per-port accessor. `BridgeError` adds `Decap`/`InvalidLinkPorts`/`DuplicatePort`. No sockets; still unwired to `router.rs`/`usernet.rs` (real path 0).
- `src/l2.rs`: `peek_last_port` added (read-only, tail, no consume; FIFO/bounds/shared budget unchanged). The existing 2-port fixture keeps its scenario but VNI200 uses ports 3/4 and sends use explicit egress; new `l2_vxlan_link_bridge_multi_port_continuous_fifo_and_detach` covers VNI100 3 ports (port1 A/B, port2 C, port3 D) and VNI200 2 ports (port4 E, port5 F): ARP A->D broadcast egress [2,3] one copy each (not per terminal behind port1), reply [1], data [3]; 3-frame A->D burst queued on port3 and drained FIFO in order with wrong-port sends idle; B behind port1 broadcast still [2,3] two copies; detach port3 with a queued frame releases queue/terminal/FDB (total 0, A->D DroppedUnknown, frame from D PortNotRegistered), re-register and D re-ARPs to relearn, A->D returns; detach port2 and relearn C similarly; VNI200 isolated; remove 200 leaves 100 working; detach on removed VNI is UnknownVni.
- Docs: `docs/V0_2_0_U4_INTERNAL_L2.md` §22 (including 22.6 integration plan for `VxlanUplink::spawn` / `Route::Vxlan` / `vxlan.rs` receive: keep L3/ARP/ACL/flow/session ownership; explicit L2 edge and mapping, fixed peer/VNI/VTEP and eth port IDs, per-port ownership, non-privileged UDP only, cleanup, verification split; not implemented and not a real-connection PASS).
- Measurements: `cargo fmt --all -- --check` clean; `cargo clippy --locked -p sstp-usernet --all-targets -- -D warnings` exit 0; selected bridge tests 2/2; `cargo test --locked -p sstp-usernet --lib` 249/0/2; workspace lib 249/0/2 + 36/0/0 = 285/0/2; debug build OK; musl not rebuilt/static checks not measured; capacity within AGENTS §17.
- Non-goals/unverified: real VXLAN/VTEP/underlay UDP/ARP interop, real NIC/TUN/TAP, real NAT/SSTP/PPP, Phase 10b UDP/router integration, load/RSS/memory, fuzz/abnormal input, musl rebuild/static checks. Bridge not wired (real path 0). Model limits: >=2 ports, no intra-link/multicast/flooding, per-segment FDB, bridge-global port IDs, no real eth port mapping. Existing unresolved items unchanged.
- Commit/push: existing branch only; no merge/tag/release/public change. No secrets.

## R42/R43 unit 15 (review 8140983062) — Ethernet/VXLAN mixed-role boundary

- `src/vxlan_link.rs`: added non-test `PortRole` (`Ethernet`/`Vxlans`) and `LinkBoundary<'a>` with a complete per-port role map; `receive_ethernet`/`send_ethernet` pass plain Ethernet bytes, `receive_vxlans`/`send_vxlans` use the shipped RFC 7348 codec, and all four role combinations are exercised in one L2 segment. `VniLinkBridge::new` rejects >`l2::PORT_CAP` (64) ports (`TooManyPorts`); `register_port`/`add_terminal`/`detach_port`/`receive`/`port_queued_frames`/`send` reject non-link ports (`NotALinkPort`; `send` already did). `receive`/`send` were refactored through `receive_inner`/`recv_inner`; no socket, VTEP, TUN/NIC, router/NAT, or product path. Existing 2-port/3-port fixtures and default L2 contracts unchanged.
- New fixture `l2_vxlan_link_boundary_mixed_ethernet_and_vxlans_ports`: VNI100 port1 Ethernet A/B, port2 Ethernet C, port3 VXLAN D; VNI200 port4 VXLAN E, port5 Ethernet F. Normal ARP-equivalent exchange + bidirectional data both directions, continuous FIFO drains both ways, role coverage/mismatch, non-link-port refusal, VNI isolation, detach/re-attach with queued frames on both a VXLAN and an Ethernet port (queue/terminal/FDB release, DroppedUnknown, re-register/re-learn restores), and a 65-port link rejected by the cap.
- Measurements: new test 3/3 consecutive PASS; sstp lib 250/0/2 (2 ignored perf bench); workspace lib 250/0/2 + 36/0/0 = 286/0/2; gateway_relay 7/7; debug build OK; clippy `-p sstp-usernet --lib --no-deps -- -D warnings` clean; rustfmt clean on changed files. The previous 249 lib count is replaced by 250 with the new test; no existing test deleted/relaxed. Docs: `docs/V0_2_0_U4_INTERNAL_L2.md` §22.7 and §22.5.
- Non-goals/unverified: real VXLAN/VTEP/underlay UDP/ARP interop, real NIC/TUN/TAP, real NAT/SSTP/PPP, Phase 10b router/UDP integration, load/RSS/memory, fuzz/abnormal input, musl rebuild/static checks. Boundary not wired (real path 0); U4 not complete, not a real-connection PASS. Unregistered MAC acceptance/trust/ACL/auth/verification changes and defaults out of scope. Existing unresolved items unchanged (Yamux isolation, Soak INTERRUPTED, R41.2/R41.3-B, client-initiated clean EOF, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, musl artifact not rechecked).
- Commit/push: existing branch only; no merge/tag/release/public change. No secrets.

## R42/R43 unit 16 (review 8141480242) — persistent L2 lifecycle owner (default disabled, explicit internal spec, teardown release)

- `src/l2_lifecycle.rs` (new, non-test, non-socket): `L2LifecycleSpec` (internal explicit VNI/segment/link_ports + exact per-port role map), `L2Lifecycle` (one owner holding the bridge and role table), `L2Owner` (None = disabled, Some = one owner, invalid = fail closed), `L2LifecycleRelease` (links_removed/segments_remaining/queued_frames_released), and `owner_for_run` used by `serve::run_on_managed`. `VniLinkBridge::link_specs` added as a read-only snapshot. `ResolvedConfig` gained `pub(crate) l2_lifecycle_spec: Option<L2LifecycleSpec>`, never deserialized from TOML (`Config` denies unknown fields; no such section; `[network.vxlan]` is L3 and does not set it), resolve = None. `ServerHandle` holds the owner and closes it before supervisor stop in `ServerHandle::shutdown` and in `Drop` (detach ports then remove links via existing bridge paths; reports `segments_remaining`). No new listener/socket/VTEP/TUN/NAT/external I/O; router/usernet remain unwired (real path 0); L3 VXLAN and defaults unchanged.
- 5 normal in-memory fixtures (fixed frames, no sockets/VTEP/NIC/TUN): default disabled + enabled L3 config does not create the owner; explicit mixed-role owner (Ethernet/Ethernet/VXLAN) passes broadcast one-copy-per-port with re-encapsulation round-trip, unicast byte-exact, reverse VXLAN ingress, queues drained; detach with queued frame releases FIFO/terminal/FDB (later unicast DroppedUnknown, queue 0) and close leaves 0 segments, close-with-queue reports 1 released; invalid specs (empty, missing role, duplicate VNI) fail closed with no fallback; run-path helper None disabled / explicit one owner / close 0 segments.
- Measurements: 5 new tests x3 consecutive = 5/5 each; full lib 255/0/2 (2 ignored perf bench); workspace lib 255/0/2 + 36/0/0; gateway_relay 9/9; clippy `-p sstp-usernet --lib --no-deps -- -D warnings` exit 0; debug build OK; rustfmt clean on changed files. Per review scope, no full workspace all-targets/triple runs/rebuild; musl not rebuilt/measured.
- Integration/real I/O (not implemented): existing `VxlanUplink::spawn`/`recv_loop` and `vxlan.rs::handle_frame` remain L3/ARP/ACL/flow/session boundaries; a future real path would be underlay RX -> peer/VNI/MAC checks -> `L2Lifecycle::receive_vxlans` -> egress `send_vxlans`/`send_ethernet`, TX via `Route::Vxlan`/`send_from_vpn` -> `receive_ethernet`/`send_*`. Unwired (real path 0); fixed peer/VNI/VTEP + real eth port IDs, multi-port local/gateway MAC policy, ARP learning/BC scope, flow ownership/cleanup, MTU/overhead, ACL/ingress compatibility still need decisions. No new privileges (non-privileged UDP only); real VTEP/NIC/TUN/connection is a separate unit. No L3 replacement, NAT fallback, unregistered-MAC acceptance/trust, ACL/auth/verification extension.
- Not claimed/not measured: real VXLAN/VTEP/underlay UDP/ARP interop, real NIC/TUN/TAP, real NAT/SSTP/PPP, Phase 10b router/UDP integration, load/RSS/memory, fuzz/abnormal input, musl rebuild/static checks (PT_INTERP/DT_NEEDED). L2 lifecycle not on the product data path (real path 0); U4 not complete, not a real-connection PASS. Existing unresolved items unchanged (Yamux isolation, Soak INTERRUPTED, R41.2/R41.3-B, client-initiated clean EOF, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, musl artifact not rechecked). 24h Soak/real cluster/physical VTEP/Windows/OCI require separate approval.
- Evidence/commit: existing branch only, commit/push, no merge/tag/release/public change; no secrets/PEM/logs.

## R42/R43 unit 17 (review 8172298798) — owner-based internal SOCKS5 CONNECT entry, unit34 multi-flow (df4250d / 77c3212)

- `src/socks5_internal.rs`: the config-driven helper (`InternalSocks5Config` /
  `handle_internal_connect`) was replaced by `InternalSocks5Entry`, one owner
  holding the bridge `Arc`, the pre-declared IPv4 destination (`allowed`),
  `LocalPrincipal`, `SessionBinding`, `EgressPolicy`, timeouts, `RelayLimits`
  and active/peak flow counters. It serves multiple CONNECTs concurrently
  (per-flow internal flow + relay), refuses principal mismatch before any flow
  (0x02) and lets the existing `InternalFlowResolver` reject a binding
  reservation/id mismatch (0x02). Resolution goes through the internal path
  with no gateway argument, so there is no external/NAT fallback in the
  component. `shutdown()` consumes the entry and shuts the bridge down only
  when it is the last Arc owner, releasing registration/IPAM through the
  existing bridge lifecycle (Err if clones remain).
- `wstp/src/socks5.rs`: `Socks5Target` carries ATYP; `read_greeting` returns
  `GreetingOutcome` so the client front keeps the original contract (0xFF +
  clean close, request not read) while the internal entry can refuse before
  reading. Client front response codes/UDP ASSOCIATE path unchanged.
- Tests (in-memory, no sockets/TUN/VTEP/NIC/external I/O):
  - unit33 now 8 cases: connect-failure 0x01 (no early 0x00), domain ATYP 0x02
    (no resolution), UDP ASSOCIATE/BIND 0x07, binding mismatch 0x02,
    policy deny 0x02, greeting rejection 0xFF + close without processing a
    CONNECT, unsupported ATYP 0x08; then A normal release + IPAM release.
  - unit34: same entry, two concurrent CONNECTs to the same pre-declared
    destination -> both 0x00, peak 2, byte isolation; one flow ending normally
    leaves the other working with a new payload (shared reservation alive),
    counters 2->1->0; owner `shutdown()` releases A and B registrations/IPAM
    and all B echo tasks exit normally.
  - client-front regression `socks5_rejected_method_gets_0xff_and_closes`
    (factory must not run, 0xFF, CONNECT not processed, close).
- Measurements: `cargo test --locked -p sstp-usernet --lib` 293/0/2 (was 290);
  `socks5_relay` 4/4; `cargo clippy --locked --all-targets -- -D warnings`
  exit 0 (one scoped allow for the trusted constructor's argument count);
  `cargo fmt --all -- --check` clean; `cargo check --locked -p sstp-usernet
  --no-default-features` exit 0.
- Docs: `docs/u3/U23_INTERNAL_SOCKS5_COMPONENT_OWNER.md`; evidence §4 appended
  to `docs/results/R42/UNIT33_INTERNAL_SOCKS5_ENTRY_EVIDENCE.md`.
- Not claimed/not measured: real `serve` wiring (`internal_resolver` remains
  None), listener/product exposure, real WSTP/PPP principal/reservation
  issuance and lifetime, real OCI/rootless run, UDP ASSOCIATE, real SSTP/PPP/
  WSTP/VXLAN, load/RSS/memory, fuzz/abnormal input, musl rebuild/static checks.
  A memory fixture with trusted parts is not a product PASS and is not an
  authorization/PASS for the issuance contract. Existing unresolved items
  unchanged (Yamux isolation, Soak INTERRUPTED, R41.2/R41.3-B, client-initiated
  clean EOF, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, musl artifact not
  rechecked). No new privileges/sockets/dependencies/host settings/ACL/defaults.
- Commit/push: existing branch only, commit/push, no merge/tag/release/public
  change; no secrets/PEM/logs.

## R42 unit46b/c (review 8227926588) — UDP ASSOCIATE exited-flow accounting and separate-owner TCP preservation

- unit46b (`unit46b_udp_associate_real_loopback_transport`): real loopback TCP control, real UDP BND (the relay's own socket, distinct from the client endpoint), two datagrams echoed, peer B stopped before control EOF so its flow exits normally; EOF then reports flows=2 joined=2 aborted=0 panicked=0 unobserved=0 clean=true, active associations 0, owner clean, sibling CONNECT still works. The fixture is a regression detector for dropping an Exited flow's JoinHandle (would report 1).
- unit46c (`unit46c_owner_preservation_after_control_shutdown`): owner1 fully shut down (clean/ok, endpoint released), then a separate owner2 (new reservation/peer) performs CONNECT/echo after owner1 shutdown, EOF, active_flows 0, owner2 clean/ok, endpoint released.
- Test seam: test-only non-parked live UDP ASSOCIATE control (`serve_udp_associate_live_connection`, `spawn_udp_associate_with_peer`); production dispatch/defaults/auth/ACL/ports unchanged. No new dependencies.
- Measurements: `cargo test --locked --lib unit46b` 1/1 (5.58 s), `unit46c` 1/1 (4.63 s); full lib 325/0/2 (19.99 s); clippy --locked --all-targets -- -D warnings exit 0; fmt --check exit 0.
- Docs: `docs/results/R42/UNIT45_UDP_ASSOCIATE_SHUTDOWN_EVIDENCE.md` sections 5/6; this tracker.
- Not claimed/not measured: production listener/OS UDP/TUN-less external sockets/real network/SSTP/PPP/OS UDP relay/load/abnormal/kill/fuzz/musl rebuild; sequential TCP flows on one owner (initial runs showed a tracked/timed_out_aborted task at shutdown and io_errors on drop, not claimed as PASS); persistent tracked task (max_flows+1) not counted as a flow leak. No new privileges/sockets/dependencies/host settings/ACL/defaults; no merge/tag/release/publicization/PR #1; free model only.
- Commit/push: existing branch only, commit/push, no merge/tag/release/public change; no secrets/PEM/logs.

## R42 unit47a/unit47c (review 8235160388) — bounded exited-flow accounting, prompt reap, sequential re-attach

- unit47a (`unit47a_udp_exited_flows_bounded_prompt_reap`): owner cap 2; six sequential flows (four exited, two live at EOF) with the test seam closing each flow and re-attaching the same destination. Concurrency never exceeds 2; cumulative exits (4) exceed it. Final control EOF report: flows=6 joined=6 aborted=0 panicked=0 unobserved=0 clean=true, active associations 0, owner clean/ok, A endpoint/IPAM released. This covers the finite retention/prompt-reap lifecycle (no Vec accumulation to EOF).
- unit47c (`unit47c_udp_seam_close_sequential_reattach`): two flows closed through the seam while the control stays open, each re-attached with a fresh flow/reply; final report flows=4 joined=4 clean, active 0, owner clean.
- Code: `UdpExitedFlows` (bounded pending VecDeque, fixed cap 16, cumulative total/joined/aborted/panicked/unobserved, overflow counted unobserved and fail-closed) replaces the unbounded `exited_flows: Vec<UdpFlow>`; the relay reaps finished handles in the Exited arm and at the top of each loop. `shutdown_exited_flows` folds already-classified exited counts into the report; the shared-deadline shutdown now classifies terminal Aborted/Joined/Panicked once and does not re-await a consumed JoinHandle, and the abort phase counts each pending flow exactly once (no aborted-at-issuance + unobserved double count).
- Measurements: `cargo test --locked --lib unit47a` 1/1, `unit47c` 1/1; full lib 327/0/2 (20.95 s); `cargo clippy --locked --all-targets -- -D warnings` exit 0; `cargo fmt --all -- --check` exit 0.
- Docs: this tracker; `docs/results/R42/UNIT45_UDP_ASSOCIATE_SHUTDOWN_EVIDENCE.md` §7.
- Not claimed/not measured: production listener/OS UDP/real network/SSTP/PPP/load/abnormal/kill/fuzz/musl rebuild; the seam is `#[cfg(test)]` only; no new privileges/sockets/dependencies/host settings/ACL/defaults; no merge/tag/release/publicization/PR #1; free model only.
- Commit/push: existing branch only, commit/push, no merge/tag/release/public change; no secrets/PEM/logs.
