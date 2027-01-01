# R42 transport status table (data completeness / normal EOF / post-connection cleanup)

Purpose: concise current-status table for the R42 normal data-exchange contrast requested by the latest dot review (review comment 8115805864). The three contract items are separated: data completeness, normal EOF, and post-connection cleanup. Past invalid tests and unmeasured items are not marked PASS.

## Status table

| 項目 | 対象 | 判定 | 根拠（証跡） |
| --- | --- | --- | --- |
| データ完全性 | `engineio_polling_transport_rpk_echo` (Polling, loopback TCP, payload 5000 bytes, byte i = i % 251) | PASS | echo byte match; inner TLS 1.3 asserted; 1 passed / 0 failed / 1 filtered out; ~0.06s (docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md) |
| データ完全性 | `engineio_websocket_transport_rpk_echo` (WebSocket, loopback TCP, same payload) | PASS | echo byte match; inner TLS 1.3 asserted; 1 passed / 0 failed / 1 filtered out; ~0.39s (this run: cargo test -p wstp-experimental --features engineio-client --test engineio_rpk engineio_websocket_transport_rpk_echo) |
| データ完全性 | direct TCP 64MiB (managed echo target, route=direct) | PASS | 67108864/67108864 bytes, SHA-256 match, full close observed (docs/results/R42/EVIDENCE_DIRECT_64M.md) |
| 通常EOF | direct TCP 64MiB | PASS | full_eof (peer close) received=true (docs/results/R42/EVIDENCE_DIRECT_64M.md) |
| 通常EOF | actual polling transport | NOT PASS / 実測 | clean EOF (Ok(0)) on the client stream not observed (client=ConnectionLost, server=CleanEof); fixture now sends the server-side close_notify (verified emitted), cause localized to the client adapter write-shutdown semantics (docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md, review 8119555882 section) |
| 通常EOF | actual WebSocket transport | NOT PASS / 実測 | clean EOF (Ok(0)) on the client stream not observed (client=ConnectionLost, server=CleanEof); fixture now sends the server-side close_notify (verified emitted), cause localized to the client adapter write-shutdown semantics (docs/results/R42/WEBSOCKET_NORMAL_TERMINATION_EVIDENCE.md, review 8119555882 section) |
| 後処理 | axum server task (no-connection test `polling_transport_server_task_collection`) | PASS | task join Ok within 5s via standard graceful shutdown (docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md) |
| 後処理 | per-connection echo task (connection test) | PASS | task join Ok within 5s, exit CleanEof; axum serve future success not proven (docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md) |
| 後処理 | axum server task (WebSocket, no-connection test `websocket_transport_server_task_collection`) | PASS | task join Ok within 5s via standard graceful shutdown (docs/results/R42/WEBSOCKET_NORMAL_TERMINATION_EVIDENCE.md) |
| 後処理 | per-connection echo task (WebSocket, connection test `websocket_transport_normal_data_then_termination`) | PASS | task join Ok within 5s, exit CleanEof (docs/results/R42/WEBSOCKET_NORMAL_TERMINATION_EVIDENCE.md) |
| 後処理 | relay unit path (relay_bidirectional unit tests) | PASS | relay task join Ok within 5s (PipeStream unit path only; see docs/results/R42/UNIT_TEST_RELAY_TERMINATION.md) |
| 通常EOF (server-initiated) | actual polling transport, server standard close | PASS / 実測 | `polling_transport_normal_data_then_server_initiated_termination`: after the echo exchange the server sends close_notify (client write side kept open); client stream clean EOF (Ok(0)), client standard close, server echo task exit CleanEof + join Ok ≤5s, post-connection axum server task join Ok ≤5s — 3/3 PASS (docs/results/R42/POLLING_SERVER_INITIATED_CLOSE_EVIDENCE.md) |
| 後処理 (post-connection) | axum server task after the connection phase (Polling) | PASS / 実測 | standard graceful shutdown trigger after the data exchange + termination; axum server task join Ok within 5s (same test, review 8121269381 round; closes the no-connection-only gap flagged in review 8113046990) |
| 通常EOF (server-initiated) | actual WebSocket transport, server standard close | PASS / 実測 | `websocket_transport_normal_data_then_server_initiated_termination`: after the echo exchange the server sends close_notify (client write side kept open); client stream clean EOF (Ok(0)), client standard close, server echo task exit CleanEof + join Ok ≤5s, post-connection axum server task join Ok ≤5s — 3/3 PASS, same contract outcome as Polling (docs/results/R42/WEBSOCKET_SERVER_INITIATED_CLOSE_EVIDENCE.md) |
| 後処理 (post-connection) | axum server task after the connection phase (WebSocket) | PASS / 実測 | standard graceful shutdown trigger after the data exchange + termination; axum server task join Ok within 5s (same WebSocket test, review 8121574591 round) |

