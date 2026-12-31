# U-NET 第2次開発レビュー/対応（2026-12-17）

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 対象: 第2次開発指示（R1、R2〜R6、U2残作業、共通IPAM追加回帰、U3 Linux TUN隔離PoC、ABC受け入れ、U4/U5、容量、自律継続、終了条件）。
- 開始時基準: 製品コード `99c9606` / 製品文書 `90cc8e2` / 研究ブランチ `3128b99`。
- 開始時差分: `90cc8e2..HEAD` は空（製品/研究とも基準と同一）。`99c9606..HEAD` は docs のみ（`DEPENDENCY_AUDIT_20261217.md`、夜間レポート/ステータス、`cargo-audit.log`、`dependency-tree.txt`、`sbom.cdx.json`、計 5337 insertions）。
- R1 対応後: 製品 `b22583d`（`fix(wstp): intersect common/WSTP ACL and restrict per-user allow (R1)`）。研究 `3128b99`（変更なし）。
- 承認範囲: U1レビュー指摘修正、U2残作業の設計/実装/統合試験、IPAM追加回帰、U3 Linux TUN隔離研究PoC実装、既存ライブラリAPI評価、U4試験準備、U5品質/依存監査/文書。研究ブランチ内の試作は承認済み。製品プロトコルの正式採用はPoCレビュー後。
- 制約:  master/タグ/Release/本番/U3-U4正式採用は別承認。旧SoakはINTERRUPTED（27096/86400s）で再開/新規24h Soakは行わない。凍結Soak/worktree/バイナリ/Cargo.lock/証跡は不変。サーバーTUN/raw/packet/追加特権/カーネル機能/ホストrouting-FW-sysctl変更/自作TCP-IP-暗号/恒久fork/unsafe自作/秘密ログ/疑似成功は禁止。隔離・管理下・dummy data/credentials のみ。
- R7 の定義: 指示には R1 と R2〜R6 の明記のみ。R7 は第2次指示の U2残作業/共通IPAM/U3 PoC/ABC/U4-U5/容量/自律/終了条件の統合レビュー項目として本レビューで定義する（個別番号が無いため）。

## 1. R1: WSTP 共有ACL×WSTP ACL の積集合（優先）

### 1.1 現状と設計要求の照合

- 現状（修正前）: `src/serve.rs::build_wstp_base_policy` が `egress.allow_cidrs` に `wstp.allow_cidrs` を `extend`（和集合）。`wstp/src/server.rs` も base allow に per-user `allow_cidrs` を `extend`（追加）。`EgressPolicy` は allow 一致/明示 deny 優先/`allow_public` のグローバル許可。
- 要求: `UNIFIED_USERNET_PLAN.md` §4 / `UNIFIED_USERNET_REVIEW.md` R-07: 統合有効時の外部ACLは既存共有ACLとWSTP ACLの**積集合**。Gatewayは既存ポート許可×ユーザー別許可の積集合、明示denyは変換前後とも優先。R1はTCP/UDP両方、既存設定互換/既定/空リスト/拒否優先/意図しない拡大なし、単体+統合回帰。
- 判断: base の allow は和集合→積集合が必須。per-user allow は現行の「追加」設計（`wstp/src/users.rs` コメント）と要求の「意図せず拡大しない」が衝突するため、**per-user allow を base への制限（積集合、空=制限なし）**に変更する。これで per-user 設定が shared/WSTP の許可範囲を広げない。deny は union/優先。`allow_public` は AND（両層がグローバル許可時のみ）。TCP/UDP は policy が transport 非依存で、同じ合成を両方に適用。

### 1.2 意味論（実装/テスト）

- 空 allow 層 = 「明示的制限なし」（deny-all ではない）。両層 nonempty = 明示 allow の積集合（CIDR交差）。片方 empty = もう片方。
- deny: base/wstp/user の deny は union し、allow/`allow_public` より優先。WSTP 現行スキーマに deny フィールドはないが、合成は union で将来対応。
- `allow_public`: AND。両層 true のときのみグローバルユニキャスト許可。
- per-user: 空 = 制限なし（base そのまま）。non-empty = base の明示 allow と積集合（base にない CIDR は追加されない）。`allow_public` は base を維持（グローバルは base 任せ）、deny は base deny を維持。
- 既存設定: WSTP allow 空（既定）なら common allow を維持。common allow 空 + WSTP allow ありなら WSTP allow を使う（common 側は制限なし）。両方空 + `allow_public=true` は従来どおりグローバル許可。per-user allow を「追加」として使っていた既存設定は**狭くなる**（R1の意図的な least-privilege 変更）。追加が必要なら base の common/WSTP allow へ明示追加（積集合の都合で両側/適切な層へ）。これは互換性の限界として記録し、サイレント拡大はしない。

### 1.3 変更/試験（R1実施済み）

- `src/serve.rs`: `build_wstp_base_policy` を common/WSTP の `EgressPolicy::intersect_layers` へ。単体 5/5（積集合、空=制限なし、deny優先、allow_public false/AND、global維持）。
- `wstp/src/relay.rs`: `EgressPolicy::intersect_layers` / `restrict_by_user` と CIDR 交差/重複除去を追加。単体 11/11（`base_layers_intersect_with_empty_as_no_restriction`、`per_user_allow_restricts_without_expansion` 含む）。
- `wstp/src/server.rs`: TCP/UDP の per-user 適用を `restrict_by_user` に変更（extend 廃止）。`wstp/src/users.rs` コメントを制限/空=なしに更新。`src/serve.rs` の base/per-user コメント更新。
- 統合回帰: `wstp/tests/gateway_relay.rs` に `base_intersection_tcp_udp_allowed_and_wstp_only_denied` 追加（実TLS/SOCKS5/UDP ASSOCIATE、TCP/UDP の許可/WS-TPのみ拒否/フォールバックなし）。gateway_relay 7/7（既存6+新1）。
- 検証: root lib 203/0/2 ignored、wstp lib 11/11、gateway_relay 7/7、`cargo clippy --locked --all-targets --all-features -- -D warnings` clean、fmt clean。
- CI: `49920927457`（b22583d）を dispatch（queued/in_progress）。旧 `49900927378` は 90cc8e2/docs 時点の success（R1前）。R1 のCI結果は別途記録。
- 制約/影響: WSTP の per-user allow 意味変更（追加→制限）は既存ユーザー設定に影響し得る。WSTP TUN/着信/UDP内部は今回の対象外/未実装のまま。R1はU2統合前のACL修正であり、SSTPの既存ACL/ゲートウェイ動作を変更しない（WSTP base のみ）。

