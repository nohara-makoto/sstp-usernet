# sstp-usernet — 開発引き継ぎ文書 (HANDOFF)

- 作成: 2026-12-04（第1開発セッション終了時）
- 更新: 2026-12-04（第3セッション R08a・R08b-1・R08b-2・R08b-2a 完了）
- 対象: v0.1（`AGENTS.md`）。**v0.1 は未完了**。第3セッション継続で R08c（SSTP/PPP制御・認証試行制限・TLS世代分離の完全版）から再開する。
- 状態: 第3セッションは R08b-1 で一旦区切り。TCP FIN/half-close/timeout（R08a）と双方向MRU/MTU/UDP境界（R08b-1）を実証。本書は継続向けに整理済み。

## 1. プロジェクトの目的と設計原則

- **目的**: Linux 上で非特権・完全ユーザーモードの SSTP VPN サーバ。Windows 標準 SSTP クライアントが接続でき、仮想 IPv4 内で端末間通信、外部宛て TCP/UDP をユーザーモード NAT で中継する。外部 ICMP Echo は非特権 Ping Socket が使える場合のみ。
- **上位文書**: `AGENDA.md`（理念・不変条件）と `AGENTS.md`（v0.1 仕様・試験・完成判定）。両者は変更禁止。矛盾時は記録して人間の判断を求める。
- **Rust + musl 完全静的リンク・単一バイナリ**。設定・秘密は外部ファイル。
- **TUN/TAP・カーネル PPP・pppd・Raw Socket・特権・追加 Capability 不要**。
- **upstream 無改変**。独自 TLS/暗号/TCP-IP スタック禁止。
- **自作コードは `#![forbid(unsafe_code)]`**。入力は全て信頼できない。
- 優先順位: 安全性・正しさ > 可搬性 > 単純性 > 性能。

## 2. 現在のアーキテクチャとタスク所有構造

データフロー（外部宛て）:
```
Windows SSTP client
  -> TCP/TLS (rustls)
  -> HTTP SSTP_DUPLEX_POST (sstp.rs)
  -> SSTP control/data (sstp.rs)
  -> PPP LCP/IPCP/CHAP (ppp.rs, mschapv2.rs, mppe.rs, crypto_binding.rs)
  -> SessionGate (session.rs)  [認証∧CB∧LCP∧IPCP∧IP予約∧!closing]
  -> Router (router.rs)  [内部L3 or 外部分類 Route{Internal,External,Dropped}]
  -> Usernet (usernet.rs)  [netstack-smoltcp -> OS TCP/UDP]
  -> OS sockets
```

