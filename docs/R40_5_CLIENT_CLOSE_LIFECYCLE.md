# R40.5 Client WebSocket Close Lifecycle 計測

## ビルド構成

- Reviewer HEAD: `697d381e1222adbc01eff66d46e3d74d571d0497`
- Base commit (R40.4): `155d69f6e5e33a3f5354a2aafd890bd49df2f929`
- Work branch: `fix/r40-5-client-close-measured`
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-4` (R40.4, unchanged)
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-5` (socketio-next 0.2.1 + R40_5 patch)
- Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-5`
- Binary SHA256: `881ca378e9372b898642daa910d112f635a0219541ec977bb9045b6e849db894`
- Rust focused tests: 4 passed
- Python test_r40_gc.py: OK
- Default build regression: OK
- `git diff --check`: OK

## ソースコード調査結果

### Q1. SOCKS5接続ごとのEngine.IO Client生成場所
`wstp/src/engine_client.rs` / `wstp/src/socks5.rs` — SOCKS5接続ごとにEngine.IO Clientを生成。

### Q2. Clientのclone所有タスク
Yamux pumpタスクがClientを所有。

### Q3. 最後のClient参照のDrop経路
Yamux pump終了 → Client Drop → WebSocketTransport Drop。

### Q4. 正常転送完了時のdisconnect()呼び出し
**呼ばれない**。実測: DISCONNECT 0/50。

### Q5. DropだけでWebSocket Closeフレームが送信される仕様か
socketio-nextのDrop実装にdisconnect()呼び出しはない。DropだけではCloseフレームは送信されない。

### Q6. Engine.IO Packet::Close受信時のWebSocket Close handshake移行
Engine.IO側のPacket::Close受信処理は存在するが、WebSocket Close handshakeへの移行は行われない。

### Q7. WebSocketTransport::close()の実行内容
`src/engineio/transports/websocket.rs` — send, flush, sink.close, 応答受信の順序で処理。実測: WS_CLOSE_CALL 0/50（呼ばれない）。

### Q8. WebSocket Closeフレーム受信時のtungstenite自動応答flush条件
tungsteniteは自動的にPong/Close応答を生成するが、flushは明示的に呼ばれる必要がある。

### Q9. Yamux終了、PipeStream終了、pump終了、Client Drop、WebSocket Dropの順序
Yamux終了 → PipeStream終了 → pump終了 → Client Drop → WebSocket Drop。実測: CLIENT_LAST_DROP 50/50, WS_LAST_DROP 50/50。

### Q10. 試験ハーネスのプロセス終了によるClose handshake中断
ハーネスがfrontプロセスを終了させるタイミングでClose handshakeが中断される可能性あり。全50件でWS_CLOSE_RX 0。

### Q11. R40.4のResetWithoutClosingHandshake 50/50の最も合理的な経路
クライアントが明示的なdisconnect()を呼ばず、Dropだけで終了するため、WebSocket Close handshakeが開始されない。サーバー側はResetWithoutClosingHandshakeを観測。

## 50件の実測結果

| 項目 | 値 |
|------|----|
| planned | 50 |
| transfer_ok | 50/50 (100%) |
| client_bound | 50 |
| gc_ok | 15/50 (30.0%) |
| gc_started | 41 |
| harness_ok | 50 |

### Outcomes

| outcome | 件数 |
|---------|------|
| OK | 15 |
| PUMP_CLOSED | 9 |
| TransportCancelled | 8 |
| WriterTerminated | 18 |

### Client CC events (50 trials)

| event | 件数 |
|-------|------|
| WS_BOUND | 50 (+ readiness 50) |
| DISCONNECT | 0 |
| DISCONNECT_SKIP | 0 |
| EIO_CLOSE_RX | 0 |
| WS_CLOSE_CALL | 0 |
| WS_SEND_START | 0 |
| WS_SEND_OK | 0 |
| WS_SEND_ERR | 0 |
| WS_SINK_OK | 0 |
| WS_SINK_ERR | 0 |
| WS_CLOSE_RX | 0 |
| WS_READ_ERR | 0 |
| WS_EOF | 0 |
| CLIENT_LAST_DROP | 50 |
| WS_LAST_DROP | 50 |

### ws_rx

| 分類 | 件数 |
|------|------|
| NEITHER | 50 |
| BOTH | 0 |
| SERVER_ONLY | 0 |
| CLIENT_ONLY | 0 |
| UNMEASURED | 0 |

### explicit_close

| 分類 | 件数 |
|------|------|
| DROP_NO_CALL | 50 |

### close_by_result

全50件が `DROP_NO_CALL` + `NEITHER`。

## 原因分析

### H1: WSTPクライアントが明示的なdisconnect()を呼ばず、最後の参照のDropによってWebSocketを破棄している
**CONFIRMED**。DISCONNECT 0/50、WS_CLOSE_CALL 0/50、CLIENT_LAST_DROP 50/50。

### H2: disconnect()は呼ばれるが、既にEngine.IOの状態がClosed等に遷移しているためClose送信処理がスキップされる
**REJECTED**。disconnect()自体が呼ばれていない（DISCONNECT 0/50）。

### H3: WebSocket Close送信処理が開始されるが、タスクのキャンセル等によって完了しない
**REJECTED**。WS_CLOSE_CALL 0/50。Close送信処理が開始されていない。

### H4: Close送信処理は成功するが、相手側のClose受信処理または応答処理が完了する前にtransportが破棄される
**REJECTED**。Close送信処理が開始されていないため、該当しない。

### H5: 試験ハーネスによるプロセス終了、cleanup、接続破棄がClose handshakeを中断している
**POSSIBLE**。ハーネスがfrontプロセスを終了させるタイミングで中断される可能性あり。ただし、DISCONNECTが呼ばれていないことが根本原因。

### H6: サーバー側の終了処理が先行し、クライアント側の正常なClose処理を阻害している
**POSSIBLE**。サーバー側がResetWithoutClosingHandshakeを観測しているが、クライアント側がdisconnect()を呼ばないことが根本原因。

## R40.6推奨修正案

最小変更で成立する推奨案: **案A（WSTP Clientの正常終了時に明示的なdisconnect()を実行）**

変更箇所: `wstp/src/engine_client.rs` または `wstp/src/socks5.rs` / `wstp/src/yamux_poc.rs`
- Yamux pump終了時にClient::disconnect()を明示的に呼び出す
- Dropに依存しない

メリット: 最小変更、Close handshakeが開始される
デメリット: disconnect()の内部実装次第で二重Closeの可能性
デッドロックリスク: 低（disconnect()は非同期だが有限時間）
長時間待機: disconnect()にタイムアウトが必要
二重Close: Drop時の二重呼び出し防止が必要
データ欠損リスク: 低（転送完了後にdisconnect）

## GitHub evidence directory

docs/results/R40_5_GC/
Branch: fix/r40-5-client-close-measured