### 1.4 P0: AllowList の状態を型で区別（Unset vs Explicit(empty)）

- 空の `Vec` は「入力では制限なし（Unset）」と「積集合の結果、許可対象なし（Explicit(empty)）」を区別できなかった。`AllowList` enum（`Unset` / `Explicit(Vec<cidr>)`）を導入し、`from_input` は入力空→Unset、`intersect`/`restrict` は Explicit(empty) を Unset に落とさない。上位の明示的空を下位 user ACL が再拡張しないことを型/単体で保証。
- `EgressPolicy.allow_cidrs` → `allow: AllowList`。`src/serve.rs::build_wstp_base_policy` と `wstp/src/cli.rs`（`--allow-cidr`）は `from_input` で構築。既存の許可/拒否挙動は不変（base 空×user 非空→user allow、base 非空×user 非空→積集合、deny/allow_public は base 維持）。
- 回帰 `acl_allow_list_state_matrix`（8ケース）: ①Unset/Unset/public off ②Unset/Unset/public on ③Unset+user 明示 ④base 明示+user 未設定 ⑤部分交差（積集合のみ） ⑥非交差→Explicit(empty)（public off で全拒否、user CIDR へ非拡張） ⑦上位 Explicit(empty) に下位非空→Explicit(empty) 維持（public on でも allow list は空） ⑧deny 重複で deny 優先。加えて `intersect_layers` が非交差で Explicit(empty)、Unset 層を伝播することを確認。
- 既存の外部テスト（acl_deny_over_allow / gateway_relay / udp_relay / udp_engineio / socks5_relay）は `AllowList::Explicit` で構築。検証: wstp lib 15/15（+matrix）、wstp 統合全 green、root `wstp_policy` 5/5、`clippy --all-targets --features wstp -D warnings` clean、fmt clean。CI は push 後に確認。

## 2. R2〜R6: InternalResolver 再評価/インターフェース改善

### 2.1 現行設計（`wstp/src/relay.rs`）

- `pub type ResolveFuture = Pin<Box<dyn Future<Output = io::Result<Option<TcpStream>>> + Send>>;`
- `trait InternalResolver { fn resolve(&self, addr: &str, port: u16) -> ResolveFuture; }`
- `connect_egress_with_internal(addr, port, policy, gateway, internal, timeout)`: resolver 先、`Ok(Some)`=内部（外部不使用）、`Ok(None)`=通常 gateway/external、`Err`=拒否/フォールバックなし。root の WSTP config は `internal_resolver: None`。mock 3/3（Some/None/Err）。
- UDP: 現行の `handle_udp_stream_with_gateway` は flow_id ごとの OS UDP ソケット/外部ACLのみ。内部/VXLAN UDP の resolver/抽象化はない（U4依存）。

### 2.2 課題と評価

- R2 認証済み主体/セッション世代: trait が `addr/port` だけを受け、ユーザー/SPKI/セッションID/generation/期限を持たない。resolver が別主体/旧世代/失効セッションの宛先を処理し得る。サーバーは opcode 後に最新スナップショットで再認証するが、宛先ごとの主体/世代束縛と resolver への受け渡しが不足。→ 解決コンテキストに principal/session/generation/deadline/cancel を追加し、resolver は現行セッション/世代のみ許可、失敗は Err（外部フォールバックなし）。SSTP SessionGate/認証/認可は弱めない。
- R3 DNS解決後の実宛先分類: resolver は元の hostname/port を受け、外部は DNS 後に policy 再判定。内部は DNS/実IP の分類と ACL/内部経路の整合が不明。→ resolver に「解決後の実IPv4/ポート/種別（internal/external/denied）」を返す/検査する API か、呼び出し側で DNS 解決後の実宛先を再分類してから resolver/外部へ。DNS キャッシュ/検索ドメイン/複数回答の扱いと、拒否時フォールバック禁止を明記。
- R4 OS TcpStream 型依存: `TcpStream` 固定で、仮想/内部トランスポート（ルーター/インプロセス/TUN/UDS等）やモックを表現しにくい。→ `ResolveFuture` の出力を `Box<dyn AsyncRead + AsyncWrite + Unpin + Send>`（または transport enum）に一般化。TCP/UDP の境界/フロー/世代は維持。WSTP 側は既存 API/型を広げ、root の実装は内部スタック整備後。
- R5 共通タイムアウト/キャンセル: resolver に期限/キャンセルがなく、外部の total timeout も resolver 内には及ばない。セッション失効/切断で resolver future が残り得る。→ `deadline`/`CancellationToken`（または abort 可能な handle）を渡し、resolver/中継を共通期限で打ち切り、失効/切断で select/キャンセル。既存の connect/relay/idle タイムアウトを維持。
- R6 UDP内部通信の抽象化: UDP は flow_id/OS ソケット/外部ACLのみ。内部/VXLAN UDP のフロー/戻り/送信元/世代/ACL の抽象化がない。→ UDP 用の internal transport/flow 抽象（または明示 BLOCKED）を設計。U4/VXLAN 依存項目は BLOCKED とし、U2全体を止めない。現行の外部UDP/回帰は維持。

### 2.3 現行設計を維持できるか/変更範囲

