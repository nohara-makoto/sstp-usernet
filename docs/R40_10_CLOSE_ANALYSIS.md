# R40.10 Close Analysis

## GC_UNRESOLVED 2件 (A25, A32)

| 試験 | gc | api_outcome | peer_gc | verified_result | close_by_result |
|------|-----|-------------|---------|-----------------|-----------------|
| A25 | PUMP_CLOSED | (none) | PEER_NO_ACK/PUMP_CLOSED | GC_UNRESOLVED | PUMP_CLOSED/NONE/WS_SEND_OK/BOTH |
| A32 | PUMP_CLOSED | (none) | PEER_NO_ACK/PUMP_CLOSED | GC_UNRESOLVED | PUMP_CLOSED/NONE/WS_SEND_OK/BOTH |

両件とも:
- GC_FIFO_END queued=0, pending=0, markers=0, uncertain=0, peer=true
- WS_CLOSE_RX=BOTH (双方Close受信成功)
- transfer_ok=1, upload_ok=1
- Client側DISCONNECT, WS_CLOSE_CALL, WS_SEND_OK, WS_SINK_OK全て観測
- Server側GC_WS_FLUSH_OK, GC_WS_CLOSE_OK観測
- GC_START, GC_CLOSE_ENQUEUED, GC_WRITER_CLOSE_RECEIVED, GC_BATCH_FLUSH_START観測
- GC_ACK_RECEIVED未観測 (PUMP_CLOSEDのためACK待機前にpump終了)

原因: outbound pumpがGC開始前に終了 (PUMP_CLOSED)。WriterがClose処理を完了する前にpumpがabortされた。
FIFO残留なし (NO_DATA_OBSERVED)。
WebSocket双方Close受信は成功 (BOTH)。

## PEER_CLOSED_BEFORE_ENQUEUE 2件 (A07, A36)

| 試験 | gc | api_outcome | peer_gc | verified_result |
|------|-----|-------------|---------|-----------------|
| A07 | Closed | PeerObserved(Closed) | PEER_NO_ACK/Closed | PEER_CLOSED_BEFORE_ENQUEUE |
| A36 | Closed | PeerObserved(Closed) | PEER_NO_ACK/Closed | PEER_CLOSED_BEFORE_ENQUEUE |

両件とも:
- GC_FIFO_END queued=0, pending=0, markers=0, uncertain=0, peer=true
- GC_START, GC_CLOSE_ENQUEUED, GC_ACK_SENDER_DROP, GC_LOCAL_CLEANUP (GC_CLOSE_ENQUEUED後にPeer Close)
- GC_ACK_RECEIVED未観測 (Peer Close先行のためACK未受信)
- GC_OUTCOME value=PeerObserved(Closed)
- WS_CLOSE_RX=BOTH
- transfer_ok=1, upload_ok=1

原因: Peer CloseがGC_CLOSE_ENQUEUED後に到着。Closeパケット投入後にPeer Closeが発生し、GC_ACKが未受信のまま終了。
FIFO残留なし。双方Close受信成功。

## CLOSE_INCOMPLETE_OR_ERROR 7件

| 試験 | gc | api_outcome | peer_gc | SendAfterClosing |
|------|-----|-------------|---------|------------------|
| A02 | WriterTerminated | PeerObserved(WriterTerminated) | PEER_NO_ACK/WriterTerminated | 2 |
| A10 | TransportCancelled | PeerObserved(TransportCancelled) | PEER_NO_ACK/TransportCancelled | 5 (flush) |
| A13 | TransportCancelled | PeerObserved(TransportCancelled) | PEER_NO_ACK/TransportCancelled | 0 |
| A16 | TransportCancelled | PeerObserved(TransportCancelled) | PEER_NO_ACK/TransportCancelled | 0 |
| A19 | TransportCancelled | PeerObserved(TransportCancelled) | PEER_NO_ACK/TransportCancelled | 0 |
| A22 | WriterTerminated | PeerObserved(WriterTerminated) | PEER_NO_ACK/WriterTerminated | 2 |
| A48 | TransportCancelled | PeerObserved(TransportCancelled) | PEER_NO_ACK/TransportCancelled | 0 |

