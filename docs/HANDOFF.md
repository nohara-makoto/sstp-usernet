# sstp-usernet — 開発引き継ぎ文書 (HANDOFF)

- 作成: 2026-12-04（第1開発セッション終了時）
- 更新: 2026-12-05（Phase 7a-3b-1 完了。基準コミットは fe1b5f1）
- 対象: v0.1（`AGENTS.md`）。**v0.1 は未完了**。
- 次: **Phase 7a-2（残存品質保証）から再開する。**（その後 Phase 5/6）
- 状態: R08c-1 で SSTP/PPP 制御状態機械とデータパス安全を実装。R08c-1a で独立レビューを反映（RFC 1661 §5.8/§6.4、§4.6、RFC 1332/1877、MS-SSTP §2.2）。R08c-1b で交渉状態と結果の整合を修正。R08c-2 で認証試行制限・未認証接続数制限・TLS 世代管理を実装。R08c-2a でハンドシェイク期限を handshake のみに分離、AuthLimiter、per-session inbound MRU、TLS 試験を修正。R08c-2a-1 で未知ユーザーの短絡評価と sweep を修正。R08d で外部 ICMP Echo 中継を実装（実疎通は環境 BLOCKED）。R08d-1 で ICMP チェックサム検証・専用経路・外部 seq・`verify_icmp_reply`・絶対期限・try_send・起動前 resolve・範囲検証を修正。R08d-1a で Router Echo Code 確認とレート純粋関数を追加。Phase 7a-1 で ICMP 絶対期限・I/O エラー区別・再接続リーク試験を追加。Phase 7a-1b で Usernet 回収結果伝播（`JoinSet<bool>`）・Supervisor abort 後 join 確認・親子停止期限整合を実装。v0.1 は未完了。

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

タスク所有構造（R07b2〜R08b-2a で確立）:
- **サーバ側**: 単一 `supervisor()` が 1 つの `JoinSet<u64>` と `task_to_session: HashMap<task::Id,u64>` で全接続タスクを所有。select に `join_next_with_id()`（`if !set.is_empty()` で busy loop 回避）を置き常時回収。正常終了は `Ok((task_id,session_id))` で meta 除去、panic/abort は `Err(JoinError).id()` と `task_to_session` で SessionMeta を回収。停止は accept 停止→全 session に closing+notify→`SHUTDOWN_GRACE`(9s) で `join_next` ドレイン。期限超過時は `abort_all()` 後、**`SUPERVISOR_ABORT_GRACE`(2s) 以内で `join_next` により回収確認**し、未確認は `tracing::error!` で明示（正常回収と混同しない）。親子期限は worst-case セッション teardown(8s) を親が超えるよう導出で整合。`ServerHandle` は `Drop` で abort、`shutdown()/wait()` は take した `JoinHandle` を `AbortOnDrop` で包み await 中キャンセルでも supervisor を abort（detach 防止）、`SUPERVISOR_HARD`(12s) 期限付き。Phase 7a-1c で `SHUTDOWN_GRACE`(9s) は `SESSION_TEARDOWN_MAX`(各段階の和=8s) を導出で包含、abort 後 join に `SUPERVISOR_ABORT_GRACE`(2s)、`SUPERVISOR_HARD` 超過後の supervisor/reloader abort join に `SUPERVISOR_ABORT_JOIN_GRACE`(2s) を適用（無期限待機なし）。
- **セッション側 (`Usernet`)**: `watch` 協調停止を全マネージャへ配布。トップは `JoinSet<bool>`。base タスクは `spawn_base` で `AssertUnwindSafe(fut).catch_unwind()` に包み、clean（通常停止 `Ok(Ok(()))`）を `true`、異常終了 `Ok(Err(()))`・panic `Err(_)` を `false` として返し、非 clean は `fatal` チャンネルでも通知（稼働中セッション用）。各マネージャは停止時に自らの子 `JoinSet` を `abort_and_join`（全回収確認時のみ `true`）してから return。`Usernet::shutdown` は各マネージャの `bool` を集約し `all_clean && !forced` の時のみ `true`（子回収未確認・異常終了・panic・強制 abort を正常回収と混同しない）。`shutdown_result: Option<bool>` で初回結果を保持し再呼び出しで失わない。停止要求（watch `send(true)`）と停止完了（supervisor future 完了）を区別。Phase 7a-1c で `shutdown_all_clean`/`shutdown_forced` を `self` に保持し、協調ドレイン中に取得した失敗結果・強制フェーズがキャンセルで失われない（再呼び出しで再開）。Phase 7a-1d で `spawn` に `SessionGate` を渡し、入力（`inject`/`inject_icmp_echo`）、応答配送（stack-output→PPP tx）、外部 TCP/UDP/ICMP の新規ソケット生成直前（`tcp_conn`/`udp_relay`/`icmp_echo_task`）で `network_ready()` を検査（失効後の新規処理を拒否）。
- **PPP writer**: `AbortOnDrop<JoinHandle>` で親タスクのキャンセル・panic 時も writer を abort。`WRITE_TIMEOUT`（10s）で write/flush に期限。`run_session` の select が writer 完了を監視して reader 待ちを解除（二重 poll 防止に `writer_finished` フラグ）。R08c-1 でライタ入力を「完全な SSTP フレーム」に変更し、Router/NAT からの PPP フレームと SSTP 制御フレーム（Echo/Disconnect Ack/Abort/Protocol-Reject）を run_session 経由で単一ライタに集約（順序保証）。SSTP キープアライブ（Hello Timer、`limits.sstp_hello_interval_sec`/`sstp_echo_timeout_sec`）を select に追加。Phase 7a-1d で通常データと終了制御フレームを**別キュー**に分離（data: 通常＋非終了制御、term: CallDisconnectAck/CallAbort/LCP TerminateAck）。`writer_loop` は `biased` select で term を優先（満杯 data キューに非阻害）、Gate 失効後は未送信通常データを破棄、term は常に送信後 writer 終了（後続フレーム非連結）、書込エラー/期限切れは `Err` で writer 終了し接続閉鎖（不完全フレームへの連結なし）。
- **終了順序（run_session）**: ① `gate.close()`（共有 closing）② `drop(reg)`（Router 解除・配送停止・router tx 破棄）③ `nat.shutdown(2s)`（NAT 全タスク・外部OSソケット回収、未確認は debug ログ）④ writer を 2s 期限で停止・回収 ⑤ `drop(reservation)`（仮想IP・session id 解放）。各段有界。
- **TCP (R07c)**: セッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で非ブロッキング取得。`OwnedSemaphorePermit` を中継タスクが生存期間中保持し、成功/失敗/異常/abort で RAII 解放。超過時は仮想 `TcpStream` を `drop`。`tcp_relay` は `pending`→ループ先頭で `spawn`、select は `tcp.next`/`children.join_next`（`if has_children`）/`stop`。`tcp_conn` の接続期限は `limits.connect_timeout_sec`、`copy_bidirectional` の `Err` は呼び出し側で `debug` ログ（個別フロー失敗でセッション全体は終了しない）。`abort_and_join` の成否を `Result` で返し、未確認は fatal 扱い。
- **UDP (R07d/R08b-2a)**: セッション単位フローテーブル。1 フロー = 1 OS UDP ソケット＋1 所有タスク（並行 recv なし）。キー `(client src, external dst)`。フローは世代ID・有界送信キュー・connected ソケット・最終通信時刻を持つ。UDP Manager は `task_to_flow: HashMap<task::Id,(FlowKey,generation)>` を持ち、正常 `Ok((id,end))`・panic/abort `Err(JoinError).id()` いずれでも世代チェック付きで FlowEntry を retire（旧世代で新世代を削除しない）。UDP writer の panic（`writer_id` 一致）は基盤異常（fatal 即時伝播）、個別フローの panic は当該フローのみ終了（枠再利用）。送受信キューとも Full＝当該データグラムのみ破棄（フロー維持）/Closed＝フロー終了。受信バッファ `payload_max+1` で切り詰め検出、超過は配送しない。`max_udp_per_client` は同時フロー上限、超過拒否・既存継続・idle 回収・枠再利用。OS ソケット生成直前/直後で stop 再確認、生成前に ACL 検査。