- TCP 能動/外部: 現行の None 挙動/外部 relay は維持可能。内部 TCP は U3/U4 の内部スタック/端末/戻りが前提なので、今回はインターフェース/コンテキスト/期限/キャンセル/一般化ストリームとモック試験まで。root の `internal_resolver: None` を維持し、製品挙動は変えない（None = 従来）。
- 循環依存: trait/型は wstp に置き、root が実装（root → wstp 既存）。wstp から root への依存は追加しない。root の実装は root の router/IPAM/SessionGate を使う。WSTP-only で内部 backend がない場合は None/拒否（統合 backend なしは拒否の方針）。
- サーバーTUN依存: 追加しない。内部経路は既存のユーザーモード/ルーター/仮想スタックの範囲。TUN はクライアント側/研究のみ。
- 記録: 設計変更理由/代替案（trait拡張 vs 新trait vs ラッパー、TcpStream固定 vs 汎用stream、context追加 vs 呼び出し側で束縛、timeout/cancel方式、UDP抽象の段階）をレビュー/設計文書に残す。代替: 最小のcontext付きtrait+汎用streamを第一候補、UDPは後続/BLOCKED。

### 2.4 実施/状態（R2〜R6、2026-12-17）

- 実装（R2〜R5）: `wstp/src/relay.rs` に `ResolverContext`（addr/port/principal/session_id/authz_generation/deadline/cancel）、object-safe `RelayStream`/`BoxedStream`（`Pin<Box<dyn RelayStream>>`、OS TcpStream 非依存）、`InternalResolver::resolve(ctx)`、`connect_egress_with_internal(ctx, ...)` を追加。pre-cancel/expired deadline は `ConnectionAborted`/`TimedOut` で即失敗、resolver `Err` は外部フォールバックなし、`Ok(Some)` は汎用ストリームを返す。`wstp/src/server.rs` は TCP 接続前に `username`/`sid`/`snap2.generation`/deadline/cancel を渡し、`term_rx` で connect 前/中/relay 中を cancel（connect 完了前に term なら STATUS_OK を書かずに終了、relay 中は cancel して終了）。UDP 内部は未実装（R6）。
- 試験: wstp lib relay 12/12（`internal_resolver_some_prevents_external_path` は duplex の汎用ストリーム、`none` は外部へ、`err` はフォールバックなし、`cancel_or_deadline_fails_closed`、context の principal/session/generation/deadline/cancel を検証）。gateway_relay 7/7（R1のTCP/UDP積集合含む）、root lib 203/0/2 ignored、`cargo check --workspace` clean、`cargo clippy --locked --all-targets --all-features -- -D warnings` clean、fmt clean。
- R6（UDP内部抽象）: U4/VXLAN/内部UDPスタック依存のため **BLOCKED/NOT RUN**（U2全体は停止しない）。既存の外部UDP（flow_id/OSソケット/ACL/idle/上限/回収）と回帰は維持。UDP内部用 transport/flow 抽象はU4の対向/戻り/世代/API確認後に別途実装。疑似成功/外部フォールバックなし。
- 循環依存: trait/stream は wstp に置き、root は None のまま（実装は内部スタック整備後）。wstp→root 依存なし。サーバーTUN/raw/特権/自作TCP-IPなし。SSTP認証/Crypto Binding/PPP/IPCP/SessionGate/資源制限は未変更。既存の外部TCP/UDP/SOCKS5/HTTP CONNECT回帰は維持。
- 残: root への実resolver配線（内部TCP/VXLANスタック/端末/戻りが整ってから）、UDP内部抽象（U4）、接続中の完全非同期キャンセル（現在はboundary select/期限/協調cancel; 必要ならconnect試行内cancelを追加）。R2-R5のインターフェース/モック/サーバー配線は完了。

## 3. R7: U2残作業/IPAM/U3/ABC/U4-U5/終了条件の統合

- U2残作業: 共通宛先分類、内部/Gateway整合、認証/認可維持、TCP/UDP範囲、IPAM整合、非ready端末、失効/切断/回収、外部中継回帰、SSTP回帰。U3/U4非依存を先行、依存項目だけ BLOCKED。モック/実通信を区別。
- IPAM: 同時予約/重複/固定/枯渇/切断/再利用/旧世代分離/Gateway-broker予約/異常終了解放/上限、SSTP互換。IPAM成立とWSTP端末IP割当は別項目（後者はU3依存/BLOCKED可）。
- U3: 研究ブランチで隔離PoC実装（TUN単体 smoke は維持）、API評価、IP所有/ライフサイクル、発信/新規着信の独立評価、TCP/UDP、MTU/MRU、half-close、切断/再接続/キャンセル、資源回収、既存互換。dummy/隔離のみ。自作TCP-IP/暗号/fork/ホスト設定変更/製品正式統合は対象外。成立しない場合はコード/コンパイル/実行/制約API/根拠/代替案。
- ABC: 6方向×TCP/UDP=12セル、実/模擬、新規接続、データ一致、終了、回収、commit/binary/env、既存応答を新規成功に数えない、matrix selftestをABC成功にしない。
- U4: U3非依存の試験準備（VXLAN API/制約、対向/underlay/ABCD 24セルのハーネス/NOT RUN記録）。U5: fmt/check/clippy/test、host/musl CI、Windows native CI、非特権OCI、ライセンス/SBOM手段評価、cargo audit。CI待機中も独立作業。長時間試験のツールtimeoutと試験異常終了を区別。
- 容量: AGENTS §17（/home<50G警告/<30G新規ビルド停止、/<15G/<10G、/tmp≥70%/≥85%、専用build area、target増殖防止、各段階で使用量記録、mail/Maildir保護、旧Soak証跡保持/再開なし）。
- 自律/終了: 承認範囲の通常判断で停止しない。BLOCKEDは独立課題へ。実装/試験/レビュー/修正/再試験/commit-pushを反復。承認済み実行可能作業が全て完了、または残りが設備不足/仕様判断依存まで継続。最終報告 `docs/UNIFIED_USERNET_PHASE2_REPORT_20261217.md`（12項目）。

## 4. R1 以外の現行未解決/NOT RUN（維持）

