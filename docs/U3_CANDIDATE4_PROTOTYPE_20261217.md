# U3 candidate 4 Rust prototype（netstack-smoltcp passive accept）

- 日付: 2026-12-17
- 状態: 研究ブランチ `research/u3-candidate4`、スタンドアロン crate `research/u3-candidate4`。26テスト（lib 7、lifecycle 16、passive_accept 3）。lifecycle は 15/16 green で、`reconnect_matrix_verified` の1件は意図的な赤（failed same-TIME-WAIT 後の 3s 待ち same-4-tuple NOT ESTABLISHED、P0/コールドダウン記録）。`--skip reconnect_matrix_verified` の serial は 25 passed / 548.31s、parallel（matrix/scaling 除外）は 24 passed / 86.80s。scaling 100/500/1000 は 339.46s で green（FD 4 / OS tasks 3 / RSS 高水位 5692→9192KB / frames clear 0 / parse 0）。timing matrix は 15s 期限で 71.59s、FIN 送信時のみ shutdown ~10.0-10.1s（TIME-WAIT）。同一4-tuple は clean CLOSED+3s で VERIFIED、failed SYN 後は ~12s で VERIFIED（30s も VERIFIED）。peer EOF を `RecvError::Finished` で検出するハーネス修正、`run_peer_hold` の ESTABLISHED 化、probe/scaling 追加。clippy `-D warnings` clean、fmt clean。0.2.5維持。
- 位置づけ: 受動着信の公開API実現性の**隔離プロトタイプ**。WSTP 統合、実 TUN/特権、製品 ACL/資源上限、ABC 実測ではない（NON-CLAIM）。

## 1. P3 4区分の確定（U3 受動着信）

| 区分 | 該当 | 対応/記録 |
|---|---|---|
| 外部ライブラリにAPI無し | `TcpListener` の受動 accept は公開（`Stream<Item=(TcpStream, local, remote)`）。`TcpStream` に**inherentな close/shutdown メソッドは無い**が、tokio の `AsyncWriteExt::shutdown`（`AsyncWrite::poll_shutdown`）は存在する。0.2.5 の実装は状態依存で、A〜G の実測は §3/§5 を参照。 | 受動 accept は可。shutdown の完了/FIN は状態依存で、Drop-only は閉じない。明示 close/teardown の保証は別課題（§4）。 |
| 自プロジェクト未実装 | WSTP 内側TLS/セッション/世代とフローキー/ACL/資源上限の統合、受動配線、明示 close/teardown、IP再利用時の旧フロー破棄。 | 製品側は未実装（BLOCKED のまま）。本試作はAPI/ライフサイクル性質のみ。 |
| 試験設備不足 | 実WSTP underlay、ABC 12セル、Windows/実クライアント TUN、本番経路。 | 未実測/NOT RUN。隔離の模擬リンクで代替（mock≠real）。 |
| 仕様判断 | 受動フローを raw IP で運ぶか WSTP フローで運ぶか、accepted stream の local/remote 順序、close 意味論（FIN/RST/明示close）、クライアント側 TUN の特権/運用。 | §3/§4 に記録。正式採用は別レビュー。 |

## 2. 第一候補の選択（候補4）

- 選択: **候補4（netstack-smoltcp 直接IP／TUNなし生IPをクライアントTUNに接続）**。
- 理由: 無改変の公開APIで受動 accept（`TcpListener`）と TCP/UDP が使える。smoltcp 直接利用で自作TCP/IP不要。バッファ/フィルタ/上限の設定点がある。AGENTS §4 の第一候補系統（netstack-smoltcp）に一致し、fork/ソース改変を避けられる。
- 不成立/制約時の代替: 候補3（既存WSTP L4への受動配送/acceptブリッジ、TUNなし。ただし既存crate拡張は「無改変/フォーク禁止」原則との整合を先に確認）→ 候補2（クライアントTUN＋smoltcpで能動/受動明示分離）。候補1/4の代替として、上流の close/受動API状況を再確認する。
- 正式採用は PoC レビュー後（別承認）。本試作は候補4の性質確認まで。

## 3. 実装と試験

`research/u3-candidate4`（`#![forbid(unsafe_code)]`、forkなし）:

- `Bridge`: netstack egress ⇔ smoltcp peer の模擬 raw-IP リンク（無制限チャネル/Mutexキュー、TUN/特権なし）。
- netstack `StackBuilder`（TCP有効/UDP/ICMP無効、MTU 1500）＋`TcpListener`（受動 accept）＋`Stack::split` の ingress/egress ブリッジ。
- 能動側は smoltcp の `tcp::Socket`（ライブラリ利用、独自TCP/IPなし）。ソースポートは試験ごとに変える（同一4-tupleの再利用を避ける）。
- テスト `tests/passive_accept.rs`:
  1. `passive_accept_handshake_and_flow_key`: ハンドシェイク、echo、flow key（サーバ:ポート／peer:ポートの5-tuple集合）。
  2. `peer_close_allows_reconnection`: ピア正常close後に別ソースポートで2本目が成立し、flow keyが新しいこと（資源回収/受付継続）。
  3. `dropping_accepted_stream_does_not_close_connection_on_netstack_0_2_5`: 特性試験。accepted stream の `Drop` では FIN/RST が出ず（drop後にegressフレームなし、ピアは確立継続）、3秒後も確立継続（`terminated=false`）を**現行制限として**アサート。将来の挙動変更時は意図的に更新する。
- テスト `tests/lifecycle.rs`（A〜G + 2 controls + クリーンTIME-WAIT/同一4-tuple再接続3反復 + 資源回収、11テスト、70.89s serial／14.01s parallel、debug）。**本節のA-Gはレビュー前測定**で、旧FIN/RSTカウントにはパーサーoffsetバグの影響を含む。P0-P4修正後の正は §5.2 の before/after を参照（9テスト/112.04s の記述は履歴）。
  - A `a_drop_only`: Drop のみ。サーバー側 FIN/RST なし、ピアは ESTABLISHED のまま（`FIN-WAIT-2` ではなく A では ESTABLISHED 記録）。新規ポート follow-up は成功。
  - B `b_shutdown`: `AsyncWriteExt::shutdown` のみ（10s を有限 timeout）。10001ms で timeout、`None`。サーバー FIN/RST 0、ピアは ESTABLISHED 継続（データ2フレームは送受信済み）。新規ポート follow-up 成功。
  - C `c_shutdown_then_drop`: shutdown（10s timeout、未完了）→ 即 Drop。B と同じく `None`/FIN 0/ピア ESTABLISHED。follow-up 成功。
  - D `d_peer_normal_end`: ピアが Echo/close 先行、サーバーは echo 後 Drop のみ。ピアは FIN-WAIT-1/2 へ（`FIN-WAIT-2` 観測）、サーバー FIN 0。follow-up 成功。
  - E `e_both_normal_end`: ピア Echo/close → サーバー echo 完了後に shutdown（~1ms で `Some(Ok(()))`）→ Drop。ピアは TIME-WAIT/CLOSED。follow-up 成功。フレームログの `server_fin=0` はレビュー前測定のoffsetパーサー由来（修正後は §5.2 で server_fin=1）。旧記述は履歴とし、ピア状態と shutdown 戻り値に加えて修正後のFINカウントを正とする。
  - F `f_unsent_data_server_side`: サーバーが 256KiB を `write_all` 後に shutdown。全データがピアに届き、ピアは CLOSE-WAIT（FIN 受信/データ flush 済み）だが shutdown は 10s で `None`、サーバー FIN 0。follow-up 成功。**通知と完了の区別**（FIN は送られたが API が Pending 継続）を示す。
  - G `g_timeout_cancellation`: サーバーの read を 1s でキャンセル後 shutdown。shutdown は 10s で `None`、ピアは CLOSE-WAIT、サーバー FIN 0。follow-up 成功。
  - controls: `control_fresh_followup`（fresh harness で helper/スタック健全性）、`control_shutdown_then_fresh_harness`（shutdown 後の fresh harness でも accept/echo 成功）。両方 true。
  - `reconnect_same_vs_new_port_timewait`: `PeerScript::ReconnectOnly` で peer が send/close し、同一スタックで同ポート再接続と新ポート再接続を試行。このRunでは同ポート/新ポートとも `Some(true)` だが、初回接続がサーバー未drainで SYN-SENT のままだったため TIME-WAIT 依存の同ポート判定には使えない（値は print、assert しない）。ピア先行 close の TIME-WAIT は E で観測済み。
- 実行結果（2026-12-17、debug、`--test-threads=1`）:

```text
lifecycle: 9 passed; 0 failed（112.04s）
passive_accept: 3 passed（18.01s）
cargo test --workspace: 9+3 pass（130.05s、lifecycle 112.04s + passive 18.01s）
cargo clippy --all-targets -- -D warnings  → clean（lifecycle の unused-mut 修正後）
cargo fmt --all -- --check                 → clean
```