全7件:
- GC_FIFO_END queued=0, pending=0, markers=0, uncertain=0, peer=true
- GC_START, GC_CLOSE_ENQUEUED, GC_WRITER_CLOSE_RECEIVED, GC_BATCH_FLUSH_START観測
- SendAfterClosing 7件中5件 (A10,A13,A16,A19,A48) でGC_X3_FAILURE phase=flush, packet=close, total=1, data=0, only_close=true
- GC_ACK_RECEIVED未観測 (Peer Close先行)
- WS_CLOSE_RX=BOTH (全7件)
- transfer_ok=1, upload_ok=1

原因: Peer Close先行でWriterがCloseパケットflush中にSendAfterClosingが発生。GC ACK未受信。
FIFO残留なし。双方Close受信成功。

## Case C (PAUSE=20) 10件分析

Case CのGC_UNRESOLVED 2件:
- C01: gc=Closed, api=PeerObserved(Closed), verified=PEER_CLOSED_BEFORE_ENQUEUE
- C02: gc=Closed, api=PeerObserved(Closed), verified=PEER_CLOSED_BEFORE_ENQUEUE

Case CのCLOSE_INCOMPLETE_OR_ERROR 1件:
- C05: gc=TransportCancelled, api=PeerObserved(TransportCancelled), SendAfterClosing 1件

## 正常終了判定の根拠

GC_ACK成立率100%は必須条件ではない。

正常終了と判定可能な根拠:
1. 両方向転送完全性 (transfer_ok=1, upload_ok=1, SHA一致)
2. 通常データ残留なし (FIFO NO_DATA_OBSERVED, queued=0, pending=0)
3. 正常な終了処理 (GC_WS_FLUSH_OK, GC_WS_CLOSE_OK, WS_WAIT_RX, WS_SINK_OK)
4. WebSocket双方Close受信 (BOTH)
5. 関連タスクとリソースの解放 (CLIENT_LAST_DROP, WS_LAST_DROP, FD安定)
6. 関連ソケットの終了結果 (disconnect_result=OK, duplicate_disconnect=0)

上記6条件をすべて満たす場合、GC ACK未成立でも正常終了候補 (PEER_CLOSED_BEFORE_ENQUEUE) として分類可能。

## 集計の整合性

R40.9 verified_result:
- Case A: GC_AND_WS_OK 35, WS_OK_PEER_NO_ACK 4, PEER_CLOSED_BEFORE_ENQUEUE 2, GC_UNRESOLVED 2, CLOSE_INCOMPLETE_OR_ERROR 7 = 50
- 正常終了候補3分類合計: 41/50 (82%)

R40.8 verified_result (再集計):
- Case A: GC_AND_WS_OK 35, WS_OK_PEER_NO_ACK 6, PEER_CLOSED_BEFORE_ENQUEUE 0, GC_UNRESOLVED 4, CLOSE_INCOMPLETE_OR_ERROR 5 = 50
- 正常終了候補2分類合計: 41/50 (82%)

R40.9でPEER_CLOSED_BEFORE_ENQUEUE 2件がGC_UNRESOLVED 4→2に再分類。
CLOSE_INCOMPLETE_OR_ERROR 5→7に増加 (R40.9の新分類条件による)。

Case C (PAUSE=20):
- R40.9: GC_AND_WS_OK 10, PEER_CLOSED_BEFORE_ENQUEUE 1, CLOSE_INCOMPLETE_OR_ERROR 1 = 12
- 正常終了候補2分類合計: 11/12 (91.7%)

全62件の分類合計: 52正常終了候補 + 10未解決・要分析 = 62。