- U2: 内部TCP/VXLAN実配線、rootへのresolver実配線、UDP内部はU4依存。WSTP端末へのIP割当はU3依存（IPAM成立とは別）。Windows標準SSTP実クライアント/K8s/SNI/T27-T31実機は未完了/NOT RUN。
- U3: WSTP TUNクライアント/受動受付/ABC 6方向は研究/隔離PoC段階。U4: 対向/underlay/ABCD 24セルは NOT RUN/BLOCKED。VXLAN核は既存実装/試験済み。
- 旧Soak INTERRUPTED（再開不要）。master/merge/tag/Release/本番/U3-U4正式採用は別承認。

## 5. U3隔離PoC実装とCI修正（2026-12-17）

- U3隔離PoC（研究 `e9e28a8`）: `harnesses/u3_isolated_poc.py` を追加。`unshare -Urn`内で TUN UDPメカニクス（1/1400/2048、資源上限拒否、アイドル回収）、IPライフサイクル（別サブネット/旧世代拒否/新ポート成立）、モックトランスポート（TCP half-close/世代不一致拒否/現行サービス/フロー上限）を確認し 3/3グループ合格。`docs/U3_ISOLATED_POC_20261217.md` に非主張（実WSTPコア/ABC 12セル/正式採用ではない、mock≠real）を明記。既存 `u3_tun_smoke.py`（TUN単体 3/3）は維持。
- U3残BLOCKED: 受動accept（server→client新規フロー→TUNブリッジ）のClient Core APIが未実装のため実ABC 6方向は NOT RUN/BLOCKED。解除条件はAPI確認→候補1-4の1つ決定→隔離/実対向で12セル実測（`u3u4_matrix.py --check-evidence`）。
- CI修正（`59ae790`）: audit失敗の原因は (a) `webpki-roots(-certs)` の `CDLA-Permissive-2.0` がdeny allow外、(b) path依存 `wstp-experimental` のversion未指定でcargo-deny wildcard判定、(c) 未使用allow（Zlib/MPL-2.0/OpenSSL/Unicode-DFS-2016）の警告。Cargo.tomlにpath version追加、deny.tomlにCDLA追加・未使用allow削除。ローカル `cargo deny check` は advisories/bans/licenses/sources ok・警告なし、`cargo metadata --locked` OK。Audit 49929170691 / CI 49929175816 を再実行、Windows 49929234937 はloopback socks5 fetch失敗（49923556676）の再現確認として再実行中（ユニットテストは合格、loopback e2eは要調査）。
- 環境/容量: /home 24G/255G空き、/ 18G/78G、/tmp 30M/3.9G（R1時以降ほぼ不変）。旧Soak INTERRUPTED/証跡保持、再開なし。
- IPAM追加回帰（`108142e`/`e65c5d6`/`b04810f`）: `reserved_extra`が動的プールから除外（preferredで拒否）かつ固定IP衝突をnew/allocateで拒否する試験を追加。ipam 12/12（既存11+新規1、同時/重複/固定/枯渇/切断/再利用/旧世代/Gateway-broker/上限含む）。fmt/clippy root+wstp clean。CI 49929887757（b04810f, final code）/ Audit 49929170691（deny fix, success）/ Windows 49930759563（ff2af4c, hardened loopback）実行中。
- Windows U5（**R1回帰**、原因特定/修正済み）: 当初「既存/非導入」としていたが、Linux再現で**R1 `restrict_by_user` の base 空×user 非空 collapse**が原因と確定（reviewer指摘どおり）。再現（非ループバック私設 192.168.110.200、ACL対象、ループバックバイパス回避）: buggy A'（サーバーallowなし/ユーザー allow 192.168.110.0/24）TCP=FAIL/UDP=TIMEOUT、B'（双方allow）PASS、E'（許可なし）FAIL（弱体化なし）。修正 `d79e0d3`: base allow空×user非空→user allowを実効allowに（base非空は積集合のまま、allow_public/denyはbase維持）。固定後 A' TCP+UDP PASS、B' PASS、E' FAIL（弱体化なし）。F(deny-over-allow) TCP/UDP e2e追加（`acl_deny_over_allow` 2/2: TCP拒否/UDP未到達、allow-only通る）。unit relay 14/14、gateway/socks5/udp/users/root green。**Windows CI 49959754019 success（windows-client loopback + transport-matrix、以前失敗）→ R1回帰が原因と確定（Windows固有/既存ではない）**。フルCI 49959758021: 非テストjob green、tests(host/musl)実行中（ローカル包括緑・deny test含む）。

## 6. 追加レビュー対応（§2 ACL真理値表 / §3 U2機能単位分解 / §4 U3候補比較）

### §2 ACL意味論の真理値表（R1 `restrict_by_user` 含む、2026-12-17 修正後）

記号: base allow = 共有/WSTP の明示 allow（空=明示制限なし）、user allow = ユーザー登録の allow（空=制限なし）、allow_public = base のグローバル許可（base所有、per-userで変えない）、deny = base deny（union/優先、per-user denyは現行スキーマに無し）、Gateway = ゲートウェイ宛（別経路、loopback直接は拒否し許可Gatewayへ）。「許可/拒否」は最終 effective policy の `is_allowed`。

| base allow | user allow | allow_public | deny | 結果（effective allow_cidrs / 判定） |
|---|---|---|---|---|
| 空（制限なし） | 空 | true | なし | base.clone() → グローバル許可（public可、loopback/私設はdeny） |
| 空 | 非空 | true | なし | **user allowを実効allow**（今回の修正）。user CIDR許可 + publicはallow_public。base外CIDRは追加されない（allow_cidrs層） |
| 空 | 非空 | true | target含む | allow=user allow だが **deny優先** → target拒否（F） |
| 空 | 非空 | false | なし | allow=user allow のみ（public拒否）。private/user CIDRのみ許可 |
| 非空 | 空 | - | - | base.clone()（baseの明示allowを維持） |
| 非空 | 非空（base内/部分） | - | - | **積集合**（baseにないCIDRは追加されない、拡大なし） |
| 非空 | 非空（base外のみ） | - | - | 積集合=空 → allow_cidrs層で拒否（publicはallow_public次第）。拡大なし |
| 任意 | 任意 | AND | 優先 | allow_public は両層AND（base維持）。denyはallow/allow_publicより常に優先 |