主要ファイル責務:
- `src/serve.rs`: TCP 待受・TLS accept・HTTP・SSTP CallConnect・PPP ネゴシエーション・`run_session`・Router/Usernet 結合・`supervisor`/`ServerHandle`・`MruSet`/`FaultFlags` 配線。
- `src/session.rs`: `SessionGate`（転送許可の論理積・共有 closing）、`IpAllocator`、`SessionRegistry`（ユーザー/IP 一意、`Reservation` RAII）。
- `src/router.rs`: 仮想 IPv4 L3 転送。送信元詐称拒否、IPv4/checksum/TTL/frag 検証、`Route{Internal,External,Dropped}`、client_to_client、ルーター自身 ICMP Echo、TTL 減算+checksum 更新、未割当/予約 dst の外部流出防止、セッション毎 `recv_mru` の入/出検証、`SSTP_MAX_IPV4=4089`。
- `src/acl.rs`: 外部宛先 ACL（loopback/link-local/unspecified/broadcast/multicast/仮想サブネット/server_ip 常時禁止、`NEVER_RELAY_RANGES` 常時拒否、`PRIVATE_RANGES` は明示 allow、deny_cidrs 優先、allow_public=グローバルユニキャストのみ）。
- `src/usernet.rs`: セッション単位 netstack-smoltcp。TCP Semaphore・UDP フローテーブル・外部中継・応答を raw IPv4 で返す。`fatal` 伝播・`task_to_flow`・`catch_unwind`・Full/Closed・`shutdown_result`。Phase 7a-2a: `inject`→stack・既存 UDP フロー投入・UDP bind/connect 後・ICMP Echo Reply 配送前に gate 検査、外部 Identifier を socket2 `local_addr` で取得し `verify_icmp_reply` で照合（不一致拒否）。Phase 7a-2b: ICMP Echo Reply 配送直前に絶対期限を再確認。
- `src/sstp.rs`: HTTP ヘッド解析、SSTP 4B ヘッダ+制御/データパケット、属性、Crypto Binding 検証。
- `src/ppp.rs`: PPP フレーミング（LCP/IPCP/CHAP）。
- `src/tls.rs`: 証明書読込・検証・世代交換・ホットリロード。
- `src/poc_phase1.rs`: Phase 1 PoC（生 IPv4 TCP/UDP 中継、Ping Socket）。
- 他: `auth.rs`(NTハッシュ), `mschapv2.rs`, `mppe.rs`, `crypto_binding.rs`, `config.rs`, `init.rs`, `phase0.rs`。

パケット境界（重要）:
- SSTP wire = 4B SSTP ヘッダ + PPP フレーム。PPP フレーム = 2B Protocol Field + IPv4 パケット。
- `sstp::parse_frame()` は PPP フレーム（Protocol Field 込み）を返す。`ppp::split()` は 2B Protocol Field を除去し IPv4 を返す。
- netstack-smoltcp は生 IPv4 を要求。`nat.inject` には `ppp[2..]`（Protocol Field 除去済み）を渡す。
- netstack TCP API: `local` = VPN クライアント、`remote` = 外部接続先。ACL/connect には `remote` を使う。
- IPv4 実効上限 = 4095(SSTP 12bit) − 4(SSTP) − 2(PPP) = **4089**（`router::SSTP_MAX_IPV4`）。

## 3. 現在の実装状況（PASS / PENDING / BLOCKED）

凡例: 実装済/単体試験済/実通信試験済/部分実装/未実装/FAIL/BLOCKED。

