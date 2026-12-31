# U-NET 開発計画（フェーズ/作業/試験）

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0（`eb53834`）
- 基準: `integration/sstp-wstp @ 9c3c4a1`
- 日付: 2026-12-17
- 状態: 計画（初回）。製品コード変更はレビュー後に開始。U0 ゲート前は実装しない。凍結 Soak 対象は変更しない。master 統合/タグ/正式リリース/本番配備は別承認。
- 関連: `docs/UNIFIED_USERNET_REVIEW.md`、`docs/UNIFIED_USERNET_U0_FEASIBILITY.md`、`docs/UNIFIED_USERNET_TRACEABILITY.md`、`docs/UNIFIED_USERNET_ADDENDUMS.md`

## 1. 計画原則

- 文書ドリブン: 正本設計書と本計画/試験/対応表を基準にし、チャット/口頭の追加説明に依存しない。矛盾/不足は記録して責任者判断。
- U0 ゲート: U0 の成立性レポート/責任者レビューまで U1 以降の実装を開始しない（Gateway/発信の調査・準備は可）。
- 最小変更/Upstream First/安全性: 自作 unsafe/TCP/IP/暗号なし、upstream 無改変、既存 API/ライブラリ優先。失敗は fail closed。
- 制約維持: サーバー非特権/cap-drop ALL/read-only/musl static、TUN/TAP/raw/packet/カーネル機能なし、サーバー TUN 依存/特権なし、Linux/Windows 共通ソース/CLI/workspace、TUN は Linux クライアント限定の任意機能、Windows TUN は当面無効/将来対応。
- Soak 保全: 凍結 worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行プロセス/証跡を変更しない。Soak ホストでは Soak 完遂・集計までビルド/負荷試験をしない（別ホスト/隔離環境なら並行可）。旧 Soak 証跡を新候補の合格に流用しない。
- 変更管理: 各段階で小さなコミット/テスト/push/再開点。専用 worktree/target/隔離ネットワーク/ポート/証跡。master 統合/タグ/リリース/配備は別承認。

## 2. 全体シーケンス/ゲート

```text
文書/差分/トレース/追補 (done: 2026-12-17)
  -> U0 成立性調査/PoC (API, 着信搬送, TUNブリッジ, 共通IP, VXLAN戻り)
  -> U0 レポート/責任者レビュー  [GATE]
  -> U1 共通 Gateway
  -> U2 SOCKS5 内部/VXLAN 発信
  -> U3 Linux TUN 共通 IP/双方向 (ABC 6方向)
  -> U4 VXLAN 双方向 (ABCD 12方向)
  -> U5 回帰/性能/耐久 (24h 混在 Soak は別候補/別証跡)
```

- U0 ゲート: 書面の成立性レポート（PASS/BLOCKED/未確定）と責任者レビュー。着信/共通 IP/VXLAN 双方向が不成立なら要件を削除せず BLOCKED/報告し、U1/U2（Gateway/発信）は継続可能。
- 各フェーズ: 設計/作業/試験/証拠/レビューの小さな単位。フェーズ境界で合格条件を満たして次へ。未達なら次へ進まない（または範囲を責任者判断）。
- 並行可: U0 の API 調査と文書/追補、U1 の設計準備。ただし実装/結合はゲート後。Soak ホストのビルド/負荷は Soak 完遂・集計後（別ホスト可）。

## 3. U0 作業パッケージ（成立性確認を優先）

| WP | 内容 | 成果物 | 完了条件 |
|---|---|---|---|
| U0-W1 | 公開 API 調査: netstack-smoltcp 0.2.5 / smoltcp の受動 listener/accept と能動 connect/initiate、UDP/MTU/バッファ/切断、pinned/musl/Windows | API/制約表（受動/能動を分離）、PoC 設計 | 利用可能API/制約/代替を根拠付きで記録。自作スタック不要の判断 |
| U0-W2 | 受動配送 PoC（PoC-2）: 既存 L4 でサーバー起点接続をクライアントへ届けられるか、最小拡張/クライアント accept ブリッジ/IP パケット搬送の要否。能動外向きは別回帰 | 搬送方式案/プロトコル影響/規模/BLOCKED 判定（受動/能動を分離） | 隔離環境で受動の成立/不成立を実証。任意 IP 搬送は自動承認しない |
| U0-W3 | TUN ブリッジ PoC（PoC-3）: Linux クライアントで受動の受理 TCP/UDP ↔ TUN（MRU/MTU/half-close/回収/特権/経路）。能動は別 | 内容一致/否定/回収の証跡（受動/能動を分離） | クライアント側のみで成立/不成立。サーバー TUN/特権なし |
| U0-W4 | 共通 IP PoC（PoC-4）: 2 端末相当で受動/能動を分け、予約/重複/再割当/切断/旧通信分離/世代 | 所有権/世代の証跡（双方向） | 重複拒否/再利用分離/回収。broker IP 衝突なし。片方の成功を他方に流用しない |
| U0-W5 | VXLAN PoC（PoC-5）: 固定 VTEP/VNI/ルート/MAC で受動の戻り/送信元（TUN着信）と能動の発信を分離（設備あたり） | 戻り/ACL/障害/発信の証跡（受動/能動を分離） | 成立/設備不足 BLOCKED（欠落点明記）。発信は別途 |
| U0-W6 | リスク/成立性レポート/責任者レビュー事項 | `UNIFIED_USERNET_U0_FEASIBILITY.md` 更新/レポート | PASS/BLOCKED/未確定と次フェーズ範囲を明記。要件削除なし |

