# U-NET 設計レビュー（Draft 2.0）と開発計画の入力

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0（`eb53834`、2026-12-17）
- 基準: `integration/sstp-wstp @ 9c3c4a1`（設計書記載の基準。ブランチの最新 HEAD は着手時に確認）
- 日付: 2026-12-17
- 状態: 設計レビューと開発計画（初回報告）。製品コード変更はレビュー後に開始。凍結 Soak 対象は変更しない。master 統合/タグ/正式リリース/本番配備は別承認。
- 関連: `docs/UNIFIED_USERNET_U0_FEASIBILITY.md`（U0 詳細）、`docs/UNIFIED_USERNET_DEV_PLAN.md`（フェーズ/試験計画）、`docs/UNIFIED_USERNET_TRACEABILITY.md`（対応表）、`docs/UNIFIED_USERNET_ADDENDUMS.md`（追補案）

## 1. 設計書からの抽出

### 1.1 目的と範囲

- 目的: SSTP、WSTP、VXLAN を共通のユーザーモード IPv4 ネットワーク基盤として扱う。Draft 1.0 の Gateway/内部発信/外部ソケット中継を維持し、Linux WSTP TUN 端末への共通 IP 割当と許可された TCP/UDP 新規着信、VXLAN 先との双方向通信を追加目標とする。
- 追加: WSTP Linux TUN の共通 IP/双方向、VXLAN 双方向、ABCD の 12 方向 TCP/UDP 疎通。
- 対象外: SOCKS5/HTTP CONNECT 単独の新規着信（将来課題）、Windows TUN（当面）、汎用 L2/TAP/任意 IP プロトコル/IPv6/動的 VTEP 学習。
- 制約: サーバー非 root、cap-drop ALL、read-only rootfs、musl static、TUN/TAP/raw/packet socket/カーネル PPP/NAT/forwarding 不要、自作 unsafe 禁止、Upstream First。隔離/承認済みネットワークのみ。

### 1.2 必須要件（設計書の要求を抽出）

