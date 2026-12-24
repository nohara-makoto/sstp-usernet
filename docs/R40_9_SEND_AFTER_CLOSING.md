# R40.9 SendAfterClosing Analysis

## SendAfterClosing 発生状況

PAUSE=0 (50 trials): 7件 (WriterTerminated 2 + TransportCancelled 5)
PAUSE=20 (12 trials): 1件 (TransportCancelled 1)

## failure_batch (PAUSE=0)

| 分類 | 件数 |
|------|------|
| CLOSE_ONLY | 7 |
| DATA_PRESENT | 0 |
| UNKNOWN | 0 |

## failure_phase (PAUSE=0)

| phase | 件数 |
|-------|------|
| flush | 7 |
| feed | 0 |

## GC_X3_FAILURE events

全7件で `phase=flush, packet=close, total=1, data=0, only_close=true`。

GC_BATCH_FLUSH_STARTにも同様の情報を付加。

## SendAfterClosing判定

- CLOSE_ONLY: 7件 (Closeのみのバッチ、通常データなし)
- DATA_PRESENT: 0件
- UNKNOWN: 0件

## GC_ACK_RECEIVEDとの関係

SendAfterClosing 7件のうち、GC_ACK_RECEIVED 0件 (Peer Close先行のためACK未受信)。

## Peer Closeとの先後関係

全7件で GC_WRITER_CLOSE_RECEIVED → GC_BATCH_FLUSH_START → SendAfterClosing (flush phase) の順序。

Peer Close受信後にWriterがCloseパケット送信をflushしようとして発生。

## R40.8との比較

R40.8: SendAfterClosing 5件 (PAUSE=0), 2件 (PAUSE=20)
R40.9: SendAfterClosing 7件 (PAUSE=0), 1件 (PAUSE=20)

PAUSE=0で5→7に増加 (CloseOutcome API追加による計測精度向上の可能性)。

## 結論

SendAfterClosingはCloseのみのバッチ (only_close=true, total=1, data=0) で発生。
通常データを含むケースは0件。
flush段階で発生 (feed段階では0件)。
Peer Close先行時にWriterがCloseパケット送信を試みて発生。
>