タスク所有構造（R07b2/R07c/R07d で確立）:
- **サーバ側**: 単一 `supervisor()` が 1 つの `JoinSet<u64>` で全接続タスクを所有。accept・登録・reap が同一タスク内のため登録競合なし。`try_join_next` で終了済みハンドルを逐次回収（蓄積防止）。停止は accept 停止→全 session に closing+notify→`SHUTDOWN_GRACE` で `join_next` ドレイン（残り abort）。`ServerHandle` は `Drop` で abort（detach 防止）、`shutdown()` は `SUPERVISOR_HARD` 期限付き await。接続上限時は `try_acquire_owned` で拒否し shutdown を妨げない。
- **セッション側 (`Usernet`)**: `watch` 協調停止を全マネージャへ配布。各マネージャ（runner / stack 入出力 / TCP / UDP）は停止時に自らの子 `JoinSet` を `abort_and_join`（abort 後 join_next で期限付き回収）してから return。`Usernet::shutdown` はマネージャを await して子のドレインを確認。停止要求（watch `send(true)`）と停止完了（supervisor future 完了）を区別。
- **PPP writer**: `AbortOnDrop<JoinHandle>` で親タスクのキャンセル・panic 時も writer を abort。`WRITE_TIMEOUT`（10s）で write/flush に期限。`run_session` の select が writer 完了を監視して reader 待ちを解除（二重 poll 防止に `writer_finished` フラグ）。
- **終了順序（run_session）**: ① `gate.close()`（共有 closing）② `drop(reg)`（Router 解除・配送停止・router tx 破棄）③ `nat.shutdown(2s)`（NAT 全タスク・外部OSソケット回収）④ writer を 2s 期限で停止・回収 ⑤ `drop(reservation)`（仮想IP・session id 解放）。各段有界。
- **TCP (R07c)**: セッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で非ブロッキング取得。`OwnedSemaphorePermit` を中継タスクが生存期間中保持（connect＋中継）し、成功/失敗/異常/abort で RAII 解放。超過時は仮想 `TcpStream` を `drop`（待機タスク非生成）。`tcp_relay` は `pending` ステージ→ループ先頭で `spawn`、select は `tcp.next`/`children.join_next`（`if has_children` で空セット busy loop 回避）/`stop`。`tcp_conn` の接続期限は `limits.connect_timeout_sec`、`copy_bidirectional` の `Err` は呼び出し側で `debug` ログ（個別フロー失敗でセッション全体は終了しない）。
- **UDP (R07d)**: セッション単位フローテーブル。1 フロー = 1 OS UDP ソケット＋1 所有タスク（**並行 recv なし**）。キー `(client src, external dst)`。フローは世代ID・有界送信キュー・connected ソケット・最終通信時刻を持つ。同一フローへの新規データグラムはキューへ `try_send`。フロータスクは select で「クライアント送信 / OS 受信 / idle / stop」を処理（複数応答・非1対1 UDP 対応）。応答は成功実装と同一の `(payload, dst, src)` 順序。受信バッファ `mtu+1` で切り詰め検出、切り詰めは配送しない。`max_udp_per_client` は同時フロー上限（累積非依存）、超過拒否・既存継続・idle 回収・枠再利用。世代IDで旧フロー終了が新同一キーを誤削除しない。OS ソケット生成前に ACL 検査、stop 後は新規フロー禁止。

主要ファイル責務:
- `src/serve.rs`: TCP 待受・TLS accept・HTTP・SSTP CallConnect・PPP ネゴシエーション・`run_session`・Router/Usernet 結合・`supervisor`/`ServerHandle`。
- `src/session.rs`: `SessionGate`（転送許可の論理積・共有 closing）、`IpAllocator`、`SessionRegistry`（ユーザー/IP 一意、`Reservation` RAII）。
- `src/router.rs`: 仮想 IPv4 L3 転送。送信元詐称拒否、IPv4/checksum/TTL/frag 検証、`Route{Internal,External,Dropped}`、client_to_client、ルーター自身 ICMP Echo、TTL 減算+checksum 更新、未割当/予約 dst の外部流出防止。
- `src/acl.rs`: 外部宛先 ACL（loopback/link-local/unspecified/broadcast/multicast/仮想サブネット/server_ip 常時禁止、`NEVER_RELAY_RANGES` 常時拒否、`PRIVATE_RANGES` は明示 allow、deny_cidrs 優先、allow_public=グローバルユニキャストのみ）。
- `src/usernet.rs`: セッション単位 netstack-smoltcp。TCP Semaphore・UDP フローテーブル・外部中継・応答を raw IPv4 で返す。
- `src/sstp.rs`: HTTP ヘッド解析、SSTP 4B ヘッダ+制御/データパケット、属性、Crypto Binding 検証。
- `src/ppp.rs`: PPP フレーミング（LCP/IPCP/CHAP）。
- `src/tls.rs`: 証明書読込・検証・世代交換・ホットリロード。
- `src/poc_phase1.rs`: Phase 1 PoC（生 IPv4 TCP/UDP 中継、Ping Socket）。TCP SYN/SYN-ACK/ACK とデータ処理の参照実装。
- 他: `auth.rs`(NTハッシュ), `mschapv2.rs`, `mppe.rs`, `crypto_binding.rs`, `config.rs`, `init.rs`, `phase0.rs`。

