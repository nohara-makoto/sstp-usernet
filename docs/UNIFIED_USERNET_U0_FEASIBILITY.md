# U-NET U0 成立性確認（設計レビュー優先）

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0（`eb53834`）
- 基準: `integration/sstp-wstp @ 9c3c4a1`
- 日付: 2026-12-17
- 状態: 2026-12-17 U0 実行（PoC-1/2/4 実施、PoC-3/5 BLOCKED/NOT RUN）。詳細は `docs/u0/U0_REPORT.md`。製品コード/仕様変更なし。凍結Soakは不変。
- 位置づけ: U-NET計画 §5 の U0（API・着信・IP管理・VXLAN 成立性調査）を、実装着手前の判断材料として具体化したもの。U0は実装の承認ではない。

## 1. U0の目的と問い

U0の目的は、WSTP Linux TUN 端末への共通 IP 割当と許可された TCP/UDP 新規着信、VXLAN との双方向通信が、既存の非特権・ユーザーモード・Upstream First の制約下で成立するか否かを、根拠付きで判定すること。成立しない場合は要件を削除せず、BLOCKED として責任者へ報告し、Gateway と既存発信機能の開発を継続できるようにする。

主な問い:

- Q1 着信搬送: 既存 WSTP トランスポート（L4）で、サーバー起点の TCP/UDP 接続を WSTP Linux TUN クライアントへ届ける方式は何か。IP パケット搬送への変更は必要か、許容範囲は何か。
- Q2 ライブラリ API: `netstack-smoltcp` / `smoltcp` の公開 API で、着信 TCP/UDP、IP 所有権、MRU/MTU、切断を隔離環境で実証できるか。pinned バージョン・musl 静的・Windows ネイティブで確認できるか。
- Q3 共通 IP: SSTP/WSTP TUN/VXLAN で共通の IP 所有権・予約・世代・再利用・切断分離を実装できるか。SOCKS5 専用 broker IP との衝突を避けられるか。
- Q4 TUN 送信元/戻り: TUN 端末の送信元 IP と戻り経路を保持できるか。SOCKS5 起点は broker 送信元になり得るため、端末固有 IP を保証しない設計と整合するか。
- Q5 VXLAN 戻り: 固定 VTEP/VNI/ルート/MAC の既存仕様に、WSTP TUN 端末への戻りと WSTP→VXLAN 発信を追加できるか。underlay/ACL/戻りルートは管理者設定のままで成立するか。
- Q6 資源/上限/回収: 着信・フロー・キュー・タスク・セッションの上限と、切断/再割当/経路障害時の非フォールバック/回収を既存方式で拡張できるか。

## 2. 既存の事実（根拠）

### 2.1 netstack-smoltcp 0.2.5 の着信 API

- `StackBuilder::build()` は `enable_tcp` 有効時、`(Stack, Option<Runner>, Option<UdpSocket>, Option<TcpListener>)` を返す（`netstack-smoltcp-0.2.5/src/stack.rs`）。
- `TcpListener` は `Stream<Item = (TcpStream, SocketAddr local, SocketAddr remote)>`（同 `src/tcp.rs`）。インターフェースは any-IP、デフォルトルート `0.0.0.0/32` 相当（`0.0.0.0:1`）、MTU/送受信バッファ設定可能。
- 現行 `src/usernet.rs` は `enable_tcp(true)` でこの listener を生成し、`tcp_relay` で受理、`tcp_conn` で目的の OS ソケットへ新規 `TcpStream::connect` して中継する（Gateway ポートは `127.0.0.1` へ変換、ACL 判定あり）。つまり「スタック側で TCP を終端し、外部へ新規ソケットを生成する」既存の利用がある。
- これは TCP の終端/中継プリミティブの存在を示す。ただし、WSTP トランスポート越しにサーバー起点の接続をクライアントへ届ける仕組み、クライアント TUN への橋渡し、共通 IP 所有権は未実装。

### 2.2 WSTP の現状

