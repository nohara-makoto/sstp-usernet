# U-NET 要求トレーサビリティ表（Draft 2.0）

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0（`eb53834`）／本表は `docs/UNIFIED_USERNET_REVIEW.md` の R/P/A ID に対応
- 基準: `integration/sstp-wstp @ 9c3c4a1`／日付: 2026-12-17
- 状態: 設計レビュー/計画（実装前）。「現行」は基準コミットの事実。「計画/ U0」は本計画。Soak 凍結対象は変更しない。
- 状態の凡例: 既存=現行で該当/維持、部分=一部のみ、ギャップ=未実装、U0=成立性調査/PoC、計画=U1以降で実装、対象外=今回非対象、要判断=責任者レビュー。

## 1. 必須要件の対応表

| ID | 設計要求（要約） | 設計節 | 現行実装/根拠 | 計画/試験 | 検証/証跡 | 状態 |
|---|---|---|---|---|---|---|
| R-01 | SSTP/WSTP/VXLAN を共通ユーザーモード IPv4 基盤に。Draft 1.0 の Gateway/内部発信/外部ソケット中継を維持 | §1,§3 | SSTP Router/IpAllocator/SessionRegistry/Gateway/ACL、usernet 外部ソケット中継、VXLAN（§15.3） | U1/U2 統合、既存回帰 | TCP/UDP 内容一致、relay 回帰、拒否/回収 | 既存（基盤）/統合は計画 |
| R-02 | WSTP Linux TUN に共通 IP、許可 TCP/UDP 新規着信 | §1,§2,§4,§7 | 統合クライアントに TUN なし。研究 PoC は tun2socks 発信型。netstack 着信 API は存在（usernet 外部 TCP 終端/中継） | U0-W2/W3/W4、U3 | ABC 6 方向、新規着信、IP 所有/再利用/回収 | ギャップ（U0 優先） |
| R-03 | VXLAN との双方向（WSTP→VXLAN 発信、VXLAN→WSTP TUN 着信） | §1,§6 | 固定 VTEP/VNI、UdpSocket、内 Ethernet/IPv4、ingress_allow 既定空、既定拒否。WSTP TUN 着信なし | U0-W5、U2/U4 | ABCD 12 方向、戻り/送信元/障害/非フォールバック | 部分（VXLAN 既存）/ギャップ（WSTP 着信） |
| R-04 | 認証/明示認可、全経路。SSTP SessionGate 弱めない。WSTP TUN は別 readiness | §2,§4 | 既存 SSTP 認証/Binding/PPP/IPCP、WSTP 認証/grant、ACL | U1〜U4、既存 T 回帰 | 認証/Binding/ACL/非 ready 拒否、回帰 | 既存（前提）/統合は計画 |
| R-05 | 共通 IP 所有権/予約/世代/再利用/切断分離。broker IP は必要時のみ/衝突なし | §4 | SSTP 側の割当/セッション。共有アロケータ/世代なし | U0-W4、U3/U4 | 重複/再利用/旧状態分離/回収、broker 衝突なし | ギャップ（U0） |
| R-06 | 宛先分類（明示拒否→Gateway→仮想サブネット→VXLAN 制御リンク禁止→明示 VXLAN 経路→通常外部）の整合。未割当/非 ready/拒否/経路障害を外部 OS ソケットへ非フォールバック。DNS 解決後の実宛先を認可 | §4 | 既存 ACL/Router/Gateway/relay、DNS 経由の外部接続。統合判定は未実装 | U1/U2、U0-W2 | 分類/拒否/非フォールバック/DNS 回帰 | 部分（既存）/統合は計画 |
| R-07 | Gateway は既存ポート許可×ユーザー別許可の積集合。明示 deny は変換前後とも優先。統合時の直接 loopback 中継は拒否し許可 Gateway へ。統合有効時は既存共有 ACL（Draft 1.0 由来は Appendix A に再掲）と WSTP ACL の積集合。旧構成は既定 OFF | §4 | 既存 ACL/Gateway/relay。統合判定/OFF は未実装 | U1/U2、U0-W2 | 積集合/deny/loopback 拒否/OFF 回帰 | 部分（既存）/統合は計画 |
| R-08 | 端末間新規接続は global client_to_client と主体/宛先/プロトコル/ポートの明示許可。WSTP 着信はクライアント側明示許可。VXLAN 着信は ingress_allow+端末許可。鍵失効/無効化/許可変更/切断で終了 | §4 | 既存 ACL/client_to_client/ingress_allow/セッション終了。統合許可の合成は未実装 | U1〜U4 | 許可/否定/失効/変更/切断、旧フロー混入なし | 部分（既存）/統合は計画 |
| R-09 | 現行 L4/発信型 TUN の事実。TUN だけでは着信しない。U0 で受動（TCP Listener/accept）と能動（connect/initiate）を分離し、搬送方式/API/成立性を決定。自作/恒久 fork 禁止。BLOCKED/報告、Gateway/発信継続 | §5 | WSTP L4、研究 TUN 発信型、netstack TcpListener API 存在、usernet 外部 TCP 終端/能動中継 | U0-W1〜W6 | 受動/能動の分離 PoC、搬送/TUN/IP/VXLAN、BLOCKED/責任者レポート | U0（優先） |
| R-10 | root/wstp 循環なし。外部 relay 保持/内部のみ仮想スタック。WSTP-only で Gateway/外部中継維持/統合 backend なしは拒否。共通 source/CLI/workspace、TUN は Linux 任意 | §5,§16 | workspace [".","wstp"]、TUN 依存なし、usernet 外部 relay、共通クライアント/CLI、client commonization 方針 §16 | U1〜U4、CI 依存木/ビルド | 循環なし/TUN 依存木空/WSTP-only 設定拒否/共通ビルド | 既存（方針）/ガードレール追加は計画 |
| R-11 | VXLAN 固定 VTEP/VNI/経路/静的 MAC/MTU/ACL/逆方向フロー維持。WSTP→VXLAN/VXLAN→WSTP TUN。SOCKS5 は broker 送信元で端末 IP 保証なし。TUN 送信元/戻り PoC。VXLAN 暗号化前提なし | §6 | §15.3 の固定 VTEP/VNI/戻り/ACL/既定拒否。WSTP TUN 統合なし | U0-W5、U2/U4 | 12 方向、戻り/送信元/障害/ACL、SOCKS5 限界の記録 | 部分（VXLAN 既存）/ギャップ（WSTP 着信） |
| R-12 | ABCD 12 方向 TCP/UDP 新規接続/完全一致。既存接続の流用禁止。Gateway/SOCKS5/HTTP CONNECT 別途。Dave→Gateway 対象外。異常/資源/回収。WS/WSS/Polling 回帰。未実施は NOT RUN/BLOCKED | §7 | 試験ハーネス/既存回帰あり。ABCD/新規着信は未実施 | U3/U4、U5 | 12 方向 TCP/UDP、否定/障害/資源/回収、回帰 | 計画（U0/U3/U4） |
| R-13 | Appendix A の継承要件（U-T01〜15 の認可/回帰/資源回収を、Draft 1.0 原文の代わりに範囲/受け入れを再定義しリポジトリ内試験/証跡に対応）+追加（共通 IP/ABC/ABCD/VXLAN 逆/非フォールバック/同時負荷）。性能/資源/終了記録。旧 Soak 流用禁止 | §8/App. A | 既存 U-T/Soak 証跡（凍結 Soak は別）。追加試験は未実施 | U1〜U5 | 追加試験/性能/資源/正常・異常終了/別証跡 | 計画 |
| R-14 | U0〜U5 段階/合格条件。凍結 Soak/worktree/バイナリ/Cargo.lock/プロセス/証跡不変。専用 worktree/target/隔離網。追補案。master/merge/tag/release は別承認。Issue 親子管理 | §9 | 凍結 Soak 07bfb0d/af7083ba/Cargo.lock/実行中。文書/追補は本計画 | 全フェーズ/Soak 保全 | 凍結不変/別 worktree/証跡/承認記録 | 計画（Soak は実行中/不変） |
| R-15 | 未確定（着信搬送/能動・着信 API/共通 IP 実装/TUN 送信元/VXLAN 戻り/資源上限）は実装前検証。SOCKS5 単独/Windows TUN/汎用 L3/L2 は対象外 | §9 | 設計 §9 の未確定一覧。実装前 | U0-W1〜W6 | 検証/BLOCKED/責任者レビュー | U0（未確定） |

