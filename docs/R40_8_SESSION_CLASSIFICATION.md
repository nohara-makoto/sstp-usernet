# R40.8 Session Classification

## Case A (PAUSE=0, 50 trials)

### session_result

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 35 |
| WS_OK_PEER_NO_ACK | 6 |
| GC_UNRESOLVED | 4 |
| CLOSE_INCOMPLETE_OR_ERROR | 5 |
| DATA_AT_RISK | 0 |
| CLOSE_TIMEOUT | 0 |
| TRANSFER_OR_HARNESS_FAILED | 0 |
| UNMEASURED | 0 |

### session_by_gc

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK/OK/BOTH/NO_DATA_OBSERVED | 35 |
| WS_OK_PEER_NO_ACK/TransportCancelled/BOTH/NO_DATA_OBSERVED | 2 |
| WS_OK_PEER_NO_ACK/WriterTerminated/BOTH/NO_DATA_OBSERVED | 4 |
| GC_UNRESOLVED/Closed/BOTH/NO_DATA_OBSERVED | 4 |
| CLOSE_INCOMPLETE_OR_ERROR/TransportCancelled/BOTH/NO_DATA_OBSERVED | 3 |
| CLOSE_INCOMPLETE_OR_ERROR/WriterTerminated/BOTH/NO_DATA_OBSERVED | 2 |

### 正常終了2分類合計

GC_AND_WS_OK (35) + WS_OK_PEER_NO_ACK (6) = 41/50 (82%)

### Case C (PAUSE=20, 12 trials)

### session_result

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 5 |
| WS_OK_PEER_NO_ACK | 3 |
| GC_UNRESOLVED | 2 |
| CLOSE_INCOMPLETE_OR_ERROR | 2 |
| DATA_AT_RISK | 0 |
| CLOSE_TIMEOUT | 0 |
| TRANSFER_OR_HARNESS_FAILED | 0 |
| UNMEASURED | 0 |

### 正常終了2分類合計

GC_AND_WS_OK (5) + WS_OK_PEER_NO_ACK (3) = 8/12 (66.7%)

### GC_AND_WS_OK条件

- 既存GC成功
- 双方Close受信
- Client/Server終了処理成功
- 通常データ残留未観測

### WS_OK_PEER_NO_ACK条件

- Peer Close先行でGC ACKが成立しなかったが、双方Close受信、通常データ残留未観測、Writerエラーなし等

### DATA_AT_RISK

0件 (全試験でNO_DATA_OBSERVED)。

### UNMEASURED

0件 (全試験でFIFO証跡あり)。