- `restrict_by_user` の `allow_public: base.allow_public` は**per-user制限を拡大しない**（allow_publicはbase所有でper-userが変更しない、review §1 line 24「グローバルはbase任せ」）。per-user allow_cidrsはallow_publicを制限しない（publicのper-user制限はbaseのallow_public/allow_cidrsで制御）。今回のバグはallow_publicではなく**allow_cidrsのbase空collapse**だった。
- 既存互換: base非空×user非空はR1通り積集合（拡大なし、狭くなる既存設定はbaseへ明示追加）。base空×user非空は今回修正で「user allowが実効」（旧fbf8d9bのunion結果と整合、意図仕様 line 21/24）。統合有効時の外部ACLは base(common∩WSTP)×per-user の合成を維持。Gatewayは別経路（ポート許可×user許可の積集合、deny優先、loopback直接拒否→許可Gateway）。旧構成OFFで互換維持。

### §3 U2継続：U3/U4依存の機能単位分解（`internal_resolver: None` はU2完了ではない）

SSTP側だけで成立/検証可能な項目（先行・実施/計画）と、U3/U4依存（BLOCKED）を機能単位で分離:

- SSTPのみで成立（既存/回帰・先行）: 認証/MS-CHAPv2/Crypto Binding/IPCP、仮想IP割当（共通IPAM、SSTP互換）、内部L3転送（仮想端末間、外部ソケット不使用）、外部TCP/UDPソケット中継（ACL/フロー/idle/上限/回収）、非ready/未割当/詐称/フラグメント拒否、失効/切断/回収（session_teardown 10/10、teardown_cancel等）、外部ICMP Echo（Ping Socket可時）、ACL（base∩WSTP積集合/per-user制限/allow_public/deny優先）/IPAM回帰（reserved_extra追加）。→ 本セッションで回帰緑（socks5/udp/users/gateway/session_teardown/ipam/root lib 204）。
- インターフェース/資源/認可回帰（U2製品実装の土台、U3/U4非依存で先行）: `InternalResolver` コンテキスト（principal/session/generation/deadline/cancel）とfail-closed（Some/None/Err/期限/cancel）のunit（relay 14/14）、汎用ストリーム（OS TcpStream非依存）、サーキット/資源上限/タスク回収の設計と回帰。rootへの実resolver配線は内部スタック整備後（None維持、U2完了と扱わない）。
- U3/U4依存（BLOCKED/NOT RUN）: 内部TCP/VXLAN実配線（TUN/underlay/WSTP端末/戻り）、root実resolver配線、UDP内部フロー抽象（U4）、WSTP端末へのIP割当（U3）、受動着信/新規フロー（U3）。→ 機能単位でBLOCKED明記、SSTP側の成立項目と混在させない。

### §4 U3 受動着信 公開API 候補1-4 比較研究（研究ブランチ、正式採用は別レビュー）

受動着信（server→client新規フロー→TUN/IPブリッジ）の公開API実現性を、候補1-4で8基準比較（現状: 既存Client Coreは能動外向き/ server UDP処理が中心で受動accept API未実装＝BLOCKED）:

| 候補 | 公開API実現性 | 既存lib互換 | TCP/UDP | 必要仕様変更 | 実装規模 | 資源管理 | 保守性 | セキュリティ影響 |
|---|---|---|---|---|---|---|---|---|
| 1. tun2socks系上流再利用＋WSTP Core | 中（TUN→L4変換の上流API依存、受動acceptは上流実装次第） | 要評価（upstream無改変可か） | TCP/UDP（上流準拠） | 受動accept/フローキー/世代の橋渡し仕様 | 中 | 上流準拠+自作は最小 | 中（上流依存） | 既存WSTP認証/Crypto Binding再利用、ACL/回収は自作統合 |
| 2. クライアントTUN＋smoltcp（受動/能動明示分離）＋WSTPフロー変換 | 高（smoltcpは生IP/TCP-UDP、受動acceptはsmoltcp/自作ブリッジ） | smoltcp無改変可 | TCP/UDP（smoltcp） | フローキー/世代/ACL/回収の統合 | 大（smoltcp+TUN+変換） | 高（明示/上限） | 中（自作ブリッジ分） | 標準スタック、ACL/認証は既存再利用、fail closed設計 |
| 3. 既存WSTP L4拡張（受動配送/acceptブリッジ、TUNなし） | 高（既存L4に受動accept追加、TUN不要） | 既存crate改修/拡張（無改変原則との整合要） | TCP/UDP（L4準拠） | 受動accept/フローキー/世代のAPI追加 | 中 | 既存L4準拠+上限 | 高（既存近い） | 既存認証/Crypto Binding再利用、TUN特権不要 |
| 4. netstack-smoltcp直接IP（TUNなし生IP）をTUNに接続 | 中（netstackは生IP/TCP-UDP、TUN接続は明示） | netstack-smoltcp無改変可 | TCP/UDP（netstack） | TUN/生IP接続/フローキー/世代 | 中〜大 | 高（netstack準拠） | 中 | 標準スタック、既存WSTPとの橋渡し統合 |

- 現時点の選択判断（研究）: 受動acceptの公開APIが既存WSTP L4に最も自然に載るか（候補3）と、smoltcpで受動/能動を明示分離できるか（候補2）を実測/API確認で比較。候補1/4は上流の受動accept API有無を確認後に評価。P3の決定・試作は §4b（候補4を選択、正式採用はPoCレビュー後/別承認）。
- 実行状況: 隔離PoC（能動/TUN 3/3 + 受動モック 5/5、`u3_passive_accept_mock.py`: 新フロー/generation bump/旧世代拒否/上限/回収）は成立（mock/isolated、NON-CLAIM）。受動着信の**公開API成立性**は、Client Coreに受動accept/フローキー/世代のAPIが未公開のため実配線はBLOCKED。API調査で止めず、候補比較（§6）とモック・インターフェース/ライフサイクル試験で性質を確認（`docs/U3_PASSIVE_ACCEPT_FEASIBILITY_20261217.md`, 研究 `bb32800`）。compile/隔離unit/受動accept/ライフサイクル特性試験は研究で実施（9 tests/112.04s）。実WSTP受動/製品配線はNOT RUN/BLOCKED。