### 観測されたAPI/実装上の事実

- `TcpListener::next()` は `(TcpStream, local, remote)` を返す。このハーネスでは `local`=peer、`remote`=server（`TcpStream::local_addr` が src を返すため）。**向きは製品統合前に確定/記録が必要**（フローキーに使う順序を仮定しない）。
- 受動 accept と echo（ピア→netstack→peer）は成立。ピア正常close後の2本目も成立（ソースポートを分ける）。
- **APIの確認（inherent無し＝API無しではない）**: 0.2.5 の `TcpStream` に inherent な `close`/`shutdown` は無い。tokio の `AsyncWriteExt::shutdown`（`AsyncWrite::poll_shutdown`）は trait 経由で存在する。上流 `tcp.rs` の `poll_shutdown` は `send_state=Close`（SHUT_WR）＋`send_waker` 登録＋notify で `Pending`、ソケットが `Closed` になると完了。ハンドラは `send_state=Close` かつ send_buffer 空で `socket.close()`（FIN）を送る。`Drop` は recv/send 両方を Close にして notify するが、send 側の完了/FIN は観測上保証されない。feature flags/Cargo.lock/upstream source/最小コンパイル試験で確認済み。
- **A〜G の実測（2026-12-17、debug、有限 10s timeout）**:
  - A Drop-only: サーバー FIN/RST なし、ピア ESTABLISHED 継続。新規ポート follow-up 成功。
  - B shutdown のみ: 10001ms で timeout（`None`）、FIN/RST 0、ピア ESTABLISHED 継続（データ2フレームは送受信済み）。follow-up 成功。
  - C shutdown→Drop: B と同じ（`None`/FIN 0/ピア ESTABLISHED）。follow-up 成功。
  - D ピア先行 close→サーバー echo→Drop: ピアは FIN-WAIT-1/2（FIN-WAIT-2 観測）、サーバー FIN 0。follow-up 成功。
  - E ピア close→サーバー shutdown→Drop: shutdown ~1ms で `Some(Ok(()))`, ピア TIME-WAIT/CLOSED。follow-up 成功。フレームログの `server_fin=0` はレビュー前測定のoffsetパーサー由来（修正後は §5.2 で server_fin=1）。旧記述は履歴。
  - F 256KiB 送信→shutdown: 全データがピアに到達、ピア CLOSE-WAIT（FIN 受信/flush 済み）だが shutdown は 10s で `None`、サーバー FIN 0。follow-up 成功。**通知/データ flush と API 完了の区別**（FIN は出ているが Pending 継続）を示す。
  - G read 1s キャンセル→shutdown: shutdown は 10s で `None`、ピア CLOSE-WAIT、サーバー FIN 0。follow-up 成功。
  - controls: fresh harness follow-up と shutdown 後の fresh harness とも accept/echo 成功（helper/スタック健全性を確認）。
  - 再接続: 新規ソースポートは TIME-WAIT/CLOSED 後に `Some(true)`。同一4-tuple は `ReconnectOnly` の最初の接続がサーバー未drainで SYN-SENT のままだったため不確定（値は print、assert しない）。E でピア先行 close の TIME-WAIT を確認。
  - 解釈: 0.2.5 の shutdown は「SHUT_WR 要求と waker 登録」ではあるが、完了/FIN はソケット状態依存で、B/C/F/G では 10s 内に戻らない。Drop-only は閉じない。**server-side の即時キャンセル/確実な FIN を 0.2.5 の shutdown に依存して設計しない**。新規ポートの受付/確立は全ケースで成功（スタック継続）。旧ソケットの資源回収量/リーク量は本試作では定量していない（NON-CLAIM）。フレームログの FIN 不整合は F/G でも観測され、解析/ログ側のギャップとして記録。
- 再接続時は4-tuple（特にソースポート）が衝突しないこと（固定ポートのままだと2本目が受付/確立しない事象を回避）。同一4-tupleの即時再利用可否は、TIME-WAIT 保持とサーバー側未drainの影響を切り分ける追加試験が残る。

## 4. 依存/ライセンス/制約