- WSTP は L4 通信プロキシ（SOCKS5 / HTTP CONNECT）。クライアントは外向き。サーバーに TUN/TAP・raw IP・パケット転送はない（`EXPERIMENTAL_WSTP_SPEC.md` §12.4）。
- Linux 任意 TUN は研究ツリーの `tun2socks` 系 PoC（発信型）。統合リポジトリのクライアントに TUN 実装/依存はない。Windows TUN は対象外（`EXPERIMENTAL_WSTP_SPEC.md` §12.4/後続候補）。
- したがって「TUN があること」だけでは新規着信は成立しない（計画 §5 の明記どおり）。

### 2.3 VXLAN の現状（AGENTS.md §15.3）

- 固定 VTEP/VNI、通常 UDP ソケット、内側 Ethernet/IPv4、TTL 減算/チェックサム/MTU、`ingress_allow` 既定空、外部新規着信既定拒否、戻りルートは管理者設定。
- VPN→VXLAN は初期 TCP/UDP/ICMP Echo、VXLAN→VPN は固定対向/MAC/VNI/送信元 CIDR/ACL/有効セッション/割当 IP を検証。WSTP TUN 端末向けの着信/送信元保持は未実装。
- VXLAN 自体に暗号化は前提としない（保護された underlay 必須）。

### 2.4 共通 IP の現状

- SSTP 側に `IpAllocator`/`SessionRegistry`/Router/Gateway/ACL がある。WSTP TUN/VXLAN と共有する共通アロケータ/所有権/世代は未実装。計画は共通 IP 所有権を認証主体・生存予約・世代に結び付けることを要求。

### 2.5 受動（TCP Listener/accept）と能動（connect/initiate）の区別

U0では「受動接続」と「能動接続」を分離して評価し、片方の成功を他方の成立に数えない。

| 種別 | 意味 | 既存の事実/API | U0での扱い/試験 |
|---|---|---|---|
| 受動（リッスン/accept） | スタック/終端が到着した接続を受け付ける（サーバー→クライアント、VXLAN→TUN の新規着信） | netstack-smoltcp 0.2.5 の `TcpListener`（`Stream<(TcpStream, local, remote)>`、`enable_tcp` 時）。現行 usernet は `tcp_relay` でスタック側の受理を行う | PoC-1（スタックの受動 accept）、PoC-2（WSTP越しにサーバー起点接続をクライアントへ受動配送）、PoC-3（受理→TUNブリッジ）、PoC-5（VXLAN戻り→TUN）。新規フロー/サーバー起点で試験し、既存接続の応答を着信成功に数えない |
| 能動（connect/initiate） | スタック/クライアントが許可先へ新規接続を開始（発信/VXLAN発信/外部relay） | `tcp_conn` の OS `TcpStream::connect`、WSTPクライアントの SOCKS5/HTTP CONNECT 外向き、WSTP→VXLAN 発信 | 既存の能動外向き回帰（U2/U5）と WSTP→VXLAN 発信の別試験。受動着信の成立根拠に流用しない |

## 3. 成立性評価（問い別）

- Q1 着信搬送: 受動（サーバー起点の着信）と能動（発信）を分ける。受動はスタックの `TcpListener`/accept が存在（2.1/2.5）が、WSTP トランスポートでサーバー起点接続をクライアントへ届ける方式が未解決。能動は `tcp_conn` の OS connect/WSTP SOCKS5/HTTP CONNECT 外向きで既存の回帰対象。受動の選択肢は (a) 既存 L4 リレーの逆方向/リスナー機能、(b) クライアント側 accept ブリッジ（トランスポートが接続を届け、クライアントが受けて TUN へ）、(c) IP パケット搬送（計画は自動承認しない、より大きなプロトコル変更）。U0 で受動/能動を分離して決定する。UDP はデータグラム/フロー単位で着信受理しやすいが、送信元/戻り/期限の検証が必須。
- Q2 ライブラリ API: 受動の listener/accept API（`TcpListener`/UDP）と能動の connect/initiate API（OS `TcpStream::connect`/スタックの initiate）を分けて確認する。`netstack-smoltcp` 0.2.5 の listener/UDP は確認済み。`smoltcp` 直接の listener/accept/connect API は別途確認し、netstack 経由で足りるかを判断する。pinned バージョン、musl 静的、Windows ネイティブでのビルド/動作を確認する。
- Q3 共通 IP: 設計は可能（認証主体・生存予約・世代・重複/再利用/切断分離）。実装/ハーネス PoC が必要。SOCKS5 専用 broker IP は必要な場合のみ予約し、動的/固定と衝突させない。
- Q4 TUN 送信元/戻り: クライアント側で local/remote とフロー/世代を保持し、戻り経路を整合する。SOCKS5 起点は broker 送信元になり得るため端末 IP を保証しない（設計どおり）。TUN は TCP/UDP フロー変換であり、任意 IP パケット全般ではない（計画の範囲と整合）。
- Q5 VXLAN 戻り: 固定 VTEP/VNI/ルート/MAC/ACL は既存。WSTP TUN 端末への戻りは Q1 の着信搬送に依存。設備が無い場合は BLOCKED（欠落点を明記）。
- Q6 資源/上限/回収: 既存のセッション/フロー/キュー/タスク上限と回収パターンを流用し、着信/新規フロー/逆方向フローへ拡張。fail closed、経路障害時の NAT/外部ソケットへのフォールバック禁止。