### §4b P3 決定と試作（2026-12-17、正式採用は別レビュー）

- 4区分: ①外部lib API無し＝受動accept APIは存在（0.2.5の`TcpListener`）。`TcpStream`にinherentなclose/shutdownメソッドは無いが、tokioの`AsyncWriteExt::shutdown`（`AsyncWrite::poll_shutdown`）は存在し、0.2.5の実装は状態依存（§4b-2）。②自プロジェクト未実装＝WSTP内側TLS/セッション/世代/フローキー/ACL/資源上限/受動配線/明示close/teardown。③試験設備不足＝実WSTP underlay/ABC 12セル/実TUN・クライアント。④仕様判断＝raw IPかWSTPフローか、local/remote順序、close意味論、クライアントTUNの特権/運用。
- 選択: 候補4（netstack-smoltcp直接IP＋クライアントTUN）。理由: 無改変の公開受動accept/TCP-UDP、smoltcp直接、設定点あり、AGENTS §4の第一候補系統、不成立時は候補3（既存WSTP L4拡張、無改変/フォーク原則との整合を先に確認）→候補2（smoltcp＋TUN明示分離）。
- 試作（研究 `research/u3-candidate4`、commit `dd2fbc0`、doc `docs/U3_CANDIDATE4_PROTOTYPE_20261217.md`）: スタンドアロンcrate、模擬raw-IPリンク＋smoltcp能動peer、TUN/特権/WSTPなし。9テスト green（A〜Gライフサイクル、2 controls、再接続/TIME-WAIT；112.04s、`--test-threads=1`）、clippy `-D warnings`/fmt clean。受動accept/handshake/flow key/ピアclose再接続の既存3テストも green。
- 観測: `TcpListener`の`(stream, local, remote)`はこのハーネスでlocal=peer/remote=server（向きは統合前に確定要）。`TcpStream`にinherentなclose/shutdownは無いが、`AsyncWriteExt::shutdown`は存在する。`Drop`はFIN/RSTを出さずピアはESTABLISHED/FIN-WAIT-2で継続（drop後にegressフレームなし）→ server-sideの即時キャンセル/確実なFINをshutdown/Dropに依存して設計しない。shutdownは状態依存で、E（双方正常close）は~1msで`Some(Ok(()))`・ピアTIME-WAIT、B/C/F/Gは10s timeoutで`None`（F/GはピアCLOSE-WAIT、データflush済み、フレームログのFIN 0はログ/解析ギャップ）。新規ソースポートの再接続はTIME-WAIT/CLOSED後に成功（`Some(true)`）、同一4-tupleは本試験では不確定（`ReconnectOnly`の初回接続がサーバー未drainでSYN-SENTのままで、このRunは同/新とも`Some(true)`だがTIME-WAIT依存の同ポート判定には使えない。Eのピア先行closeでTIME-WAITを確認）。fresh harness後のfollow-upは両controlでtrue。資源回収量/リーク量の定量と製品配線は未実測（NON-CLAIM）。
- 非主張: WSTP統合/TUN/実ABC/製品ACL・上限、資源回収の定量、正式採用はPoCレビュー後（別承認）。代替候補3→2。0.2.5維持、fork/更新は実測後・無改変原則の範囲。API調査（inherent/trait/feature/Cargo.lock/upstream source/最小コンパイル）は§4b-2に記録。

### §4b-2 0.2.5 shutdown/ライフサイクル実測（2026-12-17、研究 `dd2fbc0`）

`tests/lifecycle.rs`（debug、`--test-threads=1`、shutdown は有限 10s timeout、G は read 1s キャンセル、F は 256KiB）。`server_fin/rst` はフレームログ、ピア状態は peer 側 smoltcp の観測。

| ケース | 操作 | shutdown 戻り/時間 | サーバー FIN/RST | ピア | 新規ポート follow-up |
|---|---|---|---|---|---|
| A Drop-only | Drop のみ | – / 0ms | 0/0 | ESTABLISHED 継続 | true |
| B shutdown のみ | `AsyncWriteExt::shutdown` | None / 10001ms（timeout） | 0/0 | ESTABLISHED 継続（データ2フレーム送受信済） | true |
| C shutdown→Drop | shutdown→即 Drop | None / 10001ms | 0/0 | ESTABLISHED 継続 | true |
| D ピア先行 close | peer Echo/close→server echo→Drop | – / 4ms | 0/0 | FIN-WAIT-1/2（FIN-WAIT-2 観測） | true |
| E 双方正常 close | peer close→server echo→shutdown→Drop | Some(Ok(())) / ~1ms | 0/0（ログ/解析ギャップ） | TIME-WAIT/CLOSED | true |
| F 未送信データ | server 256KiB write_all→shutdown | None / 10000ms | 0/0 | CLOSE-WAIT（FIN 受信/flush 済） | true |
| G read キャンセル | server read 1s timeout→shutdown | None / 10000ms | 0/0 | CLOSE-WAIT | true |