## 2. 禁止事項/不変条件の対応

| ID | 禁止/不変 | 根拠/現行 | ガードレール/試験 | 状態 |
|---|---|---|---|---|
| P-01 | サーバー TUN/TAP/raw/packet/追加 Capability/カーネル機能/設定変更/昇格、サーバー TUN 依存/特権 | AGENTS §3/§8、依存木に TUN なし | CI 依存木（tun2socks/tun 空）、バイナリ/ビルド検査、OCI cap-drop ALL | 既存/検査追加は計画 |
| P-02 | 認証/Binding/PPP/IPCP/VXLAN/ACL/SessionGate 弱化、fail-open、認証前 IP、暗黙フォールバック | 既存実装/設計 | 既存 T01〜T31/回帰、U0〜U4 否定、fail closed 試験 | 既存/統合は計画 |
| P-03 | 自作 TCP/IP/暗号/恒久 fork/無断改変、任意 IP 搬送の自動承認、TUN だけでの着信主張 | Upstream First/設計 | 依存/ライセンス/SBOM、U0 PoC、着信の根拠記録 | 既存/U0 |
| P-04 | 凍結 Soak/証跡変更、旧証跡流用、master/merge/tag/release/配備（別承認）、SOCKS5 単独/Windows TUN/汎用 L3/L2/IPv6/動的 VTEP | 設計/AGENTS | Soak 不変チェック、別候補/別証跡、承認記録 | 既存/計画 |
| P-05 | 秘密/ペイロードログ、過大確保/無限キュー/タスク放置、unsafe 自作 | AGENTS §8/§12 | ログ検査/資源上限/静的検査/clippy | 既存/統合は計画 |

