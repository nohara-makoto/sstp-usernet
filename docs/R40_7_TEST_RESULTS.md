# R40.7 Test Results

## 50 trials summary

- planned: 50
- transfer_ok: 50/50 (100%)
- client_bound: 50
- disconnect_armed: 50
- gc_ok: 31/50 (62.0%)
- gc_started: 49
- harness_ok: 50

### Outcomes

| outcome | 件数 |
|---------|------|
| OK | 31 |
| PUMP_CLOSED | 1 |
| TransportCancelled | 9 |
| WriterTerminated | 9 |

### Client CC events (50 trials aggregate)

| event | 件数 |
|-------|------|
| WS_BOUND | 50 |
| DISCONNECT | 50 |
| DISCONNECT_SKIP | 3 |
| EIO_CLOSE_RX | 3 |
| WS_CLOSE_CALL | 47 |
| WS_SEND_START | 47 |
| WS_SEND_OK | 47 |
| WS_SEND_ERR | 0 |
| WS_SINK_OK | 47 |
| WS_SINK_ERR | 0 |
| WS_CLOSE_RX | 45 |
| WS_WAIT_START | 47 |
| WS_WAIT_RX | 45 |
| WS_WAIT_TIMEOUT | 0 |
| WS_WAIT_EOF | 0 |
| WS_WAIT_ERR | 2 |
| WS_READ_ERR | 0 |
| WS_EOF | 0 |
| CLIENT_LAST_DROP | 50 |
| WS_LAST_DROP | 50 |

### WD events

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

### ws_rx

| 分類 | 件数 |
|------|------|
| BOTH | 43 |
| CLIENT_ONLY | 2 |
| NEITHER | 5 |
| SERVER_ONLY | 0 |
| UNMEASURED | 0 |

### explicit_close

| 分類 | 件数 |
|-------|------|
| WS_SEND_OK | 47 |
| DISCONNECT_SKIP | 3 |

### disconnect_result

| 結果 | 件数 |
|------|------|
| OK | 50 |

duplicate_disconnect: 0

### Transport Read Error

| read_kind | 件数 |
|-----------|------|
| NONE | 50 |

read_phase: NOT_OBSERVED 50

### Server-side WS Close events

| event | 件数 |
|-------|------|
| GC_WS_FLUSH_START | 50 |
| GC_WS_FLUSH_OK | 50 |
| GC_WS_FLUSH_ERR | 0 |
| GC_WS_CLOSE_START | 50 |
| GC_WS_CLOSE_OK | 50 |
| GC_WS_CLOSE_ERR | 0 |
| GC_WS_CLOSE_TIMEOUT | 0 |

### Writer error kind

| 種別 | 件数 |
|------|------|
| SendAfterClosing | 11 |

writer_errors: 11, writer_cancelled: 8

### GC elapsed

- gc_elapsed_samples: 49
- gc_total_us: 16481 (16.481ms)
- gc_max_us: 747 (0.747ms)
- median_gc_us: 386 (0.386ms)

### reply_wait

- reply_wait_samples: 47
- reply_wait_median_us: 338
- reply_wait_max_us: 1127

### peer_gc

| 分類 | 件数 |
|------|------|
| ACK_BEFORE_PEER/OK | 12 |
| PEER_BEFORE_ACK/OK | 12 |
| NO_PEER_OBSERVED/OK | 7 |
| PEER_NO_ACK/WriterTerminated | 9 |
| PEER_NO_ACK/TransportCancelled | 9 |
| PEER_NO_ACK/PUMP_CLOSED | 1 |

### R40.5 vs R40.6 vs R40.7

| 項目 | R40.5 | R40.6 | R40.7 |
|------|-------|-------|-------|
| Transfer SHA OK | 50/50 | 50/50 | 50/50 |
| GC started | 41 | 50 | 49 |
| GC OK | 15/50 | 33/50 | 31/50 |
| WriterTerminated | 18 | 9 | 9 |
| TransportCancelled | 8 | 8 | 9 |
| PUMP_CLOSED | 9 | 0 | 1 |
| DrainTimeout | 0 | 0 | 0 |
| ResetWithoutClosingHandshake | 50 | 0 | 0 |
| Client DISCONNECT | 0 | 50 | 50 |
| WS Close called | 0 | 50 | 47 |
| WS Close send OK | 0 | 50 | 47 |
| WS sink close OK | 0 | 50 | 47 |
| Server WS Close received | 0 | 48 | 43 |
| Client WS Close received | 0 | 0 | 45 |
| Both WS Close received | 0 | 0 | 43 |
| Client last drop | 50 | 50 | 50 |
| WS last drop | 50 | 50 | 50 |
| DROP_NO_CALL | 50 | 0 | 0 |
| GC total elapsed | 8.659ms | 16.037ms | 16.481ms |
| GC max elapsed | 0.548ms | 0.496ms | 0.747ms |
| Median GC OK | 336us | 370us | 386us |

## Smoke test

- A01: transfer_ok=1, disconnect_armed=1, ws_rx=BOTH (GC OK)
- WD ARMED revision=R40.7 confirmed
- WD START → DISCONNECT → WS_CLOSE_CALL → WS_SEND_START → WS_SEND_OK → WS_WAIT_START → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → WD OK
- New server events: GC_WS_FLUSH_START/OK, GC_WS_CLOSE_START/OK
- New client events: WS_WAIT_START, WS_CLOSE_RX, WS_WAIT_RX
- Measurement established

## Half-close test

10/10 passed, reverse_bytes=262144, match=true, peer_close=true
(see R40_7_HALF_CLOSE_TEST.md)

## Aggregation unit test

python3 scripts/test_r40_gc.py: OK (7 tests passed)
R40.6 replay: OK (gc_ok=33, transfer_ok=50)