- ビルド・静的リンク: **PASS**（musl static-pie, no PT_INTERP/DT_NEEDED, 実測済）。
- Phase 0/1 PoC: **PASS**（`phase0-selftest` 11/11, `phase1-poc` 3/3）。
- MS-CHAPv2/MPPE/Crypto Binding: **PASS**（RFC 2759/3079, MS-SSTP ベクタ）。
- TLS ホットリロード: **PASS**（世代交換・失敗維持・期限切れ新規拒否・**実 TCP/UDP 継続・認証中更新で A の CB・片側/消失/不一致・rename/symlink/同一mtime・監視品質**、T24/T27/T28/T29/T30）。
- `init`/`check-config`/`hash-password`: **PASS（自動PTY）**（`tests/cli_pty.rs` 15件: hash-password 非表示/二度入力/TOML/実認証連携・不一致/無効名/TTYなし/長すぎ拒否、init 既定生成/権限/既存dir・symlink拒否/最終確認no非生成/検証失敗回収/existing mode、check-config 重複IP/不正nt_hash/特殊仮想IP・pool交差・上限拒否、TLS生成CA実ハンドシェイク）。
- SSTP HTTP/パケット: **PASS**（独立固定バイト列試験あり）。
- PPP LCP/IPCP/CHAP: **PASS**。
- 仮想ルーター（内部 L3・双方向 MRU）: **PASS**（router 単体＋2セッション実転送 `router_integration`、`tests/mru_mtu.rs`）。**Phase 7a-2a**: TTL 満了→Time Exceeded、DF+宛先 recv_mru 超過→Frag Needed、非DF超過ドロップ、エラー応答抑止、送信元 gate 検査（router 単体7件）。
- 外部 TCP 中継: **PASS（基本通信＋フロー上限・枠再利用＋FIN/half-close/connect timeout/上限超過の完全ハンドシェイク）**（`external_tcp_via_sstp`, `tcp_flow_limit_and_reuse`, `tcp_connect_refused_reuses_permit`, `tests/tcp_close.rs` 5件）。
- 外部 UDP 中継: **PASS（基本通信＋フローテーブル・再利用・複数応答・idle 延長・回収・Full/Closed）**（`external_udp_and_tcp_via_sstp`, `udp_*`, `mru_mtu::udp_*`, `fault_injection::udp_response_full_keeps_flow`）。
- セッション終了・全タスク所有権: **PASS（部分）** — `tests/session_teardown.rs` 9件＋`tests/teardown_cancel.rs` 2件＋fault-injection 8件で、supervisor 常時回収・JoinError メタ回収（SessionMeta＋UDP FlowEntry）・base タスク異常/panic 伝播・UDP writer 即時伝播・`ServerHandle` キャンセル安全・終了結果の正確な集約を実証。**Phase 7a-1b**: トップ `JoinSet<bool>` 化で Manager の子タスク回収未確認・異常終了・panic・強制 abort を `Usernet::shutdown` の戻り値へ伝播（`usernet` 単体2件）、Supervisor は `SHUTDOWN_GRACE`(5s) 超過で `abort_all` 後 `SUPERVISOR_ABORT_GRACE`(2s) 以内に join 回収確認（`supervisor_aborts_after_deadline_and_confirms_reaping`）、子回収失敗が他セッション・既存 UDP 通信に回帰なし（`child_reclaim_failure_propagates_without_regression`）。**Phase 7a-1c**: 停止期限を各段階明示＋導出で親子整合（`serve::tests::shutdown_deadlines_are_aligned`）、abort 後 join に有限期限（writer/supervisor/reloader）、`Usernet::shutdown` の `shutdown_all_clean`/`shutdown_forced` を `self` 保持でキャンセル安全性（`usernet::tests::shutdown_cancel_preserves_failure_result`）、test-only `fault_counters` で abort 経路進入と abort 後 join を実証（`supervisor_aborts_after_deadline_and_confirms_reaping`）。**Phase 7a-1d**: SessionGate を通常 IPv4 入力・Router 宛先配送・Usernet 入出力・外部ソケット生成直前・Writer 送信直前に適用、Writer で通常データと終了制御を別キュー化（term 優先・満杯非阻害・失効後データ破棄・書込停止で有限終了）（`serve::tests::writer_*` 4件, `stalled_writer_ends_session_and_bob_continues`）。**Phase 7a-2a**: 送信元 gate・inject→stack・既存 UDP フロー・bind/connect 後・ICMP Reply 配送前に gate 検査、ICMP 外部 Identifier 照合（`verify_icmp_reply_rejects_wrong_ident`, `real_ping_socket_identifier_matches`）。**PENDING**: トキオタスク数の直接計測、ライタ書込停止の直接試験（構造＋fault で担保）、回収未確認の決定的 fault（§9）。
- TCP FIN/half-close・connect timeout: **PASS**（R08a。`tests/tcp_close.rs` 5件）。
- 双方向 MRU・宛先 MRU・SSTP 最大フレーム長整合: **PASS**（R08b-1。`MruSet`・Router 毎 `recv_mru`・MTU-28・4089。`tests/mru_mtu.rs` 6件＋router 単体3件）。
- SSTP/PPP 制御（Echo/Disconnect/Abort/LCP Terminate/Echo/Code-Reject/Protocol-Reject、Identifier/再送/重複、キープアライブ、Magic-Number、Restart Timer、SSTP 制御属性）: **PASS（R08c-1/1a/1b・R08c-2・R08c-2a）**（`tests/sstp_ppp_control.rs` 40件, `tests/ratelimit.rs` 10件, `tests/tls_generation.rs` 3件, `tests/mru_session.rs` 1件、host/musl）。
- fuzzing（T11）: **PASS（smoke fuzz＋境界値）** — `tests/fuzz_smoke.rs` 7件＋router/serve/usernet 単体 fuzz（実本番パーサー, 固定 seed xorshift64*, 各12,000反復, panic検出）。本来の coverage-guided fuzzing（cargo-fuzz/libFuzzer）は nightly 無し・offline で **BLOCKED**（Phase 7a-2b）。
- 認証試行制限・未認証接続数制限: **PENDING（未実装）**。
- TLS 世代分離の完全版（接続毎期限評価・再開分離）: **PENDING（主要部 PASS）**。
- 外部 ICMP Echo: **PASS（実装済、実疎通 BLOCKED）**（R08d/R08d-1/R08d-1a・Phase 7a-2a で Identifier 照合追加。実 Ping Socket 疎通は `ping_group_range` 空で BLOCKED）。
- Windows 標準クライアント相互運用: **BLOCKED**（Windows 実機なし）。
- コンテナ試験: **BLOCKED**（ランタイムなし）。
- Ping Socket 実疎通: **BLOCKED**（`ping_group_range` 空）。

## 4. 既知の問題と技術的負債（残課題のみ）

R07a〜R08b-2a で解決済みの項目は §2・§3 に反映済み。ここには残課題のみを記す。

- **SSTP/PPP 制御**: 完了（R08c-1/1a/1b）。
- **認証試行制限・未認証接続数制限・TLS 世代**: 完了（R08c-2・R08c-2a）。
- **外部 ICMP Echo**: 実装完了（R08d・R08d-1）。実外部 Echo Reply の中継は環境 BLOCKED（`ping_group_range` 空）。`auto`/`enabled`/`disabled`・`external_access=false`・レート/同時上限・絶対期限・擬似成功禁止・ICMP 検証を試験。
- **write/flush 期限・異常終了通知**: 部分。`WRITE_TIMEOUT`（10s）と writer 完了監視（`AbortOnDrop`）は実装済。個別の write/flush タイムアウト種別と異常終了の明示通知、ライタ書込停止の直接試験は未整備。
- **全タスク終了の厳密検証**: 構造的担保＋fault-injection で主要異常を実証済。残：トキオタスク数の直接計測、Manager 子回収未確認の伝播、Supervisor `abort_all` 後の join 確認（§9）。
- **ICMP エラー生成（TTL/MTU/DF）**: **実装済み（Phase 7a-2a）**。ピア転送で TTL 満了→Time Exceeded(11/0)、DF+宛先 recv_mru 超過→Frag Needed(3/4, Next-Hop MTU)。元ヘッダ+8B 引用・チェックサム・宛先 recv_mru 制限・レート制限(10/秒)・エラー応答抑止。ローカル宛ては非エラー、外部 NAT は偽エラー非生成。

