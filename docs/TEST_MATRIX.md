# sstp-usernet — 試験マトリクス (TEST_MATRIX)

`AGENTS.md` §10 の T01〜T31 と各フェーズ合格条件を追跡する。

状態: **PASS**（実行して合格）/ **FAIL**（実行して不合格）/ **PENDING**（未実装・未実行）/
**BLOCKED**（環境・外部条件で実行不可）。PASS には試験方法と根拠を残す。

- 最終更新：2026-12-10（Phase 6 Windows標準SSTP単機 実通信 PASSに加え、大量転送修正版 `4553ca4` / SHA-256 `e8096b4e…176` で1 GB双方向転送 PASS（diffなし・SHA-256一致）。`docs/PHASE6.md` セクション7。2台相互/実機純アイドル/再接続は PENDING、OCI/CI/Ping Socket実機は BLOCKED）

## フェーズ合格条件

| フェーズ | 条件 | 状態 | 根拠 |
| --- | --- | --- | --- |
| Phase 0 | rustls標準暗号＋smoltcp系＋Ping Socket＋認証情報生成＋証明書生成を同一バイナリにリンクしmuslで実行。実APIを呼ぶ。 | **PASS** | `phase0-selftest` 11/11 PASS。static-pie, no PT_INTERP/DT_NEEDED, ldd=statically linked（2026-12-04） |
| Phase 1 | TUNなしで生IP TCP/UDP中継、Ping可/不可の縮退 | **PASS**（PoC） | `phase1-poc` 3/3。ただしTCPはOS→仮想方向のみ実証。**双方向・half-close・timeout・複数フロー・ACL・リソース回収は別途未達（PENDING）** |
| Phase 2 | RFC2759/3079 テストベクトル、hash-password | **PASS** | 13 lib + phase2 統合テスト PASS（musl target でも実行）。PTYで hash-password の TOML と T18 ハッシュ一致を確認（2026-12-04） |
| Phase 3 | 制御フレーム正常/異常、分割入力、再送、init、証明書世代 | **進行中** | config/check-config/TLS世代入替/init 完了。SSTP/PPP 制御状態機械（R08c-1/1a/1b）・認証試行制限/未認証接続数制限・TLS 世代（R08c-2・R08c-2a）完了。残：T12（直接 vs SNI）、T31（コンテナ） |
| Phase 4 | 内部IP転送、分岐、詐称/重複拒否、切断時クリーンアップ | **進行中**（R07a〜R07d・R08a・R08b-1・R08b-2・R08c-1/1a/1b・R08c-2 完了） | 内部L3転送・2セッション実転送・外部TCP/UDP実通信・ACL・資源回収・TCP FIN/half-close/timeout・双方向MRU/MTU/UDP境界・異常終了伝播/タスク所有権/キャンセル安全・**SSTP/PPP制御状態機械/データパス安全（R08c-1/1a/1b）・認証試行制限/未認証接続数制限・TLS 世代（R08c-2・R08c-2a）・外部ICMP Echo（R08d, 実疎通 BLOCKED）** は PASS。残：T09 のタスク数直接計測・ライタ書込停止の直接試験 |
| Phase 5 | 独立SSTPクライアントでIP割当・内外通信 | **BLOCKED**（Phase 5a） | sstpc 未導入・pppd 実行不可・ppp モジュール/`/dev/ppp` 無し・root 不可。`docs/PHASE5.md` に再現コマンドと段階別結果。Windows 実機も BLOCKED。 |
| Phase 6 | Windows標準クライアント2台、直接/SNI、相互/外部通信 | **進行中**（単機 実機 PASS） | Windows標準SSTP単機で MS-CHAPv2/CryptoBinding/IPCP/ICMP/SSH(22)/RDP(3389) 実通信 **PASS**、1 GB双方向転送（diffなし・SHA-256一致）**PASS**（`docs/PHASE6.md` セクション7、ベースライン `4553ca4` / SHA-256 `e8096b4e…176`）。**PENDING**: 2台相互通信・実機での純粋な長時間アイドル維持（ローカル30分PASS）・再接続・直接443 vs SNI比較（T12）。**BLOCKED**: OCI/CI/Ping Socket実機 |
| Phase 7 | 非特権musl、scratch、fuzzing、資源制限、依存監査、README | PENDING | 未着手 |

