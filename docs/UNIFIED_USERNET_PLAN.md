# U-NET — SSTP / WSTP / VXLAN ネットワーク統合化計画

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- Draft 2.0 / 2026-12-17
- Draft 1.0 を置換する次期開発設計案。実装・検証は未実施。
- 推奨格納先: docs/UNIFIED_USERNET_PLAN.md
- 基準: integration/sstp-wstp @ 9c3c4a1（着手時に最新 HEAD を確認）
- 専用ブランチ: feature/unified-usernet（衝突時は別名）

## 1. 目的と範囲

SSTP、WSTP、VXLAN を共通のユーザーモード IPv4 ネットワーク基盤として扱う。Draft 1.0 の Gateway・内部発信・外部ソケット中継（Appendix A に再掲）を維持し、Linux WSTP TUN 端末への共通 IP 割当と許可された TCP/UDP 新規着信、VXLAN 先との双方向通信を追加目標とする。SOCKS5/HTTP CONNECT 単独での新規着信は将来課題。Windows TUN は当面対象外。汎用 L2、TAP、任意 IP プロトコル、IPv6、動的 VTEP 学習は対象外。

サーバー非 root、cap-drop ALL、read-only rootfs、musl static、TUN/TAP・raw/packet socket・カーネル PPP/NAT/forwarding 不要、自作 unsafe 禁止、Upstream First を維持する。管理者承認済みの隔離試験と許可されたネットワークだけを対象とする。

## 2. 接続モデル

| 方式 | IP | Gateway | 内部発信 | 新規着信 | VXLAN 発信 | VXLAN 着信 |
|---|---|---|---|---|---|---|
| SSTP | 共通プール | TCP/UDP | TCP/UDP | 許可時 | 許可時 | 許可時 |
| WSTP SOCKS5 | 不要 | TCP/UDP | TCP/UDP | 対象外 | 許可時 | 対象外 |
| WSTP HTTP CONNECT | 不要 | TCP | TCP | 対象外 | 許可時 TCP | 対象外 |
| WSTP Linux TUN | 共通プール | TCP/UDP | TCP/UDP | 許可時 | 許可時 | 許可時 |

全経路で認証・明示認可を前提とする。SSTP 内部 ICMP は既存仕様を維持。WSTP ICMP は今回必須にしない。外部通信は既存ソケット再生成を維持し、全フローのパケット化を要求しない。

## 3. 論理構成

```mermaid
flowchart TB
 A[Alice SSTP .101] <--> R[Unified Usernet Router]
 B[Bob SSTP .102] <--> R
 C[Charlie WSTP TUN .103] <--> W[Authenticated WSTP endpoint]
 W <--> R
 P[SOCKS5 / HTTP CONNECT] --> D[Destination policy]
 W --> D
 D --> R
 D --> G[Gateway .1 / approved local sockets]
 D --> N[Existing OS socket relay]
 R --> G
 R --> N
 R <--> V[Existing userspace VXLAN uplink]
 V <--> E[Dave 192.168.50.10]
```

例: 10.100.0.0/24、Gateway .1、broker .2、Alice .101、Bob .102、Charlie .103。値は例示であり固定仕様ではない。VXLAN は別サブネットへの L3 ルーティングであり、同一 Ethernet セグメントではない。

## 4. 共通アドレス・認可・経路

既存 Router、IpAllocator、SessionRegistry、Gateway、ACL、VXLAN の責務を再利用する。SSTP の SessionGate は一切弱めず、WSTP TUN の認証済み endpoint は別の readiness 条件を持つ設計とする。共通 IP 所有権は認証主体と生存中の予約・世代に結び付け、重複・再利用・切断時の旧通信混入を防ぐ。SOCKS5 専用 broker IP は必要な場合のみ予約し、動的/固定 IP と衝突させない。

宛先分類は明示拒否、Gateway、仮想サブネット、VXLAN 制御リンク禁止、明示 VXLAN 経路、通常外部経路の順で整合させる。未割当、非 ready、拒否、経路障害を外部 OS ソケットへフォールバックしない。DNS 解決後の実宛先を認可する。Gateway は既存ポート許可とユーザー別許可の積集合。明示 deny は変換前後とも優先。統合時の直接 loopback 中継は拒否し、許可 Gateway に移行する。統合有効時の外部 ACL は既存の共有 ACL（Draft 1.0 由来は Appendix A に再掲）と WSTP ACL の積集合を維持する。旧構成は既定 OFF で互換維持。

