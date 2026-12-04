# sstp-usernet — 開発引き継ぎ文書 (HANDOFF)

- 作成: 2026-12-04（第1開発セッション終了時）
- 更新: 2026-12-04（第2セッション R07a〜R07d 完了。基準コミットは R07d コミット）
- 対象: v0.1（`AGENTS.md`）。**v0.1 は未完了**。次セッションは Phase 4 残（TCP half-close/timeout・認証試行制限・外部ICMP）と Phase 5 結合から再開する。

## 1. プロジェクトの目的と設計原則

- **目的**: Linux 上で非特権・完全ユーザーモードの SSTP VPN サーバ。Windows 標準 SSTP クライアントが接続でき、仮想 IPv4 内で端末間通信、外部宛て TCP/UDP をユーザーモード NAT で中継する。外部 ICMP Echo は非特権 Ping Socket が使える場合のみ。
- **上位文書**: `AGENDA.md`（理念・不変条件）と `AGENTS.md`（v0.1 仕様・試験・完成判定）。両者は変更禁止。矛盾時は記録して人間の判断を求める。
- **Rust + musl 完全静的リンク・単一バイナリ**。設定・秘密は外部ファイル。
- **TUN/TAP・カーネル PPP・pppd・Raw Socket・特権・追加 Capability 不要**。
- **upstream 無改変**。独自 TLS/暗号/TCP-IP スタック禁止。
- **自作コードは `#![forbid(unsafe_code)]`**。入力は全て信頼できない。
- 優先順位: 安全性・正しさ > 可搬性 > 単純性 > 性能。

## 2. 現在のアーキテクチャ

データフロー（外部宛て）:
```
Windows SSTP client
  -> TCP/TLS (rustls)
  -> HTTP SSTP_DUPLEX_POST (sstp.rs)
  -> SSTP control/data (sstp.rs)
  -> PPP LCP/IPCP/CHAP (ppp.rs, mschapv2.rs, mppe.rs, crypto_binding.rs)
  -> SessionGate (session.rs)  [認証∧CB∧LCP∧IPCP∧IP予約∧!closing]
  -> Router (router.rs)  [内部L3 or 外部分類]
  -> Usernet (usernet.rs)  [netstack-smoltcp -> OS TCP/UDP]
  -> OS sockets
```

主要ファイル責務:
- `src/serve.rs`: TCP 待受、TLS accept、HTTP、SSTP CallConnect、PPP ネゴシエーション、セッション維持（`run_session`）、Router/Usernet 結合。
- `src/session.rs`: `SessionGate`（転送許可の論理積）、`IpAllocator`、`SessionRegistry`（ユーザー/IP 一意、`Reservation` RAII）。
- `src/router.rs`: 仮想 IPv4 L3 転送。送信元詐称拒否、IPv4/checksum/TTL/frag 検証、client_to_client、ルーター自身 ICMP Echo、TTL 減算+checksum 更新、未割当/予約 dst の外部流出防止。
- `src/acl.rs`: 外部宛先 ACL（loopback/link-local/unspecified/broadcast/multicast/仮想サブネット/server_ip 常時禁止、deny_cidrs 優先、allow_cidrs、allow_public=グローバルユニキャストのみ、private/CGNAT は明示許可）。
- `src/usernet.rs`: セッション単位 netstack-smoltcp。外部 IPv4 を stack へ、TCP/UDP を OS ソケットへ中継、応答を raw IPv4 で返す。
- `src/sstp.rs`: HTTP ヘッド解析、SSTP 4B ヘッダ+制御/データパケット、属性、Crypto Binding 検証。
- `src/ppp.rs`: PPP フレーミング（LCP/IPCP/CHAP）。
- `src/tls.rs`: 証明書読込・検証・世代交換・ホットリロード。
- `src/poc_phase1.rs`: Phase 1 PoC（生 IPv4 TCP/UDP 中継、Ping Socket）。**TCP SYN/SYN-ACK/ACK とデータ処理の参照実装**。
- 他: `auth.rs`(NTハッシュ), `mschapv2.rs`, `mppe.rs`, `crypto_binding.rs`, `config.rs`, `init.rs`, `phase0.rs`。