### Phase 7a-1b 完了と残課題（2026-12-05）

- **Phase 7a-1b は完了**（資源回収の本体コード改修）。以下を実装・実証:
  - **spawn_base → Usernet::shutdown の子タスク回収結果の伝播**: トップ `JoinSet<bool>` 化＋`shutdown` 集約で、子タスク回収未確認・Manager 異常終了・panic・強制 abort を戻り値 `false` へ伝播（`usernet` 単体2件）。
  - **Supervisor の `abort_all` 後の join 確認**: `SHUTDOWN_GRACE`(5s) 超過で `abort_all` 後 `SUPERVISOR_ABORT_GRACE`(2s) 以内に `join_next` 回収確認、未確認は `tracing::error!`。
  - **親子タスクの停止期限整合**: `SHUTDOWN_GRACE` を worst-case セッション teardown(4s) 超の 5s に、`SUPERVISOR_HARD` を 9s に整合（※ Phase 7a-1c でさらに厳密化）。
- **残課題（PENDING）**:
  - **SessionGate 失効後の通常データ配送停止**（R08c-1 で一部、完全版は未）。
  - **ICMP の外部 Identifier 取得値は照合されていない**（Reply ヘッダから取得しているが照合に用いていない）。
  - **回収未確認（unconfirmed reaping）の決定的 fault**: unabortable タスクは current-thread runtime で deadlock するため、構造実装＋`tracing::error!` で担保し、決定的試験は PENDING。
  - **FD リーク試験（`repeated_reconnect_does_not_leak_fds_or_ips`）は簡易試験**であり、完全な資源回収証明ではない。
  - トキオタスク数の直接計測・ライタ書込停止の直接試験。
- 次セッションは **Phase 7a-2** から再開する。

### Phase 7a-1c 完了（停止期限整合とキャンセル安全性、2026-12-05）

- **停止期限の明示と導出（`src/serve.rs`）**: `SESSION_TEARDOWN_GRACE`(2s), `WRITER_ABORT_JOIN_GRACE`(2s) を明示。`SESSION_TEARDOWN_MAX`(=8s) を各段階の和として導出、`SHUTDOWN_GRACE`(=9s) と `SUPERVISOR_HARD`(=12s) を導出で親子整合（単なる延長を回避）。`SUPERVISOR_ABORT_JOIN_GRACE`(2s) 新設。PPP writer・supervisor・reloader の abort 後 join に有限期限を適用し無期限待機を排除、未確認はログで明示。`serve::tests::shutdown_deadlines_are_aligned` で構造を検証。
- **Usernet::shutdown キャンセル安全性（`src/usernet.rs`）**: `all_clean`/`forced` を `self.shutdown_all_clean`/`self.shutdown_forced` に移して保持。協調ドレイン中に取得した失敗結果・強制フェーズが future キャンセルで失われない。`usernet::tests::shutdown_cancel_preserves_failure_result`（失敗取得→別マネージャ待機中にキャンセル→再実行で `false`）。`slow_manager` テストフック追加。
- **証拠強化（test-only `fault_counters`）**: `SUPERVISOR_ABORT_PATH`/`SUPERVISOR_REAPED_AFTER_ABORT` を `#[cfg(feature="fault-injection")]` で公開。`supervisor_aborts_after_deadline_and_confirms_reaping` で `abort_path()==1`・`reaped_after_abort()>=1` を検証（デッドロックを起こさない）。
- 実測: host/musl `cargo test` ok（lib 129 + fault_injection 8）、musl fault-injection 8 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,413,216 bytes sha256 f568d9b9…2535、phase0 11/11・phase1 3/3。
- **残課題（次工程へ引き継ぎ、削除しない）**: SessionGate 失効後の通常データ配送停止、ICMP 外部 Identifier 照合、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2。

### Phase 7a-1d 完了（SessionGate 失効とデータパス停止、2026-12-05）

- **SessionGate 適用範囲（`src/serve.rs`, `src/router.rs`, `src/usernet.rs`, `src/session.rs`）**: 通常 IPv4 入力（`router.route` 直前）、Router→宛先配送（`Router::deliver` で宛先 `SessionGate` 検査、`Endpoint` に gate 保持）、Usernet 入力（`inject`/`inject_icmp_echo`）と応答配送（stack-output→PPP tx）、外部 TCP/UDP/ICMP の新規ソケット生成直前（`tcp_conn`/`udp_relay`/`icmp_echo_task`）、Writer 通常データ送信直前で `network_ready()` 検査。失効後の新規処理を拒否。ロック保持中の `.await` なし。既存 OS 送信は取消不能、進行中 I/O は停止通知＋有限期限で終了。
- **Writer 終了処理（`src/serve.rs`）**: 通常データ（data キュー）と終了制御フレーム（term キュー: CallDisconnectAck/CallAbort/LCP TerminateAck）を分離。`writer_loop` は `biased` select で term 優先（満杯 data キューに非阻害）。Gate 失効後は未送信通常データを破棄、term は常に送信後 writer 終了（後続フレーム非連結）。書込エラー/期限切れは `Err` で writer 終了し接続閉鎖（不完全フレームへの連結なし）。単一 Writer 所有を維持。test-only `stall_writer` で書込停止を有限期限で再現。
- **試験**: `serve` 単体4件（`writer_discards_data_after_gate_close`, `writer_sends_terminate_after_gate_close`, `writer_terminate_not_blocked_by_full_data_queue`, `writer_stalled_write_ends_in_finite_time`：実 duplex I/O 境界）。`tests/fault_injection.rs` 9件（`stalled_writer_ends_session_and_bob_continues`：実 SSTP/UDP 通信中の書込停止→有限終了、Bob 継続）。TCP/UDP 切断回収・他セッション継続・同一仮想IP再割当の旧応答非混入は既存 `session_teardown`/`udp_flow_limit`/`fault_injection` で維持（回帰なし）。
- 実測: host/musl `cargo test` ok（lib 133 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 410635e7…a566、phase0 11/11・phase1 3/3。
- **残課題（次工程へ引き継ぎ、削除しない）**: ICMP 外部 Identifier 照合、TTL/MTU/DF エラー、fuzzing、TLS 残試験、OCI 化、トキオタスク数直接計測・ライタ書込停止の直接試験（構造＋fault で担保）、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2。