端末間の新規接続は global client_to_client と主体・宛先・プロトコル・ポートの明示許可を満たすこと。WSTP 着信はクライアント側の明示許可も必要。VXLAN からの新規着信は既存 ingress_allow と対象端末の許可を満たすこと。既存の SSTP 認証、Crypto Binding、PPP、IPCP、外部認証、VXLAN の検証を弱めない。鍵失効、ユーザー無効化、許可変更、切断時に対象通信を終了する。

## 5. 成立性確認と実装境界

現行 WSTP は L4 中継、現行 TUN PoC は発信型 tun2socks であり、新規着信や共通 IP 割当は実装済みではない。TUN の存在だけで着信は成立しない。既存 netstack-smoltcp / smoltcp とクライアント側ライブラリの公開 API を調査し、許可された TCP/UDP 双方向接続、IP 所有権、着信受理、切断、MRU/MTU の成立性を小規模隔離 PoC で確認する。

具体的な着信搬送方式と必要なプロトコル変更は U0 の設計レビューで決定する。既存の L4 限定仕様との整合が必要であり、任意 IP パケット搬送への変更を自動承認しない。独自 TCP/IP スタックや暗号の実装、恒久 fork は禁止。成立しない場合は BLOCKED として責任者へ報告し、Gateway と既存発信機能の開発は継続可能。

root crate と wstp crate の循環依存を作らない。既存の外部 relay を保持し、内部接続だけ必要な仮想スタックを利用する。WSTP-only では Gateway/外部中継を維持し、必要な統合 backend がない設定は拒否する。Linux/Windows 共通ソース・CLI・workspace を維持し、TUN 依存は Linux クライアント限定の任意機能とする。

## 6. VXLAN 統合

既存固定 VTEP/VNI、明示経路、静的 MAC、MTU、送受信 ACL、逆方向フロー管理を維持する。WSTP から許可 VXLAN 宛先への接続と、VXLAN 側から許可 WSTP TUN 端末への新規着信を追加目標とする。SOCKS5 起点は broker の送信元となり得るため、端末固有 IP の保持を保証しない。TUN 端末の送信元 IP と戻り経路の整合は PoC で確認する。VXLAN 対向の戻り経路は管理者が設定する。VXLAN 自体に暗号化機能があるとはみなさず、承認済み保護 underlay を前提とする。

## 7. ABCD Integration Test

隔離された試験ネットワークで Alice (SSTP1)、Bob (SSTP2)、Charlie (WSTP Linux TUN)、Dave (VXLAN 側 LAN) を同時稼働させる。各端末に試験用 TCP/UDP サービスを置き、許可された全 12 方向の新規接続と応答データ完全一致を確認する。単なる既存接続上の応答を逆方向新規着信の成功と数えない。

| 発信元 / 宛先 | Alice | Bob | Charlie | Dave |
|---|---|---|---|---|
| Alice | - | 必須 | 必須 | 必須 |
| Bob | 必須 | - | 必須 | 必須 |
| Charlie | 必須 | 必須 | - | 必須 |
| Dave | 必須 | 必須 | 必須 | - |

各セル TCP/UDP。Gateway は A/B/C から許可 TCP/UDP、SOCKS5 単独から Gateway/内部/VXLAN/外部、HTTP CONNECT の TCP を別途確認。Dave から Gateway の新規接続は対象外。許可外通信、非 ready、IP 重複・再割当、鍵失効、VXLAN 経路障害、MTU、半閉塞、タイムアウト、キュー上限、切断後回収も確認。WS/WSS/HTTP(S) Polling の既存回帰を保持し、着信対応の搬送範囲は PoC で明示する。未実施は NOT RUN/BLOCKED。

## 8. 開発段階

| Phase | 内容 | 合格条件 |
|---|---|---|
| U0 | API・着信・IP 管理・VXLAN 成立性調査 | 根拠、隔離 PoC、仕様レビュー |
| U1 | 共通 Gateway | TCP/UDP 内容一致、拒否試験 |
| U2 | SOCKS5 内部/VXLAN 発信 | 許可先への接続、外部 relay 回帰 |
| U3 | Linux TUN 共通 IP・双方向通信 | ABC 全6方向 TCP/UDP |
| U4 | VXLAN 双方向統合 | ABCD 全12方向 TCP/UDP |
| U5 | 回帰・性能・耐久 | 非特権 OCI、musl、Windows native、24h 混在 Soak |