## 3. 受け入れ条件の対応

| ID | 受け入れ（要約） | 対応要求 | 試験/証拠 | 状態 |
|---|---|---|---|---|
| A-01 | U0 書面レポート/API/着信/共通 IP/VXLAN/PoC/BLOCKED | R-09/R-15 | U0-W1〜W6、レビュー/責任者記録 | 計画（U0） |
| A-02 | U1 Gateway: TCP/UDP 一致/拒否/非フォールバック/回収 | R-01/R-06/R-07 | U1 試験/回帰 | 計画 |
| A-03 | U2 SOCKS5 内部/VXLAN 発信/外部 relay 回帰 | R-01/R-03/R-06 | U2 試験/回帰 | 計画 |
| A-04 | U3 Linux TUN 共通 IP/双方向 ABC 6 方向/所有/回収 | R-02/R-05/R-07/R-12 | U0-W2..W4、U3 試験 | 計画（U0 優先） |
| A-05 | U4 VXLAN 双方向 ABCD 12 方向/戻り/障害/非フォールバック | R-03/R-11/R-12 | U0-W5、U4 試験 | 計画 |
| A-06 | U5 回帰/性能/耐久/OCI/musl/Windows/24h 混在（別候補/別証跡） | R-12/R-13 | U5 試験/Soak（別） | 計画 |
| A-07 | 凍結 Soak/証跡不変、旧証跡流用なし、master/merge/tag/release なし | R-14/P-04 | 不変チェック/承認記録 | 既存/計画 |

## 4. ギャップ/要判断（責任者レビュー）

- 着信搬送: 既存 L4 拡張/クライアント accept ブリッジ/IP パケット搬送の要否と許容範囲（R-09/R-15、U0-W2）。プロトコル/セキュリティ/保守影響。
- 共通 IP の範囲（SSTP/WSTP TUN/VXLAN）と broker/Gateway の定義/優先、固定/動的の扱い（R-05、U0-W4）。
- VXLAN ingress_allow/戻りルートと WSTP TUN 着信のマッピング、SOCKS5 起点の送信元保証の扱い（R-03/R-11、U0-W5）。
- Draft 1.0 の原文はブランチに無い。`UNIFIED_USERNET_PLAN.md` Appendix A で継承挙動/U-T01〜15 の範囲/受け入れを再定義し、リポジトリ内の試験/証跡に対応付け済み（Draft 2.0 単独で追跡可能）。差異/未対応が判明した場合は責任者レビュー。資源上限の初期値、WSTP-only の統合 backend なし判定、root/wstp 依存方向の具体（R-10/R-15）。
- U0 で不成立の場合: 要件は削除せず BLOCKED/報告。U1/U2 継続可（R-09）。