### Phase 7a-2a 完了（IPv4ルーティング境界とICMP、2026-12-05）

- **SessionGate 限定残（`src/router.rs`, `src/usernet.rs`）**: `Router::route` 送信元 gate、`inject`→stack 投入前、既存 UDP フロー投入前、UDP bind/connect 後、ICMP Echo Reply 配送直前で `network_ready()` 検査。開始済み I/O（取消不能）と失効後の新規処理（拒否）を区別。
- **ICMP 外部 Identifier 照合（`src/usernet.rs`）**: socket2 `local_addr().as_socket_ipv4().port()` で kernel 割当 Identifier を取得、送信・受信とも使用、`verify_icmp_reply(icmp, ident, ext_seq, payload)` で照合（不一致拒否）。取得不可時は中継しない（擬似成功なし）。Raw Socket・権限昇格なし。実 Ping Socket 試験は `ping_group_range` 空で BLOCKED。
- **TTL/MTU/DF ICMP エラー（`src/router.rs`）**: ピア転送で TTL 満了（hop<=1）→ICMP Time Exceeded(11/0)、DF+宛先 recv_mru（next-hop MTU, 既知値）超過→ICMP Frag Needed(3/4, Next-Hop MTU)。元 IPv4 ヘッダ+8B 引用、IPv4/ICMP チェックサム、宛先 recv_mru 制限（deliver）。ローカル宛て（server_ip）は TTL 非減算・非エラー、外部 NAT は新 OS ソケット方式で偽エラー非生成、ICMP エラーへのエラー応答（type 3/4/5/11/12）抑止。フラグメント再構成・汎用 ICMP プロキシなし。
- **試験**: router 単体7件（`ttl_one_forwarded_sends_time_exceeded`, `ttl_two_forwarded_normally`, `df_over_next_hop_mtu_sends_frag_needed`, `df_at_next_hop_mtu_forwarded`, `non_df_over_mtu_dropped`, `icmp_error_in_response_to_error_suppressed`, `source_gate_not_ready_dropped`）。usernet 単体2件（`verify_icmp_reply_rejects_wrong_ident`, `real_ping_socket_identifier_matches`）。既存 TCP/UDP/内部 ping 回帰なし。
- 実測: host/musl `cargo test` ok（lib 140 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 b61b6489…1fff、phase0 11/11・phase1 3/3。
- **残課題（次工程 Phase 7a-2b へ引き継ぎ）**: 実 Ping Socket 疎通（BLOCKED）、fuzzing、TLS 残試験、OCI 化、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6。

### Phase 7a-2b 完了（パーサー・入力境界・fuzzing、2026-12-05）

- **IPv4/ICMP 限定残（`src/router.rs`, `src/usernet.rs`）**: TTL/MTU 判定前に宛先有効性（登録∃∧gate ready）確認、登録消失時は MRU=0 非代入・破棄（偽 Frag Needed 非生成）。unspecified/multicast(224/4)/broadcast(255.255.255.255) 送信元・宛先拒否。ICMP エラー・不正 ICMP（チェックサム不正/解析不能）へのエラー抑止（`should_suppress_icmp_error`）。ICMP エラー生成に有限レート制限（`ICMP_ERR_RATE=10`/秒, 固定窓）。外部 NAT TTL=0/1 は新 OS ソケット方式のため中継（偽エラー非生成）を文書化・試験。ICMP Echo Reply 配送直前に絶対期限再確認。
- **fuzzing（T11）**: cargo-fuzz/libFuzzer 不可（nightly 無し・offline）→ 固定 seed xorshift64* の再現可能疑似ランダム入力試験（実本番パーサー直接検証, test-only 再実装なし）＋境界値試験。対象: sstp parse_frame/parse_http_head/validate_message, ppp split/parse_lcp/parse_options/parse_ipcp_configure/parse_chap, router route, crypto_binding verify/compound_mac, serve parse_icmp_echo_request/is_icmpv4_packet, usernet verify_icmp_reply。各12,000反復, catch_unwind で panic 検出（発見時最小入力出力）。代替試験のみで本来の fuzzing 完了としない。
- **試験**: `tests/fuzz_smoke.rs` 7件。router 単体6件（fuzz_route_no_panic, boundary_ipv4_truncations_no_panic, special_source_and_dest_rejected, icmp_error_rate_limited, dst_registration_gone_no_error, external_ttl_zero_and_one_relayed）。serve 単体 fuzz_icmp_parsers_no_panic、usernet 単体 fuzz_verify_icmp_reply_no_panic。既存回帰なし。
- 実測: host/musl `cargo test` ok（lib 150 + fuzz_smoke 7 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 d664d820…5ca、phase0 11/11・phase1 3/3。
- **残課題（次工程 Phase 7a-3 へ引き継ぎ）**: 実 Ping Socket 疎通（BLOCKED）、本来の coverage-guided fuzzing（cargo-fuzz/nightly 不可）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6。

### Phase 7a-3a 完了（TLS世代管理と証明書更新の最終品質保証、2026-12-05）

- **T27**: `established_session_survives_reload_with_tcp_udp`（A→B 更新で確立済みセッションの**実 UDP/TCP 中継継続**, LCP Echo のみを証拠にしない）、`reload_during_ppp_auth_binds_crypto_to_a`（TLS=A 確立後 PPP 認証中に B 更新→**A の leaf ハッシュで CB 成功**）、`tls_generation_a_to_b_live`（新規=B, stale CB 実クローズ拒否）。
- **T28**: `one_sided_and_missing_reloads_keep_old_then_recover`（cert/key 片側・鍵消失・不一致で旧維持→回復）、`invalid_reload_keeps_old_then_recovers`（破損鍵）、`tls` 単体（期限切れ/未有効/名前不一致/サイズ/鍵不一致）。
- **T29**: `rename_replacement_reload`、`symlink_switch_reload`（**ローカル FS の Secret 相当シンボリックリンク切替**; 実 K8s は BLOCKED）、`tls::same_mtime_content_change_applies`（**同一 mtime 内容変更を内容ハッシュで検出**）、`tls::no_change_cycles_no_regeneration`（**変更なし監視周期で世代非増加**）。
- **T30/監視品質**: `tls::no_valid_pair_fails_initial_load`、`tls::reload_keeps_old_on_expired_candidate`、`TlsGeneration::is_valid_at`（接続毎期限, serve が新規拒否）、`tls::reloader_ends_on_shutdown`（停止で監視終了）。init/check-config は監視非起動。
- **試験区分**: 単体（tls lib）／実 TLS 接続（tls_generation）／模擬 Secret（symlink）／実 K8s（BLOCKED）を区別。
- 実測: host/musl `cargo test` ok（lib 153 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、**7,429,600 bytes sha256 d664d820…5ca（7a-2b と同一: test-only 変更のため本番バイナリ不変）**、phase0 11/11・phase1 3/3。
- **残課題（次工程 Phase 7a-3b へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験（実クライアント A/B 分離の完全版）、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、CLI 本体改修（次工程）。