## 自動試験 T01〜T31

| ID | 内容 | 状態 | 根拠 / 備考 |
| --- | --- | --- | --- |
| T01 | RFC2759 ChallengeHash/NTResponse/Authenticator Response | **PASS** | `mschapv2::tests::rfc2759_9_2_*` が §9.2 の値と一致（Challenge D02E4386..., NT-Response 82309ECD..., Auth S=407A5589...） |
| T02 | RFC3079 鍵導出、MS-SSTP Compound MAC | **PASS** | `mppe` が RFC3079 §3.5.3（MasterKey/SendStartKey）一致。`crypto_binding` が MS-SSTP 例の SHA256/SHA1 Compound MAC 一致 |
| T03 | 誤パスワード/無効ユーザー/認証前IPv4/誤Nonce・証明書・MAC拒否 | **PASS**（R08c-1） | `verify_nt_response`/`verify_authenticator_response_from_hash`/`verify_compound_mac_*` の改竄・誤鍵拒否は PASS。**認証前IPv4拒否**は `ipv4_before_ipcp_is_not_forwarded_but_after_is`（IPCP 成立前の IPv4 は転送されず、成立後に転送）。**状態順序**は `sstp_unexpected_control_triggers_abort`, `sstp_duplicate_call_connected_triggers_abort`, `lcp_wrong_identifier_is_ignored_then_correct_ack_opens`。R08c-1a: `lcp_restart_timer_retransmits_then_expires`, `sstp_invalid_attribute_triggers_abort_with_status_info`。R08c-1b: `lcp_old_ack_after_nak_ignored`, `ipcp_nak_server_ip_fails`, `lcp_renegotiation_during_chap_fails`, `lcp_renegotiation_during_ipcp_fails`, `lcp_renegotiation_blocks_ipv4`。 |
| T04 | HTTP/SSTP/PPP 分割・結合・短文・長さ矛盾・状態違反でpanicなし | **PASS**（R08c-1） | パーサ異常（短文/長さ矛盾/属性 overrun/HTTP）は sstp 単体で PASS。**状態違反**（Call Connected 先行・重複・未知制御・LCP 再交渉・未知プロトコル）は `tests/sstp_ppp_control.rs` で panic せずクローズ/Abort を確認。分割・結合は `http_leftover_preserved`, `multiple_frames_in_one_buffer`。R08c-1a: `lcp_echo_with_bad_magic_length_is_discarded`, `lcp_echo_before_open_is_discarded`, `lcp_magic_collision_is_nakd_with_new_magic`, `lcp_reject_optional_mru_is_removed_and_resent`, `queue_full_does_not_block_shutdown`。R08c-1b: `lcp_bad_request_after_ack_invalidates`, `lcp_reject_does_not_resurrect`, `negotiated_mru_reflected_to_router`, `lcp_magic_nak_then_echo`。**Phase 7a-2b**: 実パーサへの固定 seed fuzz（`fuzz_*`, `boundary_*`）で空/短文/長さ矛盾/属性/未知/オーバーフロー入力の panic なしを確認。 |
| T05 | 仮想IP重複/詐称/未割当/TTL/フラグメント/MTU/内部無効化 | **PASS**（R07a＋R08b-1） | 重複/詐称/未割当/TTL/フラグメント/内部無効化は router 単体で PASS（`spoofed_source_rejected`, `unassigned_dst_dropped`, `client_to_client_disabled_drops`, `invalid_external_packets_dropped_before_nat`）。**MTU/モード境界**は `per_session_recv_mru_forward`, `local_recv_mru_inbound_boundary`, `sstp_max_ipv4_boundary`（router 単体）と `tests/mru_mtu.rs`（`udp_max_payload_boundary`, `internal_forward_respects_dest_mru`, `sstp_max_ipv4_roundtrip`）で実証。2セッション実転送は `router_integration`。**Phase 7a-2a**: TTL 満了→Time Exceeded、DF+宛先 recv_mru 超過→Frag Needed(Next-Hop MTU)、非DF超過ドロップ、エラーへのエラー応答抑止、送信元 gate 検査を `ttl_one_forwarded_sends_time_exceeded`, `ttl_two_forwarded_normally`, `df_over_next_hop_mtu_sends_frag_needed`, `df_at_next_hop_mtu_forwarded`, `non_df_over_mtu_dropped`, `icmp_error_in_response_to_error_suppressed`, `source_gate_not_ready_dropped`（router 単体, 実バイト列・チェックサム）で実証。 |
| T06 | 内部TCP/UDP/ICMP Echoが外部ソケット非生成で目的端末へ | **PENDING**（R07a部分PASS） | 内部転送で外部ソケット非生成は router 単体・`router_integration` で確認。残：アプリ実転送の隔離試験。 |
| T07 | 外部TCP connect/転送/half-close/拒否/timeout、UDP複数フロー/期限 | **PASS**（R07c＋R07d＋R08a＋R08b-1） | TCP: connect/転送/拒否/枠再利用（`external_tcp_via_sstp`, `tcp_flow_limit_and_reuse`, `tcp_connect_refused_reuses_permit`）。**half-close（client/server両方向）・graceful FIN・connect timeout・上限超過の完全ハンドシェイク**は `tests/tcp_close.rs`（`client_half_close_graceful_fin_reuses_permit`, `external_os_half_close_then_client_fin`, `connect_timeout_releases_permit`, `limit_blocks_full_handshake_third_flow`, `graceful_fin_isolated_and_reclaimed_on_disconnect`）で実証。UDP: 同一フロー複数データグラム・ソケット再利用・複数応答・独立フロー・idle回収（`udp_flow_limit_and_reuse`, `udp_same_flow_socket_reuse`, `udp_multiple_responses`, `udp_independent_flows`, `external_udp_and_tcp_via_sstp`）・**idle期限延長**（`mru_mtu::udp_idle_extension`）。 |
| T08 | 許可通信のみ外部ソケット生成、禁止宛先へconnect/sendしない | **PASS**（R07a） | 許可時ソケット生成は外部TCP/UDP実通信で確認。禁止宛先は `denied_invalid_and_disabled_external_create_no_socket` と `loopback_destination_creates_no_socket` で「サーバ受信カウンタ=0」を確認。特殊用途拒否は `acl::tests::iana_special_purpose_denied`。**注意：サーバ受信ゼロは「通信が到達しない」証拠であり、ソケット非生成の直接証拠とは区別する**（ソケット非生成は external_access=false で `Usernet` 非生成＝OSソケット非生成の構造と ACL 単体で担保）。 |
| T09 | 切断/異常/再接続/IP再利用でタスク・ソケット・割当漏れなし | **部分PASS**（R07b2＋R07c＋R07d＋R08b-2） | 実証済（`tests/session_teardown.rs` 9件, host/musl, ランタイム生存下）: CallDisconnect/CallAbort/TLS EOF/複数セッション/server 正常終了で外部OSソケット閉鎖・同一ユーザー再接続・**同一仮想IP再利用（ip_a==ip_b）**・同一UDP5タプルで旧応答非混入・接続上限時 shutdown・connect と shutdown 競合・SessionGate Clone 間失効・NAT停止後ソケット非生成。R07c: TCPフロー終了・枠再利用・SSTP切断で全TCPフロー回収。R07d: `udp_alice_bob_same_port_isolated` でSSTP切断後、BobのUDPフローを維持しつつAliceを回収。**R08b-2**: supervisor の `join_next_with_id` 常時回収・JoinError 時 SessionMeta 回収、base タスク（runner/bridge/manager/writer）異常終了を該当セッションの致命的異常として run_session へ伝播（他セッション・supervisor 継続）、`ServerHandle::shutdown/wait` の AbortOnDrop キャンセル安全（`tests/teardown_cancel.rs` 2件）、fault-injection（`--features fault-injection`）で panic ユーザ回収＋IP再利用・runner 異常で該当セッションのみ終了（`tests/fault_injection.rs` 2件）。**R08b-2a**: UDP Manager `task_to_flow` で FlowEntry を正常/panic/abort いずれでも回収（世代チェック、旧世代で新世代非削除）、UDP writer 異常終了の即時伝播、base task panic を `catch_unwind` で検知、応答キュー Full/Closed 区別、`shutdown_result` で再呼び出し結果保持。fault-injection 6件（`udp_flow_panic_reuses_slot_and_bob_continues`, `udp_writer_panic_closes_only_that_session`, `base_panic_closes_only_that_session`, `udp_response_full_keeps_flow`, `panic_user_is_reaped_and_server_survives`, `runner_death_closes_only_that_session`）。**R08c-1**: 確立後の LCP 再交渉・Terminate・未知プロトコル・SSTP 状態違反で即座にデータパスを閉じ（`gate.close()`→Router 解除→NAT/writer 回収→IP 予約解放）、Call Disconnect で Ack 後クローズ、`data_path_closed_on_disconnect_releases_ip_for_reuse` で同一仮想IP再利用を確認。**Phase 7a-1b**: トップ `JoinSet<bool>` 化で Manager の子タスク回収未確認・異常終了・panic・強制 abort を `Usernet::shutdown` の戻り値 `false` へ伝播（`usernet` 単体2件：`shutdown_clean_is_true_and_idempotent`, `shutdown_propagates_child_reclaim_failure`）。Supervisor は `SHUTDOWN_GRACE`(5s) 超過で `abort_all` 後 `SUPERVISOR_ABORT_GRACE`(2s) 以内に `join_next` で回収確認、未確認は `tracing::error!`（`supervisor_aborts_after_deadline_and_confirms_reaping`）。子タスク回収失敗が他セッション・既存 UDP 通信に回帰なし（`child_reclaim_failure_propagates_without_regression`）。**Phase 7a-1c**: 停止期限を各段階明示＋導出で親子整合（`serve::tests::shutdown_deadlines_are_aligned`）、abort 後 join に有限期限（writer/supervisor/reloader）、`Usernet::shutdown` の `shutdown_all_clean`/`shutdown_forced` を `self` 保持でキャンセル安全性（`usernet::tests::shutdown_cancel_preserves_failure_result`）、test-only `fault_counters` で abort 経路進入と abort 後 join を実証（`supervisor_aborts_after_deadline_and_confirms_reaping`）。**Phase 7a-1d**: SessionGate を通常 IPv4 入力・Router 宛先配送・Usernet 入出力・外部ソケット生成直前・Writer 送信直前に適用、Writer で通常データと終了制御を別キュー化（term 優先・満杯非阻害・失効後データ破棄・書込停止で有限終了）（`serve::tests::writer_*` 4件, `stalled_writer_ends_session_and_bob_continues`）。**未検証（PENDING）**: トキオタスク数の直接計測、ライタ書込停止の直接試験、回収未確認（unconfirmed reaping）の決定的 fault（unabortable タスクは current-thread runtime で deadlock するため構造実装＋ログで担保）。 |
| T10 | 最大クライアント/未認証/フロー/キュー/認証試行超過で全体停止なし | **PASS**（R07c/R07d/R08c-2） | TCP: `tcp_flow_limit_and_reuse`（`max_tcp_per_client`）。UDP: `udp_flow_limit_and_idle_reuse`（`max_udp_per_client`）。未認証接続数: `unauth_limit_rejects_excess_and_reuses_slot`, `unauth_slot_released_after_full_handshake`, `existing_session_continues_while_unauth_held`（`server.max_unauthenticated`）。認証試行: `per_user_lockout_after_repeated_failures`, `global_limit_rejects_after_failures`, `bounded_table_rejects_unknown_when_full`, `lockout_expires_and_auth_resumes`（`auth.max_attempts`/`global_max_attempts`/`max_tracked_users`）。`shutdown_at_max_clients` で接続上限時 shutdown。 |
| T11 | fuzzing（HTTPヘッダ/SSTP/PPP/IPパーサ） | **PASS（smoke fuzz＋境界値）** / 本来の fuzzing は BLOCKED | `tests/fuzz_smoke.rs` 7件＋router/serve/usernet 単体 fuzz（実本番パーサー, 固定 seed xorshift64*, 各12,000反復, panic検出）。cargo-fuzz/libFuzzer は nightly 無し・offline で BLOCKED（Phase 7a-2b）。 |
| T12 | TLS終端・直接とTCPパススルーで同じ結果 | **PENDING** | サーバTLS終端は実装。直接 vs SNIパススルーの比較試験は未（要2経路） |
| T13 | 外部ping有効時、実Echo Reply中継、Identifier/Sequence/ペイロード復元 | **BLOCKED**（実疎通） | 本環境で Ping Socket 不可。実 Echo Reply の取得は BLOCKED。`icmp_echo` モック試験で「実応答なし＝成功応答なし」を確認。 |
| T14 | ICMP不正長/Type/Code/チェックサム/詐称/禁止宛先/期限/重複/不一致拒否 | **PASS**（モック/純粋関数） | `parse_icmp_echo_request_rejects_bad_checksum`, `parse_icmp_echo_request_rejects_reply_type`, `parse_icmp_echo_request_rejects_non_echo`, `verify_icmp_reply_matching`, `bad_checksum_external_icmp_no_reply`。実 NIC 試験は BLOCKED。**Phase 7a-2a**: 外部 Identifier を socket2 `local_addr` で取得し `verify_icmp_reply` で照合（`verify_icmp_reply_rejects_wrong_ident`）、実 Ping Socket 試験 `real_ping_socket_identifier_matches` は環境 BLOCKED。 |
| T15 | 複数端末同一Id/Seqで混同なし、レート/同時/メモリ/timeout/解放 | **PASS**（モック/純粋関数） | セッション毎の独立リレー＋外部 seq 採番＋`verify_icmp_reply`＋`Semaphore(max_icmp_pending)`＋レート窓＋絶対期限。`auto_mode_internal_router_ping_works` 等で session 分離・継続を確認。実 NIC 試験は BLOCKED。 |
| T16 | Ping Socket不可模擬で auto=警告+無効化, enabled=起動エラー, disabled=非生成 | **PASS** | `auto_mode_external_icmp_no_pseudo_reply_session_alive`, `disabled_mode_no_icmp_and_session_alive`, `enabled_mode_errors_without_ping_socket`, `external_access_false_starts_without_ping`。 |
| T17 | 非root・全Cap剥奪で Ping Socket 許可/不許可を実試験 | **BLOCKED**（許可側） | 不許可側は本環境で auto/disabled/enabled を実測。許可側（実 Ping Socket）は環境 BLOCKED。 |
| T18 | RFC2759 §9.2 `clientPass` NTハッシュ = 44ebba8d...89ae、UTF-16LE等 | **PASS** | `auth::tests::rfc2759_9_2_clientpass` 他（サロゲートペア・前後空白保持・空/NUL拒否・ユーザー名非依存） |
| T19 | hash-password をPTYで、非表示/二度入力/TOML/認証連携 | **PASS**（自動PTY） | `tests/cli_pty.rs::hash_password_pty_happy`（実バイナリPTY・非表示・TOML・生成NTハッシュが実MS-CHAPv2検証通過）、`hash_password_rejects_bad_inputs`（不一致/無効名exit2/TTYなし非ゼロ）、`hash_password_too_long_rejected`。秘密非出力 |
| T20 | check-config 正常受理/重複・無効拒否、秘密非出力 | **PASS** | `check_config_rejects_bad_users`（正常受理・重複IP・不正nt_hash拒否・秘密非出力）、`config_rejects_bad_virtual_ips`（unspecified/multicast/broadcast/loopback仮想IP・pool禁止範囲拒否）。ソケット非生成 |
| T21 | Windows標準SSTPでCLI生成認証、誤パスワード拒否、変更後失効 | BLOCKED | Windows実機なし |
| T22 | init 全既定+必須のみで完全生成、既定一致、秘密非表示 | **PASS**（自動PTY） | `init_defaults_pty`（実バイナリPTY・空Enterで5ファイル生成・dir0700/secret0600/公開0644・check-config OK・生成nt_hashが実認証で有効・秘密非表示） |
| T23 | init 出力先既存/空/リンク/書込不可/途中失敗/取消で安全終了 | **PASS（主要部）** | `init_rejects_existing_and_no_tty`（既存dir拒否・既存ファイル不変・TTYなし非ゼロ・dir未作成）。EOF無限ループを本体修正（`ask!`でEOF拒否）。残：書込不可/取消/途中I/O失敗は PENDING |
| T24 | testモードCA/サーバー証明書 別鍵・SAN・EKU・期間・連鎖 | **PASS（主要部）** | `tls_test_mode_chain_and_handshake`（CA秘密鍵非出力・SAN localhost・ServerAuth EKU・有効期間・鍵一致・**生成CA信頼で実TLS成功・未信頼/名前不一致で失敗**）。残：実クライアントA/B分離の完全版は PENDING |
| T25 | existingモード 有効PEM読込/コピー/元不変/秘密最小権限 | **PASS** | `init_existing_mode_copies_pair`（実バイナリPTY・正常コピー・元不変・秘密鍵0600・test-ca非生成） |
| T26 | 生成構成でWindows接続、既存信頼CA必須、テストCA結果記録 | BLOCKED | Windows実機なし |
| T27 | 証明書A→B更新で新規=B, 既存=A継続, Crypto Binding分離, 再開拒否 | **PASS**（R08c-2＋7a-3a） | `tls_generation_a_to_b_live`（新規=B, stale CB は実クローズ拒否）、`established_session_survives_reload_with_tcp_udp`（**実 UDP/TCP 中継継続**）、`reload_during_ppp_auth_binds_crypto_to_a`（認証中更新→A で CB 成功）。再開無効・0-RTT 無効は `tls` 単体。 |
| T28 | 証明書のみ/鍵のみ/不一致/破損/消失/サイズ/期限/名前/途中 で旧世代維持 | **PASS**（R08c-2＋7a-3a） | `one_sided_and_missing_reloads_keep_old_then_recover`（cert/key 片側・鍵消失・不一致で旧維持→回復）、`invalid_reload_keeps_old_then_recovers`（破損鍵）。期限切れ/未有効・名前不一致・サイズ・鍵破損は `tls` 単体。 |
| T29 | 同一mtime/サイズ変更, 上書き, rename, リンク切替, 重複監視なし | **PASS**（7a-3a） | `same_mtime_content_change_applies`（同一 mtime 内容変更を内容ハッシュで検出）、`rename_replacement_reload`、`symlink_switch_reload`（ローカル FS の Secret 相当リンク切替; 実 K8s は BLOCKED）、`no_change_cycles_no_regeneration`（変更なしで世代非増加）。 |
| T30 | 有効組なし初回拒否, 期限切れで新規拒否, 更新後再接続, init/checkは監視非起動 | **PASS**（7a-3a） | `no_valid_pair_fails_initial_load`、`reload_keeps_old_on_expired_candidate`、`TlsGeneration::is_valid_at`（接続毎期限, serve が `is_valid_at` で新規拒否）、`reloader_ends_on_shutdown`。init/check-config は監視非起動（既存構造）。 |
| T31 | scratch非root・全Cap剥奪・読取専用で外部PEM置換→新規接続反映 | **PASS（コンテナ相当、2026-12-13）** / 実K8sはBLOCKED | `tests/oci/tls-reload-test.sh`（Phase G）7/7: 読取専用bind mountへ外部PEM置換→新規TLSが新証明書を使用・PID不変。実Kubernetes Secret伝播は未検証 |

