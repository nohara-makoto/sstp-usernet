# U-NET 既存文書の追補案（未適用）

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0（`eb53834`）／基準: `integration/sstp-wstp @ 9c3c4a1`
- 日付: 2026-12-17
- 状態: 追補**案**（提案）。既存の AGENDA.md / AGENTS.md / EXPERIMENTAL_WSTP_SPEC.md は本稿では変更しない（責任者レビュー/承認後に適用）。製品コード変更なし。凍結 Soak 対象は変更しない。master 統合/タグ/正式リリース/本番配備は別承認。
- 関連: `docs/UNIFIED_USERNET_REVIEW.md`、`docs/UNIFIED_USERNET_DEV_PLAN.md`、`docs/UNIFIED_USERNET_TRACEABILITY.md`、`docs/UNIFIED_USERNET_U0_FEASIBILITY.md`
- 適用ルール: 追補案は提案であり、既存の非目標/安全性/可搬性/Soak 保全を緩和しない。矛盾/不足は記録して責任者判断。Draft 1.0 はブランチに存在しない（Draft 2.0 のみ）ため、参照/継承の根拠は責任者確認。

## 1. AGENDA.md への追補案（新規 §0.2 候補）

### 提案文（抜粋・そのまま貼付可能な形）

```text
#### 0.2 U-NET 統合化計画（Draft 2.0、2026-12-17）

SSTP、WSTP、VXLAN を共通のユーザーモード IPv4 ネットワーク基盤として扱う次期開発計画（Draft 2.0）を登録した。目的は、Draft 1.0 の Gateway/内部発信/外部ソケット中継を維持しつつ、Linux WSTP TUN 端末への共通 IP 割当と許可された TCP/UDP 新規着信、VXLAN 先との双方向通信を追加すること。ABCD 隔離試験で 12 方向 TCP/UDP の疎通とデータ完全一致を確認する。

対象外（今回）: SOCKS5/HTTP CONNECT 単独の新規着信（将来課題）、Windows TUN（当面）、汎用 L2/TAP/任意 IP プロトコル/IPv6/動的 VTEP 学習。サーバー非 root/cap-drop ALL/read-only/musl static、TUN/TAP/raw/packet socket/カーネル PPP/NAT/forwarding 不要、自作 unsafe 禁止、Upstream First、サーバー側の TUN 依存/特権混入禁止、Linux/Windows 共通ソース/CLI/workspace（TUN は Linux クライアント限定の任意機能、Windows TUN は当面無効/将来対応）を維持する。

状態: 設計計画であり、実装/検証は未実施。U0（API/着信/共通 IP/VXLAN 成立性調査）を優先し、U0 ゲート/責任者レビューまで実装しない。既存の凍結 Soak/worktree/バイナリ/Cargo.lock/プロセス/証跡は変更しない。master 統合/タグ/正式リリース/本番配備は別承認。詳細は docs/UNIFIED_USERNET_PLAN.md、レビュー/開発計画/トレーサビリティ/U0 成立性/追補案の各文書を参照。本節は既存の非目標/§10 を置換しない。矛盾/不足は記録し、独断で要件を削除/緩和しない。
```

- 整合: §0.1（WSTP 承認）、§4（非目標）、§10（VXLAN/認証拡張）、§11（判断基準）と整合。U-NET は追加目標であり、既存の非目標を拡大しない。
- 注意: 「実装/検証未実施」「U0 ゲート」「Soak 不変」「別承認」を明記し、承認と実装合格を混同しない。

## 2. AGENTS.md への追補案（新規 §17 候補）

### 提案文（抜粋）

```text
## 17. U-NET 統合化（次期開発サイクル、計画）

2026-12-17 の計画（Draft 2.0）に基づく次期統合。SSTP/WSTP/VXLAN を共通ユーザーモード IPv4 基盤として扱い、Linux WSTP TUN の共通 IP/許可 TCP/UDP 新規着信/双方向、VXLAN 双方向、ABCD 12 方向 TCP/UDP を追加目標とする。SOCKS5 単独着信/Windows TUN/汎用 L2/L3/IPv6/動的 VTEP は対象外。

- 不変条件: サーバー非特権/cap-drop ALL/read-only/musl static、TUN/TAP/raw/packet/カーネル機能/設定変更なし、自作 unsafe/TCP/IP/暗号/恒久 fork なし、Upstream First、サーバー TUN 依存/特権なし、Linux/Windows 共通 source/CLI/workspace（TUN は Linux クライアント限定の任意機能、Windows TUN は当面無効/将来対応）。認証/Crypto Binding/PPP/IPCP/VXLAN 検証/ACL/SessionGate を弱めない。fail closed。
- U0 ゲート: API/着信搬送/クライアント TUN ブリッジ/共通 IP/VXLAN 戻りの成立性調査と隔離 PoC（netstack-smoltcp 0.2.5 の TcpListener/UdpSocket 等の公開 API、自作スタック不要の判断）。U0 レポート/責任者レビューまで U1 以降の実装を開始しない。着信搬送/共通 IP/VXLAN 双方向が不成立なら要件を削除せず BLOCKED/報告し、Gateway/発信は継続。
- フェーズ: U1 共通 Gateway、U2 SOCKS5 内部/VXLAN 発信、U3 Linux TUN 共通 IP/双方向（ABC 6 方向）、U4 VXLAN 双方向（ABCD 12 方向）、U5 回帰/性能/耐久（24h 混在 Soak は別候補/別証跡）。各フェーズの合格条件/試験/資源/回収を計画に従う。既存 U-T01〜15 と T01〜T45 の関連回帰を維持。
- 依存/ビルド: root/wstp の循環依存を作らない。サーバー/統合に TUN 依存/特権を入れない（CI 依存木/ビルド/マーカー検査）。musl 静的/Windows native を維持。未使用コード/依存は保守性優先で許容。
- Soak/環境: 凍結 Soak（worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行/証跡）を変更しない。Soak ホストでは完遂・集計までビルド/負荷試験をしない（別ホスト可）。専用 worktree/target/隔離ネットワーク/証跡、dummy 資格情報。旧 Soak 証跡を新候補に流用しない。
- 管理: 文書ドリブン（設計書/レビュー/計画/対応表/追補案）。仕様変更/不成立は独断で削除/緩和せず責任者へ。master 統合/タグ/正式リリース/本番配備は別承認。実装は U0 ゲート/レビュー後。本節は §15/§16 を置換しない。
```