**パケット境界（重要）**:
- SSTP wire = 4B SSTP ヘッダ + PPP フレーム。
- PPP フレーム = 2B Protocol Field + IPv4 パケット。
- `sstp::parse_frame()` は PPP フレーム（Protocol Field 込み）を返す。
- `ppp::split()` は 2B Protocol Field を除去し IPv4 を返す。
- **netstack-smoltcp は生 IPv4 を要求**。`nat.inject` には `ppp[2..]`（Protocol Field 除去済み）を渡す。
- **netstack TCP API: `local` = VPN クライアント、`remote` = 外部接続先**。ACL/connect には `remote` を使う（`poc_phase1.rs` 実測、`examples/forward.rs` 参照）。

## 3. 現在の実装状況

凡例: 実装済/単体試験済/実通信試験済/独立クライアント検証済/部分実装/未実装/FAIL/BLOCKED

- ビルド・静的リンク: 実装済・実測済（musl static-pie, no PT_INTERP/DT_NEEDED）。
- Phase 0/1 PoC: 実装済・実通信試験済（`phase0-selftest` 11/11, `phase1-poc` 3/3）。
- MS-CHAPv2/MPPE/Crypto Binding: 実装済・単体試験済（RFC ベクタ）。
- TLS ホットリロード: 実装済・単体試験済（世代交換・失敗維持）。
- `init`/`check-config`/`hash-password`: 実装済・試験済。
- SSTP HTTP/パケット: 実装済・単体試験済（独立固定バイト列試験あり）。
- PPP LCP/IPCP/CHAP: 実装済・単体試験済。
- 仮想ルーター（内部 L3）: 実装済・単体試験済・**2セッション実転送試験済**（ICMP/UDP/TCP raw, TTL/checksum, 詐称拒否）。
- 外部 UDP 中継: 実装済・**実通信試験済**（`external_udp_and_tcp_via_sstp`, SSTP_TEST_EGRESS_IP）。
- 外部 TCP 中継: 実装済・**実通信試験済**（`external_tcp_via_sstp`, 生 TCP ハンドシェイク）。
- ~~NAT 資源管理（TCP Semaphore/UDP フローテーブル）~~ → **R07c/R07d で実装済**: TCP は `Semaphore(max_tcp_per_client)`＋`OwnedSemaphorePermit`、UDP はフロー毎ソケット＋所有タスクのフローテーブル（`max_udp_per_client`・idle 回収・世代ID）。JoinSet 全タスク所有権は R07b。
- 外部 ICMP Echo: **未実装**。
- Windows 標準クライアント相互運用: **BLOCKED**（Windows 実機なし）。
- コンテナ試験: **BLOCKED**（ランタイムなし）。
- **外部 TCP/UDP は基本通信が成立した段階であり、NAT 全体は未完成**。

## 4. 既知の問題と技術的負債（現在のコミットコードと照合済）