## 4. U0 PoC 計画（隔離・製品変更なし）

| PoC | 目的（受動/能動の別） | 方法（概要） | 合格条件 | 失敗時 |
|---|---|---|---|---|
| PoC-1 | netstack 受動 TCP accept の実証（能動は別回帰） | 隔離ハーネスで `StackBuilder`（enable_tcp）の `TcpListener` を受理し、接続/データ/切断/半閉塞/上限を確認。能動の connect/initiate は別試験 | 受動 accept の API/挙動/資源/回収が想定どおり。pinned バージョン/musl で再現 | ライブラリ/API の制約を記録し、代替（smoltcp 直接等）を U0 で比較。独断の自作スタックは禁止 |
| PoC-2 | WSTP トランスポートの受動配送（サーバー起点）。能動外向きは別回帰 | 既存 L4 でサーバー起点接続をクライアントへ受動配送できるか、最小拡張が要るかを試験。届いた接続をクライアント側 listener/TUN ブリッジへ渡す。能動（WSTP→VXLAN/外部relay）は別回帰 | 受動配送の成立/不成立を実証。可能なら実装方針を確定、不可なら必要プロトコル/搬送変更の規模と案を文書化し BLOCKED/責任者報告。能動は既存回帰で確認 | 任意 IP パケット搬送への変更は自動承認しない。Gateway/発信は継続 |
| PoC-3 | Linux TUN ↔ 受動受理接続ブリッジ（能動は別） | クライアント側で受理した（受動）TCP/UDP を TUN へ変換（MRU/MTU、half-close、回収）。能動の TUN 発信は別。特権/経路はクライアント側/オペレータ管理 | 受動ブリッジの TCP/UDP 内容一致、切断/再利用/回収、ACL/特権の否定。能動は別試験 | TUN 不可は fail closed。サーバー側 TUN/特権は追加しない |
| PoC-4 | 共通 IP 予約/所有/世代（受動着信/能動発信を分離） | 2 端末相当（SSTP/WSTP TUN のハーネス）で、受動着信と能動発信のそれぞれについて予約/重複/再割当/切断/旧通信混入を試験 | 双方向で重複拒否、再利用時の旧状態分離、所有権/世代の整合。片方の成功を他方に流用しない | 設計/実装を BLOCKED/報告。要件は削除しない |
| PoC-5 | VXLAN 固定戻り（受動→TUN）と WSTP→VXLAN 発信（能動）の分離 | 固定 VTEP/VNI/ルート/MAC の隔離環境で、受動の戻り/送信元保持（TUN着信）と能動の発信を別々に確認（設備あたり） | 受動戻り/能動発信それぞれの成立、ACL/障害時非フォールバック。設備不足は BLOCKED（欠落点明記） | 設備不足は BLOCKED（欠落点明記）。VXLAN 発信は別途 |