## Known unachieved items (not PASS)

- no-Yamux 64MiB old runs (`t64`/`t_recon`/`ws64`, cb68b2e): INVALID for the
  normal relay path. They used the serve echo + SOCKS5 front contract
  (echo-mode target, no close) and their terminal data already shows a
  first-byte content mismatch (match:false, first_mismatch=0), so they are
  not evidence of a normal-relay defect and are not PASS. The controlled
  64MiB comparison with payload p1 and the closing-contract target
  (`EVIDENCE_64M_NOYAMUX_COMPARISON.md`) shows direct and polling preserve
  the full SHA-256; WS resets at 64MiB with no terminal record. The
  no-Yamux polling EOF non-propagation is a separate close-propagation
  observation within that comparison, not a retroactive change to the old
  runs.
- actual polling transport: the normal termination contract (both client stream and server-side echo handler task clean EOF) does not hold (client=ConnectionLost, server=CleanEof) — NOT PASS / 実測. With the fixture correction (server-side close_notify now sent and verified emitted), the cause is localized to the client adapter's write-shutdown semantics: `PipeStream::poll_shutdown` fires the same shutdown notification as Drop and the default-build client inbound pump exits on it, so the client's own write shutdown terminates its receive path before the server close_notify can arrive (docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md, review 8119555882 section).
- actual WebSocket transport: same observation and same localization as the polling transport (shared client adapter path) — NOT PASS / 実測 (docs/results/R42/WEBSOCKET_NORMAL_TERMINATION_EVIDENCE.md, review 8119555882 section).
- Yamux connection isolation defect (iso7/9/10) — FAIL/BLOCKED, recorded in
  docs/results/R42/yamux/ISOLATION_DEFECT.md and
  docs/results/R42/yamux/ISOLATION_TIMING_ANALYSIS.md (separate from this
  table). The existing logs show a teardown-latency/stall pattern in iso7/9
  and an invalid iso10 (all connections ended before the 2s kill); a
  controlled per-case fixture has not been run in this round. The layer is
  not narrowed; the 150s re-test in BASELINE.md completed all connections,
  so permanent blocking is not established.
- R43 large-scale repetition — not run (deferred).

## Unit-level observation of the localized cause (review 8119989752)