- 依存: `netstack-smoltcp =0.2.5`、`smoltcp =0.14.0`、`tokio`（1.x、MIT/Apache-2.0）。いずれも upstream 無改変。`Cargo.lock` をコミット。
- 本crate: `#![forbid(unsafe_code)]`、unsafe/FFI/独自TCP-IP/暗号なし。netstack/smoltcp のAPI利用のみ。
- 非主張: WSTP（内側TLS/認証/Crypto Binding/セッション/世代/IPAM/ACL）未統合、TUN/特権なし、実クライアント/ABC未実測、IPv6/ブリッジ/任意プロトコル対象外、製品の上限/バックプレッシャ/タイムアウトは未実装（試験の5秒/3秒は試験用）。
- 次アクション: (1) P0-P4 の測定系修正とA-G/controls/クリーン再接続/資源回収の再試験は完了（§5）。0.2.5 は維持し、fork/更新/独自スタックは未実施。製品で server-side の即時キャンセル/確実な FIN が必要かは、0.2.5 の観測（Eのみ即時、B/C/F/Gは10s pending、F/GはFIN送信済み）を踏まえ別レビューで判断する。(2) WSTPフロー/世代/ACL/資源上限の隔離モック拡張。(3) 可能なら実対向/ABC（設備があれば）。(4) 正式採用は別レビュー。代替は候補3→2。

## 5. 独立ハーネスレビュー対応（P0-P4、2026-12-17）

責任者側の直接レビュー指摘（P0-1〜P4、P1〜P3）に対応し、研究ブランチで修正・再試験・commit/push した。製品ブランチにはレビュー記録のみを反映し、製品コード/依存は変更していない。

### 5.1 指摘と対応の要約

- **P0-1  TCPフラグ取得位置**: 旧 `tcp_flags` は `ihl + 20 + 13` を読んでおり、IPv4/TCP 20バイトヘッダーではオフセット53（通常はペイロード/範囲外）を参照していた。0に潰すため、FIN/RSTカウントが実態と無関係に0になり得た。smoltcp の checked `Ipv4Packet`/`TcpPacket` に置換し、IPv4 version/IHL/total length、next header、TCP data offset/frame bounds を事前/既存APIで検証。TCPオプションを含む `payload_len` を導出。`FrameEvt` に `parse_ok`/`data_offset`/`payload_len`/`parse_error` を追加し、`frame_stats` は `parse_failures`、`data_frames`（payload_len>0）、`pure_ack`、`syn_frames`、`payload_bytes` を分離。`unwrap_or(0)` による正常値変換を廃止。単体試験7件（SYN/ACK、全フラグ、IPv4オプション、TCPオプション、truncated/protocol、bad IHL/total、bad TCP data offset）。A-G/資源試験は `parse_failures == 0` を必須化。
- **P0-2 Tokioの同期ブロック/スレッド分類**: 試験の `std::sync::mpsc` + `recv_timeout`/`join` を current_thread ランタイム内で使っていた。peer driver は専用のブロッキングOSスレッド（`spawn_blocking`）に分離し、async 側は `tokio::time::timeout` で待つ。`thread::sleep`/`join` は peer/blocking スレッド内のみ、sync Mutex（frames queue/log）は短時間で await を跨がない。`recv`/`recv_timeout`/`thread::join`/ロック保持/ await跨ぎ/ランタイム占有を点検し、current_thread と parallel の両方で成立することを確認。専用OSスレッド（peer）と Tokioタスク（harness/accept/echo）を区別して記録。
- **P0-3 試験期限の整合**: peer deadline 8s 対 shutdown 10s を、B/C/G は `PEER_OBSERVE=11s`（shutdown 10sより長い）、A/D/E は 5s に統一。peer/shutdown/フレームは同一プロセスの `Instant` 基準。peer の TIME-WAIT/CLOSED/EOF/再接続時刻と shutdown start/end の rel time を記録。E の shutdown は ~2ms、D の Drop 後は ~6ms で TIME-WAIT。
- **P0-4 誤PASS防止**: `PeerReport::default()` へのフォールバックを廃止し、report/timeout/panic を区別。followup/open_echo は flow key（peer port/server port）を検証し、stale/duplicate の flow/conn ペアは破棄して再取得（E の古いペアで誤PASSしない）。parse failure は失敗。D は Drop 前後の stats を分離し、E は fresh harness 制御を追加。異常挙動の再現（Drop-only/shutdown pending）と製品要求の合格を区別して記載。
- **P1 A〜G全再試験**: 11テスト（A〜G + 2 controls + クリーン再接続 + 資源回収）を serial/parallel で再実行。B/C/F/G は「FIN送信（フレーム/ピア状態）」と「shutdown Future完了」を別項目で記録。F/G は FIN送信済み・shutdown pending、E は両方成立、B/C は FINなし・pending、A/D は Drop-only。旧FIN/RSTカウントはoffsetバグで無効のため、比較は「旧=無効」と明記。
- **P2 再接続/資源回収（第1次）**: 測定系修正後、echo harness で peer 先行 close → TIME-WAIT → 同一4-tuple/新ポート再接続を3反復。同一/新とも `Some(true)`、TIME-WAIT 5〜7ms。ただしこの第1次試験は `is_active`/データ未確認で、`Some(true)` は接続確立の証明ではない（第2次§7で検証済みマトリクスに置換）。旧 `ReconnectOnly` の初回SYN-SENT/未drainは不確定として履歴に残す。資源回収は43接続の反復、FD 4で安定（base/peak 4）、frames 90→clear後0、parse 0、RSS 8160/8476KB（clear後同じ。アロケータ高水位でRSSはリーク証明にしない）を記録。ログメモリは clear 前後の frames/RSS で分離。
- **P3 依存**: netstack-smoltcp 0.2.5 を維持。fork/更新/独自スタックは未実施。修正は研究crateのテスト/測定系と、研究crate内のパースヘルパーに限定（製品へ組込みなし）。smoltcpのwire APIはupstream無改変。
- **P4 報告**: 旧レポートの該当箇所を訂正し、旧測定値の有効範囲を明記（§5.5）。研究ブランチで commit/push、製品ブランチにはレビュー記録のみ。master/タグ/Release/本番/新規Soakの承認範囲は維持。