- ~~**Router Err フォールバック**~~ → **R07a で解決**: `serve.rs` の `if route().is_err()` フォールバックと `external_dst()` を廃止。`router.route()` が `enum Route{Internal,External{dst,ipv4},Dropped}` を返し、外部は全IPv4検証通過後のみ。
- ~~**IPv4 共通検証の一元化不足**~~ → **R07a で解決**: `router.route()` が唯一の検証経路。重複検証を廃止。
- ~~**external_access=false 未反映**~~ → **R07a で解決**: `run_session` で false のとき `Usernet` 非生成（`nat=None`）。
- ~~**ACL 特殊用途アドレス**~~ → **R07a で解決**: `acl.rs` に `NEVER_RELAY_RANGES`（常に拒否）と `PRIVATE_RANGES`（明示allowで許可）を導入。
- ~~**TCP count 非解放**~~ → **R07c で解決**: `usernet.rs` はセッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で取得し `OwnedSemaphorePermit` を中継タスクが保持。成功/失敗/異常/abort で RAII 解放。超過時は仮想 `TcpStream` を `drop`。JoinSet は `join_next` で継続回収。
- ~~**UDP データグラム毎ソケット**~~ → **R07d で解決**: フロー毎に 1 つの OS UDP ソケット＋1 つの所有タスク。`(src,dst)` キーで Manager が管理、同一フローはキューへ投入、データグラム毎のソケット/受信タスク非生成。
- ~~**UDP フローテーブル回帰**~~ → **R07d で解決**: 旧失敗（共有 `Arc<OsUdp>` 並行 recv）を避け、単一オーナータスクで直列化。`udp_same_flow_socket_reuse` 等で単一・複数データグラム・ソケット再利用を確認。世代IDで旧フロー終了の誤削除を防止。
- ~~**子タスク detach**~~ → **R07b2 で解決**: `usernet.rs` は各マネージャが停止時に自らの子 `JoinSet` を `abort_and_join`（abort 後 join_next で期限付き回収）してから return。`Usernet::shutdown` はマネージャを await して子のドレインを確認。停止要求（watch）と停止完了を区別。
- ~~**終了待ち**~~ → **R07b2 で解決**: `run_session` は `nat.shutdown(2s)` で NAT と tx を確実に落としてから writer を 2s 期限で停止・回収（`AbortOnDrop` でキャンセル時も abort）。無期限待機なし。
- ~~**Gate 失効/終了順序**~~ → **R07b2 で解決**: `SessionGate.closing` を `Arc<AtomicBool>` で共有（Clone 間で失効）。終了順序 ①gate.close ②Router 解除 ③NAT 停止 ④writer 停止 ⑤Reservation 解放を実装。
- **write/flush 期限・異常終了通知**: 部分（R07b2）。write/flush に `WRITE_TIMEOUT`（10s）を適用し、writer 完了を `run_session` の select で監視して reader 待ちを解除。`AbortOnDrop` で親キャンセル/panic 時も abort。NAT inject は `try_send` で非ブロッキング。
- ~~**サーバ側 detach**~~ → **R07b2 で解決**: 単一 `supervisor()` が 1 つの `JoinSet` で全接続タスクを所有（登録競合なし・`try_join_next` で蓄積防止）。`ServerHandle` は `Drop` で abort（detach 防止）、`shutdown()` で `SUPERVISOR_HARD` 期限付き await。接続上限時は `try_acquire_owned` で拒否し shutdown を妨げない。
- ~~**TCP count 非解放**~~ → **R07c で解決**: `usernet.rs` はセッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で取得し `OwnedSemaphorePermit` を中継タスクが保持。成功/失敗/異常/abort で RAII 解放。超過時は仮想 `TcpStream` を `drop`。JoinSet は `join_next` で継続回収。
- ~~**UDP データグラム毎ソケット**~~ → **R07d で解決**: フロー毎に 1 つの OS UDP ソケット＋1 つの所有タスク。`(src,dst)` キーで Manager が管理、同一フローはキューへ投入、データグラム毎のソケット/受信タスク非生成。
- ~~**UDP フローテーブル回帰**~~ → **R07d で解決**: 旧失敗（共有 `Arc<OsUdp>` 並行 recv）を避け、単一オーナータスクで直列化。`udp_same_flow_socket_reuse` 等で単一・複数データグラム・ソケット再利用を確認。世代IDで旧フロー終了の誤削除を防止。
- **SSTP/PPP 制御**: Echo/Disconnect/Abort/LCP Terminate 等の一部のみ。
- **MRU 交渉**: 双方向 MRU・宛先 MRU 未実装。設定 MRU と SSTP 4095 上限の整合（4089）未整備。
- **認証試行制限**: 未実装。
- **TLS 世代管理残**: 期限切れ新規拒否の接続毎評価・セッション再開分離の完全版が残。
- **外部 ICMP Echo**: 未実装。

## 5. 失敗した実装と教訓