Appendix A に明示する継承要件（Draft 1.0 の U-T01〜15 の認可・回帰・資源回収条件を、ブランチに無い原文の代わりに範囲/受け入れを再定義し、リポジトリ内の試験/証跡に対応付ける）を引き継ぐ。追加試験として共通 IP 所有権、ABC/ABCD 新規着信、VXLAN 逆方向、経路障害時の非フォールバック、同時負荷を必須とする。外部 relay の性能比較、RSS/FD/タスク数、正常/異常終了の記録を残す。旧 Soak の証跡を新候補の合格に転用しない。

## 9. 開発管理・責任者レビュー

既存の凍結 worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行プロセス、証跡を変更しない。専用 worktree/target/隔離ネットワークで実施。AGENDA.md、AGENTS.md、EXPERIMENTAL_WSTP_SPEC.md の追補案を作り、従来の L4 限定仕様との整合をレビューする。master merge、正式タグ、リリース、配備は別承認。GitHub Issue は重複を避けて親子管理する。

設計上の未確定事項: 着信搬送方式、既存ライブラリの能動接続/着信 API、共通 IP 予約の具体的実装、TUN の送信元保持、VXLAN 戻り経路、資源上限。実装前に検証する。SOCKS5 単独の着信、Windows TUN、汎用 L3/L2 は今回の対象外。

Draft 1.0 は本ブランチに存在しない。本計画（Draft 2.0）と以下の Appendix A で、継承する挙動/要求と試験を自己完結させる。Draft 1.0 の原文に依存する追跡は行わない。対応付けが不明な項目は責任者レビュー事項とし、要件を削除しない。

## Appendix A. Draft 1.0 由来の継承要件/試験（Draft 2.0 自己完結）

### A.1 継承する挙動/要求

| 継承項目 | Draft 2.0 での再掲/受け入れ | リポジトリ内の根拠/対応 | 状態 |
|---|---|---|---|
| Gateway/内部発信/外部ソケット中継 | 維持。Gateway は既存ポート許可×ユーザー別許可、deny 優先、loopback 拒否、OFF 既定。外部は新規 OS ソケット生成（TCP/UDP）、ICMP Echo は Ping Socket 可時。SSTP SessionGate は弱めない | AGENTS §5/§6/§10.3/§15.3、src/router.rs, src/usernet.rs, src/vxlan.rs、既存 soak/CI | 既存/維持 |
| U-T01〜15（認可/回帰/資源回収） | 認証/認可、Crypto Binding/PPP/IPCP、ACL/非 ready 拒否、資源上限/回収、既存回帰。原文はブランチに無いため、本表で範囲/受け入れを再定義 | AGENTS T01〜T45、tests/*、CI（feature-check/main）、既存 Soak 証跡（凍結 Soak は別） | 継承（自己完結化） |
| VXLAN/Phase A〜H 関連 | 固定 VTEP/VNI/経路/ACL/戻り、既定拒否/ingress_allow、既存試験の回帰 | AGENTS §15.3/§15.4（T40〜T42/Phase 10） | 既存/維持 |
| 追加試験（Draft 2.0） | 共通 IP 所有権/世代、ABC/ABCD 新規着信、VXLAN 逆方向/戻り、経路障害時非フォールバック、同時負荷、ABCD 12 方向 TCP/UDP | 本計画 §7/§8、`UNIFIED_USERNET_TRACEABILITY.md` | 計画 |

### A.2 追跡ルール

- R-01〜R-15/P-01〜P-05/A-01〜A-07 は、本計画の節と本 Appendix A、または `UNIFIED_USERNET_TRACEABILITY.md` に対応付ける。Draft 1.0 の原文を必要としない。
- U-T01〜15 の個別原文が無いため、A.1 の範囲/受け入れを正本とする。原文と差異が判明した場合は要件を削除せず、責任者レビューで差分/追加を判断する。
- 既存 Soak（07bfb0d/af7083ba/Cargo.lock/実行/証跡）は継承の証跡として参照するが、新候補の合格には流用しない。