- controls: `control_fresh_followup` と `control_shutdown_then_fresh_harness` は両方 true（helper/スタック健全性、shutdown 後の fresh harness でも accept/echo 成功）。
- 再接続: `RECONNECT` は新規ソースポートで `Some(true)`（TIME-WAIT/CLOSED 後）。同一4-tuple は `ReconnectOnly` の初回接続がサーバー未drainで SYN-SENT のままのため不確定（printのみ、assertしない）。E でピア先行 close の TIME-WAIT を確認。
- フレームログの `server_fin=0` は E/F/G のピア TIME-WAIT/CLOSE-WAIT と不整合。ピア状態と shutdown 戻り値を主証拠にし、ログ/解析ギャップとして記録（機能の成功主張には使わない）。
- 解釈: 0.2.5 の shutdown は SHUT_WR 要求と waker 登録ではあるが、完了/FIN はソケット状態依存で B/C/F/G は 10s 内に戻らない。Drop-only は閉じない。**server-side の即時キャンセル/確実な FIN を shutdown/Drop に依存しない**。新規ポートの受付/確立は全ケースで成功（スタック継続）。旧ソケットの資源回収量/リーク量は定量していない（NON-CLAIM）。
- API調査: inherent な close/shutdown は無いが `AsyncWriteExt::shutdown` は存在（inherent不在＝API不在ではない）。上流 `tcp.rs` の `poll_shutdown` は `send_state=Close`（SHUT_WR）＋`send_waker` 登録＋notify で `Pending`、ソケット `Closed` で完了。ハンドラは `send_state=Close` かつ send_buffer 空で `socket.close()`（FIN）。`Drop` は recv/send 両方を Close にして notify するが send 完了/FIN は観測上保証されない。feature flags/Cargo.lock/upstream source/最小コンパイル試験で確認。0.2.5 維持、fork/更新は実測後・無改変原則の範囲。
### 2026-12-17 研究ハーネス独立レビュー記録（P0-P4、研究のみ）

- 責任者レビューで、研究試験ハーネスの P0-1（TCPフラグoffset/パーサー）、P0-2（current_threadでの同期recv/join）、P0-3（peer 8s vs shutdown 10s）、P0-4（default fallback/誤PASS）、P1（A-G再試験とFIN送信/shutdown完了の分離）、P2（クリーンTIME-WAIT/同一4-tuple、資源回収/ログ分離）、P3（0.2.5維持）、P4（旧報告の有効範囲）が指摘された。
- 研究ブランチで修正/再試験/commit/push。lib 7 + lifecycle 11 + passive_accept 3 = 21テスト green（serial: lifecycle 70.89s/passive 9.02s、parallel: 14.01s/4.01s）、clippy/fmt clean。DはDrop前後でserver_fin 0→1（Drop cleanupがFIN/RST）、E/F/GはFIN送信済みでEのみshutdown完了、B/CはFINなし/pending、クリーン再接続3反復はTIME-WAIT 5〜7ms・同一/新ポートとも成功、資源回収は43接続/FD 4安定/frames 90→0/RSS記録（RSSは高水位でリーク証明にしない）。
- 製品コード/依存/ビルドは未変更。0.2.5維持、fork/更新/独自スタックなし。正式採用はPoCレビュー後（別承認）。master/タグ/Release/本番/新規Soakは別承認。
- 旧§4b-2のFIN/RST 0はoffsetパーサー由来で無効。旧parallel failureは固定port/フロー検証不足のハーネス不具合で、ライブラリ結論ではない。詳細/before-afterは研究doc `docs/U3_CANDIDATE4_PROTOTYPE_20261217.md` §5.2/§5.4を参照。

- 試験のassertは0.2.5の観測挙動を固定するもので、依存変更時は意図的に更新し候補4を再評価する。
- 最初のコミットはtarget/（337M）を巻き込んだため amend で除去し、`4af13e1` は6ファイル（doc/Cargo/.gitignore/src/test）のみ。`dd2fbc0` で `tests/lifecycle.rs` 追加（A〜G/2 controls/再接続）と docs 訂正（4ファイル）。push済み。

### P2 再評価（2026-12-17）

- §3のSSTPのみ項目（認証/IPCP/内部L3/外部TCP-UDP/ICMP/ACL/IPAM/teardownなど）はWSTP TUN未完成に依存せず、既存回帰で緑。SSTPのみで検証可能な項目がWSTP TUNを理由に保留されていないことを確認（新たな隠れ保留は検出せず）。
- U3/U4依存（内部TCP/VXLAN実配線、root実resolver、UDP内部抽象、WSTP端末IP割当、受動着信）はBLOCKED/NOT RUNのまま。`internal_resolver: None` はU2完了ではない。P3試作は製品挙動/配線を変えない。

## 7. 2026-12-17 ステータス（P0-P3/P1 CI）

- P0完了: `AllowList`（Unset/Explicit、Explicit(empty)）を導入し、`intersect_layers`/`restrict_by_user`で上位明示空の再拡張を防止。`acl_allow_list_state_matrix`（8ケース）追加、既存テストを`AllowList::Explicit`へ更新、`src/serve.rs`/`wstp/src/cli.rs`構築更新。`wstp` lib 15/15、root `wstp_policy` 5/5、clippy/fmt clean。コミット `9a3c6d0`。
- P1完了: フルCI `49959758021` success（P0前・tests含む全job）。P0後のLinux/Windows回帰: full `50024949221` success、Windows client `50024943828` success、`wstp-e0` `50026256240` success（workflow target-pathバグを `09f449f` で修正; 初回 `50024937750` は当該バグでfailure）。P0コードのfull/windowsは `9a3c6d0`、workflow修正は `09f449f`、docs追記は別commit。
- P2: 上記再評価。P3: 上記§4b/§4b-2（`dd2fbc0`、9テスト green 112.04s、shutdown/ライフサイクル実測とdoc訂正）。docs commit `5302c41` 後の回帰（コード変更なし）: `cargo test --workspace --lib` 204+15 pass、`wstp_policy` 5/5、`session_teardown` 10/10、`teardown_cancel` 2/2、`udp_flow_limit` 5/5。P4: 自律継続。master/タグ/Release/本番/新規24h Soakは別承認。旧Soak INTERRUPTED/凍結、新規Soakなし。

## 8. 2026-12-20 ステータス（R37: WSTP 根本原因調査・クリーン async 再計測）