パケット境界（重要）:
- SSTP wire = 4B SSTP ヘッダ + PPP フレーム。PPP フレーム = 2B Protocol Field + IPv4 パケット。
- `sstp::parse_frame()` は PPP フレーム（Protocol Field 込み）を返す。`ppp::split()` は 2B Protocol Field を除去し IPv4 を返す。
- netstack-smoltcp は生 IPv4 を要求。`nat.inject` には `ppp[2..]`（Protocol Field 除去済み）を渡す。
- netstack TCP API: `local` = VPN クライアント、`remote` = 外部接続先。ACL/connect には `remote` を使う。

## 3. 現在の実装状況（PASS / PENDING / BLOCKED）

凡例: 実装済/単体試験済/実通信試験済/部分実装/未実装/FAIL/BLOCKED。

- ビルド・静的リンク: **PASS**（musl static-pie, no PT_INTERP/DT_NEEDED, 実測済）。
- Phase 0/1 PoC: **PASS**（`phase0-selftest` 11/11, `phase1-poc` 3/3）。
- MS-CHAPv2/MPPE/Crypto Binding: **PASS**（RFC 2759/3079, MS-SSTP ベクタ）。
- TLS ホットリロード: **PASS**（世代交換・失敗維持・期限切れ新規拒否）。
- `init`/`check-config`/`hash-password`: **PASS**。
- SSTP HTTP/パケット: **PASS**（独立固定バイト列試験あり）。
- PPP LCP/IPCP/CHAP: **PASS**。
- 仮想ルーター（内部 L3）: **PASS**（単体6＋2セッション実転送 `two_sessions_internal_ipv4`）。
- 外部 TCP 中継: **PASS（基本通信＋フロー上限・枠再利用＋FIN/half-close/timeout）**（`external_tcp_via_sstp`, `tcp_flow_limit_and_reuse`, `tcp_connect_refused_reuses_permit`, `tests/tcp_close.rs` 5件: `client_half_close_graceful_fin_reuses_permit`, `external_os_half_close_then_client_fin`, `connect_timeout_releases_permit`, `limit_blocks_full_handshake_third_flow`, `graceful_fin_isolated_and_reclaimed_on_disconnect`）。
- 外部 UDP 中継: **PASS（基本通信＋フローテーブル・再利用・idle）**（`external_udp_and_tcp_via_sstp`, `udp_same_flow_socket_reuse`, `udp_multiple_responses`, `udp_independent_flows`, `udp_flow_limit_and_idle_reuse`, `udp_alice_bob_same_port_isolated`）。
- セッション終了・全タスク所有権: **PASS（部分）** — 終了・回収は `tests/session_teardown.rs` 9件で実証。R08b-2: supervisor 常時回収・JoinError メタ回収、base タスク異常終了の run_session 伝播、`ServerHandle` キャンセル安全（`tests/teardown_cancel.rs` 2件）。R08b-2a: UDP Manager の `task_to_flow` による FlowEntry 回収（正常/panic/abort、世代チェック）、UDP writer 異常終了の即時伝播、base task の panic を `catch_unwind` で検知、応答キュー Full/Closed 区別、`shutdown_result` による再呼び出し結果の保持（fault-injection `tests/fault_injection.rs` 6件）。ただしトキオタスク数の直接計測・ライタ書込停止の直接試験は **PENDING**（§9）。
- TCP FIN/half-close・connect timeout: **PASS**（R08a。`tests/tcp_close.rs` 5件で client/server 両方向 half-close・graceful FIN・connect timeout・上限超過の完全ハンドシェイク・permit 再利用を実証。本番中継は `copy_bidirectional` で変更不要）。
- 双方向 MRU・宛先 MRU・SSTP 最大フレーム長整合: **PASS**（R08b-1。`serve::ppp_negotiate` がクライアント LCP MRU を解析し `MruSet` を算出、Router がセッション毎 `recv_mru` を入/出で検証、usernet が `min(local,peer,4089)` を MTU に、UDP payload 上限 = MTU-28。`tests/mru_mtu.rs` 6件＋router 単体3件）。
- SSTP/PPP 制御（Echo/Disconnect/Abort/LCP Terminate の完全版）: **PENDING（一部のみ）**。
- 認証試行制限: **PENDING（未実装）**。
- TLS 世代分離の完全版（接続毎期限評価・再開分離）: **PENDING（主要部 PASS）**。
- 外部 ICMP Echo: **PENDING（未実装）**。
- Windows 標準クライアント相互運用: **BLOCKED**（Windows 実機なし）。
- コンテナ試験: **BLOCKED**（ランタイムなし）。
- Ping Socket 実疎通: **BLOCKED**（`ping_group_range` 空）。

