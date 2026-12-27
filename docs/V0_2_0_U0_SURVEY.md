# V0.2.0 U0 — コネクター・共通ルーター・Ethernet側の現状調査 (review 8124263825)

- 対象: branch `fix/r41-abnormal-close-reconnect` (本書追加時のHEADはコミットメッセージに記載)。
- 基準: [V0_2_0_USERNET_INTEGRATION.md](V0_2_0_USERNET_INTEGRATION.md)（291f51cb の blob 2b86e845… を無変更収載、`git hash-object` 一致確認済み）と AGENTS.md §6/§15。
- 本書はU0の調査・fixture実測の記録であり、U1以降の実装完了を意味しない。

## 1. 入口別の現存機能・未実装・未測定・設計判断

### 1.1 SSTP / PPP（本体サーバー）— 実装あり

- 経路: `src/serve.rs`（TCP/TLS受付 → SSTP → PPP）→ `src/router.rs::Router::route()`（唯一のIPv4検証・分類点）→ `Route::{Internal, GatewayLocal, External, Vxlan, Dropped}`。
- 認証: MS-CHAPv2 既存 + PAP/Argon2id/saslauthd (§15, `src/pap_auth` 相当の `tests/pap_auth.rs`, `src/saslauthd.rs`)。
- セッション管理: `src/session.rs`（`SessionGate::network_ready`, `IpAllocator`, `SessionRegistry` 世代照合 `deliver_if_current`）、`src/ipam.rs`。
- 外部NAT: `src/usernet.rs`（セッション別 netstack-smoltcp + 非特権ICMP Echo）。
- 仮想GW: `Route::GatewayLocal`（明示許可ポートのみ127.0.0.1へリレー。`tests/gateway_invalid_pkt.rs`, `tests/gateway_stress.rs`, `tests/gateway_windows_syn.rs` は実TLS/TCPで検証）。
- 試験: `tests/router_integration.rs`, `tests/usernet_integration.rs`, `tests/icmp_echo.rs`, `tests/session_teardown.rs`, `tests/tcp_flow_limit.rs`, `tests/udp_flow_limit.rs`, `tests/ratelimit.rs`, `tests/mru_mtu.rs` ほか。多くは実TLS/SSTP/PPPフルパス。
- 設計判断: 検証は `route()` の一点に集約、fail-closed、フラグメント破棄、詐称送信元破棄。

### 1.2 共通IPv4ルーター/セッション管理 — PPP入口専用のまま

- 現存: `Router::register(sid, ip, recv_mru, inbound_mru, tx, gate)` はPPPセッション前提（SID+`SessionGate`+PPP送信チャネル）。IP所有権は `by_ip`/`eps` 表、切断は `Registration` のDrop、配送は `deliver_to_session`（IP再利用競合対策 P2a）。
- 未実装: WSTP/SOCKS5入口のために「所有者・権限・世代」を抽象化した共通登録APIは存在しない。U1（共通宛先判定と所有者管理）はここから着手する必要がある。
- 設計判断: 既存PPP経路の挙動・設定を変えずに登録経路を一般化することが U1 の設計条件（本書 §3 提案）。

### 1.3 WSTP — 独立crate、仮想IPv4経路は未接続 (U2 未実装)

- 現存: `wstp/`（Engine.IO v4 WS + Long Polling、内部TLS 1.3 RPK、`relay.rs`/`relay_credit.rs` の直接egressリレー、`socks5.rs` E1フロント（CONNECTのみ・loopback・no-auth）、`users.rs` ストア、per-user制限、終了系はR40〜R42で計測済み）。
- 仮想GWリレー: `GatewayConfig` による127.0.0.1ローカルサービスへのリレー（`wstp/tests/gateway_relay.rs` 7試験）は存在するが、これは宛先ポートの許可制御であって仮想IPv4アドレスの付与・内部転送ではない。
- 未実装: WSTPセッションへの仮想IP割当、`sstp_usernet` 側ルーター/内部端末への経路。`wstp/src/lib.rs` は「independent of the SSTP product」を明言し、`sstp_usernet` への依存は現状ゼロ（逆依存も無し）。
- 設計判断: 統合は意図的に未実装（E0実験の独立性）。U2での接続方法（lib依存追加か共有crate抽出か）は別途判断が必要。

### 1.4 Linuxクライアント（client crate）— C1 PoC、TUN未実装

- 現存: `client/`（プロファイル検証、fail-closedセッション、`proxy.rs` の SOCKS5 CONNECT + HTTP CONNECT loopbackフロント、`tcp_stack.rs`/`datapath.rs` のアクティブ smoltcp TCP スタック、自己試験）。
- 未実装: TUNフロント。`client/src/lib.rs` 冒頭で「No network connection, TUN, OS route/DNS changes … implemented or claimed」と明記。設計書 `docs/C2_TUN_INTEGRATION_DESIGN_20261219.md` のみ存在。
- 設計判断: C1は研究PoCの位置づけ。Bob/Charlieの「WSTP/クライアントTUN」構成は TUN 実装が前提であり、本リリース要件（内部L2含む）に対し未実装。

### 1.5 SOCKS5サーバー入口 (U3, Charlie) — 未実装