### 5.2 A-G/controls の before/after（serial、debug）

旧FIN/RSTは旧offsetパーサーのため**無効**（通常0）。shutdown/peer状態の旧値は単純ケースの方向性として参考。新値が正。

| ケース | shutdown戻り/時間 | ピア状態/EOF | server FIN/RST（before→after Drop） | data/pure_ack/syn/payload | parse failures | follow-up |
|---|---|---|---|---|---|---|
| A Drop-only | none/0ms | ESTABLISHED/false | 0→0（旧0は無効） | 0/1/2/0 | 0 | true |
| B shutdown のみ | None/10000ms | ESTABLISHED/false | 0→0（旧0は無効） | 0/1/2/0 | 0 | true（streamは観測中open、後にDrop） |
| C shutdown→Drop | None/10001ms | ESTABLISHED/false | 0→0（旧0は無効） | 0/1/2/0 | 0 | true |
| D ピア先行close | none/0ms | FIN-WAIT-1→TIME-WAIT (6ms)/false | before 0/1/0 → after 1/1/1（旧0は無効） | 2/1/2/12 | 0 | true |
| E 双方正常close | Some(Ok)/2ms | TIME-WAIT (6ms)/false | 1/1/1（旧0はログギャップ扱い） | 2/3/4/12 | 0 | true（fresh harnessもtrue） |
| F 256KiB→shutdown | None/10001ms | CLOSE-WAIT/false | 1→1（旧0は無効） | 192/64/2/262144 | 0 | true |
| G read 1s取消→shutdown | None/10000ms（start rel 1002/end 11003） | CLOSE-WAIT/false | 1→1（旧0は無効） | 0/2/2/0 | 0 | true |

- 制御: fresh followup true、shutdown後のfresh harness followup true（peer ESTABLISHED、parse 0）。
- クリーン再接続（第1次・参考）: 3反復とも TIME-WAIT 5〜7ms、同一4-tuple/新ポートとも `Some(true)`（5〜6ms）、状態 `[SYN-SENT,ESTABLISHED,FIN-WAIT-1,TIME-WAIT]`。**このSome(true)はis_active/データ未確認の旧試験で証明ではない**。第2次の検証済みマトリクス（§7）で、新ポートはverified、同一4-tupleはNOT ESTABLISHEDとして置換。
- 資源回収: 20×2 + final 2 = 43 accepted、FD 4（base/peak 4）、frames 90→clear後0、parse 0、RSS 8160/8476KB（clear後も同じ; 高水位/アロケータ）。FDの粗いリーク上限は合格、RSSはリーク証明にしない。
- 旧 suite: lifecycle 9テスト 112.04s + passive 3 18.01s（serial）、full 130.05s。第1次: 21テスト、serial lifecycle 70.89s + passive 9.02s（約79.91s）、parallel lifecycle 14.01s + passive 4.01s。第2次: 23テスト（lifecycle 13）、serial lifecycle 185.49s / parallel 82.44s、lifecycle 12/13 green + 1 intentional red（same-4-tuple NOT ESTABLISHED）、lib 7/passive 3 green。

### 5.3 API/async/ロック監査（P0-2/P0-4）