## 4. 既知の問題と技術的負債（残課題のみ・重複整理済み）

R07a〜R07d で解決済みの項目（Router Err フォールバック / IPv4 検証一元化 / external_access 未反映 / ACL 特殊用途 / TCP count 非解放 / UDP データグラム毎ソケット / UDP フローテーブル回帰 / 子タスク detach / 終了待ち / Gate 失効・終了順序 / サーバ側 detach）は本書 §2・§3 に反映済みで、ここには残課題のみを記す。

- **write/flush 期限・異常終了通知**: 部分。`WRITE_TIMEOUT`（10s）と writer 完了監視（`AbortOnDrop`）は実装済。個別の write/flush タイムアウト種別と異常終了の明示通知は未整備。
- **SSTP/PPP 制御**: Echo/Disconnect/Abort/LCP Terminate 等の一部のみ。
- **認証試行制限**: 未実装（送信元IP依存の SNI プロキシ経由でも機能する方式が必要）。
- **TLS 世代管理残**: 期限切れ新規拒否の接続毎評価・セッション再開分離の完全版が残。
- **外部 ICMP Echo**: 未実装。
- **全タスク終了の厳密検証**: R08b-2/R08b-2a で supervisor 常時回収・JoinError メタ回収（SessionMeta＋UDP FlowEntry）・base タスク異常/panic 伝播・UDP writer 即時伝播・`ServerHandle` キャンセル安全・終了結果の正確な集約を実装・試験済。残：トキオタスク数の直接計測・ライタ書込停止の直接試験（§9、R08c 以降）。
- **ICMP エラー生成（TTL/MTU/DF）**: v0.1 は破棄のみ。規格準拠の ICMP エラー返送は未実装（対象外として記録）。

## 5. 失敗した実装と教訓（UDP フローテーブル）

### UDP フローテーブル版の回帰（第1セッション）
- **試した方式**: `(src,dst)` キーに `HashMap<_, UdpFlow{sock:Arc<OsUdp>, last}>`、同一フローで OS UDP ソケット再利用、idle スイーパ回収。データグラム毎に `udp_flow` タスクを spawn し**共有 sock で send/recv**。
- **失敗した試験**: `external_udp_and_tcp_via_sstp`（単一データグラム）が `Ipv4Packet::new_checked` で Err。1通目は以前 PASS していたが flow-table 版で単一も回帰。
- **判明した原因**: 同一 `Arc<OsUdp>` に複数タスクが**並行 recv** し、応答の関連付け/順序が崩れる疑い。`last` 更新とスイーパのロック競合の可能性。
- **revert**: 動作版 `af393a4:src/usernet.rs`（データグラム毎ソケット）に復元。flow-table 版は未コミット。
- **再実装時の注意**: フロー毎に単一 reader タスクを置き送受信を直列化。共有 sock への並行 recv を避ける。ソケット再利用時は connect を維持し応答元検証をフロー単位で。回帰前に単一データグラム試験を先に通す。

### R07d で再実装・解決（2026-12-04）
- 上記「再実装時の注意」どおり、フロー毎に**単一の所有タスク（単一 reader）**で送受信を直列化し、共有 `Arc<OsUdp>` の並行 recv を排除。
- `udp_same_flow_socket_reuse`（同一ソケット再利用）・`udp_multiple_responses`・`udp_independent_flows`・`udp_flow_limit_and_idle_reuse`・`udp_alice_bob_same_port_isolated` で単一/複数データグラム・複数応答・独立フロー・上限/idle・分離を確認し、**回帰なし**。
- 旧動作版の復元: `git show af393a4:src/usernet.rs`。