## Phase 7a-3b-1 の判定

- Phase 7a-3b-1 は **完了**（CLI安全性の限定残修正）。
  - **init ファイル保護**: `generate` は作成失敗時に削除せず、作成後のみ自前ファイルを `remove_file`＋`remove_dir`（空のみ）。`generate_cleans_up_on_validation_failure`、`generate_preserves_existing_dir_and_symlink`。
  - **対話入力**: 非機密サマリ＋最終確認 yes/no（`ask_confirm`）、no/EOF/中断で非生成（`init_final_confirm_no_generates_nothing`）、未知cert/yes-no/ICMPモード拒否、行長・再試行有限、password zeroize。
  - **設定境界**: Router 宛先 0.0.0.0 拒否（`dst_unspecified_dropped`）、仮想IP検証を `is_unicast_host` でプール・固定IP共通化、プール禁止範囲交差（`config_rejects_pool_intersection`）、上限（`config_rejects_excessive_limits`、各項目固有の理由）、fixed loopback 拒否（`config_rejects_non_unicast_fixed_ip`）。
  - **試験区分**: 単体（config/users/tls）／実バイナリPTY（hash-password/init）／実TLS接続（生成CA）／実K8s（BLOCKED）。
- T19/T20/T22/T25: **PASS**。T23/T24: **PASS（主要部）**。T11: **PASS（smoke fuzz）**、coverage-guided fuzzing は **BLOCKED**。
- T09 の残 PENDING: トキオタスク数の直接計測、ライタ書込停止の直接試験、回収未確認の決定的 fault。
- T13/T17 の実外部疎通（実 Ping Socket）は **BLOCKED を維持**。次セッションは Phase 7a-3c（資源直接計測・長時間運転・TLS運用品質残修正）。