- 隔離: 専用 worktree/target/ネットワーク/ポート/証跡、dummy 資格情報。Soak ホストでは Soak 完遂・集計までビルド/負荷しない（別ホスト/別承認の隔離環境なら並行可）。既存 Soak 証跡を流用しない。
- 受動/能動の分離: PoC-1〜3/5 は受動（accept/戻り）を中心に、能動（connect/発信）は既存回帰/別試験。PoC-4 は双方向を分けて評価。片方の成功を他方に流用しない。Draft 1.0 の原文はブランチに無いため、継承は `UNIFIED_USERNET_PLAN.md` Appendix A で自己完結化し、R-13 はそれに対応する。
- U0 は実装承認ではない。U1 以降の範囲は U0 レポート/レビューで確定。

## 4. フェーズ計画（U1〜U5）

| Phase | 目的 | 主な作業 | 試験/合格条件 |
|---|---|---|---|
| U1 共通 Gateway | 共通の Gateway/許可判定/中継を統合し、既存発信/外部 relay を維持 | Gateway/ACL/宛先分類/ループバック拒否/積集合/旧構成 OFF の設計・実装・設定 | TCP/UDP 内容一致、拒否/非フォールバック、DNS 実宛先、Gateway 積集合、回収。U-T 既存/新規 |
| U2 SOCKS5 内部/VXLAN 発信 | SOCKS5 内部/VXLAN 発信と外部 relay 回帰 | broker/送信元/許可/VXLAN 経路/外部 relay/ACL | 許可先接続、拒否、VXLAN 発信、外部 relay 回帰、資源/回収 |
| U3 Linux TUN 共通 IP/双方向 | WSTP Linux TUN の共通 IP/許可 TCP/UDP 新規着信/双方向（ABC 6 方向） | クライアント TUN 任意機能（Linux）、受理/ブリッジ、共通 IP、ACL、回収 | ABC 6 方向 TCP/UDP 内容一致、新規着信、IP 所有/再利用/回収、特権/経路分離 |
| U4 VXLAN 双方向 | VXLAN→WSTP TUN 着信と WSTP→VXLAN 発信の統合（ABCD 12 方向） | VXLAN ingress/戻り/送信元、統合 backend、ACL/経路障害 | ABCD 12 方向 TCP/UDP、VXLAN 戻り/非フォールバック/障害、回収 |
| U5 回帰/性能/耐久 | 既存回帰/性能/耐久/非特権 OCI/musl/Windows native/24h 混在 Soak（別候補） | 回帰、ベンチ/資源、Soak（別バイナリ/worktree/証跡）、依存/ライセンス/SBOM | 既存 T 再実施、24h 混在（別候補/別証跡）、RSS/FD/タスク/正常・異常終了、OCI/musl/Windows |

### ABCD 12 方向（U3/U4 の必須）

| 発信元\宛先 | Alice (SSTP) | Bob (SSTP) | Charlie (WSTP TUN) | Dave (VXLAN LAN) |
|---|---|---|---|---|
| Alice | - | 必須 | 必須 | 必須 |
| Bob | 必須 | - | 必須 | 必須 |
| Charlie | 必須 | 必須 | - | 必須 |
| Dave | 必須 | 必須 | 必須 | - |

- 各セル TCP/UDP、応答データ完全一致。既存接続上の応答を逆方向新規着信の成功に数えない。
- 別途: Gateway は A/B/C から許可 TCP/UDP、SOCKS5 単独から Gateway/内部/VXLAN/外部、HTTP CONNECT の TCP。Dave→Gateway は対象外。
- 許可外/非 ready/IP 重複/再割当/鍵失効/VXLAN 経路障害/MTU/半閉塞/タイムアウト/キュー上限/切断後回収。WS/WSS/HTTP(S) Polling 回帰。着信搬送範囲は PoC で明示。未実施は NOT RUN/BLOCKED。