- `recv`/`recv_timeout`: asyncテストから除去。peer報告は `spawn_blocking` の `JoinHandle` を `tokio::time::timeout` で待つ。タイムアウト/panicは明示エラー。
- `thread::sleep`: peer driver（`run_peer_script`/`run_peer_echo`/`run_peer_hold`）の専用ブロッキングスレッド内のみ。Tokioタスク内には無い。
- `thread::join`: 試験の `std::thread` join を廃止（spawn_blocking/JoinHandleへ）。
- sync Mutex: `Bridge` の peer queue/frame log は `pop_front`/1件push/len/clear の短区間のみ。await跨ぎなし。`frame_stats`/`clear_frames` も短区間。
- ランタイム占有: peer driverは blocking pool/専用OSスレッド。`#[tokio::test]` は current_thread のまま。parallel でも14.01sで全緑。
- フロー/観測: flow key検証とstaleペア破棄、`parse_failures` 必須、`PeerReport` defaultなし。Eの古いペアによる誤PASSを排除。DはDrop前後のstats、Eはfresh harness制御。
- 残るNON-CLAIM: 資源回収の厳密なリーク量（RSS高水位）、実WSTP/ABC/製品配線、0.2.5のserver-side即時キャンセル保証。

### 5.4 旧測定の有効範囲と訂正（P4）

- 旧 `tcp_flags` のoffsetバグにより、旧FIN/RSTカウント（server/peer fin/rst）は20バイトヘッダーで通常0であり、FIN送信の有無の根拠にならない。旧data_framesの `len>40 && !FIN/RST` もTCP/IPv4オプションやpure ACKの分類に注意が必要。旧A-GのFIN/RST数値は無効。peer状態/shutdown戻り/データ到達は単純ケースの参考だが、修正後の新値を正とする。
- 旧 fixed port（8080/65000等）と `--test-threads=1` 前提の並列実行は、ハーネス分離不良で passive_accept のハンドシェイクが空データ/長時間待ちになることがあった（background `cargo test`）。これはライブラリの結論ではなく、固定port/フロー検証不足のハーネス不具合。修正後は parallel も green（lifecycle 14.01s、passive 4.01s）。
- 旧 `PeerReport::default()` はtimeout/切断/正常終了を区別しなかった。旧 8s peer vs 10s shutdown は観測期間中にpeerが終了し得た。旧 D/E の「FIN未観測/ログギャップ」は、修正前はパーサー/ログの影響を含み、DはDrop後FIN、E/F/GはFIN送信が修正後に観測された。これらは旧期待値を再評価した結果で、新しいassertは before/after と parse/fresh 制御を含む。
- 旧値の有効範囲: 20バイトIPv4/TCPヘッダー（オプションなし）、serial/`--test-threads=1`、固定port、フロー検証なし、parser修正前。並列結果、FIN/RSTカウント、オプション付きフレーム、stale flowを含む判定には使わない。新測定（§5.2）が有効。
- 研究ブランチの修正/試験/commit/push（`research/u3-candidate4`）と、製品ブランチのレビュー記録のみの変更を分離。製品コード/依存/0.2.5は未変更。master/タグ/Release/本番/新規Soakは別承認。

## 6. 参考

- 研究: `docs/U3_PASSIVE_ACCEPT_FEASIBILITY_20261217.md`, `docs/U3_WSTP_CLIENT_CORE_API_20261217.md`（既存のモック5/5・API調査）。
- 製品側: U3 受動着信/明示closeは BLOCKED/NOT RUN のまま。P0/P1のACL/CIとは独立。

## 7. 第2次測定系レビュー対応（P0-P4、2026-12-17）

第2次レビュー指摘に対応。`reconnect_matrix_verified` は旧 `Some(true)` を接続確立の証明として扱わないよう修正し、同一4-tupleの未成立を意図的な赤として記録する。P1/P2/P3の測定を追加。製品コード/依存は未変更。

### 7.1 P0: 再接続の検証済みマトリクス（is_active誤PASSの修正）