### Phase 7a-3b 完了（CLI・初期設定・設定検証の品質保証、2026-12-05）

- **hash-password（T19, `tests/cli_pty.rs`）**: 実バイナリPTY（`script`）で `hash_password_pty_happy`（非表示・二度入力・正しいTOML・生成NTハッシュが実MS-CHAPv2検証通過・秘密非出力）、`hash_password_rejects_bad_inputs`（不一致・無効名exit2・TTYなし非ゼロ）、`hash_password_too_long_rejected`。
- **init（T22/T23）**: `init_defaults_pty`（空Enterで完全生成・7.1既定一致・dir0700/secret0600/公開0644・check-config OK・生成nt_hashが実認証で有効）、`init_rejects_existing_and_no_tty`（既存dir拒否・既存ファイル不変・TTYなし非ゼロ・dir未作成）、`init_existing_mode_copies_pair`（T25）。
- **TLS生成（T24, `tls_test_mode_chain_and_handshake`）**: CA秘密鍵非出力・SAN localhost・ServerAuth EKU・有効期間・鍵一致・**生成CA信頼で実TLSハンドシェイク成功・未信頼/名前不一致で失敗**（証明書検証は無効化しない）。
- **check-config/設定境界（T20）**: `check_config_rejects_bad_users`（正常受理・重複IP・不正nt_hash拒否・秘密非出力）、`config_rejects_bad_virtual_ips`（unspecified/multicast/broadcast/loopback仮想IP・pool禁止範囲拒否）。
- **本体修正（最小）**: `src/init.rs` の `ask!` でEOF（read_line=0）をErrで拒否（無限ループ防止）。`src/config.rs` に server_ip/pool の unspecified/multicast/loopback 拒否。`src/router.rs` の宛先 unspecified 拒否追加、`router_ab` 試験ヘルパーを `mem::forget` から通常のRAII所有へ修正。HANDOFF の TTL/MTU/DF 未実装という古い記述を訂正。
- **試験区分**: 単体（config/users/tls）／実バイナリPTY（hash-password/init）／実TLS接続（生成CA）／実K8s（BLOCKED）を区別。
- 実測: host/musl `cargo test` ok（lib 153 + cli_pty 9 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 20830fee…fb6、phase0 11/11・phase1 3/3。
- **残課題（次工程 Phase 7a-3c へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、資源直接計測・TLS運用品質残修正（次工程）。

### Phase 7a-3b-1 完了（CLI安全性の限定残修正、2026-12-05）

- **init ファイル保護（`src/init.rs`）**: `generate` はディレクトリ作成失敗時に削除処理を行わない。作成成功後のみ、この実行が作成したファイルだけを `remove_file` し、`remove_dir`（空のみ成功）で回収。既存dir・symlink・競合で既存データを保護（`generate_cleans_up_on_validation_failure`, `generate_preserves_existing_dir_and_symlink`）。
- **対話入力（`src/init.rs`）**: 非機密サマリ＋最終確認 yes/no（`ask_confirm`）を実装。no/EOF/中断で非生成（`init_final_confirm_no_generates_nothing`）。未知cert/yes-no/ICMPモードを有限再試行で拒否。行長（`MAX_LINE`）・再試行（`MAX_RETRIES`）有限。password zeroize。
- **設定境界（`src/config.rs`, `src/users.rs`, `src/router.rs`）**: Router 宛先 0.0.0.0 拒否（`dst_unspecified_dropped`）。`is_unicast_host` でプール・固定IP共通化（users は network/broadcast 併用）。プール禁止範囲交差（`range_has_forbidden`, `config_rejects_pool_intersection`）。上限（`config_rejects_excessive_limits`、各項目固有の理由）。fixed loopback 拒否（`config_rejects_non_unicast_fixed_ip`）。
- 実測: host/musl `cargo test` ok（lib 154 + cli_pty 15 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9）、musl fault-injection 9 ok、clippy -D warnings（default/feature）、fmt、musl static-pie no PT_INTERP/DT_NEEDED、7,433,696 bytes sha256 c1beac08…c41f5、phase0 11/11・phase1 3/3。
- **残課題（次工程 Phase 7a-3c へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、資源直接計測・TLS運用品質残修正（次工程）。

## 5. 失敗した実装と教訓（UDP フローテーブル）

### UDP フローテーブル版の回帰（第1セッション）
- **試した方式**: `(src,dst)` キーに `HashMap<_, UdpFlow{sock:Arc<OsUdp>, last}>`、同一フローで OS UDP ソケット再利用、idle スイーパ回収。データグラム毎に `udp_flow` タスクを spawn し**共有 sock で send/recv**。
- **失敗した試験**: `external_udp_and_tcp_via_sstp`（単一データグラム）が `Ipv4Packet::new_checked` で Err。1通目は以前 PASS していたが flow-table 版で単一も回帰。
- **判明した原因**: 同一 `Arc<OsUdp>` に複数タスクが**並行 recv** し、応答の関連付け/順序が崩れる疑い。`last` 更新とスイーパのロック競合の可能性。
- **revert**: 動作版 `af393a4:src/usernet.rs`（データグラム毎ソケット）を復元。flow-table 版は未コミット。
- **再実装時の注意**: フロー毎に単一 reader タスクを置き送受信を直列化。共有 sock への並行 recv を避ける。ソケット再利用時は connect を維持し応答元検証をフロー単位で。回帰前に単一データグラム試験を先に通す。