## 6. 開発環境・ビルド・再現手順

- OS: Debian 13 (trixie), kernel 6.12, x86_64
- Rust: 1.100.1（`rust-toolchain.toml` 固定）, musl target `x86_64-unknown-linux-musl` 導入済, `musl-gcc` あり
- **ネットワーク名前解決が不安定なため `cargo --locked --offline` を使用**（依存はキャッシュ済）。依存ライブラリを変更して回避しない。
- ビルド（release, musl 静的）: `cargo build --locked --offline --release --target x86_64-unknown-linux-musl`
- host 試験: `cargo test --locked --offline`
- musl 試験: `cargo test --locked --offline --target x86_64-unknown-linux-musl`
- fmt: `cargo fmt --all -- --check`
- clippy: `cargo clippy --locked --offline --all-targets -- -D warnings`
- 静的確認: `readelf -lW`（PT_INTERP なし）, `readelf -dW`（DT_NEEDED なし）, `sha256sum`
- 外部実通信: `SSTP_TEST_EGRESS_IP=192.168.3.230 cargo test --locked --offline --test usernet_integration --test tcp_flow_limit --test udp_flow_limit`（非ループバック IPv4。無い環境では外部実通信試験は BLOCKED 記録、本番 ACL バイパス禁止）
- Phase 0/1 PoC: `sstp-usernet phase0-selftest`, `sstp-usernet phase1-poc`
- 制約: Windows 実機なし、Ping Socket 不可（`ping_group_range` 空）、コンテナランタイムなし

### 最新ビルド実測（基準コミット `4014e19`）
- release バイナリ: `target/x86_64-unknown-linux-musl/release/sstp-usernet`
- サイズ: **7,257,280 bytes**
- SHA-256: **`1802508f9d4a35e3ecaf7bebeef37245279b6e0610f10bf8e7860b6d364f0a03`**（R08b-2a）
- 形式: ELF 64-bit LSB pie executable, x86-64, static-pie linked, stripped
- PT_INTERP: なし / DT_NEEDED: なし
- `phase0-selftest` 11/11 PASS, `phase1-poc` 3/3 PASS
- 直近の基準 SHA: R08b-2 `b9efdb08…4969` / R08b-1 `90e82850…ef28`

## 7. 参照先

- `AGENTS.md` §5.1.1(TLS), §5.2/§5.4(SSTP/Crypto Binding), §6.1〜6.4(NAT/ICMP), §7.1(設定), §8(安全性), §9(フェーズ), §10(試験)
- `src/poc_phase1.rs`（TCP SYN/SYN-ACK/ACK, データ処理, Ping Socket）
- netstack-smoltcp upstream `examples/forward.rs`（`handle_inbound_stream`）
- `Cargo.lock` 固定依存（rustls 0.23.48, netstack-smoltcp 0.2.5, smoltcp 0.14.0, socket2 0.6.5, rcgen 0.14.10, tokio 1.54.1 等）
- 主要コミット: `7304579`(P0) `1d1669f`(P1) `2eda83c`(P2) `80d5485`(R04c) `fb234ca`(P4a) `af393a4`(R06c) `5124cd8`(R06e) `f191144`(docs) `32bb390`(R07a) `6439f1d`(R07b) `7c4591b`(R07b2) `7a72589`(R07c) `4014e19`(R07d)
- 試験ファイル: `tests/phase0_link.rs`, `tests/phase1_poc.rs`, `tests/phase2_auth.rs`, `tests/ppp_neg.rs`, `tests/serve_handshake.rs`, `tests/router_integration.rs`, `tests/usernet_integration.rs`, `tests/session_teardown.rs`, `tests/tcp_flow_limit.rs`, `tests/tcp_close.rs`, `tests/mru_mtu.rs`, `tests/teardown_cancel.rs`, `tests/fault_injection.rs`(feature), `tests/udp_flow_limit.rs`（共通ヘルパ `tests/common/mod.rs`）

