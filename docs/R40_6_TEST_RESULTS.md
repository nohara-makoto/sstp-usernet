# R40.6 Test Results

## 50 trials summary

- planned: 50
- transfer_ok: 50/50 (100%)
- client_bound: 50
- disconnect_armed: 50
- gc_ok: 33/50 (66.0%)
- gc_started: 50
- harness_ok: 50

### Outcomes

| outcome | 件数 |
|---------|------|
| OK | 33 |
| TransportCancelled | 8 |
| WriterTerminated | 9 |

### Client CC events (50 trials aggregate)

| event | 件数 |
|-------|------|
| WS_BOUND | 50 |
| DISCONNECT | 50 |
| DISCONNECT_SKIP | 0 |
| EIO_CLOSE_RX | 0 |
| WS_CLOSE_CALL | 50 |
| WS_SEND_START | 50 |
| WS_SEND_OK | 50 |
| WS_SEND_ERR | 0 |
| WS_SINK_OK | 50 |
| WS_SINK_ERR | 0 |
| WS_CLOSE_RX | 0 |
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
| SERVER_ONLY | 48 |
| NEITHER | 2 |
| BOTH | 0 |
| CLIENT_ONLY | 0 |
| UNMEASURED | 0 |

### explicit_close

| 分類 | 件数 |
|------|------|
| WS_SEND_OK | 50 |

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

### GC elapsed

- gc_elapsed_samples: 50
- gc_total_us: 16037 (16.037ms)
- gc_max_us: 496 (0.496ms)
- median_gc_us: 370 (0.370ms)

### R40.5 vs R40.6

| 項目 | R40.5 | R40.6 |
|------|-------|-------|
| Transfer SHA OK | 50/50 | 50/50 |
| GC started | 41 | 50 |
| GC OK | 15/50 | 33/50 |
| WriterTerminated | 18 | 9 |
| TransportCancelled | 8 | 8 |
| PUMP_CLOSED | 9 | 0 |
| DrainTimeout | 0 | 0 |
| ResetWithoutClosingHandshake | 50 | 0 |
| Client DISCONNECT | 0 | 50 |
| DISCONNECT_SKIP | 0 | 0 |
| WS Close called | 0 | 50 |
| WS Close send started | 0 | 50 |
| WS Close send OK | 0 | 50 |
| WS sink close OK | 0 | 50 |
| Server WS Close received | 0 | 48 |
| Client WS Close received | 0 | 0 |
| Both WS Close received | 0 | 0 |
| Client last drop | 50 | 50 |
| WS last drop | 50 | 50 |
| DROP_NO_CALL | 50 | 0 |
| GC total elapsed | 8.659ms | 16.037ms |
| GC max elapsed | 0.548ms | 0.496ms |
| Median GC OK | 336us | 370us |

## Smoke test

- A01: transfer_ok=1, disconnect_armed=1, ws_rx=SERVER_ONLY (GC OK)
- WD ARMED revision=R40.6 confirmed
- WD START → DISCONNECT → WS_CLOSE_CALL → WS_SEND_START → WS_SEND_OK → WS_SINK_OK → WD OK
- Measurement established
