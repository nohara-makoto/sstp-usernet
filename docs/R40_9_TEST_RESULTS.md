# R40.9 Test Results

## Case A (PAUSE=0, 50 trials)

- planned: 50
- transfer_ok: 50/50 (100%)
- upload_ok: 50/50 (100%)
- client_bound: 50
- disconnect_armed: 50
- gc_ok: 35/50 (70.0%)
- gc_started: 48
- harness_ok: 50
- gc_elapsed_samples: 48
- gc_total_us: 17999 (17.999ms)
- gc_max_us: 712 (0.712ms)
- median_gc_us: 393 (0.393ms)

### Outcomes (Case A)

| outcome | 件数 |
|---------|------|
| OK | 35 |
| Closed | 2 |
| TransportCancelled | 9 |
| WriterTerminated | 2 |
| PUMP_CLOSED | 2 |

### Client CC events (Case A, 50 trials)

| event | 件数 |
|-------|------|
| WS_BOUND | 50 |
| DISCONNECT | 50 |
| DISCONNECT_SKIP | 0 |
| EIO_CLOSE_RX | 0 |
| WS_AFTER_EIO | 0 |
| WS_CLOSE_CALL | 50 |
| WS_SEND_START | 50 |
| WS_SEND_OK | 50 |
| WS_SEND_ERR | 0 |
| WS_SINK_OK | 50 |
| WS_SINK_ERR | 0 |
| WS_CLOSE_RX | 50 |
| WS_WAIT_START | 50 |
| WS_WAIT_RX | 50 |
| WS_WAIT_TIMEOUT | 0 |
| WS_WAIT_EOF | 0 |
| WS_WAIT_ERR | 0 |
| WS_READ_ERR | 0 |
| WS_EOF | 0 |
| WS_LATE_DATA | 0 |
| CLIENT_LAST_DROP | 50 |
| WS_LAST_DROP | 50 |

### WD events (Case A)

| event | 件数 |
|-------|------|
| ARMED | 50 |
| START | 50 |
| OK | 50 |
| ERR | 0 |
| TIMEOUT | 0 |
| DRAIN_FAILED | 0 |
| NO_START | 0 |
| INCOMPLETE | 0 |

### ws_rx (Case A)

| 分類 | 件数 |
|------|------|
| BOTH | 50 |

### FIFO state (Case A)

| fifo_state | 件数 |
|------------|------|
| NO_DATA_OBSERVED | 50 |

### session_result (Case A)

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 35 |
| WS_OK_PEER_NO_ACK | 4 |
| GC_UNRESOLVED | 4 |
| CLOSE_INCOMPLETE_OR_ERROR | 7 |

### verified_result (Case A)

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 35 |
| WS_OK_PEER_NO_ACK | 4 |
| PEER_CLOSED_BEFORE_ENQUEUE | 2 |
| GC_UNRESOLVED | 2 |
| CLOSE_INCOMPLETE_OR_ERROR | 7 |

### api_outcome (Case A)

| 結果 | 件数 |
|------|------|
| LocalAck | 35 |
| PeerObserved(Closed) | 2 |
| PeerObserved(TransportCancelled) | 9 |
| PeerObserved(WriterTerminated) | 2 |

### failure_batch (Case A)

| 分類 | 件数 |
|------|------|
| CLOSE_ONLY | 7 |

### failure_phase (Case A)

| phase | 件数 |
|-------|------|
| flush | 7 |

### Server-side events (Case A)

| event | 件数 |
|-------|------|
| GC_WS_FLUSH_OK | 50 |
| GC_WS_CLOSE_OK | 50 |
| GC_WS_CLOSE_TIMEOUT | 0 |
| GC_TAIL_START | 4 |
| GC_TAIL_TIMEOUT | 0 |
| GC_TAIL_DATA | 0 |
| GC_EIO_CLOSE_OMITTED | 0 |
| GC_PEER_STOP | 0 |
| GC_OUTCOME | 50 |

### writer_error_kind (Case A)

| 種別 | 件数 |
|------|------|
| SendAfterClosing | 7 |

writer_errors: 7, writer_cancelled: 7

### reply_wait (Case A)

- RX: 50, median 463.5us, max 713us, timeout 0

## Case C (PAUSE=20, 12 trials)

- planned: 12
- transfer_ok: 12/12 (100%)
- upload_ok: 12/12 (100%)
- client_bound: 12
- disconnect_armed: 12
- gc_ok: 10/12 (83.33%)
- gc_started: 12
- harness_ok: 12
- gc_total_us: 6019 (6.019ms)
- gc_max_us: 748 (0.748ms)
- median_gc_us: 505 (0.505ms)

### Outcomes (Case C)

| outcome | 件数 |
|---------|------|
| OK | 10 |
| Closed | 1 |
| WriterTerminated | 1 |

### Client CC events (Case C, 12 trials)

| event | 件数 |
|-------|------|
| WS_BOUND | 12 |
| DISCONNECT | 12 |
| WS_CLOSE_CALL | 12 |
| WS_SEND_OK | 12 |
| WS_SINK_OK | 12 |
| WS_CLOSE_RX | 12 |
| WS_WAIT_RX | 12 |
| WS_WAIT_TIMEOUT | 0 |
| WS_WAIT_ERR | 0 |
| WS_LATE_DATA | 0 |
| CLIENT_LAST_DROP | 12 |
| WS_LAST_DROP | 12 |

### ws_rx (Case C)

| 分類 | 件数 |
|------|------|
| BOTH | 12 |

