# R40.5 Final Report

## R40.5 Overall

- Reviewer HEAD: `697d381e1222adbc01eff66d46e3d74d571d0497`
- Worker HEAD: `697d381e1222adbc01eff66d46e3d74d571d0497`
- Remote HEAD: (pending push)
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-4` (R40.4)
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-5` (socketio-next 0.2.1 + R40_5 patch)
- Binary SHA256: `881ca378e9372b898642daa910d112f635a0219541ec977bb9045b6e849db894`

- Fork build: OK
- Default build: OK
- Python aggregation tests: OK (4 tests)
- Smoke test: OK (measurement established)
- 50 trials: completed (50/50 transfer, 0 errors)
- Replay consistency: OK (pre/post match)
- Evidence checksum: SHA256SUMS verified (53 entries)

## Transfer success: 50/50
## GC started: 41
## GC success: 15/50 (30.0%)
## GC success / started: 15/41 (36.6%)
## WriterTerminated: 18
## TransportCancelled: 8
## PUMP_CLOSED: 9
## DrainTimeout: 0
## Unmeasured: 0

## ResetWithoutClosingHandshake: 50/50

## Client bound: 50
## Disconnect called: 0
## Disconnect skipped: 0
## Engine.IO Close received: 0
## WS Close called: 0
## WS send started: 0
## WS send OK: 0
## WS send error: 0
## WS sink close OK: 0
## WS sink close error: 0
## WS Close received: 0
## Client last drop: 50
## WS last drop: 50
## DROP_NO_CALL: 50

## WS Close observation:
- BOTH: 0
- SERVER_ONLY: 0
- CLIENT_ONLY: 0
- NEITHER: 50
- UNMEASURED: 0

## GC elapsed total: 8.659s (8659us... wait, 8659us = 8.659ms)

Correction: gc_total_us = 8659 → 8.659ms
## GC elapsed maximum: 0.548ms (548us)
## GC elapsed median OK: 0.336ms (336us)

## R40.4 vs R40.5比較表

(see R40_5_TEST_RESULTS.md)

## H1～H6判定

- H1: CONFIRMED — Client never calls disconnect(), relies on Drop
- H2: REJECTED — disconnect() not called at all
- H3: REJECTED — WS Close send never started
- H4: REJECTED — Close send never started
- H5: POSSIBLE — harness cleanup may interrupt, but root cause is no disconnect() call
- H6: POSSIBLE — server-side termination may inhibit, but root cause is client-side

## 代表的な実測イベント列

A01 (TransportCancelled):
- Server: GC_SESSION → GC_WRITER_START revision=R40.4 → GC_TRANSPORT_READ_ERR kind=ResetWithoutClosingHandshake → GC_CLOSE_SESSION → GC_STOP phase=enqueue cause=TransportCancelled → GC_RESULT_ERR reason=TransportCancelled elapsed_us=94
- Client: WS_BOUND → CLIENT_LAST_DROP → WS_LAST_DROP (no DISCONNECT, no WS_CLOSE_CALL)

## summary.jsonの実際の全文

(see docs/results/R40_5_GC/summary.json)

## 原因分析

根本原因: WSTPクライアントが正常終了時に明示的なdisconnect()を呼ばない。
Engine.IO/Socket.IOのClient::drop()にdisconnect()呼び出しがないため、
WebSocket Close handshakeが開始されない。
結果としてサーバー側はResetWithoutClosingHandshakeを50/50で観測。

## R40.6推奨修正案

案A: WSTP Clientの正常終了時に明示的なdisconnect()を実行（最小変更）
- 変更箇所: wstp/src/engine_client.rs / socks5.rs / yamux_poc.rs
- メリット: 最小変更、Close handshake開始
- デメリット: 二重Close防止が必要
- デッドロックリスク: 低
- データ欠損リスク: 低

## GitHub証跡ディレクトリURL

docs/results/R40_5_GC/ (53+ files)
Branch: fix/r40-5-client-close-measured
Commit: (pending)
