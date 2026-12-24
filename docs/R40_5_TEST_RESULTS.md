# R40.5 Test Results

## 50 trials summary

- planned: 50
- transfer_ok: 50/50 (100%)
- client_bound: 50
- gc_ok: 15/50 (30.0%)
- gc_started: 41
- harness_ok: 50

### Outcomes

| outcome | 件数 |
|---------|------|
| OK | 15 |
| PUMP_CLOSED | 9 |
| TransportCancelled | 8 |
| WriterTerminated | 18 |

### Client CC events (50 trials aggregate)

| event | 件数 |
|-------|------|
| WS_BOUND | 50 |
| DISCONNECT | 0 |
| DISCONNECT_SKIP | 0 |
| EIO_CLOSE_RX | 0 |
| WS_CLOSE_CALL | 0 |
| WS_SEND_START | 0 |
| WS_SEND_OK | 0 |
| WS_SEND_ERR | 0 |
| WS_SINK_OK | 0 |
| WS_SINK_ERR | 0 |
| WS_CLOSE_RX | 0 |
| WS_READ_ERR | 0 |
| WS_EOF | 0 |
| CLIENT_LAST_DROP | 50 |
| WS_LAST_DROP | 50 |

### ws_rx

| 分類 | 件数 |
|------|------|
| NEITHER | 50 |
| BOTH | 0 |
| SERVER_ONLY | 0 |
| CLIENT_ONLY | 0 |
| UNMEASURED | 0 |

### explicit_close

| 分類 | 件数 |
|------|------|
| DROP_NO_CALL | 50 |

### close_by_result

全50件: `DROP_NO_CALL/NEITHER`

### Transport Read Error

| read_kind | 件数 |
|-----------|------|
| ResetWithoutClosingHandshake | 50 |

read_phase: NO_ACK 35, POST_ACK 15

### GC elapsed

- gc_elapsed_samples: 41
- gc_total_us: 8659 (8.659ms)
- gc_max_us: 548 (0.548ms)
- median_gc_us: 336 (0.336ms)

### R40.4 vs R40.5

| 項目 | R40.4 | R40.5 |
|------|-------|-------|
| Transfer SHA OK | 50/50 | 50/50 |
| GC started | 41 | 41 |
| GC OK | 14/50 | 15/50 |
| WriterTerminated | 23 | 18 |
| TransportCancelled | 4 | 8 |
| PUMP_CLOSED | 9 | 9 |
| DrainTimeout | 0 | 0 |
| ResetWithoutClosingHandshake | 50 | 50 |
| Server WS Close observed | 0 | 0 |
| Client WS Close observed | N/A | 0 |
| Both WS Close observed | N/A | 0 |
| Explicit disconnect | N/A | 0 |
| Client last drop | N/A | 50 |
| WS last drop | N/A | 50 |
| Drop without observed close | N/A | 50 |
| GC total elapsed | 7.465s | 8.659s |
| GC max elapsed | 0.538s | 0.548s |
| Median GC OK | 336.5us | 336us |

## Smoke test

- A01: transfer_ok=1, client_bound=1, ws_rx=NEITHER, close_by_result=DROP_NO_CALL/NEITHER
- Measurement established: new events present, mono_ns present, SHA256 OK

## Aggregation unit test

python3 scripts/test_r40_gc.py: OK (4 tests passed)
