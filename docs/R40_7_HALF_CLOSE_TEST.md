# R40.7 Half-Close Test

## 試験内容

wstp/src/engine_client.rs の r407_ws_half_close テスト (#[ignore])

1. loopbackにWebSocketサーバーを起動
2. 実際のEngine.IO Clientを接続
3. Clientからrequestを送信
4. ClientのAsyncWrite::shutdown()を実行
5. shutdown完了後の追加writeが失敗することを確認
6. shutdown完了後に初めて逆方向送信を許可
7. Serverから4096 bytes ×64フレームを送信
8. Clientが262144 bytesを完全受信
9. 全受信バイトの内容と順序を照合
10. PipeStreamをDrop
11. ServerがWebSocket Closeを受信
12. Serverが応答flush
13. ハングせず終了

## 結果

10回実行、全PASS (rc=0)

| Trial | 終了コード | 受信バイト数 | 一致 | Peer Close | 実行時間 |
|-------|-----------|-------------|------|-----------|---------|
| 1 | 0 | 262144 | true | true | 60.6s |
| 2 | 0 | 262144 | true | true | 1.5s |
| 3 | 0 | 262144 | true | true | 0.2s |
| 4 | 0 | 262144 | true | true | 0.2s |
| 5 | 0 | 262144 | true | true | 0.2s |
| 6 | 0 | 262144 | true | true | 0.2s |
| 7 | 0 | 262144 | true | true | 0.3s |
| 8 | 0 | 262144 | true | true | 0.2s |
| 9 | 0 | 262144 | true | true | 0.2s |
| 10 | 0 | 262144 | true | true | 0.2s |

## 集計

- Half-close success: 10/10
- Reverse transfer bytes: 262144 (all trials)
- Reverse SHA/content match: true (all trials)
- Write after shutdown rejected: verified
- Peer Close received: true (all trials)
- Half-close timeout: none

## イベントトレース (Trial 1)

CC DISCONNECT
CC WS_CLOSE_CALL
CC WS_SEND_START
CC WS_SEND_OK
CC WS_WAIT_START
CC WS_CLOSE_RX code=NONE
CC WS_WAIT_RX
CC WS_SINK_OK
CC CLIENT_LAST_DROP
CC WS_LAST_DROP
R407_HALF_CLOSE reverse_bytes=262144 match=true peer_close=true

## 制限

この試験はWebSocketおよびEngine.IO Client経由のhalf-close検証である。
Yamux、SOCKS5、TLSを含む全経路のhalf-close保証を意味するものではない。