## 5. 試験計画

- 既存: U-T01〜15（認可/回帰/資源回収）を引き継ぎ、T01〜T31/Phase A〜H の関連回帰を維持。PAP/Argon2id/saslauthd/VXLAN の既存試験（T32〜T45）も統合時に再実施。
- 追加: 共通 IP 所有権/世代/再利用/切断分離、ABC/ABCD 新規着信（既存接続の流用禁止）、VXLAN 逆方向/戻り/送信元、経路障害時非フォールバック、半閉塞/バックプレッシャ/キュー/タスク/フロー上限、同時負荷、IP 再利用時の旧状態混入なし、SOCKS5 起点の送信元限界。
- 環境/ビルド: 隔離ネットワーク/専用 worktree/target/ポート/証跡、dummy 資格情報。非特権 OCI（cap-drop ALL/read-only）、musl 静的（PT_INTERP/DT_NEEDED なし）、Windows native（TUN 無効/共通 CLI）。fmt/clippy --locked -D warnings、host/musl 回帰、依存/ライセンス/SBOM、監査。
- Soak: 24h 混在（SSTP/WSTP PAP など）は U5 の別候補/別バイナリ/別 worktree/別証跡。凍結 Soak（07bfb0d/af7083ba）とは別。旧証跡を流用しない。Soak ホストのビルド/負荷は凍結 Soak 完遂・集計後（別ホスト可）。
- 記録: 各試験のコマンド/環境/期待/実測/PASS-FAIL-BLOCKED-NOT RUN/証跡 SHA/未検証。モック/同一実装で実機 PASS にしない。U0 は実装承認ではない。

## 6. 環境/Soak/制約（再掲）

- 凍結 Soak: worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行プロセス/証跡を変更しない。24h Soak は実行中（2026-12-17 00:08 JST 時点 WSTP 108259/SSTP 10825、失敗0、RSS 8056 kB、FD 11、threads 9）。完了/集計まで対象を変えない。
- 別 worktree/target/隔離ネットワーク/コンテナ名/証跡。/tmp tmpfs の大規模ビルド回避、ディスク/メモリ/CPU 余裕確認。
- サーバー非特権/cap-drop ALL/read-only、musl 静的、TUN/TAP/raw/packet/カーネル機能/設定変更なし、サーバー TUN 依存/特権なし。クライアント TUN は Linux 任意/クライアント側明示特権/オペレータ管理経路。
- 認証/Crypto Binding/PPP/IPCP/VXLAN/ACL/SessionGate を弱めない。fail closed。秘密/ペイロードをログに出さない。unsafe 自作なし。
- master 統合/タグ/正式リリース/本番配備は別承認。U0 ゲート/各フェーズの責任者レビューを守る。

## 7. リスク/緩和とレビュー

- 着信搬送が既存 L4 で成立しない: 最小拡張/クライアント accept ブリッジ/IP パケット搬送の選択肢と影響を U0 で評価。任意 IP 搬送は自動承認しない。不成立なら BLOCKED/報告、U1/U2 は継続。
- 共通 IP の所有権/再利用の競合: 世代/予約/切断分離の PoC/試験。競合時は fail closed。
- VXLAN 戻り/設備不足: 隔離対向/管理者ルート。不足は BLOCKED（欠落点）。
- 資源/過負荷/回収: 上限/タイムアウト/セマフォ/JoinSet の既存パターン拡張。試験で確認。
- 依存/ビルド/プラットフォーム: 依存木/CI 検査（サーバー TUN フリー）、musl/Windows ネイティブ、共通 workspace/循環なし。
- Soak/本番への影響: 凍結対象/別候補/別証跡、master/merge/release は別承認。Soak ホストのビルド/負荷は完遂後/別ホスト。
- 責任者レビュー: U0 ゲート、U1 前の搬送/共通 IP 範囲、U3/U4 の TUN/VXLAN 範囲、U5 の Soak 候補。仕様変更/不成立は独断で削除/緩和しない。

## 8. 完了/記録

- 各フェーズ: 設計/作業/試験/証拠/レビュー/コミット/再開点。U0 完了時に書面レポート。U1〜U5 は各合格条件と試験証跡で完了判定。
- 最終: 統合/リリース/配備は別承認。本計画は実装着手前の計画であり、U0/レビュー前のコード変更は行わない。