- `is_active()`はSynSentでもtrueのため、成功条件を `ESTABLISHED` + 対向の新規accept（accept logのseq）+ 固有データの双方向一致 + FINハンドシェイク（TIME-WAIT/CLOSED）に変更。`ReconnectAttempt`にmode/local_port/established/accepted/accept_seq/data_ok/expected/echoed/close_half/fully_closed/final_state/states/elapsed/errorを保持。失敗時は状態遷移とerrorを記録。attempt socketは結果記録後にSocketSetから除去し、old socketはCLOSED後に除去して同一4-tuple再利用を試行。
- マトリクス結果（echo harness、peer先行close、TIME-WAIT 6ms、old CLOSED 10006ms）:
  - `same_timewait`（local 40001, TIME-WAIT中）: **NOT ESTABLISHED**（SYN-SENT、3000ms、acceptなし）。
  - `new_port_timewait`（local 40002）: **verified**（ESTABLISHED/accept seq 4/9→9/TIME-WAIT）。
  - `same_after_closed`（local 40001, old CLOSED後）: **NOT ESTABLISHED**（SYN-SENT、3001ms、acceptなし）。
  - `new_after_closed`（local 40003）: **verified**（ESTABLISHED/accept seq 8/13→13/TIME-WAIT）。
- 旧 `Some(true)` は証明ではない。テストは `same_after_closed.verified()` を必須にして意図的に失敗（line 848）。同一4-tupleの再利用はこのハーネスではNOT ESTABLISHED。サーバー側accepted streamのDrop/shutdownギャップ/4-tuple未解放が混同要因になり得るが、仮定せず記録。新ポート経路は確立。要件は緩和しない。
- 受容ログ: SYN再送を含むため件数の完全一致はassertせず、established attemptごとの `accept_seq > baseline` と `accepted` を直接確認。stale/duplicate flowはフローkey検証で破棄。

### 7.2 P1: shutdownタイミングのマトリクス（B/C vs F/G）

6シナリオを独立harnessで比較（serial、各11s peer観測）:
`accept_only`/`accept_yield`: FIN 0、shutdown pending、ESTABLISHED、followup true、~11.2s。
`accept_short_wait`(50ms)/`read_wait`(200ms)/`small_data`(256B)/`large_data`(256KiB): FIN 1、CLOSE-WAIT、shutdown pending、小/大はデータ全量到達、followup true、parse 0。
サマリ: no_write_fin 2/6（short_wait/read_wait）、data_fin 2/6（small/large）、shutdown_done 0/6。**FIN送信とshutdown Future完了は別**で、待機追加だけでなくaccept後yield/短待機/read/データでFIN送信が変わる。測定のみで、製品修正として待機時間追加は採用しない。

### 7.3 P2: 非同期期限の再確認

- `PEER_OBSERVE` を11s→**15s**（B/C/F/G/control、10s shutdown + スケジューリング余裕）。P1 matrixは11s（10s shutdown + 1s）、reconnect matrixはpeer 25s/await 30s、`after_close_wait` 12s > smoltcp 10s TIME-WAIT。Gのread 1s + shutdown 10s + peer 15sで余裕を確保。開始時刻/各期限/rel timeを記録。

### 7.4 P3: 段階的資源回収

- 5 stage（normal/drop/timeout/cancel/reconnect）×10 + follow-up、計56 accepted。FD 4（base/peak 4）、OS tasks 3（base 2）、RSS 5504→9852KB（clear後も同じ; アロケータ高水位でRSSはリーク証明にしない）、frames 90前後→clear後0、parse 0。内部netstackソケット数は0.2.5の公開APIで非公開のため `NOT_EXPOSED`（accepted/framesを代理）。Drop/timeout/cancelでFD増は無いがRSS増を記録。ログメモリはclear前後で分離。43接続の既存試験は基準として保持。gross FD上限/follow-up回復はassert、RSSは記録。

### 7.5 P4/実行結果/制約

- 0.2.5維持、上流無改変、unsafe追加なし、fork/更新/独自スタックなし。製品コード/依存/ビルド未変更。same-4-tuple NOT ESTABLISHEDは要件緩和せず記録。master/タグ/Release/本番/新規Soakは別承認、容量管理/Maildir/Git証跡を維持。
- clippy/fmt clean。full parallel 82.44s（lib 7 + lifecycle 12/13 + passive 3 green）、full serial 185.49s（同一の意図的赤）。この赤はsame-4-tuple未成立の修正結果で、フレークではない。

## 8. 第三次測定（2026-12-18）: peer EOF 修正、15s timing、同一4-tuple probe、100/500/1000 scaling、評価

- **ハーネス修正（製品/ライブラリ変更ではない）**: peer の EOF 検出を
  `socket.recv` の空バッファコールバックから smoltcp の
  `RecvError::Finished` に変更。旧実装は FIN 後に EOF を観測できず、
  timing matrix の `peer_eof=false` の原因だった。`run_peer_hold` の
  確立判定を `is_active()`（SYN-SENT でも true）から
  `State::Established` に変更。echo の Drop-only 対策（明示 shutdown +
  200ms linger）はハーネス側のまま。`attempt` の読み取りも Finished で
  打ち切り、不完全データを mismatch として記録。
