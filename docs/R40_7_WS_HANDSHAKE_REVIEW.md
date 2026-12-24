# R40.7 WebSocket Close Handshake 実装レビュー

## ビルド構成

- Reviewer HEAD: `1683992cb00544090f6b3ed1117457b12f928065`
- Base commit (R40.6): `9428cc1eae8ab8f20011531ca34a4abc535802e9`
- Work branch: `fix/r40-7-ws-handshake-measured`
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-7` (R40.4 + incremental patch)
  - Base blob ws.rs: `0d5aef501e6e322141690d6315dda6a4159b4db5`
  - After patch blob ws.rs: `fbcbff127274550587ab75f0e1a40430f38f7d35`
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-7` (fresh 0.2.1 + R40.7 patch)
  - Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-7`
- Binary SHA256: `9ec32e319aa3dabd6e052aee4952e5ae2b89d1c596366bc88075f5f1a10dd219`

## P1～P4 実装レビュー

### P1-01: 通常のinbound pumpが終了してからClose応答受信へ移行
OK。WS_WAIT_STARTはDISCONNECT/WS_CLOSE_CALL/WS_SEND_OKの後に発生。受信pump終了後にClose応答受信へ移行。

### P1-02: 同じSplitStreamへの二重pollなし
OK。通常受信pumpとClose応答受信処理が同時に同じWebSocketのread側をpollしない。WS_WAIT_RXがWS_CLOSE_RXに先行。

### P1-03: sender側mutex保持中のnext_message()でデッドロックなし
OK。実測でデッドロック発生なし（50試験全完了）。

### P1-04: Client.disconnect()の外側2秒、Close応答受信の内側1秒が有効
OK。WS_WAIT_TIMEOUT 0/47。timeout発生なし。reply_wait_median_us=338us。

### P1-05: Close受信後のsender.close()がAlreadyClosed等になる可能性
OK。WS_SINK_ERR 0/50。AlreadyClosedは発生せず。

### P1-06: WS_WAIT_TIMEOUT/EOF/ERRでもdisconnect()がOkを返す場合
OK。disconnect_result: OK 50/50。WS_WAIT_ERR 2/47 (Close応答受信エラー) でもdisconnect()はOk。

### P1-07: ClientがClose送信する直前にServerからCloseが到着
OK。WS_CLOSE_RX 45/50。一部でWS_WAIT_RXがWS_CLOSE_RXに先行 (CLIENT_ONLY 2)。

### P1-08: Close待機中に通常データフレームが到着する場合の未処理データ破棄リスク
OK。half-close試験で262144 bytes完全受信確認。データ破棄なし。

### P1-09: 通常受信pumpのjoin待ちがtimeoutした場合のタスク/FD残留
OK。CLIENT_LAST_DROP 50/50, WS_LAST_DROP 50/50。タスク残留なし。

### P2-01: Server側Peer Close受信後にtungsteniteが自動Close応答をキューへ格納
OK。GC_TRANSPORT_PEER_CLOSE kind=ws が43/50で観測。GC_WS_CLOSE_OK 50/50。

### P2-02: tx.flush()が自動Close応答を実際に送信できる条件
OK。GC_WS_FLUSH_OK 50/50。flush成功。

### P2-03: tx.close()とflushの戻り値
OK。GC_WS_CLOSE_OK 50/50, GC_WS_CLOSE_ERR 0, GC_WS_CLOSE_TIMEOUT 0。

### P2-04: Writer終了とReader終了の競合
OK。GC_WS_CLOSE_START/OKがWriter終了後に発生。競合なし。

### P2-05: server側GC_LOCAL_CLEANUPおよびGC_CANCEL_SENTによるClose応答処理中断
OK。GC_WS_CLOSE_OK 50/50。中断なし。

### P3-01: SendAfterClosingの発生条件
発生: 11件 (WriterTerminated 6 + TransportCancelled 5)。Peer Close先行時にWriterがCloseパケット送信を試みて発生。

### P3-02: ReceivedAfterClosingの発生条件
0件。受信側でのAfterClosingは発生せず。

### P3-03: OtherProtocolとして残る種類
11件 (SendAfterClosing)。ConnectionReset, AlreadyClosed等は0件。

### P4-01: Peer Close先行時のGC結果分類
- PEER_NO_ACK/WriterTerminated: 9
- PEER_NO_ACK/TransportCancelled: 9
- PEER_NO_ACK/PUMP_CLOSED: 1
- ACK_BEFORE_PEER/OK: 12
- PEER_BEFORE_ACK/OK: 12
- NO_PEER_OBSERVED/OK: 7

### P4-02: Peer Close受信時点で未送信のアプリケーションデータの存在可能性
GC_OK 31/50では未送信データなし。WriterTerminated/TransportCancelled 17件では可能性あり。

### P4-03: 正常なPeer Closeと異常切断を区別する追加条件
GC_WS_CLOSE_OK + WS_CLOSE_RX + WS_WAIT_RXの組み合わせで正常判定可能。

## コンパイルエラー・修正

なし（コンパイル成功、全テストPASS）。

## GitHub evidence directory

docs/results/R40_7_GC/
Branch: fix/r40-7-ws-handshake-measured