## 5. 注記

- 本表は設計レビュー/計画の対応表であり、実装完了/合格の主張ではない。状態は U0/レビュー/試験で更新する。Draft 1.0 はブランチに無く、`UNIFIED_USERNET_PLAN.md` Appendix A と本表で自己完結化している（R-06〜R-08 は正本の§4の記述に対応）。
- U0 実行結果（2026-12-17）: PoC-1 受動 accept **PASS**、PoC-2 能動外向き **PASS**/受動着信 **NOT_RUN/BLOCKED**、PoC-3 **BLOCKED/NOT RUN**、PoC-4 共通 IP 論理 **PASS 14/14**、PoC-5 **BLOCKED/NOT RUN**。`docs/u0/U0_REPORT.md` と `docs/u0/evidence/` を参照。
- 凍結 Soak（07bfb0d/af7083ba/Cargo.lock/実行/証跡）は不変。24h Soak は実行中で、本計画の候補/証跡と別。master 統合/タグ/正式リリース/本番配備は別承認。

## 6. 2026-12-17 Phase 2 更新

- R-07: R1 fixed (`b22583d` / R2-R5 `d475488`). base = common explicit allow ∩ WSTP allow（空=明示制限なし、deny union/優先、allow_public AND）; per-user non-empty は base 明示allowと積集合（拡張なし）、空=制限なし。root policy 5/5、relay 12/12、gateway_relay 7/7（TCP/UDP統合）、root lib 203/0/2、clippy/check clean。per-user non-empty は union/追加から制限へ変更（documented migration）。CI 49922758212 (d475488) in_progress、49920927457 は superseded/cancel。
- R-09/R-02/R-04: U3 PoC実装承認。研究/API/TUN smoke/matrixは維持、製品正式採用はPoCレビュー後。R2-R5 interface 実装（context/generic stream/timeout-cancel/server wiring）、R6 UDP内部は U4依存 BLOCKED/NOT RUN。WSTP TUN端末へのIP割当はU3依存（IPAM成立とは別）。
- R-05/R-11: SSTP live IPAM integration (`99c9606`)。WSTP IP割当はU3依存。VXLAN核は既存/試験済み、ABCD/対向/underlay/戻りは NOT RUN/BLOCKED。
- R-12: ABC/ABCD matrix/harness/evidence checker は整備、実機PASSは未取得（既存応答/モック/ selftest を実通信PASSにしない）。U5: cargo audit exit 0、dependency tree/metadata SBOM（hashes/tooling pending）、CI 49900927378 success (99c9606)、d475488 CI 49922758212 確認中。
- 2026-12-17 最終: R1 `b22583d`/R2-R5 `d475488`/CI deny `59ae790`/`b04810f`/`ff2af4c`/IPAM回帰 `108142e`/`e65c5d6`/Windows hardening `ff2af4c`/docs `705bbbd`/`a6637ea`/`b45ab09`。Linux CI 49929887757（b04810f, final HEADとコード同一）**success（tests含む全緑）**、Audit 49929170691 success、`cargo deny check` 全ok・警告なし、ipam 12/12（reserved_extra回帰）、U2回帰（socks5/udp/users/teardown/gateway）green。U3隔離PoC（研究 `a91efd1`）3/3 mock/isolated、受動accept BLOCKED/実ABC NOT RUN。U4準備完了/ABCD実測 NOT RUN。Windowsデータrelay失敗は既存・非導入（hardened 49930759563で再現、PASS未宣言、調査BLOCKED）。最終報告 `docs/UNIFIED_USERNET_PHASE2_REPORT_20261217.md`（12項目）。49931364220 cancelled(redundant)。master/merge/tag/Release/本番/U3-U4正式採用/新規Soakは別承認。
- 正式採用/ master/merge/tag/Release/本番/新規24h Soak は別承認。