- Shared adapter termination contract organized (write completion / read completion / full task release separable at the adapter data plane; the drop watch already separates write shutdown from full release; the conflation is only in the default receive pump's selection of `shutdown_notify`) — docs/results/R42/ADAPTER_TERMINATION_CONTRACT.md.
- `adapter::tests::pipe_shutdown_flushes_pending_write_before_eof` (existing, previously unmeasured individually): 1 passed (0.00s, 120s deadline) — adapter data plane delivers queued data before clean EOF across a write shutdown — PASS / 実測.
- New test-only observation `adapter::tests::write_shutdown_wakes_shutdown_notify_while_read_side_alive`: a registered `shutdown_notify` waiter is woken by the write-side shutdown within 1s while the peer read path is still alive (data then clean EOF) — 3/3 PASS / 実測. This is the unit-level independent observation of the conflation; the client clean EOF item above remains NOT PASS (no product change this round).
- Local regression: `cargo test -p wstp-experimental --lib` 31 passed / 0 failed; rustfmt clean. Pre-existing compile errors in test targets `gateway_relay` (E0061) and `fuzz_smoke` (E0433) verified identical at baseline 43654e8 — not caused by this change, repair deferred as a next-item candidate.

## Unit-layer normal contract completion + gateway_relay repair (review 8120358284)

- New boundary test `adapter::tests::half_closed_writer_still_receives_reverse_data_then_clean_eof` (the boundary NOT measured in the previous round): after `a` ends its write side, `a` still fully receives reverse-direction normal data from `b` (a's own receive path survives its local write shutdown), and the whole-pair normal release is a separate observation — clean EOF (Ok(0)) only after BOTH write sides end. Deterministic readiness (forward exchange fully received before shutdown), finite 2 s deadlines, no sleep — 3/3 PASS / 実測 (docs/results/R42/ADAPTER_BOUNDARY_REVERSE_RECEIVE.md §1).
- `cargo test -p wstp-experimental --lib` 32 passed / 0 failed (31 + 1 new).
- `gateway_relay` E0061 repaired fixture-only (6th argument `CancellationToken::new()`, mirroring the product's own `handle_stream` wrapper; product API and execution conditions unchanged): `--test gateway_relay` 7 passed / 0 failed (33.27s) — the ordinary gateway relay regression is green again (docs/results/R42/ADAPTER_BOUNDARY_REVERSE_RECEIVE.md §2). `fuzz_smoke` (E0433) intentionally untouched (review scoped fuzz out; separate candidate).
- Pre-existing workspace-wide fmt drift at baseline f7b565e (87 diff blocks in untouched files, pinned toolchain 1.100.1) recorded; only this round's two changed files are rustfmt-clean; unrelated files not reformatted.
- Standing items unchanged: client-side clean EOF on the actual polling/WebSocket transports remains NOT PASS / 実測 (no product change; pump-selection decision is the owner's, per ADAPTER_TERMINATION_CONTRACT.md §4).

## Next candidate (one independent unverified item)

1. ~~server-initiated close（クライアント書込み shutdown なしでサーバ側からの close_notify を受ける）小規模対照~~ — **review 8121269381 round で Polling 実施済み・PASS 3/3**、**review 8121574591 round で WebSocket 側も実施済み・PASS 3/3**（両transportとも実測。表の「通常EOF (server-initiated)」行と docs/results/R42/POLLING_SERVER_INITIATED_CLOSE_EVIDENCE.md / WEBSOCKET_SERVER_INITIATED_CLOSE_EVIDENCE.md 参照）。残る未達は client-initiated 方向のみ（下記 Known unachieved items）。
2. クライアント側 clean EOF (Ok(0)) の残る未達（client-initiated 方向）は製品クライアントアダプタの write-shutdown 時の受信パス終了という設計的事項に局所化された（review 8119555882 section参照）。製品コード変更は本試験側反復の範囲外のため、所有者の判断事項。pump選択の最小修正候補は未適用のまま保持（review 8121269381 指示どおり、単位モデルの追加反復も不要）。
3. `fuzz_smoke` テストターゲットの既存E0433コンパイルエラーの修復（test-only）は次項目候補として残置（review 8120358284 では対象外）。

## Default client lifecycle at normal termination — organization + finite-release unit observation (review 8120654597)

- 既定client側の通常終了ライフサイクル契約（書込み完了／受信データ消費／最終解放）と既存終了経路6種の整合を整理し、最小の製品修正候補（inbound pump の選択を既存drop watchへ無条件化、`connect_with_outer_ca` 内のみ・約3行）を提示した。**製品コード変更・終了条件変更は今回なし**（所有者判断事項、ADAPTER_TERMINATION_CONTRACT.md §4 と docs/results/R42/CLIENT_LIFECYCLE_NORMAL_TERMINATION.md §4 参照）。
- 新規test-only単体fixture 1件（review指示の優先1件）: `engine_client::tests::client_pump_lifecycle_normal_release_after_write_shutdown`（feature `engineio-client`。既存機構のみ使用: PipeStream の write shutdown、drop watch、bounded drained handshake、実際のpump形状のモデル。全体期限10s・解放期限2s）。データ消費と最終解放を別々に記録: (1) 自側書込みshutdown後も逆方向34バイトを完全受信しpump生存を直接確認、(2) `drop(stream)` 後の pump 解放を実測 `pump_release_after_drop_ms=0`（期限2s）で観測 — 候補選択のリソース保持延長は Drop で有限時間内に終わり、無限保持ではないことを単体で実測。3/3 PASS / 実測。
- ローカル回帰: default `--lib` 32 passed / 0 failed、`--features engineio-client --lib` 36 passed / 0 failed（32+3既存drain+1新規）、`--test gateway_relay` 7 passed / 0 failed (33.27s)。clippy（default/engineio-client 両lib）exit 0・新規指摘なし。`engine_client.rs` は baseline 6cd284e 時点で6件の既存fmt driftブロックがあり、今回0件増（baseline比較で確認、無関係ブロックは再フォーマットせず）。
- Standing NOT PASS 項目（実輸送のクライアント側 clean EOF 両transport、no-Yamux 64MiB、Yamux分離）は今回も不変。`fuzz_smoke` E0433 は未触・次項目候補継続。

## Server-initiated standard close (Polling) — review 8121269381 round

- review指示の優先1件（既存fixture限定・通常データ交換後にサービス側が標準手順で終了する正常系回帰）を実施: `wstp/tests/polling_termination.rs` に `EchoMode::EchoOnceThenServerStandardClose` ハンドラ変種と新規テスト `polling_transport_normal_data_then_server_initiated_termination` を追加（test-only、製品コード変更なし）。期限付き結果・データ完全性・task終了を別々の期限・別々のassertで記録。
- 実測: (1) echo 完全一致、(2) クライアント書込みshutdownなしでサーバclose_notifyによる clean EOF (Ok(0)) 成立、(3) EOF後のクライアント標準close、(4) サーバecho task exit CleanEof・join Ok ≤5s、(5) 接続フェーズ後のaxum server task graceful shutdown join Ok ≤5s — **3/3 PASS**（各0.06–0.07s、docs/results/R42/POLLING_SERVER_INITIATED_CLOSE_EVIDENCE.md）。
- これにより「server側からの close をクライアントがclean EOFで受ける」という方向は実測PASS。standing NOT PASS である client-initiated 方向（クライアントwrite-shutdown時に受信パスが先に終了するpump選択）は別問題のままで、修正候補は未適用・所有者判断事項。
- ローカル回帰: default `--lib` 32 passed / 0 failed、`--features engineio-client --lib` 36 passed / 0 failed、`--test gateway_relay` 7 passed / 0 failed (33.27s)。clippy（test 対象・両lib）新規指摘なし。rustfmt（変更ファイルのみ）clean。WebSocket 同方向は今回未測定（1件指示のため、未測定として記録）。


## Server-initiated standard close (WebSocket) — review 8121574591 round

- review指示の一件（WebSocket 側の同じ通常利用契約・サービス起点の標準終了、既存fixture限定の最小補完のみ）を実施: `wstp/tests/websocket_termination.rs` に polling 側と同じ `EchoMode::EchoOnceThenServerStandardClose` ハンドラ変種と新規テスト `websocket_transport_normal_data_then_server_initiated_termination` を追加（test-only、製品コード変更なし）。
- 実測: (1) echo 完全一致、(2) クライアント書込みshutdownなしでサーバclose_notifyによる clean EOF (Ok(0)) 成立、(3) EOF後のクライアント標準close、(4) サーバecho task exit CleanEof・join Ok ≤5s、(5) 接続フェーズ後のaxum server task graceful shutdown join Ok ≤5s — **3/3 PASS**（各0.06s、docs/results/R42/WEBSOCKET_SERVER_INITIATED_CLOSE_EVIDENCE.md）。Polling との差: 契約結果の差なし（同一5項目とも成立）。外側15sは試験全体期限、個別5sは期限値であって実測値ではない。
- whole-target: 2 passed / 1 failed — standing NOT PASS の client-initiated 方向（client=ConnectionLost, server=CleanEof）は不変・新規作業として反復せず。
- ローカル回帰: default `--lib` 32 passed / 0 failed、`--features engineio-client --lib` 36 passed / 0 failed、`--test gateway_relay` 7 passed / 0 failed (33.27s)。clippy（test 対象・両lib）新規指摘なし。rustfmt（変更ファイルのみ）clean。Standing NOT PASS 項目（client-initiated 方向、no-Yamux 64MiB、Yamux分離）は不変。

## Normal-path post-processing evidence completion + acceptance/adoption summary (review 8121834982)

**統括（受入表・修正候補採用判断の一か所整理; 詳細は docs/results/R42/AXUM_SERVE_RESULT_PROPAGATION_EVIDENCE.md）**

- 通常データの完了: 両transportのecho完全一致はPASS（4B 今回、5000B バイトパターン既測定、relay直通64MiB SHA-256一致は既測定）。採用判断: 追加修正不要。
- 最終解放: per-connection echo task join+CleanEof PASS、axum server task join PASS。今回、両termination fixtureの「join成功だけでserve結果を見落とす」テスト補助のみの欠落（spawn内 `let _ = serve...await` による io::Result 破棄）を補完し、serve `Ok(())` をjoin siteで判定するようにした。上記表15〜18行の「axum serve future success not proven」は本ラウンドで解消（製品側は元より `wstp/src/server.rs`/`cli.rs` がserve結果を伝播・判定済み; 見落としはテスト補助のみ）。採用判断: 修正はテスト補助限定で完結、製品修正候補の追加なし。
- 残存未達（不変）: client-initiated 方向のクライアント側 clean EOF（製品pump選択の設計判断・所有者事項、ADAPTER_TERMINATION_CONTRACT.md §4）、no-Yamux 64MiB 終端SHA不一致、Yamux分離欠陥（別表）、`fuzz_smoke` E0433（test-only次項目候補）。
- 残る独立した通常利用項目: 承認範囲（loopback・小payload・外部接続/異常入力/fuzz/大規模反復は対象外）内には残存なし。範囲外の価値ある未測定: 実transportでの大payload一括転送（relay直通のみ64MiB既測定; 大規模反復は対象外・R43延期）、実WAN・外部接続（review対象外）、持続負荷下の全資源解放（対象外・R43 Soak延期）。いずれも未測定でありPASSとはしない。

**今回の実測（review 8121834982 の通常系一件 + 修正fixtureの検証）**

- WebSocket server-initiated（今roundのPASS通常系一件）: 3/3 PASS（各0.06s、5項目契約+serve結果assert込み、期限5s/外側15s）。
- Polling server-initiated（同一補完を適用したため新HEADで再検証）: 3/3 PASS（各0.06–0.07s）。
- task_collection（no-connection経路のjoin site）: 両fixtureとも 1/1 PASS（0.00s）。
- 標準回帰: default `--lib` 32/0、`--features engineio-client --lib` 36/0、`--test gateway_relay` 7/0 (33.27s)。clippy（対象test targets）exit 0・新規指摘なし。rustfmt（変更2ファイル）clean。
- 既知失敗（client-initiated 両transport）のwhole-target反復は review指示どおり未実施。

## R5 B/C: shared clock, finite global FDB, transactional register, accurate flood summary, 3-port runtime fixture (review 8284799896)

- **B1** single shared virtual clock per tick (all VNI links, one expiry/stats
  sweep). Injected clock: 59 s OK / 61 s exactly 2 expired (old per-link 2x
  clock expired at ~30 s). `l2_runtime_fdb_expiry_relearn_with_injected_clock`
  corrected: second window re-learns A/C and pumps with a static-D barrier,
  still asserting both entries expire twice (not weakened).
- **B2** global `max_fdb = 8192`, no per-port dynamic cap; 512-MAC flood
  learns/forwards, overflow counted; `core_bridge_fdb_cap` /
  `core_bridge_flooded_unicast_accurately` cover the boundary.
- **B3** transactional attach/register: failed static add/detach/register
  rolls back the new attach/terminal; pre-existing attach survives a failed
  static add; attach contract covered by runtime attach tests
  (`l2_runtime_attach_static_pin_after_build` fixed for the corrected clock
  and explicit attach).
- **B4** `PortForwardOutcome` from accepted copies (`DeliveredLearned` /
  `DeliveredFlooded` / `Broadcasted` / `DroppedInboxFull` / `DroppedUnknown`
  / `DroppedFoldback`); VXLAN header+inner via one `vxlan.rs`
  implementation (test helper fixed to use it).
- **C** `core_bridge_partial_queue_full_drops_one_port_only` (256 fill on
  port 2, next to port 2 = `DroppedInboxFull` with no accepted copy, control
  to port 1 delivered) and
  `l2_runtime_three_port_ether_vxlan_outer_bytes` (ETHER/VXLAN/ETHER +
  isolated VNI 200; learn C, known unicast single egress with VXLAN idle,
  reverse, vxlan<->ether byte-exact, broadcast both copies, VNI isolation,
  close release links=2/segments=0).
- 実測: default `--lib` **434 passed / 0 failed / 2 ignored**（+2 new C
  tests、既存 clock/attach 2件を修正）、`--test gateway_relay` **9/0**、
  clippy `--lib --tests -D warnings` exit 0、rustfmt（変更6ファイル）clean、
  `git diff --check` clean。RED: 修正前の clock 61s 早期失効と fdb-expiry
  2nd window の count 増加なしは修正後にPASS。
- OpenBSD `if_etherbridge.c`/`if_veb.c` の有限FDB/キュー/静的優先/
  フラッド/トランザクショナルattach/registerの意味論を踏襲（ISC許諾保持、
  upstream無改変、差分はRust所有権・24bit VNI/SegmentId・ポート別上限・
  カーネル非依存のみ）。新規依存・unsafe・TUN/ソケット/VTEP/外部I/Oなし。
- 継続NOT RUN: 実socket/VTEP/外部peer統合、長期suite、musl release再確認、
  新パスfuzz、512MAC/partial queueの本番規模、production-rate clock
  （injectedのみ）、Kubernetes/OCI。runtime helperはconfig MACを自動登録
  しない（harness契約、製品挙動変更なし）。partial queueはbridge-levelで、
  runtime 3-port fixtureはencapsulation/isolationまで（runtimeのポート
  キュー満杯は未測定）。
- 証跡: `docs/results/R42/REVIEW_8284799896_B_C_EVIDENCE.md`