### UDP フローテーブル版の回帰
- **試した方式**: `usernet.rs` で `(src,dst)` をキーに `HashMap<_, UdpFlow{sock:Arc<OsUdp>, last}>` を持ち、同一フローで OS UDP ソケットを再利用。idle スイーパで回収。データグラム毎に `udp_flow` タスクを spawn し共有 sock で send/recv。
- **失敗した試験**: `external_udp_and_tcp_via_sstp`（単一データグラム）が `Ipv4Packet::new_checked` で Err（2通目追加時は特に失敗）。1通目は以前 PASS していたが、flow-table 版で単一も回帰。
- **判明した原因**: 同一 `Arc<OsUdp>` に対して複数 `udp_flow` タスクが並行 `recv` し、応答の関連付け/順序が崩れる疑い。flow の `last` 更新とスイーパのロック競合の可能性。
- **未解明**: 単一データグラムでも失敗した正確なメカニズム（recv の取り合い、connect 再指定、応答の宛先/ポート）。
- **revert 理由**: 動作していた単一データグラム試験を壊すため、動作版（`af393a4:usernet.rs`、データグラム毎ソケット）に復元。
- **再実装時の注意**: フロー毎に単一の reader タスクを置き、送受信を直列化する。共有 sock への並行 recv を避ける。ソケット再利用時は connect を維持し、応答元検証をフロー単位で行う。回帰前に単一データグラム試験を先に通す。
- **復元可能コミット**: 動作版 `af393a4:src/usernet.rs`（`git show af393a4:src/usernet.rs`）。flow-table 版はコミットしていない（revert 済）。
- **R07d で再実装・解決（2026-12-04）**: 上記「再実装時の注意」どおり、フロー毎に単一の所有タスク（単一 reader）で送受信を直列化し、共有 `Arc<OsUdp>` の並行 recv を排除。`udp_same_flow_socket_reuse`（同一ソケット再利用）・`udp_multiple_responses`・`udp_flow_limit_and_idle_reuse` 等で単一/複数データグラム・複数応答・上限/idle を確認し、回帰なし。

## 6. 開発環境と再現手順

- OS: Debian 13 (trixie), kernel 6.12, x86_64
- Rust: 1.100.1（`rust-toolchain.toml` 固定）, musl target `x86_64-unknown-linux-musl` 導入済, `musl-gcc` あり
- ビルド: `cargo build --release --target x86_64-unknown-linux-musl`
- host 試験: `cargo test`
- musl 試験: `cargo test --target x86_64-unknown-linux-musl`
- fmt/clippy: `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`
- **ネットワーク名前解決が不安定なため `cargo --locked --offline` を使用**（依存はキャッシュ済）。依存ライブラリを変更して回避しない。
- release バイナリ: `target/x86_64-unknown-linux-musl/release/sstp-usernet`
- 静的確認: `readelf -lW` (PT_INTERP なし), `readelf -dW` (DT_NEEDED なし), `sha256sum`
- 外部実通信: `SSTP_TEST_EGRESS_IP=192.168.3.230 cargo test --test usernet_integration`（非ループバック IPv4。無い環境では外部実通信試験は BLOCKED 記録、本番 ACL バイパス禁止）
- Phase 0/1 PoC: `sstp-usernet phase0-selftest`, `sstp-usernet phase1-poc`
- 制約: Windows 実機なし、Ping Socket 不可（`ping_group_range` 空）、コンテナランタイムなし

## 7. 参照先

- `AGENTS.md` §5.1.1(TLS), §5.2/§5.4(SSTP/Crypto Binding), §6.1〜6.4(NAT/ICMP), §7.1(設定), §8(安全性), §9(フェーズ), §10(試験)
- `src/poc_phase1.rs`（TCP SYN/SYN-ACK/ACK, データ処理, Ping Socket）
- netstack-smoltcp upstream `examples/forward.rs`（`handle_inbound_stream`）
- `Cargo.lock` 固定依存（rustls 0.23.48, netstack-smoltcp 0.2.5, smoltcp 0.14.0, socket2 0.6.5, rcgen 0.14.10, tokio 1.54.1 等）
- 主要コミット: `7304579`(P0) `1d1669f`(P1) `2eda83c`(P2) `80d5485`(R04c) `fb234ca`(P4a) `af393a4`(R06c) `5124cd8`(R06e)
- 試験: `tests/phase0_link.rs`, `tests/phase1_poc.rs`, `tests/phase2_auth.rs`, `tests/ppp_neg.rs`, `tests/serve_handshake.rs`, `tests/router_integration.rs`, `tests/usernet_integration.rs`, `tests/session_teardown.rs`, `tests/tcp_flow_limit.rs`, `tests/udp_flow_limit.rs`（共通ヘルパ `tests/common/mod.rs`）

## 8. 次回の作業順序（優先度・依存・合格条件）

