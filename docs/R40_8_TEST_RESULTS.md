# R40.8 Test Results

## Case A (PAUSE=0, 50 trials)

- planned: 50
- transfer_ok: 50/50 (100%)
- client_bound: 50
- disconnect_armed: 50
- gc_ok: 35/50 (70.0%)
- gc_started: 50
- harness_ok: 50
- gc_elapsed_samples: 50
- gc_total_us: 20932 (20.932ms)
- gc_max_us: 883 (0.883ms)
- median_gc_us: 471 (0.471ms)

### Outcomes (Case A)

| outcome | 件数 |
|---------|------|
| OK | 35 |
| Closed | 4 |
| TransportCancelled | 5 |
| WriterTerminated | 6 |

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
| SERVER_ONLY | 0 |
| CLIENT_ONLY | 0 |
| NEITHER | 0 |
| UNMEASURED | 0 |

### FIFO state (Case A)

| fifo_state | 件数 |
|------------|------|
| NO_DATA_OBSERVED | 50 |

### session_result (Case A)

| 分類 | 件数 |
|------|------|
| GC_AND_WS_OK | 35 |
| WS_OK_PEER_NO_ACK | 6 |
| GC_UNRESOLVED | 4 |
| CLOSE_INCOMPLETE_OR_ERROR | 5 |

### Server-side events (Case A)

| event | 件数 |
|-------|------|
| GC_WS_FLUSH_OK | 50 |
| GC_WS_CLOSE_OK | 50 |
| GC_WS_CLOSE_TIMEOUT | 0 |
| GC_TAIL_START | 3 |
| GC_TAIL_TIMEOUT | 0 |
| GC_TAIL_DATA | 0 |
| GC_EIO_CLOSE_OMITTED | 0 |
| GC_PEER_STOP | 0 |

### writer_error_kind (Case A)

| 種別 | 件数 |
|------|------|
| SendAfterClosing | 5 |

writer_errors: 5, writer_cancelled: 7

### reply_wait (Case A)

- RX: 50, median 440.5us, max 1834us, timeout 0

## Case C (PAUSE=20, 12 trials)

- planned: 12
- transfer_ok: 12/12 (100%)
- client_bound: 12
- disconnect_armed: 12
- gc_ok: 5/12 (41.67%)
- gc_started: 12
- harness_ok: 12
- gc_total_us: 6449 (6.449ms)
- gc_max_us: 817 (0.817ms)
- median_gc_us: 626 (0.626ms)

### Outcomes (Case C)

| outcome | 件数 |
|---------|------|
| OK | 5 |
| Closed | 2 |
| TransportCancelled | 2 |
| WriterTerminated | 3 |

### Client CC events (Case C, 12 trials)

| event | 件数 |
|-------|------|
| WS_BOUND | 12 |
| DISCONNECT | 12 |
| DISCONNECT_SKIP | 0 |
| EIO_CLOSE_RX | 0 |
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
| GC_AND_WS_OK | 5 |
| WS_OK_PEER_NO_ACK | 3 |
| GC_UNRESOLVED | 2 |
| CLOSE_INCOMPLETE_OR_ERROR | 2 |

### writer_error_kind (Case C)

| 種別 | 件数 |
|------|------|
| SendAfterClosing | 2 |

writer_errors: 2, writer_cancelled: 2

## Half-close test

10/10 passed, EIO_FIRST passed
- reverse_bytes: 262144 (all)
- content_match: true (all)
- late_write_rejected: true (all)
- peer_close: true (all)
- timeout: none

## R40.7 vs R40.8 (Case A)

| 項目 | R40.7 | R40.8 |
|------|-------|-------|
| Transfer SHA OK | 50/50 | 50/50 |
| GC started | 49 | 50 |
| GC OK | 31/50 | 35/50 |
| WriterTerminated | 9 | 6 |
| TransportCancelled | 9 | 5 |
| PUMP_CLOSED | 1 | 0 |
| DrainTimeout | 0 | 0 |
| ResetWithoutClosingHandshake | 0 | 0 |
| Client DISCONNECT | 50 | 50 |
| WS Close called | 47 | 50 |
| WS Close send OK | 47 | 50 |
| WS sink close OK | 47 | 50 |
| Server WS Close received | 43 | 50 |
| Client WS Close received | 45 | 50 |
| Both WS Close received | 43 | 50 |
| Client last drop | 50 | 50 |
| WS last drop | 50 | 50 |
| DROP_NO_CALL | 0 | 0 |
| GC total elapsed | 16.481ms | 20.932ms |
| GC max elapsed | 0.747ms | 0.883ms |
| Median GC OK | 386us | 471us |
| SendAfterClosing | 11 | 5 |
| WS_WAIT_ERR | 2 | 0 |
| WS_WAIT_TIMEOUT | 0 | 0 |
| BOTH | 43 | 50 |
| NEITHER | 5 | 0 |

## Smoke test

- A01: transfer_ok=1, disconnect_armed=1, ws_rx=BOTH (GC OK)
- WD ARMED revision=R40.8 confirmed
- GC_FIFO_END queued=0 pending=0 markers=0 uncertain=0 peer=false
- Measurement established

## Aggregation unit test

python3 scripts/test_r40_gc.py: OK (9 tests passed)
R40.7 replay: OK (gc_ok=31, transfer_ok=50, BOTH=43, SendAfterClosing=11)
Half-close: 10/10 passed + EIO_FIRST passed