- **P2 timing 15s 再測定**: `MATRIX_SHUTDOWN_TIMEOUT`/`MATRIX_PEER_OBSERVE`
  を 15s に。accept_only/accept_yield は FIN 0/shutdown pending 15s、
  accept_short_wait(50ms)/read_wait(200ms)/small_data(256B)/large_data
  (256KiB) は FIN 1、shutdown 完了 ~10.0-10.1s（smoltcp TIME-WAIT/CLOSE_DELAY）、
  peer EOF true、データ全量到達、followup true、parse 0。FIN 送信と
  shutdown Future 完了は別。待機追加は測定のみで製品修正にしない。
  71.59s。旧 11s/10s の「pending」は、FIN 送信時の大半が 10s TIME-WAIT
  による Future 完了待ち、および peer EOF 未検出の混在だったことを分離。
- **P1 同一4-tuple probe**:
  - `same_tuple_release_probe`（clean harness、prior failed SYN なし）:
    old CLOSED ~10007ms 後に same 4-tuple +3s で VERIFIED（accept seq 1、
    データ echo、TIME-WAIT）、16.01s。
  - `same_tuple_after_failed_syn_wait`（TIME-WAIT 中に same 4-tuple を
    2s 試行して NOT ESTABLISHED を記録 → old CLOSED 待ち → 12s 待ち →
    same 4-tuple 再試行）: `failed_syn_wait` NOT ESTABLISHED（期待値）、
    `same_after_wait` VERIFIED（accept seq 3、データ echo、TIME-WAIT）、
    new-port control VERIFIED、28.02s。30s 待ちも VERIFIED（先行測定）。
  - `reconnect_matrix_verified` は failed same-TIME-WAIT 後に 3s しか
    待たないため same_after_closed が NOT ESTABLISHED のまま意図的な赤。
    コメントに 12s probe との関係を記録。赤は contamination/cooldown の
    記録であり、製品要件の緩和ではない。exact な server-side leftover
    （SYN-RECEIVED/TIME-WAIT 等）は非公開で完全分離できていない。
  - 結論: TIME-WAIT 中の即時同一4-tuple 再利用は NOT ESTABLISHED（標準的/
    保証外）。clean CLOSED + 3s で VERIFIED、failed SYN 後は ~12s で
    VERIFIED。要件は緩和せず、mandatory/desirable の分類案を評価docへ。
- **P3 scaling 100/500/1000**: `resource_scaling` を追加（各 batch 後に
  20 回の reconnect mini-phase、frames clear 前後、post-drop 記録）。
  100: 120 added/24.52s、500: 520 added/cumulative 640/106.27s、
  1000: 1020 added/cumulative 1660/208.46s、total 1660、最終 1661。
  FD 4（base/peak 4）、OS tasks 3（base 2）、RSS 5692→9192KB（clear後
  8832、post-drop 8832; アロケータ/ランタイム高水位でリーク証明にしない）、
  frames 1078/4680/9180 → clear 0、parse 0。internal netstack sockets と
  Tokio tasks は非公開で NOT_EXPOSED。full test 339.46s。FD 上限は
  base+total+128 の gross assert、RSS は記録。
- **実行/品質**: `--skip reconnect_matrix_verified` の serial は
  lib 7 + lifecycle 15 + passive 3 green、548.31s（scaling 339.46s と
  timing 71.59s を含む）。matrix 単体は 15/16 green + 1 意図的赤、19.01s。
  parallel（matrix/scaling 除外）は lib 7 + lifecycle 14 + passive 3 green、
  86.80s。fmt/clippy `-D warnings` clean。0.2.5 維持、上流無改変、
  unsafe 追加なし、fork/更新/独自スタックなし。製品コード/依存/ビルド未変更。
- **統合評価**: `docs/U3_CANDIDATE4_ASSESSMENT_20261218.md` に
  成立/未成立、実測、ハーネス/依存制約、性能/資源、残存リスク、upstream
  更新の必要性、fork-free 範囲、候補3/4 再比較、製品採用条件、
  GO/CONDITIONAL GO/BLOCKED を記載。CONDITIONAL GO（研究プロトタイプ）、
  製品採用は条件付き、同一4-tuple TIME-WAIT 即時再利用や 10s 未満の
  shutdown 完了が必須なら BLOCKED 条件。実WSTP/TUN/ABC/製品統合は
  NOT RUN/未主張。