### R07d で再実装・解決（2026-12-04）
- 上記「再実装時の注意」どおり、フロー毎に**単一の所有タスク（単一 reader）**で送受信を直列化し、共有 `Arc<OsUdp>` の並行 recv を排除。
- `udp_same_flow_socket_reuse`・`udp_multiple_responses`・`udp_independent_flows`・`udp_flow_limit_and_idle_reuse`・`udp_alice_bob_same_port_isolated` で単一/複数データグラム・複数応答・独立フロー・上限/idle・分離を確認し、**回帰なし**。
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
- 外部実通信: `SSTP_TEST_EGRESS_IP=192.168.3.230 cargo test --locked --offline --test usernet_integration --test tcp_flow_limit --test udp_flow_limit --test mru_mtu`（非ループバック IPv4。無い環境では外部実通信試験は BLOCKED 記録、本番 ACL バイパス禁止）
- Phase 0/1 PoC: `sstp-usernet phase0-selftest`, `sstp-usernet phase1-poc`
- 制約: Windows 実機なし、Ping Socket 不可（`ping_group_range` 空）、コンテナランタイムなし

### fault-injection feature の試験方法（test-only）
本番バイナリには影響しない `#[cfg(feature = "fault-injection")]` フックを試験時のみ有効化する。env var でユーザを指定し、**単一スレッド**で実行する（プロセス-global env のため）。
```bash
SSTP_TEST_EGRESS_IP=192.168.3.230 \
  cargo test --locked --offline --features fault-injection \
  --test fault_injection -- --test-threads=1
```
- `SSTP_FAULT_PANIC_USER=alice`: 認証後セッションタスクを panic（supervisor の JoinError→SessionMeta 回収）。
- `SSTP_FAULT_KILL_RUNNER=alice`: stack runner を `Err(())` で即終了（fatal 伝播）。
- `SSTP_FAULT_PANIC_BASE=alice`: base タスクを panic（`catch_unwind`→fatal）。
- `SSTP_FAULT_PANIC_UDP_WRITER=alice`: UDP writer を panic（基盤異常・即時伝播）。
- `SSTP_FAULT_PANIC_UDP_FLOW=alice`: UDP フロータスクを最初の送信後に panic（当該フロー終了・枠再利用）。
- `SSTP_FAULT_SLOW_WRITER=alice`: UDP writer を遅延させ応答キュー Full を誘発（フロー維持）。
- 6試験: `panic_user_is_reaped_and_server_survives`, `runner_death_closes_only_that_session`, `base_panic_closes_only_that_session`, `udp_writer_panic_closes_only_that_session`, `udp_flow_panic_reuses_slot_and_bob_continues`, `udp_response_full_keeps_flow`。

### 最新ビルド実測（基準コミット Phase 7a-1）
- release バイナリ: `target/x86_64-unknown-linux-musl/release/sstp-usernet`
- サイズ: **7,429,600 bytes**
- SHA-256: **`d664d8200ac0b816bbbc55c44d4203bddbd99f2b00e50abf163d29f53a6cb5ca`**（Phase 7a-2b）
- 形式: ELF 64-bit LSB pie executable, static-pie linked, stripped
- PT_INTERP: なし / DT_NEEDED: なし
- `phase0-selftest` 11/11・`phase1-poc` 3/3 PASS
- 直近の基準 SHA: Phase 7a-3b `20830fee…fb6` / Phase 7a-3a `d664d820…5ca` / Phase 7a-2a `b61b6489…1fff`

## 7. 参照先

- `AGENTS.md` §5.1.1(TLS), §5.2/§5.4(SSTP/Crypto Binding), §6.1〜6.4(NAT/ICMP), §7.1(設定), §8(安全性), §9(フェーズ), §10(試験)
- `src/poc_phase1.rs`（TCP SYN/SYN-ACK/ACK, データ処理, Ping Socket）
- netstack-smoltcp upstream `examples/forward.rs`（`handle_inbound_stream`）
- `Cargo.lock` 固定依存（rustls 0.23.48, netstack-smoltcp 0.2.5, smoltcp 0.14.0, socket2 0.6.5, rcgen 0.14.10, tokio 1.54.1 等）
- 主要コミット: `7304579`(P0) `1d1669f`(P1) `2eda83c`(P2) `80d5485`(R04c) `fb234ca`(P4a) `af393a4`(R06c) `5124cd8`(R06e) `32bb390`(R07a) `6439f1d`(R07b) `7c4591b`(R07b2) `7a72589`(R07c) `4014e19`(R07d) `a259eaa`(R08b-1) `cefad23`(R08b-2) `65e7014`(R08b-2a)
- 試験ファイル: `tests/phase0_link.rs`, `tests/phase1_poc.rs`, `tests/phase2_auth.rs`, `tests/ppp_neg.rs`, `tests/serve_handshake.rs`, `tests/router_integration.rs`, `tests/usernet_integration.rs`, `tests/session_teardown.rs`, `tests/tcp_flow_limit.rs`, `tests/tcp_close.rs`, `tests/mru_mtu.rs`, `tests/teardown_cancel.rs`, `tests/sstp_ppp_control.rs`, `tests/ratelimit.rs`, `tests/tls_generation.rs`, `tests/mru_session.rs`, `tests/icmp_echo.rs`, `tests/fault_injection.rs`(feature), `tests/udp_flow_limit.rs`（共通ヘルパ `tests/common/mod.rs`）

## 8. 次セッションの作業順序

各作業は合格条件を満たすまで次へ進まない。未達は PENDING/BLOCKED として `docs/TEST_MATRIX.md` に記録。T07/T09/T10 は全体を PASS に変更しない（部分PASSのまま、全条件充足時のみ更新）。**第3セッションで完了した R08a/R08b-1/R08b-2/R08b-2a と第4/5セッションで完了した R08c-1/1a/1b/R08c-2/R08c-2a/R08c-2a-1/R08d/Phase 7a-1b/Phase 7a-1c/Phase 7a-1d/Phase 7a-2a/Phase 7a-2b/Phase 7a-3a/Phase 7a-3b/Phase 7a-3b-1 は再掲しない**（§3 参照）。

- **Phase 5/6: 独立SSTPクライアント・Windows 実機（先行）**
  - Phase 5a（独立クライアント実接続）は本環境で **BLOCKED**（sstpc 未導入・pppd 実行不可・ppp モジュール/`/dev/ppp` 無し・root 不可）。`docs/PHASE5.md` に再現コマンドと段階別結果を記録。root での sstpc 実接続と Windows 実機（Phase 6）を待つ。
- **Phase 7a-2: 残存品質保証/OCI 配布準備**（scratch 非特権コンテナ、fuzzing、依存監査、README、SBOM、T09 のタスク数直接計測・ライタ書込停止の直接試験・回収未確認の決定的 fault）。