共通: 専用 worktree/target/隔離ネットワーク/ポート/証跡、dummy 資格情報、Soak ホストでは Soak 完遂・集計までビルド/負荷試験をしない（別ホスト/別承認の隔離環境なら並行可）、既存 Soak 証跡を新候補の合格に流用しない。各 PoC は受動/能動を分けて PASS/BLOCKED/NOT RUN と根拠を残し、能動の成功を受動の成立に流用しない。

### 4.1 U0 実行結果（2026-12-17）

- PoC-1 受動 TCP accept（netstack-smoltcp 0.2.5 + TUN-rs、TUN 10.10.10.2/24、クライアント 10.10.10.9→10.10.10.1:8080、エコー）: **PASS**（`PASS1`/`ECHO_DONE`/`CLIENT_OK`）。受動（listener/accept）の実証。能動は別。
- PoC-2 WSTP: 能動外向き（クライアント SOCKS5 → server relay → ローカル HTTP、`poc2-hello`）**PASS**。受動（サーバー→クライアント）は現行 L4/CLI に経路なしで **NOT_RUN/BLOCKED**（プロトコル/搬送拡張は提案のみ）。
- PoC-3 TUN ↔ 受理接続ブリッジ: **BLOCKED/NOT RUN**（ストリーム↔IP パケット変換/能動方向の設計・プロトタイプ未了。PoC-1 は受動 accept/TUN 輸送を実証）。
- PoC-4 共通 IP 論理ハーネス: **PASS 14/14**（受動/能動分離、重複/世代/再利用/旧フロー拒否、broker/失効/新規セッション）。
- PoC-5 VXLAN 戻り → WSTP TUN: **BLOCKED/NOT RUN**（VXLAN 対向/underlay/WSTP TUN 端末/戻り経路が未整備/未実装）。
- 詳細/証跡: `docs/u0/U0_REPORT.md`、`docs/u0/evidence/`、`docs/u0/harnesses/`。Soak は不変（01:06 JST 時点 130589/13058、失敗0、RSS 8056 kB、FD 11、threads 9）。製品コード/仕様変更なし。プロトコル変更は提案のみ、採用は責任者レビュー後。

## 5. U0 完了/判定ゲート

U0 は書面の成立性レポート（根拠、限界、BLOCKED/責任者レビュー事項、PoC 結果）で完了とする。U0 は実装承認ではない。U1 Gateway/既存発信は継続可能。着信/共通 IP/VXLAN 双方向が不成立の場合、要件を削除せず BLOCKED/報告し、責任者の判断を仰ぐ。U0 の結果は U1〜U5 の計画/試験に反映する。

## 6. 制約/禁止

- 自作 TCP/IP スタック/暗号、恒久 fork、upstream 無断改変なし。Upstream First/無改変を維持。
- サーバー側 TUN/TAP、raw/packet socket、追加 Capability、カーネル機能/設定変更なし。クライアント TUN は Linux 限定の任意機能、特権はクライアント側の明示選択/オペレータ管理。
- 認証/Crypto Binding/PPP/IPCP/VXLAN 検証/ACL を弱めない。fail closed。TUN 不可/搬送不可は偽の成功を返さない。
- 任意 IP パケット搬送への変更を自動承認しない。生ソケットフォールバックなし。
- 凍結 Soak（worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行プロセス/証跡）を変更しない。master 統合/タグ/正式リリース/本番配備は別承認。

## 7. 責任者レビュー事項（U0で確定/判断依頼）

- 着信搬送の許容範囲: 既存 L4 リレーの拡張で足りるか、クライアント側 accept ブリッジで足りるか、IP パケット搬送が必要か（必要なら仕様/セキュリティ影響の再評価）。
- 共通 IP の範囲（SSTP/WSTP TUN/VXLAN のどこまで共通か、broker IP の扱い）。
- VXLAN の `ingress_allow`/戻りルートと WSTP TUN 着信のマッピング、SOCKS5 起点の送信元保証の扱い。
- U0 PoC の設備/隔離環境/承認（特に VXLAN 対向、TUN 特権、Windows 非対象の確認）。
- 資源上限/同時着信/キューの初期値と、Soak/性能試験の順序（Soak 完遂後/別ホスト）。