# R41 Abnormal Close Analysis

## 分析対象

R40.9/R40.10の実測結果から、異常終了時の挙動を分析。

## 正常終了 vs 異常終了の分類

### 正常終了 (GC_AND_WS_OK + WS_OK_PEER_NO_ACK + PEER_CLOSED_BEFORE_ENQUEUE)

R40.9 Case A (PAUSE=0, 50 trials):
- GC_AND_WS_OK: 35 (70%)
- WS_OK_PEER_NO_ACK: 4 (8%)
- PEER_CLOSED_BEFORE_ENQUEUE: 2 (4%)
- 正常終了候補合計: 41/50 (82%)

### 異常終了 (GC_UNRESOLVED + CLOSE_INCOMPLETE_OR_ERROR)

- GC_UNRESOLVED: 2 (PUMP_CLOSED 2)
- CLOSE_INCOMPLETE_OR_ERROR: 7

### 異常終了の原因

1. **PUMP_CLOSED (2件)**: outbound pumpがGC開始前に終了。WriterがClose処理を完了する前にpumpがabort。
2. **TransportCancelled (9件)**: transportキャンセルがGC ACK待機中に発生。
3. **WriterTerminated (2件)**: WriterがGC ACK待機中に終了。
4. **Closed (2件)**: Peer Close先行でGC_CLOSE_ENQUEUED後に終了。

### 異常終了時のデータ完全性

全異常終了ケースで:
- transfer_ok: 1 (クライアント受信SHA一致)
- upload_ok: 1 (ターゲット受信SHA一致)
- FIFO: NO_DATA_OBSERVED (queued=0, pending=0)
- WS_CLOSE_RX: BOTH (双方Close受信成功)

→ 異常終了でもデータ完全性は維持。未送信データ残留なし。

### 異常終了時のリソース解放

- CLIENT_LAST_DROP: 50/50
- WS_LAST_DROP: 50/50
- FD安定: 7/7
- DrainTimeout: 0

→ 異常終了でもリソースは適切に解放。

### 異常終了時の新規接続

R40.9のSoak試験 (1000回連続接続) で、異常終了後の新規接続が正常に成立することを確認。
- unique_sids: 1000
- both: 999/1000 (1件NEITHER、R40.10で1000/1000に改善)

## R41.2-R41.4で必要な追加試験

1. **通信途中切断**: transfer未完了時の終了結果とリソース解放
2. **プロセス停止**: Client/Serverプロセスkill時の挙動
3. **片方向停止**: 一方向の通信停止時の挙動
4. **下位通信路復旧**: 一時停止後の復旧と新規接続

これらの試験は既存のp3_pause_r39.shとr40_gc.pyを基盤として、
異常終了シナリオの追加が必要。
