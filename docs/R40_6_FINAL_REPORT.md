# R40.6 Final Report

## R40.6 Overall

- Reviewer HEAD: `eef6de491c452b6acc3271ec5af7d0c65d4d9dcb`
- Build source HEAD: `eef6de491c452b6acc3271ec5af7d0c65d4d9dcb`
- Final local HEAD: (pending)
- Remote HEAD: (pending push)
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-4` (R40.4)
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-5` (R40.5)
- Binary SHA256: `ffd9d000eba288567561d92ddea67c754070ae209c35d053f178bbf9123f1125`

- Implementation review: OK (8 points checked, no fixes needed)
- Additional fixes: none
- Fork build: OK
- Default build: OK
- Rust unit tests: 28 passed (including full_drop_signal_survives_write_shutdown)
- Python aggregation tests: OK (5 tests)
- Half-close regression: none (POST_ACK 15/50 maintained)
- Smoke test: OK (measurement established, WD ARMED present)
- 50 trials: completed (50/50 transfer, 0 errors)
- Replay consistency: OK (pre/post match)
- Evidence checksum: SHA256SUMS verified (55 entries)

## Transfer success: 50/50
## GC started: 50
## GC success: 33/50 (66.0%)
## GC success / started: 33/50 (66.0%)
## WriterTerminated: 9
## TransportCancelled: 8
## PUMP_CLOSED: 0
## DrainTimeout: 0
## Unmeasured: 0

## ResetWithoutClosingHandshake: 0/50 (was 50/50 in R40.5)

## WD ARMED: 50
## WD START: 50
## WD OK: 50
## WD ERR: 0
## WD TIMEOUT: 0
## WD DRAIN_FAILED: 0
## WD NO_START: 0
## WD INCOMPLETE: 0
## Duplicate disconnect: 0

## Client DISCONNECT: 50
## DISCONNECT_SKIP: 0
## EIO_CLOSE_RX: 0
## WS_CLOSE_CALL: 50
## WS_SEND_START: 50
## WS_SEND_OK: 50
## WS_SEND_ERR: 0
## WS_SINK_OK: 50
## WS_SINK_ERR: 0
## WS_CLOSE_RX: 0
## WS_READ_ERR: 0
## WS_EOF: 0
## CLIENT_LAST_DROP: 50
## WS_LAST_DROP: 50
## DROP_NO_CALL: 0

## WS Close observation:
- BOTH: 0
- SERVER_ONLY: 48
- CLIENT_ONLY: 0
- NEITHER: 2
- UNMEASURED: 0

## GC elapsed total: 16.037ms (16037us)
## GC elapsed maximum: 0.496ms (496us)
## GC elapsed median OK: 0.370ms (370us)

## R40.5 vs R40.6比較表

(see R40_6_TEST_RESULTS.md)

## 代表的な実測イベント列

### Smoke (A01) - GC OK, Full handshake
Server: GC_SESSION → GC_WRITER_START revision=R40.4 → GC_OUTBOUND_START → GC_START → GC_CLOSE_ENQUEUED → GC_WRITER_CLOSE_RECEIVED → GC_BATCH_FLUSH_* → GC_FINAL_FLUSH_* → GC_ACK_SENT → GC_ACK_SENDER_DROP → GC_WRITER_EXIT_OK → GC_TRANSPORT_PEER_CLOSE kind=ws → GC_CLOSE_SESSION → GC_ACK_RECEIVED → GC_WRITER_DROP → GC_CANCEL_SENT → GC_LOCAL_CLEANUP → GC_OK → GC_RESULT_OK
Client: WS_BOUND → DISCONNECT → WS_CLOSE_CALL → WS_SEND_START → WS_SEND_OK → WS_SINK_OK → CLIENT_LAST_DROP → WS_LAST_DROP
WD: ARMED → START → OK

### R40.6 improvement over R40.5
- GC success: 15/50 (30%) → 33/50 (66%) (+36 points)
- ResetWithoutClosingHandshake: 50/50 → 0/50 (eliminated)
- Server WS Close received: 0/50 → 48/50
- Client DISCONNECT: 0/50 → 50/50
- WS_SEND_OK: 0/50 → 50/50
- DROP_NO_CALL: 50/50 → 0/50
- WD: all 50 armed, started, OK (no errors, timeouts, or failures)

## 明示disconnect追加の有効性

明示的disconnect実装は非常に有効:
- ResetWithoutClosingHandshakeが50/50 → 0/50に完全解消
- サーバー側GC成功率が30% → 66%に向上
- サーバー側WebSocket Close受信が0 → 48/50に向上
- 全50試験でDISCONNECT、WS_CLOSE_CALL、WS_SEND_OK、WS_SINK_OKが観測
- 二重disconnect: 0件
- WD OK: 50/50 (no errors, timeouts, drain failures)

## 残存不具合

1. GC成功率66% (33/50)。残り17件はWriterTerminated (9) + TransportCancelled (8)。
2. Client WS Close received (WS_CLOSE_RX) は0/50。クライアント側がサーバーのCloseを受信していない。
3. NEITHER 2件: 双方Close受信なし。
4. GC total elapsed increased (8.659ms → 16.037ms) due to more GC attempts (50 started vs 41).

## R40.7の必要性と推奨案

R40.7候補:
- 案C: クライアント側受信pumpをClose handshake完了まで維持する (WS_CLOSE_RX 0/50の解消)
- 案D: サーバー側でPeer Close受信時のWriter終了とClose応答処理を改善

推奨: 案C (クライアント側受信pump維持) が最小変更でWS_CLOSE_RX向上が期待できる。

## GitHub証跡ディレクトリURL

docs/results/R40_6_GC/ (55 files)
Branch: fix/r40-6-client-disconnect-measured
Commit: (pending push)
Final commit hash: (pending)