### FIFO state (Case C)

| fifo_state | 件数 |
|------------|------|
| NO_DATA_OBSERVED | 12 |

### session_result (Case C)

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 10 |
| WS_OK_PEER_NO_ACK | 0 |
| GC_UNRESOLVED | 0 |
| CLOSE_INCOMPLETE_OR_ERROR | 1 |
| PEER_CLOSED_BEFORE_ENQUEUE | 1 |

### verified_result (Case C)

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 10 |
| PEER_CLOSED_BEFORE_ENQUEUE | 1 |
| CLOSE_INCOMPLETE_OR_ERROR | 1 |

### failure_batch (Case C)

| 分類 | 件数 |
|------|------|
| CLOSE_ONLY | 1 |

### Server-side events (Case C)

| event | 件数 |
|-------|------|
| GC_WS_FLUSH_OK | 12 |
| GC_WS_CLOSE_OK | 12 |
| GC_TAIL_START | 1 |
| GC_TAIL_TIMEOUT | 0 |
| GC_EIO_CLOSE_OMITTED | 0 |

### reply_wait (Case C)

- RX: 12, median 614.5us, max 2159us, timeout 0

## Half-close test

10/10 passed + EIO_FIRST passed
- reverse_bytes: 262144 (all)
- content_match: true (all)
- late_write_rejected: true (all)
- peer_close: true (all)
- timeout: none

## Soak test (1000 connections)

- planned: 1000
- completed: 1000
- verified: 1000
- unique_sids: 1000
- both: 999
- front FD: 7 (stable)
- server FD: 7 (stable)
- front OS threads: 7 (stable)
- server OS threads: 8 (stable)
- front RSS: 11832→13256 (median +308 KiB)
- server RSS: 10464→11940 (median +544 KiB)
- front Tokio tasks: 2→51 (median +1)
- server Tokio tasks: 3→3 (median stable)
- Leak assessment: STABLE

## Extended tests

### 1GiB (Case G)

- transfer_ok: 1, upload_ok: 1
- SHA match: client ↔ target
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: WS_OK_PEER_NO_ACK
- 終了所要時間: ~8.48s

### 2GiB (Case H)

- transfer_ok: 1, upload_ok: 1
- SHA match: client ↔ target
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 終了所要時間: ~15.86s

### PAUSE=660 (Case I)

- transfer_ok: 1, upload_ok: 1
- GC_OK: 1
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 実際のpause: 660s
- 終了所要時間: ~11min

## R40.7/R40.8 vs R40.9

| 項目 | R40.7 | R40.8 | R40.9 (A) |
|------|-------|-------|-----------|
| Transfer SHA OK | 50/50 | 50/50 | 50/50 |
| GC started | 49 | 50 | 48 |
| GC OK | 31/50 | 35/50 | 35/50 |
| WriterTerminated | 9 | 6 | 2 |
| TransportCancelled | 9 | 5 | 9 |
| PUMP_CLOSED | 1 | 0 | 2 |
| DrainTimeout | 0 | 0 | 0 |
| ResetWithoutClosingHandshake | 0 | 0 | 0 |
| Client DISCONNECT | 50 | 50 | 50 |
| WS Close called | 47 | 50 | 50 |
| WS Close send OK | 47 | 50 | 50 |
| WS sink close OK | 47 | 50 | 50 |
| Server WS Close received | 43 | 50 | 50 |
| Client WS Close received | 45 | 50 | 50 |
| Both WS Close received | 43 | 50 | 50 |
| Client last drop | 50 | 50 | 50 |
| WS last drop | 50 | 50 | 50 |
| DROP_NO_CALL | 0 | 0 | 0 |
| GC total elapsed | 16.481ms | 20.932ms | 17.999ms |
| GC max elapsed | 0.747ms | 0.883ms | 0.712ms |
| Median GC OK | 386us | 471us | 393us |
| SendAfterClosing | 11 | 5 | 7 |
| WS_WAIT_ERR | 2 | 0 | 0 |
| WS_WAIT_TIMEOUT | 0 | 0 | 0 |
| BOTH | 43 | 50 | 50 |
| NEITHER | 5 | 0 | 0 |
| GC_AND_WS_OK | N/A | 35 | 35 |
| WS_OK_PEER_NO_ACK | N/A | 6 | 4 |
| GC_UNRESOLVED | N/A | 4 | 4 |
| CLOSE_INCOMPLETE_OR_ERROR | N/A | 5 | 7 |
| 正常終了2分類合計 | N/A | 41/50 | 39/50 |
| FIFO queued>0 | N/A | 0 | 0 |
| GC_TAIL_DATA | N/A | 0 | 0 |
| SendAfterClosing | 11 | 5 | 7 |

## Smoke test

- A01: transfer_ok=1, upload_ok=1, disconnect_armed=1, ws_rx=BOTH (GC OK)
- WD ARMED revision=R40.9 confirmed
- GC_FIFO_END queued=0 pending=0 markers=0 uncertain=0 peer=false
- GC_OUTCOME value=LocalAck tasks=10
- Measurement established

## Aggregation unit test

python3 scripts/test_r40_gc.py: OK (11 tests passed)
R40.8 replay: OK (gc_ok=35, transfer_ok=50, BOTH=50, SendAfterClosing=5)
Half-close: 10/10 passed + EIO_FIRST passed
Close omission: 10/10 passed
1GiB: PASS
2GiB: PASS
PAUSE=660: PASS
Soak 1000: 1000/1000 verified