1. ~~**Router/NAT 境界・ACL 安全性**~~ → **R07a 完了（2026-12-04）**: IPv4 検証一元化（`router.route` 単一経路）・3値分類・不正パケットのNAT非フォールバック・external_access=false で Usernet 非生成・ACL特殊用途（NEVER_RELAY/PRIVATE）確立。試験: router 単体8・acl 単体7・統合4（`denied_invalid_and_disabled_external_create_no_socket`, `loopback_destination_creates_no_socket`）。既存の外部TCP/UDP実通信は回帰なし。
2. ~~**セッション終了処理・全子タスク所有権**~~ → **R07b・R07b2 完了（2026-12-04）**: 単一 `supervisor()` が 1 つの `JoinSet` で接続タスクを所有（登録競合・蓄積なし）。`Usernet` は watch 協調停止で各マネージャが子を `abort_and_join` してから return し、`Usernet::shutdown` がマネージャを await。`SessionGate.closing` 共有（Clone 間失効）。終了順序 ①gate.close ②Router 解除 ③NAT 停止 ④writer 停止（`AbortOnDrop`＋`WRITE_TIMEOUT`）⑤Reservation 解放。`ServerHandle` は `Drop` abort・`shutdown()` は `SUPERVISOR_HARD` 期限付き await、接続上限時は `try_acquire_owned` で拒否。試験: `tests/session_teardown.rs` 9件（CallDisconnect/CallAbort/TLS EOF/UDP応答待ち切断/server 正常終了/複数セッション/max_clients/connect競合/NAT停止後ソケット非生成, host/musl PASS, `ip_a==ip_b` 確認, ランタイム生存下で回収確認）。**残（次工程）**: TCP Semaphore・UDP フローテーブル、トキオタスク数の直接計測、親タスク単体キャンセル・ライタ書込停止の直接試験。
3. ~~**TCP Semaphore**~~ → **R07c 完了（2026-12-04）**: `usernet.rs` の単調増加 `count` を廃止し、セッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で非ブロッキング取得。`OwnedSemaphorePermit` を中継タスクが生存期間中保持し、成功/失敗/異常/abort で RAII 解放。超過時は仮想 `TcpStream` を `drop`（待機タスク非生成）。`tcp_conn` の接続期限を `limits.connect_timeout_sec` に、`copy_bidirectional` の `Err` をログ。JoinSet は `tcp.next`/`join_next`/`stop` を select で継続回収（空セット busy loop 回避）。試験: `tests/tcp_flow_limit.rs` 2件（`tcp_flow_limit_and_reuse`, `tcp_connect_refused_reuses_permit`, host/musl PASS, 同一セッション内フロー終了・枠再利用・SSTP切断回収）。**残**: UDP フローテーブル、half-close・connect timeout の実証。
4. ~~**UDP フローテーブル**~~ → **R07d 完了（2026-12-04）**: フロー毎に 1 OS UDP ソケット＋1 所有タスク（並行 recv なし）。`(src,dst)` キー・世代ID・有界キュー・connected ソケット・最終通信時刻。同一フローはキューへ投入。select で送信/受信/idle/stop。`max_udp_per_client` は同時フロー上限、超過拒否・既存継続・idle 回収・枠再利用。応答 `(payload,dst,src)`、切断で `abort_and_join`。試験: `tests/udp_flow_limit.rs` 5件（ソケット再利用・複数応答・独立フロー・上限/idle・Alice/Bob 分離, host/musl PASS）。**残**: TCP FIN/half-close・connect timeout、全タスク終了の厳密検証。
5. **異常系・隔離試験**: half-close、接続拒否、timeout、Alice/Bob外部通信隔離、切断回収。合格: T07/T08/T09/T10の全条件。
6. **外部 ICMP Echo**: 非特権 Ping Socket、auto/enabled/disabled、擬似成功禁止。
7. **SSTP/PPP 制御・認証・TLS 残**: Echo/Disconnect/Abort、LCP Terminate、認証試行制限、TLS世代分離の完全版。
8. **Phase 5 独立クライアント**: 既存の独立 SSTP/PPP クライアントで実接続。
9. **Phase 6 Windows 標準クライアント**: Windows 実機（BLOCKED 環境）。
10. **Phase 7 OCI・最終品質**: scratch 非特権コンテナ、fuzzing、依存監査、README。

各作業は上記合格条件を満たすまで次へ進まない。未達は PENDING/BLOCKED として `docs/TEST_MATRIX.md` に記録。

---
**このセッションはここで終了する。次セッションは Phase 3 残（init/SSTP/PPP 結合）と Phase 4b NAT 資源管理から再開する。v0.1 は未完了。**