- P0 完了: HEAD `98c1dc4`、clean/sync 0/0、CI green。コード修正なし（P1 修正は継続隔離）。
- **クリーン async クライアント（`fd_async2.py`、固定 20s 上限なし・真の並行）で R35/R36 の
  「full-duplex ~16MiB で credit/non-credit とも必ず失敗」は過度な一般化と判明**:
  - 非credit: upload 20MiB 3/3 失敗(RST)、download 20MiB 3/3 通過、full-duplex 3/3 失敗
    （upload 失敗の帰結）。→ 非credit upload 方向の大容量失敗（qcap 256/1024 とも）。
  - credit full-duplex 20MiB: 両デフォルト窓で 3/3 通過、front-default+server-明示2MiB
    窓で 3/3 ハング（one-way は通過）。→ 構成依存（真デフォルトは通る）。
  - 非credit upload 128MiB は ~5-7MiB で RST 2/2（非credit upload 大と整合）。
  - 旧 upload-128 タイムアウトはフィクスチャ（echo/socks5_client upload; plain pure-upload
    128MiB PASS）起因。rc97 は別現象・未 root-cause。
- P1-A: queue 256/512/1024 とも 20MiB full-duplex 失敗（キュー容量で閾値動かず）。
  adapter 方向別チャネル+バックプレッシャ、relay_bidirectional(2タスク+select)、
  engine_server outbound pump(Full リトライ)は構造的に正しい。qcap 64MiB でも失敗→
  キュー/close-on-Full でない。修正は行継続隔離（Engine.IO フォーク/推測/緩和なし）。
  回帰ハーネス `docs/R37_p1_fullduplex_repro.sh`（credit front-default+server-2MiB
  qcap256 で full-duplex ハング/one-way 通過を pre-fix 再現、検証済み）を追加。
- P1-B: credit download 512MiB は 256MiB（4096×64KiB フレーム予算）で停止。non-credit
  は無し。設計は承認事項（max_frames/message 拡大/合流）。P1-C: engineioxide 0.18.1,
  ws_max_frame 16MiB 単一（非公開）。片方向 20MiB 通過ゆえ主因でない。
- P2/P3/P4/P5/P6: 詳細は R37_REPORT_20261220.md。P3 max_total 設計は承認事項として
  提案（独断撤廃なし）。P4 Wine NOT RUN（NO WINE）。P5 別バイナリ（単一EXE統合未実装）。
  P6 rc1 NO-GO（P1/P2 修正と Wine/Windows 環境が前提）。
- 非claimed: production/master/タグ/Release/デプロイなし、緩和/unsafe/SSTPデータパス変更/
  Engine.IOフォーク/ホストネットワーク変更なし、queue 256 維持、WSTP 実験デフォルト無効。

## 9. 2026-12-20 R38 P0/P3 進捗
- P0-A/B: fixtures (`wstp/tests/fixtures/{sink,sender,echo_target,fd_async2,drip_upload,idle_probe}.py`) と robust harness (`wstp/tests/p1_regressions.sh`) をGit管理。exit code/timeout/error/mismatch/startup 区別、content+count検証、非credit upload(P1)・credit asymmetric full-duplex(P2)回帰、--selftest no-false-PASS。pre-fix で正しく FAIL することを検証（commit 91147f6）。
- P3 (relay-credit 300s 絶対タイムアウト): cli.rs:493 の絶対外側 timeout(idle_timeout)を除去し、credit_bridge の進捗更新型アイドル(last_progress+idle)に依存するよう修正。回帰 `wstp/tests/p3_timeout_regressions.sh`（連続が3x idle_sec生存 + アイドルが~idle_secで閉じる）POST-FIX PASS。PRE-FIX は40MiB drip(~16s, idle-sec5)が~5.7sで打ち切り（"relay-credit session timeout"）。
- 注: `crate::credit` モード(`credits` feature)は cli.rs:463 の args escaping で pre-existing にビルド不能（clean HEAD でも再現）で、同種の絶対タイムアウト(credit.rs:366)を持つが本R38では未修正/未テスト（別途。ビルド可能な relay-credit 経路を修正・回帰済み）。

### R38 P1/P2/P4/P5/P6 status (post P3 fix, commit a3a6570)
- P1 non-credit upload truncation: root-caused to ~3MiB qcap-INDEPENDENT truncation (inbound adapter channel Fulls + a rustls/engineioxide "cannot decrypt peer's message" error; NOT queue capacity — enlarging qcap 256-4096 all truncate ~3MiB, so queue sizing is NOT the fix and is disallowed). Plain SOCKS5 upload 20MiB PASSES (wstp-specific, upload-direction). Harness `noncredit-upload` regression locked (fails pre-fix). No speculative code fix shipped (primary cause needs pinning the dep-decrypt vs relay-drain; queue-enlarge disproven). Diagnostic (WSTP_DIAG on_binary Full/Closed) used for measurement, not committed to prod.
- P2 credit asymmetric-window full-duplex hang: deterministic matrix (front64KiB/server2MiB HANG; symmetric or larger-front PASS; default==64KiB). Suspect: credit_bridge sequential-drain-before-select circular wait (P2-A). Harness `credit-full-duplex` regression locked (fails pre-fix). No speculative credit_bridge fix shipped (credit accounting/order risk; next step = careful structural fix validated by matrix + R33 regression).
- P3 relay-credit 300s absolute timeout: FIXED (cli.rs:493 removed absolute outer; relies on credit_bridge progress-based idle). Regression `p3_timeout_regressions.sh` PASS post-fix (continuous survives 3x idle-sec, idle closes). Pre-fix 40MiB drip killed ~5.7s (idle-sec5). `crate::credit` mode left as-is: pre-existing build break (cli.rs:463 args escaping with `credits` feature, clean-HEAD reproduced) + same absolute pattern — separate, not fixed/testeable here.
- P4 socketio-next 0.2.1: review facts noted (writer lock held during emit incl. Pong; in_tx.send in engine_client can delay pump_client.next()/Ping-Pong). Lower priority; 16MiB single-frame deprioritized (no huge single-message accumulation found). Measurement pending/partial.
- P5 4096-frame design: see docs/R38_P5_4096_frames_design.md (256MiB credit cap = 4096x64KiB; options to raise/decouple max_frames vs max_total; no unilateral change).
- P6: Containerfile.wine added (Wine test container; NOT RUN without env). rc97/par16 separate/not-root-caused; credit_bridge close-delay observed; resource-reclaim check pending.