## 8. 次回の作業順序（第3セッション）

各作業は合格条件を満たすまで次へ進まない。未達は PENDING/BLOCKED として `docs/TEST_MATRIX.md` に記録。T07/T09/T10 は全体を PASS に変更しない（部分PASSのまま、全条件充足時のみ更新）。

- **R08a: TCP FIN/half-close・connect timeout・上限超過試験の完成** — **完了（第3セッション）**。`tests/tcp_close.rs` 5件で client/server half-close・graceful FIN・connect timeout・3本目完全ハンドシェイク時の OS 接続非発生・permit 再利用を実証。T07 の TCP 全条件が充足し T07 は **PASS**。
- **R08b-1: 双方向MRU・MTU・UDPパケット境界の整合** — **完了（第3セッション）**。`serve::ppp_negotiate` がクライアント LCP MRU(type 1)を解析し `MruSet{local_recv_mru, peer_recv_mru}` を算出（peer既定1500, 上限4089）。Router がセッション毎 `recv_mru` を入方向(`local_recv_mru`)・出方向(宛先`recv_mru`)で検証。usernet の MTU = `min(local,peer,4089)`、UDP payload 上限 = `MTU-28`、受信バッファ = 上限+1 で切り詰め検出・超過配送防止。`tests/mru_mtu.rs` 6件＋router 単体3件。T05 は **PASS**。R08a 証拠補強（half-close 後のデータ assert、connect timeout の拒否/timeout 区別・BLOCKED 記録）も完了。
- **R08b-2: UDP/JoinSet/stack runner/強制終了の資源回収** — **完了（第3セッション）**。supervisor の `join_next_with_id` 常時回収・JoinError 時 SessionMeta 回収、base タスク（runner/bridge/manager/writer）異常終了の `fatal` 伝播→run_session で gate 閉鎖・NAT/writer 回収・IP 予約解放（他セッション継続）、`ServerHandle::shutdown/wait` の AbortOnDrop キャンセル安全（`tests/teardown_cancel.rs` 2件）、fault-injection（`--features fault-injection`）で panic ユーザ回収＋IP再利用・runner 異常で該当セッションのみ終了（`tests/fault_injection.rs` 2件）。`abort_and_join` は回収未確認を成功と報告しない。UDP Full/Closed 区別、LCP MRU 検証も追加。
- **R08b-2a: 異常終了処理の独立レビュー反映** — **完了（第3セッション）**。UDP writer 異常終了の即時伝播（`break 'relay`）、UDP Manager の `task_to_flow` による FlowEntry 回収（正常/panic/abort、世代チェック、旧世代で新世代を削除しない）、base task の panic を `catch_unwind` で検知し通常停止と区別、応答キュー Full（データグラム破棄・フロー維持）/Closed（フロー終了）区別、`abort_and_join`/`shutdown_result` で回収未確認を成功と報告しない。fault-injection 6件（`udp_flow_panic_reuses_slot_and_bob_continues`, `udp_writer_panic_closes_only_that_session`, `base_panic_closes_only_that_session`, `udp_response_full_keeps_flow` 他）。
- **R08c: SSTP/PPP制御・認証試行制限・TLS残課題**（次工程）
  - Echo/Disconnect/Abort/LCP Terminate の完全版、認証試行制限（ユーザー名＋全体制限）、TLS 世代分離の完全版（接続毎期限評価・再開分離）。T09 のタスク数直接計測・ライタ書込停止の直接試験もここで扱う。
- **R08d: 外部ICMP Echoと利用不可環境での縮退**
  - 非特権 Ping Socket、auto/enabled/disabled、擬似成功禁止、非許可環境で TCP/UDP・内部ping 継続。
- **Phase 5: 独立SSTPクライアントによる結合試験**（既存の独立クライアントで実接続）。
- **Phase 6: Windows標準SSTPクライアント実証**（Windows 実機。現状 BLOCKED）。
- **Phase 7: OCI・最終品質保証**（scratch 非特権コンテナ、fuzzing、依存監査、README、SBOM）。

