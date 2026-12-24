# R40.8 FIFO Drain Analysis

## Case A (PAUSE=0, 50 trials)

### FIFO state

| fifo_state | 件数 |
|------------|------|
| NO_DATA_OBSERVED | 50 |
| QUEUED_DATA | 0 |
| FLUSH_UNCONFIRMED | 0 |
| UNKNOWN | 0 |

### GC_FIFO_END fields

全50件で `queued=0, pending=0, markers=0, uncertain=0, peer=false`。

### Case C (PAUSE=20, 12 trials)

| fifo_state | 件数 |
|------------|------|
| NO_DATA_OBSERVED | 12 |
| QUEUED_DATA | 0 |
| FLUSH_UNCONFIRMED | 0 |
| UNKNOWN | 0 |

### SendAfterClosing

- PAUSE=0: 5件 (WriterTerminated 2 + TransportCancelled 3)
- PAUSE=20: 2件 (TransportCancelled 2)

### WS_LATE_DATA

- PAUSE=0: 0
- PAUSE=20: 0

### GC_TAIL

- PAUSE=0: tail_started 3, tail_timeout 0, tail_kind {} (no data)
- PAUSE=20: tail_started 0, tail_timeout 0

### 結論

全試験でFIFO残留データなし (NO_DATA_OBSERVED 62/62)。
通常データの未送信は観測されず。
SendAfterClosingはPeer Close先行時にWriterがCloseパケット送信を試みて発生 (11→5 in PAUSE=0, 2 in PAUSE=20)。
flush未確認データ (pending>0) は0件。
GC_TAIL_DATA 0件: 終了後の通常データ再投入なし。