| ID | 必須要件 | 設計書 |
|---|---|---|
| R-01 | SSTP/WSTP/VXLAN を共通ユーザーモード IPv4 基盤として扱い、Draft 1.0 の Gateway/内部発信/外部ソケット中継を維持する | §1, §3 |
| R-02 | WSTP Linux TUN に共通 IP プールを割り当て、許可された TCP/UDP の新規着信を許可する | §1, §2, §4, §7 |
| R-03 | VXLAN 側との双方向通信（WSTP→VXLAN 発信、VXLAN→WSTP TUN 着信）を追加目標とする | §1, §6 |
| R-04 | 全経路で認証・明示認可を前提とし、SSTP の SessionGate を弱めない。WSTP TUN の認証済み endpoint は別の readiness 条件を持つ | §2, §4 |
| R-05 | 共通 IP 所有権を認証主体・生存予約・世代に結び付け、重複/再利用/切断時の旧通信混入を防ぐ。broker IP は必要な場合のみ予約し衝突しない | §4 |
| R-06 | 宛先分類（明示拒否→Gateway→仮想サブネット→VXLAN 制御リンク禁止→明示 VXLAN 経路→通常外部）を整合し、未割当/非 ready/拒否/経路障害を外部 OS ソケットへフォールバックしない。DNS 解決後の実宛先を認可 | §4 |
| R-07 | Gateway は既存ポート許可とユーザー別許可の積集合。明示 deny は変換前後とも優先。統合時の直接 loopback 中継は拒否し許可 Gateway へ。統合有効時は Draft 1.0 共有 ACL と WSTP ACL の積集合。旧構成は既定 OFF | §4 |
| R-08 | 端末間新規接続は global client_to_client と主体/宛先/プロトコル/ポートの明示許可。WSTP 着信はクライアント側明示許可も必要。VXLAN 着信は既存 ingress_allow と端末許可。鍵失効/無効化/許可変更/切断で通信を終了 | §4 |
| R-09 | 現行 L4/発信型 TUN の事実。TUN だけでは着信しない。U0 で受動（TCP Listener/accept）と能動（connect/initiate）を分離し、搬送方式/API/成立性を決定。自作/恒久 fork 禁止。BLOCKED/報告、Gateway/発信継続 | §5 | WSTP L4、研究 TUN 発信型、netstack 受動 listener API 存在、usernet 受動 accept/能動 OS connect | U0-W1〜W6（受動/能動を分離） | 受動/能動の分離 PoC、搬送/TUN/IP/VXLAN、BLOCKED/責任者レポート | U0（優先） |
| R-10 | root/wstp の循環依存を作らない。外部 relay を保持し、内部接続だけ仮想スタックを使う。WSTP-only では Gateway/外部中継を維持し、統合 backend がない設定は拒否。Linux/Windows 共通ソース/CLI/workspace、TUN は Linux クライアント限定の任意機能 | §5, §16 |
| R-11 | VXLAN の固定 VTEP/VNI/明示経路/静的 MAC/MTU/送受信 ACL/逆方向フローを維持。WSTP→VXLAN 許可、VXLAN→WSTP TUN 新規着信を追加。SOCKS5 起点は broker 送信元になり得て端末 IP を保証しない。TUN 送信元/戻りは PoC。VXLAN 戻りは管理者設定。VXLAN 暗号化は前提としない | §6 |
| R-12 | ABCD 隔離試験で Alice/Bob/Charlie/Dave の全 12 方向 TCP/UDP の新規接続と応答データ完全一致。既存接続上の応答を逆方向新規着信の成功に数えない。Gateway/SOCKS5/HTTP CONNECT の別途確認。Dave→Gateway は対象外。許可外/非 ready/IP 重複/再割当/鍵失効/VXLAN 経路障害/MTU/半閉塞/タイムアウト/キュー上限/切断後回収も確認。WS/WSS/Polling 回帰を保持。未実施は NOT RUN/BLOCKED | §7 |
| R-13 | Appendix A の継承要件（U-T01〜15 の認可/回帰/資源回収を、Draft 1.0 原文の代わりに範囲/受け入れを再定義しリポジトリ内試験/証跡に対応）+追加（共通 IP 所有権、ABC/ABCD 新規着信、VXLAN 逆方向、経路障害時非フォールバック、同時負荷）。性能/RSS/FD/タスク/正常・異常終了を記録。旧 Soak 証跡を新候補に流用しない | §8/App. A | 既存 U-T/Soak 証跡（凍結 Soak は別）。追加試験は未実施 | U1〜U5 | 追加試験/性能/資源/正常・異常終了/別証跡 | 計画 |
| R-14 | U0〜U5 の段階、U0 ゲート、各フェーズの合格条件。既存凍結 Soak/worktree/バイナリ/Cargo.lock/プロセス/証跡を変更しない。専用 worktree/target/隔離ネットワーク。AGENDA/AGENTS/EXPERIMENTAL_WSTP_SPEC の追補案。master 統合/タグ/リリース/配備は別承認。Issue は親子管理 | §9 |
| R-15 | 設計上の未確定（着信搬送、受動 listener/accept と能動 connect/initiate の API、共通 IP 予約実装、TUN 送信元保持、VXLAN 戻り、資源上限）は実装前に検証。SOCKS5 単独着信/Windows TUN/汎用 L3/L2 は対象外 | §9 |

### 1.3 禁止事項（設計書/既存不変条件）

- P-01: サーバー側の TUN/TAP、raw/packet socket、追加 Capability、カーネル PPP/NAT/forwarding/設定変更、生ソケットフォールバック、権限昇格。サーバーへの TUN 依存/特権混入。
- P-02: 認証/Crypto Binding/PPP/IPCP/VXLAN 検証/ACL/SessionGate の弱化、fail-open、認証前 IP データ許可、暗黙フォールバック。
- P-03: 自作 TCP/IP スタック/暗号、恒久 fork/upstream 無断改変、任意 IP パケット搬送の自動承認、TUN の存在だけでの着信主張。
- P-04: 既存 Soak 対象/証跡の変更、旧 Soak 証跡の流用、master 統合/タグ/正式リリース/本番配備（別承認まで）、Windows TUN の当面実装、SOCKS5 単独着信の今回実装、汎用 L2/L3/IPv6/動的 VTEP。
- P-05: 秘密/資格情報/ペイロードのログ出力、過大確保/無限キュー/タスク放置、unsafe 自作。

### 1.4 受け入れ条件（要約）

- A-01: U0 の書面レポート（API/着信/共通 IP/VXLAN の根拠、PoC、BLOCKED/責任者レビュー）。U0 は実装承認ではない。
- A-02: U1 共通 Gateway: TCP/UDP 内容一致、拒否/非フォールバック/回収。
- A-03: U2 SOCKS5 内部/VXLAN 発信: 許可先接続、外部 relay 回帰、ACL/資源。
- A-04: U3 Linux TUN 共通 IP/双方向: ABC 6 方向 TCP/UDP（新規着信を含む）、IP 所有/再利用/回収。
- A-05: U4 VXLAN 双方向: ABCD 12 方向 TCP/UDP、VXLAN 戻り/非フォールバック/障害。
- A-06: U5 回帰/性能/耐久: 非特権 OCI、musl 静的、Windows native、24h 混在 Soak（別候補/別証跡）、既存試験再実施、資源/回収。
- A-07: 凍結 Soak（07bfb0d/af7083ba/Cargo.lock/プロセス/証跡）不変、旧証跡の流用なし、master/merge/tag/release なし（別承認）。