- 現存のSOCKS5コードはすべてクライアント側フロント（`client/src/proxy.rs`、`wstp/src/socks5.rs` E1）。サーバーがSOCKS5をlistenし、認証済み利用者のCONNECT/UDP ASSOCIATEを共通宛先判定・仮想ネットワーク側へ渡す機能は存在しない。
- 仕様のCharlie（SOCKS5構成）はU3の対象。未実装・未測定。

### 1.6 VXLAN / Ethernet L2 — L3往復のみ、内部L2スイッチ未実装

- 現存: `src/vxlan.rs` Phase 10a codec（VXLAN 8B + Ethernet II + IPv4/最小ARP）、10b `VxlanUplink`（UDP socket、`serve.rs` で spawn、`Route::Vxlan`、ingress検証・ACL、inner MTU計算、ARP応答）。試験: `tests/vxlan_integration.rs`（mock VTEP往復・非route漏えいなし）、`tests/vxlan_external.rs`、`tests/vxlan_real.rs`、unit `arp_reply_roundtrip`。
- 未実装: 仕様§2の内部L2（同一L2区間の複数Ethernetポート、VNI別MAC学習/FDB上限・期限、未知ユニキャスト・ブロードキャストの転送範囲）。現状は単一固定VTEPのL3往復 + リンク制御用最小ARPのみ。
- 設計判断: 単一VTEP/単一VNI（§15.3）。**単一VTEPへのL3接続だけではL2統合合格としない**（仕様§2・review指示どおり）。内部L2は本リリースの必須要件であり未実装。

## 2. U0 fixture 実測 — 通常の内部データ交換（既存試験の再現）

- 選定: `tests/router_integration.rs::two_sessions_internal_ipv4`（実TLS/SSTP/PPPセッション2本を同一 serve インスタンスに接続し、共通ルーターで内部転送する既存の最小フルパスfixture。新規コード無し）。
- 実行コマンド（3回連続、同一条件）:
  `cargo test --locked -p sstp-usernet --test router_integration two_sessions_internal_ipv4`
- 実測: 3/3 PASS（1 passed; 0 failed、所要 0.71s / 0.78s / 0.71s、exit 0）。
- 実際に使われた経路: alice/bob とも実init生成テストCA・実MS-CHAPv2・実IPCPで仮想IPを受ける → alice発のIPv4は `Router::route()` → `Route::Internal` → bobのPPPへ配送。外部ソケット不使用。
- 実際の受信（期待値と区別して記録）:
  - alice→仮想GW ICMP Echo: aliceのPPP上で Echo Reply を受信（src=10.100.0.1, id=0x1234, seq=0x5678, 56B payload 保持、checksum検証ok）。
  - alice→bob ICMP Echo: bob側で src=ip_a, dst=ip_b, TTL=63（1減算）, checksum ok を受信。bob→alice応答も alice 側で同一内容で受信。
  - alice→bob 内部UDP・内部TCP: bob側で各ペイロード（"udp-internal"/"tcp-internal"）を受信、TTL=63。
  - 詐称送信元（src=bob IPをaliceが使用）: bobの読取300ms timeoutにより「配送無し」を観測（アサーションは非配送の観測であり、破棄カウンタの読取ではない）。
- 本実測が証明する範囲: PPP/SSTP入口のL3内部転送・仮想GW応答のみ。WSTP/SOCKS5/TUN の参加、Ethernet L2 区間、外部NAT、複数同時大量転送は証明外。

## 3. U1 の最初の小さな実装単位（提案）

仕様§4 U1「共通宛先判定と所有者管理を既存ルーターに接続」の出口条件（メモリ内2端末で転送・禁止・切断後IP再利用・旧応答破棄の自動試験）に対し、最初の単位として次を提案する。

1. `Router::register` の一般化: PPP依存（`mpsc::Sender<Vec<u8>>` へのPPPフレーム配送）を保ちつつ、入口種別（PPP / 将来のWSTP・SOCKS5）と所有者（利用者名）を登録メタデータに追加。既存PPP経路の呼出・挙動は無変更。
2. メモリ内2端末fixture（新規unit試験）: 入口種別を模した2端末で (a) 通常IPv4転送、(b) 未登録・詐称・禁止宛先の拒否、(c) 切断→IP再利用→旧世代応答の破棄（`deliver_if_current`/`deliver_to_session` の世代照合）を自動試験。
3. U2の準備: WSTP側からこの一般化登録APIを呼ぶ統合点の設計（lib依存の向き）は本単位の完了後に別判断。

U1着手前に本提案の採否をreviewで確認することが望ましい（本reviewの指示は「提案し、実測があれば報告」まで）。

## 4. 未達・未測定の集計

- U2 (WSTP↔仮想IP): 未実装（§1.3）。
- U3 (SOCKS5サーバー入口・仮想GW統合・外部NAT接続): 未実装（§1.5、§1.1のGWはPPP入口のみで個別許可ポート制）。
- U4 (VXLAN対向): L3往復は実装済み・mock VTEP試験あり、実対向VTEP相互運用は `tests/vxlan_real.rs` の実行条件依存で今回未実施。
- 内部L2（Ethernet複数ポート/FDB/MAC学習）: 未実装、リリース必須要件。
- クライアントTUN: 未実装（C1 PoC、C2設計書のみ）。
- R41〜R44の残課題は [V0_2_0_RELEASE_TRACKER.md](V0_2_0_RELEASE_TRACKER.md) のU0〜U5/R41〜R44節に集約した。
