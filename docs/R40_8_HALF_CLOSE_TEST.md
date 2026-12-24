# R40.8 Half-Close Test

## 試験内容

scripts/r408_half_close.py による自動実行

H01～H10: 通常のhalf-close試験10回
EIO_FIRST: Engine.IO Close先行試験1回

合計11回。

### 通常half-close試験内容

1. loopbackにWebSocketサーバー起動
2. 実際のEngine.IO Clientを接続
3. Clientからrequestを送信
4. ClientのAsyncWrite::shutdown()を実行
5. shutdown後の追加write拒否を確認
6. shutdown完了後に逆方向送信開始
7. Serverから4096 bytes ×64フレーム送信
8. Clientが262144 bytesを完全受信
9. 全バイト内容・順序を照合
10. PipeStreamをDrop
11. WebSocket Close交換
12. 独立disconnectタスクの完了を確認

### EIO_FIRST追加確認

ServerからEngine.IO Close packetを送信してから、
Client側がWebSocket Close処理へ移行することを確認。

## 結果

### H01～H10

10/10 PASS
- reverse_bytes: 262144 (all)
- content_match: true (all)
- late_write_rejected: true (all)
- peer_close: true (all)
- WS_SEND_OK, WS_WAIT_RX, WD OK: all
- timeout: none

### EIO_FIRST

1/1 PASS
- EIO_CLOSE_RX: observed
- WS_AFTER_EIO: observed
- WS_CLOSE_CALL: observed
- WS_SEND_OK: observed
- WS_CLOSE_RX: observed
- WS_WAIT_RX: observed
- WS_SINK_OK: observed
- DISCONNECT_SKIP: none
- peer_close: true
- reverse_bytes: 262144, content_match: true

## イベントトレース (EIO_FIRST)

CC WS_BOUND revision=R40.8
WD ARMED revision=R40.8
CC EIO_CLOSE_RX
CC DISCONNECT
CC WS_AFTER_EIO
CC WS_CLOSE_CALL
CC WS_SEND_START
CC WS_SEND_OK
CC WS_WAIT_START
CC WS_CLOSE_RX
CC WS_WAIT_RX
CC WS_SINK_OK
CC WD OK
CC CLIENT_LAST_DROP
CC WS_LAST_DROP

## 制限

この試験はWebSocketおよびEngine.IO Client経由の検証である。
Yamux、SOCKS5、TLSを含む全経路のhalf-close保証を意味するものではない。
