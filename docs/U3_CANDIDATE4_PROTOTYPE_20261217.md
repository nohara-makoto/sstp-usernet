# U3 candidate 4 Rust prototype（netstack-smoltcp passive accept）

- 日付: 2026-12-17
- 状態: 研究ブランチ `research/u3-candidate4`、スタンドアロン crate `research/u3-candidate4`。9テスト green（112.04s、`--test-threads=1`）、clippy `-D warnings` clean、fmt clean。
- 位置づけ: 受動着信の公開API実現性の**隔離プロトタイプ**。WSTP 統合、実 TUN/特権、製品 ACL/資源上限、ABC 実測ではない（NON-CLAIM）。

## 1. P3 4区分の確定（U3 受動着信）

| 区分 | 該当 | 対応/記録 |
|---|---|---|
| 外部ライブラリにAPI無し | `TcpListener` の受動 accept は公開（`Stream<Item=(TcpStream, local, remote)`）。`TcpStream` に**inherentな close/shutdown メソッドは無い**が、tokio の `AsyncWriteExt::shutdown`（`AsyncWrite::poll_shutdown`）は存在する。0.2.5 の実装は状態依存で、A〜G の実測は §3/§4b-2 を参照。 | 受動 accept は可。shutdown の完了/FIN は状態依存で、Drop-only は閉じない。明示 close/teardown の保証は別課題（§4）。 |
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
- テスト `tests/lifecycle.rs`（A〜G + 2 controls + 再接続、9テスト、112.04s、debug、`--test-threads=1`）:
  - A `a_drop_only`: Drop のみ。サーバー側 FIN/RST なし、ピアは ESTABLISHED のまま（`FIN-WAIT-2` ではなく A では ESTABLISHED 記録）。新規ポート follow-up は成功。
  - B `b_shutdown`: `AsyncWriteExt::shutdown` のみ（10s を有限 timeout）。10001ms で timeout、`None`。サーバー FIN/RST 0、ピアは ESTABLISHED 継続（データ2フレームは送受信済み）。新規ポート follow-up 成功。
  - C `c_shutdown_then_drop`: shutdown（10s timeout、未完了）→ 即 Drop。B と同じく `None`/FIN 0/ピア ESTABLISHED。follow-up 成功。
  - D `d_peer_normal_end`: ピアが Echo/close 先行、サーバーは echo 後 Drop のみ。ピアは FIN-WAIT-1/2 へ（`FIN-WAIT-2` 観測）、サーバー FIN 0。follow-up 成功。
  - E `e_both_normal_end`: ピア Echo/close → サーバー echo 完了後に shutdown（~1ms で `Some(Ok(()))`）→ Drop。ピアは TIME-WAIT/CLOSED。follow-up 成功。フレームログの `server_fin=0` はピアの TIME-WAIT と不整合で、ログ/解析のギャップとして扱い、ピア状態と shutdown 戻り値を主証拠にする。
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
  - E ピア close→サーバー shutdown→Drop: shutdown ~1ms で `Some(Ok(()))`, ピア TIME-WAIT/CLOSED。follow-up 成功。フレームログの `server_fin=0` はピア TIME-WAIT と不整合（ログ/解析ギャップ；ピア状態と shutdown 戻り値を主証拠）。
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
- 次アクション: (1) 0.2.5 の shutdown は trait 経由で存在するが完了/FIN が状態依存（E のみ即時、B/C/F/G は 10s timeout）であるため、製品で server-side の即時キャンセル/確実な FIN が必要なら、明示 teardown 設計か依存更新/ラッパを別レビューで判断する（fork/改変は原則禁止、0.2.5 維持は実測後）。(2) WSTPフロー/世代/ACL/資源上限の隔離モック拡張。(3) 可能なら実対向/ABC（設備があれば）。(4) 正式採用は別レビュー。代替は候補3→2。

## 5. 参考

- 研究: `docs/U3_PASSIVE_ACCEPT_FEASIBILITY_20261217.md`, `docs/U3_WSTP_CLIENT_CORE_API_20261217.md`（既存のモック5/5・API調査）。
- 製品側: U3 受動着信/明示closeは BLOCKED/NOT RUN のまま。P0/P1のACL/CIとは独立。