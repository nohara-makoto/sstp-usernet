# Phase 6A — SSTP Keepalive (Hello Timer) 仕様照合と診断

- 作成: 2026-12-06
- 対象: MS-SSTP §3.1.2.3 Hello Timer / §2.2.15 Echo Request・Response
- 状態: 仕様照合 完了 / 自動再現試験 追加 / musl ビルド・実機 Windows は環境 BLOCKED

> 本ドキュメントは Phase 6A（keepalive 仕様照合・診断ログ・自動試験）の記録。
> Phase 6B（ゲートウェイ中継）とは独立。

## 1. 参照仕様（一次資料）

- Hello Timer: <https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-sstp/7a0048d7-d331-48b9-b7f8-662b0166ace5>
- Echo Request/Response: <https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-sstp/7c572ceb-5719-46d0-a5dd-f68a44a90292>

仕様の要点:

1. クライアント／サーバーの双方が、SSTP 接続確立後（Call Connect Request/Ack と Call Connected の交換後）に Hello タイマーを開始する。
2. タイマーは SSTP パケット（制御パケット・データパケットの双方）を受信するたびに再始動する。
3. Hello タイマー満了時、peer は Echo Request を送る。far end は Echo Response を返す。
4. far end が「次のタイマー間隔」以内に Echo Response（または任意の SSTP パケット）を返さなければ、Call Abort を送らずに接続を abort する。
5. Hello タイマーは 60 秒を SHOULD とする。

## 2. 現行実装との照合結果

対象: `src/serve.rs::run_session`（確立後の select ループ）、`src/config.rs::Limits`。

| 仕様 | 実装 | 判定 |
| --- | --- | --- |
| 接続確立後に Hello タイマー開始 | `next_hello` は `run_session` 冒頭で生成。`run_session` はハンドシェイク（`connection()`）成功後のみ呼ばれる。 | 適合 |
| 任意の SSTP パケット受信で再始動 | 受信フレーム（`Frame::Data`/`Frame::Control` を問わず）で `awaiting_echo=false; next_hello=now+hello_interval`。 | 適合 |
| 満了時に Echo Request 送信 | `sleep_until(next_hello)` 発火で `EchoRequest` を `try_send`。 | 適合 |
| Echo Request 受信で Echo Response | `MessageType::EchoRequest` で `EchoResponse`（属性なし）を返す。 | 適合 |
| 応答/任意パケットが「次の間隔」以内に無ければ Call Abort 無しで abort | `awaiting_echo` 中に `sleep_until` 再発火で `break Err("sstp echo timeout")`。teardown は Call Abort をキューしない。 | 適合（下記の既定値差異を除く） |
| 60 秒 SHOULD | `sstp_hello_interval_sec` 既定 60。 | 適合 |
| 接続確立前のタイマーが確立後も残る | ハンドシェイクの `timeout_at(deadline, connection())` は `connection()` 成功で drop され、`run_session` は期限なし。残存タイマーなし。 | 適合 |

### 2.1 唯一の差異（修正済み）: Echo 応答待ちの既定値

- 旧実装: `sstp_echo_timeout_sec` 既定 **30 秒**（Hello 60 秒に対し「次の間隔」の半分）。
- 仕様: far end は「次のタイマー間隔」（= Hello 間隔、SHOULD 60 秒）以内に応答する必要がある。
- 修正: 既定を **60 秒** に変更（`sstp_hello_interval_sec` と一致）。`src/config.rs` の serde 既定・`Default for Limits` を更新。設定で短縮も可能。
- 効果: Echo Request 送信後は最大 60 秒待機するため、応答が遅いクライアントを仕様より早く切断するリスクを排除。Windows 実機の切断原因が keepalive  whether かは別途実測で判断する（本変更は仕様適合化であり、原因断定ではない）。

### 2.2 「Echo Response 未受信でもデータ継続受信中に誤切断しない」確認

- データパケット（`Frame::Data`）受信時も `awaiting_echo=false; next_hello=now+hello_interval` を実行するため、Echo Response が無くても PPP/IP データが継続する限りタイムアウト切断しない。自動試験 `data_while_awaiting_echo_prevents_timeout` と `normal_ppp_data_resets_hello_timer` で実証。

## 3. 追加した診断ログ（`src/serve.rs`、既定レベル warn → `RUST_LOG=info` で可視）

秘密・鍵・NTハッシュ・ペイロードは出力しない。最終受信時刻・受信カウンタでアイドル切断を診断可能にする。

- `connection accepted`（peer）
- `connection ended before established` / `handshake deadline exceeded`（理由）
- `ppp lcp opened`
- `ppp authentication complete (ms-chapv2)`（user）
- `crypto binding verified`
- `ipcp opened, virtual ip assigned`（session_id, user, ip）
- `sstp session established`（session_id, user, ip）
- keepalive: `sstp keepalive: sending echo request` / `echo timeout, closing`（last_rx_age_ms）
- `received sstp echo request` / `sent sstp echo response` / `received sstp echo response`
- `received lcp terminate request` / `sent lcp terminate ack`
- `received sstp call disconnect` / `sent sstp call disconnect ack` / `received sstp call abort`
- `invalid/unexpected sstp control message, sending call abort`（msg_type）
- `sstp read ended (eof/io error)`（rx_frames, error）
- `ppp writer ended` / `nat base task ended unexpectedly` / `router/nat ppp channel closed`
- `sstp session ended`（session_id, user, ip, duration_ms, rx_frames, last_rx_age_ms, reason）

## 4. 自動再現試験（`tests/keepalive.rs`、短縮タイマーで実時間短縮）

| 試験 | 内容 |
| --- | --- |
| `idle_sends_echo_request_and_answered_keeps_alive` | アイドルで Echo Request、応答で維持 |
| `unanswered_echo_closes_after_timeout` | 無応答でタイムアウト切断 |
| `normal_ppp_data_resets_hello_timer` | 通常 PPP データ受信でタイマー更新（誤切断なし） |
| `data_while_awaiting_echo_prevents_timeout` | Echo 待機中のデータ受信で更新（2 通目の Echo で証明） |
| `client_echo_request_is_answered` | クライアント発 Echo Request に応答 |
| `simultaneous_bidirectional_echo_stays_alive` | 双方向同時 Echo で維持 |
| `established_session_not_bounded_by_handshake_deadline` | 確立後セッションはハンドシェイク期限に拘束されない |
| `reclaim_and_reconnect_after_keepalive_timeout` | タイムアウト切断後の IP 回収・再接続 |
| `split_and_coalesced_sstp_frames_are_parsed` | TCP 分割・結合受信の SSTP フレーム解析 |

## 5. 未検証・BLOCKED

- Windows 実機で発生している切断原因と一致するかは **別途実測で判断**（本試験の PASS は原因の証明ではない）。
- musl release ビルド・全回帰・SHA-256 は低メモリ VPS の OOM と並行セッションのビルド競合により、安定実行が BLOCKED/PENDING（隔離環境・CI 復旧後に同一コミットで実施）。