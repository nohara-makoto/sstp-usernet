# R40.9 CloseOutcome API

## CloseOutcome enum

- `LocalAck`: ローカルの最終flush・ACK完了
- `PeerObserved(CloseError)`: Peer Close観測 (Closed, WriterTerminated, TransportCancelled等)
- `Failed(CloseError)`: 失敗

## Socket::close_with_outcome()

`close_with_outcome()`を呼び出し、`GC_OUTCOME`を記録した後、`legacy()`で従来結果も維持。

## GC_OUTCOME events

- `GC_OUTCOME value=LocalAck tasks=10` (PAUSE=0 smoke)
- `GC_OUTCOME value=PeerObserved(Closed)` (2件 in PAUSE=0)
- `GC_OUTCOME value=PeerObserved(TransportCancelled)` (9件)
- `GC_OUTCOME value=PeerObserved(WriterTerminated)` (2件)

## api_outcome (PAUSE=0, 50 trials)

| api_outcome | 件数 |
|-------------|------|
| LocalAck | 35 |
| PeerObserved(Closed) | 2 |
| PeerObserved(TransportCancelled) | 9 |
| PeerObserved(WriterTerminated) | 2 |

## CloseOutcome API 互換性

- LocalAck → legacy Ok
- PeerObserved(Closed) → legacy Err(Closed)
- PeerObserved(TransportCancelled) → legacy Err(TransportCancelled)
- PeerObserved(WriterTerminated) → legacy Err(WriterTerminated)
- Failed(...) → legacy Err(...)

互換性確認済み。GC_OK (35/50) は LocalAck と一致。

## Tokio Runtime num_alive_tasks

- Smoke: tasks=10 (GC_OUTCOME時)
- WD ARMED: tasks=6, WD START: tasks=8, WD OK: tasks=7
- 1000-session soak: front tokio median 50→51, server tokio median 3→3

## P4 CloseOutcome API 評価

- 旧close_gracefully APIの互換性: 維持 (legacy()で従来結果も記録)
- 終了処理の二重実行: なし (duplicate_disconnect 0)
- 既存deadline共有: 維持
- PeerObservedはPeer Close観測事実のみを意味する: 正しい
- エラー種別を保持: 正しい
- API戻り時点と後続Peer Close発生を区別: GC_OUTCOME value=PeerObserved(Closed) 2件で確認
- タイミング競合によりFailedとなるケース: 0件 (Failed 0)

## GitHub evidence directory

docs/results/R40_9_GC/
Branch: fix/r40-9-close-outcomes-measured