## 2. 既存実装との差分

| 領域 | 現状（基準 9c3c4a1） | 設計目標 | 差分/ギャップ |
|---|---|---|---|
| SSTP | 既存 Router/IpAllocator/SessionRegistry/Gateway/ACL/VXLAN（§15.3）。非特権/musl/TLS/PPP/MS-CHAPv2 など | 共通基盤として維持。Gateway/外部中継維持 | 基本は維持。共通 IP/着信の拡張対象 |
| WSTP SOCKS5/HTTP CONNECT | L4 中継（クライアント外向き）。サーバーに TUN/raw IP なし | 内部/VXLAN 発信、Gateway、外部 relay 維持。着信は対象外（SOCKS5 単独） | 発信/ACL/relay は既存。着信は対象外と明記 |
| WSTP Linux TUN | 統合クライアントに TUN 実装なし。研究 PoC は tun2socks 発信型（`research/tun-udp` a2d899b）。設計ブランチ b80db1a | 共通 IP/許可 TCP/UDP 新規着信/双方向 | 着信/共通 IP/双方向は未実装。搬送方式は U0 |
| 共通 IP | SSTP 側の割当/セッション。WSTP TUN/VXLAN との共有なし | 共通所有権/予約/世代/再利用/切断分離 | 共有アロケータ/所有権がギャップ |
| Gateway | 既存ポート許可/ユーザー別許可/127.0.0.1 リレー（usernet） | 積集合/明示 deny/loopback 拒否/旧構成 OFF | 既存の延長。判定/設定の統合が課題 |
| VXLAN | 固定 VTEP/VNI、UdpSocket、内 Ethernet/IPv4、ingress_allow 既定空、既定拒否 | WSTP→VXLAN 発信、VXLAN→WSTP TUN 着信 | 着信/送信元保持/戻りがギャップ（Q1 依存） |
| 着信搬送 | WSTP は L4。netstack-smoltcp 0.2.5 の TcpListener API は存在（usernet の外部 TCP 終端/中継で使用）。WSTP 越しのサーバー起点接続の受け渡しは未実装 | U0 で決定。許可 TCP/UDP の新規着信 | 最大の未確定。L4 拡張/クライアント accept ブリッジ/IP パケット搬送の要否 |
| クライアント共通化 | 共通クレート/CLI/workspace、cfg は cli.rs の ACL 程度。Linux TUN は研究分離 | 共通維持、TUN は Linux 任意機能、Windows 無効/将来対応 | 方針と整合。TUN のクライアント内実装は次期/ U0 後 |
| ビルド/依存 | サーバー/共通クライアントに TUN 依存なし。musl 静的/Windows native | サーバー TUN 依存/特権なし。共通 workspace | 依存木/CI 検査を追加（U1 以降のガードレール） |

## 3. 技術的課題

- 着信搬送の方式決定（L4 リレー拡張 vs クライアント accept ブリッジ vs IP パケット搬送）。プロトコル/セキュリティ/実装規模への影響評価が必須。
- クライアント TUN と受理接続のブリッジ（TCP/UDP、MRU/MTU、half-close、バックプレッシャ、切断/回収、特権/経路の分離）。
- 共通 IP 所有権/予約/世代/再利用/切断分離と、SOCKS5 broker IP/固定/動的の衝突回避。
- VXLAN の戻り経路/送信元保持/ingress_allow と WSTP TUN 着信のマッピング。SOCKS5 起点の送信元保証の限界。
- 資源/同時接続/キュー/タスク/フロー上限と、経路障害/非 ready/切断時の非フォールバック/回収。
- 依存/ワークスペース（root/wstp 循環なし、TUN 依存は Linux クライアント限定、サーバー非依存）。CI の依存木/ビルド/マーカー検査。
- 共通ソース/CLI/workspace と OS 別 cfg、Windows 無効/将来対応、musl 静的/Windows native の維持。
- 試験の複雑さ（12 方向、隔離、dummy 資格情報、Soak 保全、別ホスト/隔離環境、NOT RUN/BLOCKED の正確な記録）。

## 4. 仕様上の矛盾・不足・未確定