## 9. 独立レビューからの追加引き継ぎ事項（未達・追加検証）

以下は第2セッションの独立レビューで未達または追加検証事項として記録されたもの。R08a/R08b で扱う。

1. **UDP payload 上限と MTU 整合**: ~~UDP 受信バッファ/配送上限は IP ヘッダ・UDP ヘッダを含めた MTU と整合が必要~~ → **R08b-1 完了**（payload 上限 = MTU-28、バッファ上限+1、`udp_max_payload_boundary`/`udp_over_max_reply_not_truncated`）。
2. **TCP 上限超過試験の ACK 送信**: ~~3本目の SYN のみでなく、SYN-ACK に対する ACK まで送信して上限超過時の OS 接続非発生を検証する~~ → **R08a 完了**（`limit_blocks_full_handshake_third_flow`）。
3. **UDP idle 期限延長の独立試験**: ~~通信継続により `last` が更新され idle が延長されることを独立に試験する~~ → **R08b-1 完了**（`mru_mtu::udp_idle_extension`）。
4. **UDP ソケット生成直前の停止状態確認**: ~~OS ソケット生成直前で stop 状態を再確認する~~ → **R08b-1 完了**（bind 前後で stop 再確認を追加、既存 teardown 試験で回帰確認）。
5. **JoinSet 異常終了・panic 時のメタデータ回収**（2層に分離）:
   - **(a) Supervisor の SessionMeta 回収**（セッションタスクの panic/abort）: `join_next_with_id` の `Err(JoinError).id()` と `task_to_session` で SessionMeta を回収 → **R08b-2 完了**（fault-injection `panic_user_is_reaped_and_server_survives`）。
   - **(b) UDP Manager の FlowEntry 回収**（フロータスクの panic/abort）: `task_to_flow: HashMap<Id,(key,gen)>` で世代チェック付き retire → **R08b-2a 完了**（fault-injection `udp_flow_panic_reuses_slot_and_bob_continues`）。旧世代の完了で新世代を削除しない。
6. **stack runner 等の致命的異常終了のセッションへの伝播**: ~~netstack runner が致命的終了した場合にセッションへ伝播しデータパスを閉じることを試験する~~ → **R08b-2 完了**（`fatal` 伝播、`runner_death_closes_only_that_session`）。
7. **強制終了時の全タスク回収の厳密な検証**: 部分。R08b-2 で `ServerHandle` キャンセル安全・`abort_and_join` の成否区別を実装・試験済。残：トキオタスク数の直接計測（R08c 以降）。
8. **TCP FIN/half-close と connect timeout**: ~~FIN による graceful close、half-close、connect timeout の実証（R08a）~~ → **R08a 完了**（`tests/tcp_close.rs` 5件）。
9. **双方向 MRU と SSTP 最大フレーム長の整合**: ~~双方向 MRU・宛先 MRU・SSTP 4095 上限（4089）の整合を試験する~~ → **R08b-1 完了**（`MruSet`・`per_session_recv_mru_forward`・`sstp_max_ipv4_roundtrip`）。
10. **SSTP/PPP制御・認証試行制限・TLS世代分離・外部ICMP**: Echo/Disconnect/Abort/LCP Terminate、認証試行制限、TLS 世代分離の完全版、外部 ICMP Echo（R08c/R08d）。

## 10. 環境起因で恒常的に BLOCKED な項目

- Windows 標準 SSTP クライアント相互運用（Windows 実機なし）。
- コンテナ試験（docker/podman ランタイムなし）。
- Ping Socket 実疎通（`ping_group_range` 空）。
- 外部実通信試験は非ループバック IPv4（`SSTP_TEST_EGRESS_IP=192.168.3.230`）が必要。無い環境では BLOCKED 記録し、本番 ACL を緩めない。

---

**第2セッションはここで終了する。次セッション（第3）は R08a から再開する。v0.1 は未完了。**