## 9. 独立レビューによる追加残課題（未達）

以下は第3セッションの独立レビューで未達として記録されたもの。R08c-2 以降で扱う。T09 は全条件充足まで部分PASSを維持する。

1. ~~**Manager 配下の子タスク回収未確認を `Usernet::shutdown` の結果まで伝播する**~~: **Phase 7a-1b で解決**。トップ `JoinSet<bool>` 化＋`shutdown` 集約で伝播（`usernet` 単体2件 `shutdown_clean_is_true_and_idempotent` / `shutdown_propagates_child_reclaim_failure`）。
2. ~~**Supervisor の `abort_all` 後の join 確認**~~: **Phase 7a-1b で解決**。`SHUTDOWN_GRACE`(5s) 超過で `abort_all` 後 `SUPERVISOR_ABORT_GRACE`(2s) 以内に `join_next` 回収確認（`supervisor_aborts_after_deadline_and_confirms_reaping`）。
3. **UDP 応答キュー Full 時の同一 OS ソケット維持の実証**: Full でデータグラムを破棄しても同一 OS ソケットが維持されることを実測で確認する（現状は `udp_response_full_keeps_flow` でフロ維持を確認、ソケット同一性までは未）。
4. **TCP/UDP 通信稼働中の基盤故障注入**: 確立・通信中のセッションへ base 故障を注入し、該当セッション資源回収と他セッション継続を確認する（現状は確立直後の注入が中心）。
5. **PPP writer の書込停止とタスク数の直接計測**: ライタ書込停止の直接試験、トキオタスク数の直接計測。
6. **connect timeout 実試験と BLOCKED 早期 return の区別**: `connect_timeout_releases_permit` は実 timeout 成立と BLOCKED 早期 return を区別して記録（現状は timeout 成立時のみ PASS、不成立時は BLOCKED return）。
7. ~~**AGENTS.md §6.2 の TTL/MTU/DF に関する ICMP エラー処理**~~: **Phase 7a-2a で実装済み**（Time Exceeded / Frag Needed, Next-Hop MTU, レート制限, エラー応答抑止）。

（第2セッションのレビュー項目 1〜4・6・8・9 と第3の 5(a)(b)・6 は R08a/R08b-1/R08b-2/R08b-2a で解決済み。詳細は §3・§8 と `docs/TEST_MATRIX.md` を参照。）

**Phase 7a-1c で解決（第6回レビュー）**: 停止期限の親子整合（各段階明示＋導出、abort 後 join に有限期限、無期限待機排除）、`Usernet::shutdown` のキャンセル安全性（`shutdown_all_clean`/`shutdown_forced` を `self` 保持）、Supervisor abort 経路の証拠強化（test-only `fault_counters`）。上記 3〜7 の残課題は削除せず次工程へ引き継ぐ。

**Phase 7a-1d で解決（第7回レビュー）**: SessionGate をデータパス全境界（入力・配送・Usernet 入出力・外部ソケット生成・Writer 送信）に適用、Writer の通常データ/終了制御分離（term 優先・満杯非阻害・失効後破棄・書込停止で有限終了）。ICMP Identifier 照合・TTL/MTU/DF・fuzzing・TLS 残・OCI 化は次工程へ引き継ぐ。

**Phase 7a-2a で解決（第8回レビュー）**: SessionGate 限定残（送信元・inject→stack・既存 UDP フロー・bind/connect 後・ICMP Reply 配送前）、ICMP 外部 Identifier 照合（socket2 local_addr）、TTL/MTU/DF ICMP エラー（Time Exceeded / Frag Needed, エラー応答抑止）。実 Ping Socket 疎通は BLOCKED。fuzzing・TLS 残・OCI 化・直接資源計測は Phase 7a-2b へ引き継ぐ。

**Phase 7a-2b で解決（第9回レビュー）**: IPv4/ICMP 限定残（宛先有効性・特殊アドレス拒否・エラー抑止・レート制限・外部 TTL 文書化・Reply 絶対期限）、実パーサへの smoke fuzz＋境界値（T11 PASS）。本来の coverage-guided fuzzing は cargo-fuzz/nightly 不可で BLOCKED。TLS 残・OCI 化・長時間運転・直接資源計測は Phase 7a-3 へ引き継ぐ。

**Phase 7a-3a で解決（第10回レビュー）**: TLS 世代管理の最終品質保証（T27 実 TCP/UDP 継続・認証中更新で A の CB、T28 片側/消失/不一致、T29 rename/symlink/同一mtime/非増加、T30 期限・監視終了）。実 K8s・本来の fuzzing・実 Ping Socket は BLOCKED。CLI 本体改修・OCI 化・長時間運転・直接資源計測は Phase 7a-3b 以降へ引き継ぐ。

**Phase 7a-3b で解決（第11回レビュー）**: CLI・初期設定・設定検証の品質保証（T19 hash-password PTY、T22/T23 init、T24/T25 TLS生成、T20 check-config/設定境界）。init EOF無限ループ修正、config特殊仮想IP拒否、router 宛先 unspecified 拒否、`router_ab` RAII修正、HANDOFF の TTL/MTU/DF 古い記述訂正。実 K8s・本来の fuzzing・実 Ping Socket は BLOCKED。OCI 化・長時間運転・直接資源計測・TLS運用品質残修正は Phase 7a-3c へ引き継ぐ。

**Phase 7a-3b-1 で解決（第12回レビュー）**: init ファイル保護（作成失敗時削除なし・自前ファイルのみ回収）、対話入力の最終確認 yes/no・入力安全（行長・再試行・zeroize）、設定境界（Router 0.0.0.0 拒否・仮想IP共通検証・pool交差・上限）。実 K8s・本来の fuzzing・実 Ping Socket は BLOCKED。OCI 化・長時間運転・直接資源計測・TLS運用品質残修正は Phase 7a-3c へ引き継ぐ。

## 10. 環境起因で恒常的に BLOCKED な項目

- Windows 標準 SSTP クライアント相互運用（Windows 実機なし）。
- コンテナ試験（docker/podman ランタイムなし）。
- Ping Socket 実疎通（`ping_group_range` 空）。
- 外部実通信試験は非ループバック IPv4 が必要（`SSTP_TEST_EGRESS_IP=192.168.3.230`）。無い環境では BLOCKED 記録し、本番 ACL を緩めない。

---

**次工程は Phase 7a-3c（資源直接計測・長時間運転・TLS運用品質残修正）。Phase 5/6（独立クライアント実接続・Windows 実機）は環境 BLOCKED。v0.1 は未完了。**