- 矛盾/不足: 設計は「WSTP TUN 新規着信/共通 IP」を目標とするが、現行 WSTP は L4、外向き TUN PoC のみ。搬送方式/プロトコル変更の範囲が未定義（U0 で決定、自動承認しない）。これは矛盾ではなく未確定だが、実装前に仕様/セキュリティ影響の確定が必要。
- Draft 1.0 はブランチ内にファイルが無い（Draft 2.0 のみ）。参照/継承の根拠が追えないため、必要なら Draft 1.0 の取得/保存を責任者に確認（要件削除はしない）。
- 共通 IP の範囲（SSTP/WSTP TUN/VXLAN のどこまで、broker IP、固定/動的）と、Gateway と broker の定義/優先関係が未確定。
- VXLAN の `ingress_allow`/戻りルートと WSTP TUN 着信のマッピング、SOCKS5 起点の送信元保証の扱いが未確定（§6 と AGENTS §15.3.1 の整合）。
- 「外部は既存ソケット再生成/全フロー packet 化しない」と「TUN の新規着信」の境界（TUN は TCP/UDP フロー変換、任意 IP パケット搬送ではない）を明確化。
- root/wstp 循環依存の具体的依存方向、WSTP-only の「統合 backend がない設定」の判定/エラー、資源上限の初期値が未確定。
- Windows TUN 対象外とクライアント共通化方針（Windows TUN 無効/将来対応）は整合。TUN のクライアント内実装は U0/次期の範囲。
- U0 の未確定（設計 §9 列挙）は U0 で検証。本レビューでは実装しない。

## 5. U0 成立性の要約

- 既存: `netstack-smoltcp` 0.2.5 は `StackBuilder::build()` で `TcpListener`（Stream of `(TcpStream, local, remote)`）と `UdpSocket` を提供し、現行 usernet は外部 TCP の終端/新規 OS ソケット中継に利用している。すなわち TCP 終端/中継のプリミティブは存在する。
- 未実装: WSTP トランスポート越しのサーバー起点接続の受け渡し、クライアント TUN へのブリッジ、共通 IP 所有権、VXLAN→WSTP TUN 着信。TUN PoC は発信型。
- 評価: スタック/ライブラリの基本プリミティブは成立見込み。エンドツーエンドの受動着信/共通 IP/VXLAN 双方向は PoC 前の主張不可。U0 で PoC-1〜5（U0 設計書）を実施し、成立/BLOCKED を判定。受動（TcpListener/accept、WSTP越しのサーバー起点配送、TUNブリッジ、VXLAN戻り）と能動（OS connect、WSTP外向き、VXLAN発信）は別試験/別合格条件で評価し、片方の成功を他方に流用しない。不成立でも要件は削除せず、Gateway/発信は継続。
- U0 実行（2026-12-17）: PoC-1 受動 accept **PASS**、PoC-2 能動外向き **PASS**/受動着信 **NOT_RUN/BLOCKED**、PoC-3 **BLOCKED/NOT RUN**、PoC-4 共通 IP 論理 **PASS 14/14**、PoC-5 **BLOCKED/NOT RUN**。詳細/証跡: `docs/u0/U0_REPORT.md` と `docs/u0/evidence/`。
- 詳細: `docs/UNIFIED_USERNET_U0_FEASIBILITY.md`（2.5に受動/能動の区別、PoC表にも明記）。

## 6. 責任者レビュー事項（要件削除ではなく判断依頼）

- 着信搬送の許容範囲（L4 拡張/クライアント accept ブリッジ/IP パケット搬送の要否と、セキュリティ/プロトコル/保守への影響）。
- 共通 IP の範囲と broker/Gateway の定義/優先、VXLAN ingress/戻りと WSTP TUN 着信のマッピング、SOCKS5 送信元保証の扱い。
- U0 PoC の設備/隔離環境/承認（VXLAN 対向、TUN 特権、Windows 非対象の確認）、Soak 完遂後のビルド/負荷順序。
- Draft 1.0 の保存/参照、資源上限の初期値、U0 結果に基づく U1 以降の範囲確定。
- 技術的に成立しない/仕様変更が必要な場合は、独断で削除/緩和せず BLOCKED/変更案として報告。

## 7. 本レビューの位置づけ/実施しないこと

- 本レビューは設計レビューと開発計画の入力。製品コード/CI/Soak 対象の変更は行わない。文書（レビュー/計画/対応表/追補案/U0 設計）を Git に保存し、コミット/push する（docs-only）。
- 凍結 Soak（worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行プロセス/証跡）は変更しない。24h Soak は実行中（2026-12-17 00:08 JST 時点 WSTP 108259/SSTP 10825、失敗0、RSS 8056 kB、FD 11、threads 9）で、完了/集計まで対象を変えない。
- master 統合/タグ/正式リリース/本番配備は別承認。U0 は実装承認ではない。次回は U0 PoC の可否/設備/責任者レビューから開始する。