## 環境起因で恒常的に BLOCKED な項目

- T21, T26：Windows実機が必要（BLOCKED）。T31の実Kubernetesクラスタ分もBLOCKED（コンテナ相当はPASS）。
  なおT13/T17（許可側）は新環境（host `mail`、ping_group_range実効値で許可）でOCI Phase Fにより実Echo Replyを確認済み。
- これらは「未検証」として記録し、依存しない作業（Phase 1〜5 のローカル試験）を継続する。
- 未達の合格条件に依存する後続実装へは進まない（例：T13/T15 の実疎通を確認せずに外部ping完成を宣言しない）。

## 環境移行・CI の判定（2026-12-05、新VPS）

凡例: **PASS**（実行して合格）/ **FAIL**（実行して不合格）/ **BLOCKED**（環境で実行不可）/
**未実施**（まだ実行していない）。

| 項目 | 状態 | 根拠 / 備考 |
| --- | --- | --- |
| 新VPS 環境差分の把握 | **PASS** | Ubuntu 24.04 / カーネル7.0 / 2コア / ~952MiB RAM / 2GiB swap / 22GiB空き / Rust 1.100.1 / musl導入済 / Ping Socket不可（`ping_group_range`空） / 非ループバックIPv4 192.168.0.158 |
| muslビルド設定のリポジトリ管理 | **PASS**（設定追加） | `/.cargo/config.toml`（linker=musl-gcc, CC/AR_x86_64_unknown_linux_musl）。新規チェックアウトで再現可能。 |
| `SSTP_TEST_EGRESS_IP` の自動検出/明示/検証 | **PASS**（実装・実測） | `tests/common/mod.rs::egress_ipv4_opt()`。ハードコードIP排除。明示値は bind＋self-connect の**通信先妥当性**を検証（不正は FAIL）。自動検出不能時のみ `None`→各テストが `BLOCKED:` を出して return（FAIL と区別）。 |
| `cargo fmt --all -- --check` | **PASS** | clean。 |
| コンパイル（host, `cargo test --locked --no-run`） | **PASS** | exit 0 / 0 warnings / 0 errors、22テストターゲット。 |
| 実行試験（host, 自動検出） | **PASS** | `external_udp_and_tcp_via_sstp` が `SSTP_TEST_EGRESS_IP` 未設定で自動検出→外部中継成功。 |
| 否定試験（host, 明示不正値の拒否） | **PASS**（否定試験） | `SSTP_TEST_EGRESS_IP=10.255.255.1` の使用不能を期待どおり拒否（設定エラー）。不正入力の期待どおりの拒否は否定試験の PASS として記録（FAIL ではない）。 |
| 全回帰（host/musl）・musl静的ビルド | **PASS**（CI run `47529747740`） | `tests (host / gnu)`・`tests (musl)`・`release musl static build + verify`（PT_INTERP/DT_NEEDED 無・sha256・phase0 11/11・phase1 3/3）すべて成功。 |
| 非特権コンテナ: TLS接続成功 | **PASS**（CI run `47529747740`） | `container` ジョブで scratch・非root・全Cap剥奪・read-only・`check-config`・**TLSハンドシェイク成功**（Verify return code 0）。TLS接続成功とSSTP VPN実通信成功は別項目として区別する。 |
| 非特権コンテナ: SSTP VPN実通信（認証・内部・外部TCP/UDP） | **PASS**（CI） | scratch・非root・全Cap剥奪・read-only サーバーに対し、sstpc+pppd で認証・内部ping・外部UDP(制御下)・外部TCP 実通信成功。TLS接続成功と区別。詳細は `docs/PHASE5.md` §8.2。 |
| CI 厳格BLOCKED判定 | **PASS**（実装） | test-host/test-musl/fault-injection で `--nocapture` 出力に `BLOCKED(mandatory):` があればジョブを失敗（必須試験のBLOCKEDを成功扱いしない）。任意機能（Ping Socket実疎通）の `BLOCKED(optional):` は失敗させず BLOCKED として記録。 |
| 任意機能BLOCKED（Ping Socket実疎通） | **BLOCKED**（任意） | `src/usernet.rs` の `real_ping_socket_identifier_matches` が `BLOCKED(optional):` を出力。必須試験ではないため CI は失敗しないが、PASS とは記録しない。 |
| Phase 5 独立クライアント結合（sstpc+pppd） | **PASS** | 3製品バグ修正（PPP AC prefix・CHAP Success・Router IPv4）後、TLS/HTTP/LCP/CHAP/CB/IPCP 完了・ppp0=10.100.0.100・**内部ping 0%損失**・**外部UDP(制御下)成功**・**外部TCP成功**・**2端末間通信(Alice→Bob)成功**。サーバーは scratch/非root/全Cap剥奪/read-only。TLS接続成功とVPN実通信成功を区別。詳細は `docs/PHASE5.md` §8/§8.1/§8.2。 |
| GitHub Actions 構成 | **PASS** | `ci.yml` 7/7 ジョブ成功 (run `47581767174`: fmt / clippy×2 / test-host / test-musl / fault-injection / release-musl / container)。`phase5-probe.yml` も push 自動実行で PASS (run `47581767175`)。 |
| 非特権コンテナ試験 | **PASS**（CI）/ **BLOCKED**（ローカル） | CI で scratch・非root・全Cap剥奪・read-only の実通信まで成功。ローカルは docker/podman ランタイムなしで BLOCKED。 |
| Ping Socket 利用不可時の縮退 | **PASS**（既存試験） / 実疎通 **BLOCKED** | `icmp_echo=auto` で外部pingのみ無効化、TCP/UDP・内部ping継続。sysctl変更・Capability追加は製品条件にしない。 |
| 製品仕様・安全性・試験内容の緩和 | **なし**（意図的に維持） | 低メモリを理由にテストを削除・スキップ・検証省略しない。 |
| ベースライン資源計測 | **PASS**（CI run `47587802051`） | IDLE: RSS≈5.97MiB, FD=10, threads=3, CPU≈0.8%。2クライアント: RSS≈6.14MiB, FD=12。内部TCPスループット≈24.2 MB/s（1MiB）。切断後 IDLE に復帰（リークなし）。 |
| 依存監査（cargo audit） | **PASS** | `cargo audit` 成功（RustSec advisories なし）。 |
| 依存監査（cargo deny） | **未実施**（CI 課金エラー） | `rustls-pemfile` unmaintained (RUSTSEC-2025-0134) を `rustls-pki-types::PemObject` に移行（lib+tests）。`deny.toml` で重複バージョンを許可。CI は GitHub Actions の支出上限エラーで未実行。ローカルで tls/phase0/cli_pty 試験 PASS。 |
| SBOM | **未実施**（CI 課金エラー） | `audit.yml` で `cargo sbom` を実行する構成。CI 再開後に実行。 |
| 最終変更後の全回帰 | **未実施** | `rustls-pemfile` 移行・制御下DNS・runner 可変・soak 分離後の CI は GitHub Actions 課金/支出上限エラーで未実行。ローカルで `cargo build`・`tls` 9/9・`phase0` 1/1・`cli_pty` 15/15 PASS。CI 再開（GitHub-hosted 課金復旧 または Self-hosted `CI_RUNNER`）後に全回帰を実行し、PASS/FAIL を記録する。 |