- 整合: §15（PAP/VXLAN/Soak 保全）、§16（クライアント共通化）と整合。U-NET は追加統合であり、既存の不変条件/Soak 保全を弱めない。
- 注意: U0 は実装承認ではない。24h Soak の候補/証跡は凍結 Soak と別。Windows 実機/VXLAN 対向/実クラスタは未検証/BLOCKED を維持。

## 3. EXPERIMENTAL_WSTP_SPEC.md への追補案（§12.6 または Appendix 候補）

### 提案文（抜粋）

```text
#### 12.6 U-NET WSTP TUN 着信/共通 IP/VXLAN 統合（計画・未実装）

現行の WSTP は L4 通信プロキシ（SOCKS5/HTTP CONNECT）であり、Linux 任意 TUN はクライアント側の発信型 tun2socks 系 PoC（統合クライアントに TUN 実装/依存なし）である。U-NET 計画（Draft 2.0）は、Linux WSTP TUN への共通 IP 割当と許可 TCP/UDP の新規着信、VXLAN との双方向（WSTP→VXLAN 発信、VXLAN→WSTP TUN 着信）を追加目標とする。SOCKS5/HTTP CONNECT 単独の新規着信、Windows TUN、汎用 L2/L3/任意 IP プロトコル/IPv6/動的 VTEP は今回対象外。

U0 で、既存 L4 でサーバー起点接続をクライアントへ届ける方式（L4 拡張/クライアント accept ブリッジ/IP パケット搬送の要否）と、netstack-smoltcp/smoltcp の公開 API、共通 IP 所有権、TUN 送信元/戻り、VXLAN 戻りを隔離 PoC で確認する。搬送方式/プロトコル変更は U0 で決定し、任意 IP パケット搬送への変更を自動承認しない。自作 TCP/IP/暗号/恒久 fork は禁止。サーバー側 TUN/特権/raw/packet/カーネル機能/設定変更は追加しない。クライアント TUN は Linux 限定の任意機能、特権はクライアント側の明示選択/オペレータ管理経路。TUN 不可/搬送不可は fail closed（偽の成功を返さない）。

既存の L4 限定/サーバー非特権/musl 静的/Windows TUN 対象外を維持する。VXLAN は固定 VTEP/VNI/明示経路/静的 MAC/MTU/送受信 ACL/逆方向フロー/既定拒否/ingress_allow を維持し、WSTP TUN 着信のマッピング/戻り/送信元は U0/U4 で検証。SOCKS5 起点は broker 送信元になり得て端末 IP を保証しない（計画どおり）。VXLAN 暗号化は前提としない（保護 underlay 必須）。

状態: 計画であり、実装/検証は未実施。U0 ゲート/責任者レビューまで実装しない。凍結 Soak/worktree/バイナリ/Cargo.lock/証跡は変更しない。master 統合/タグ/正式リリース/本番配備は別承認。本追補は §12.4（発信型/クライアント限定 TUN）と §15.3（VXLAN）を置換せず、整合/未確定を記録する。
```

- 整合: §12.4（Linux TUN 発信型/クライアント限定）、§12.5（Windows 対象外）、§15.3（VXLAN）と整合。L4 限定の既定/非特権/musl を維持し、着信/共通 IP を追加目標として位置付ける。
- 注意: U0 の結果が BLOCKED の場合、要件/既定を変更せず報告。Windows TUN/Winutun/GUI は後続候補のまま。

## 4. 計画文書自体の改訂メモ（任意・提案）

- `docs/UNIFIED_USERNET_PLAN.md` に、本レビュー/開発計画/トレーサビリティ/U0 成立性/追補案へのリンクと、Draft 1.0 がブランチに無いこと/未確定事項の注記を追加する（本文の要求は変更しない）。Revision 履歴に 2026-12-17 を追記。
- または設計書を正本のまま、関連文書から参照する。本文の要件/受け入れ条件は変更しない。

## 5. 適用/レビュー

- 本稿は追補案（未適用）。適用は責任者レビュー/承認後。既存の非目標/安全性/可搬性/Soak 保全を緩和しない。矛盾/不足/Draft 1.0 不在は記録。実装は U0 ゲート/レビュー後。master 統合/タグ/正式リリース/本番配備は別承認。