# R40.7 Final Report

## R40.7 Overall

- Reviewer HEAD: `1683992cb00544090f6b3ed1117457b12f928065`
- Build source HEAD: `1683992cb00544090f6b3ed1117457b12f928065`
- Final local HEAD: (pending push)
- Remote HEAD: (pending push)
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-7` (R40.4 + incremental patch)
  - Base blob ws.rs: `0d5aef501e6e322141690d6315dda6a4159b4db5`
  - After patch blob ws.rs: `fbcbff127274550587ab75f0e1a40430f38f7d35`
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-7` (fresh 0.2.1 + R40.7 patch)
  - Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary SHA256: `9ec32e319aa3dabd6e052aee4952e5ae2b89d1c596366bc88075f5f1a10dd219`

- P1 Client Close reply wait: OK (WS_WAIT_RX 45/50, WS_WAIT_TIMEOUT 0)
- P2 Server flush/close measurement: OK (GC_WS_FLUSH_OK 50/50, GC_WS_CLOSE_OK 50/50)
- P3 Protocol error classification: OK (SendAfterClosing 11, OtherProtocol 0 after classification)
- P4 Peer Close classification: OK (BOTH 43/50, NEITHER 5/50)
- P5 50 trials: completed (50/50 transfer, 0 errors)
- P6 Half-close regression: 10/10 passed (262144 bytes, match=true, peer_close=true)

- Additional fixes: none
- Fork build: OK
- Default build: OK
- Rust unit tests: 28 passed + r404 4 passed
- Python aggregation tests: OK (7 tests)
- R40.6 replay: OK (gc_ok=33, transfer_ok=50)
- Smoke test: OK (measurement established)
- Replay consistency: OK (pre/post match)
- Evidence checksum: SHA256SUMS verified (56 entries)

## Transfer success: 50/50
## GC started: 49
## GC success: 31/50 (62.0%)
## GC success / started: 31/49 (63.3%)
## WriterTerminated: 9
## TransportCancelled: 9
## PUMP_CLOSED: 1
## DrainTimeout: 0
## Unmeasured: 0

## ResetWithoutClosingHandshake: 0/50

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
## DISCONNECT_SKIP: 3
## EIO_CLOSE_RX: 3
## WS_CLOSE_CALL: 47
## WS_SEND_START: 47
## WS_SEND_OK: 47
## WS_SEND_ERR: 0
## WS_SINK_OK: 47
## WS_SINK_ERR: 0
## WS_CLOSE_RX: 45
## WS_READ_ERR: 0
## WS_EOF: 0
## CLIENT_LAST_DROP: 50
## WS_LAST_DROP: 50
## DROP_NO_CALL: 0

## WS_WAIT_START: 47
## WS_WAIT_RX: 45
## WS_WAIT_TIMEOUT: 0
## WS_WAIT_EOF: 0
## WS_WAIT_ERR: 2

## Server WS Close received: 43
## GC_WS_FLUSH_OK: 50
## GC_WS_FLUSH_ERR: 0
## GC_WS_CLOSE_OK: 50
## GC_WS_CLOSE_ERR: 0
## GC_WS_CLOSE_TIMEOUT: 0

## SendAfterClosing: 11
## ReceivedAfterClosing: 0
## OtherProtocol: 0

## BOTH: 43
## SERVER_ONLY: 0
## CLIENT_ONLY: 2
## NEITHER: 5
## UNMEASURED: 0

## ACK_BEFORE_PEER: 12
## PEER_BEFORE_ACK: 12
## PEER_NO_ACK: 19
## NO_PEER_OBSERVED: 7

## GC elapsed total: 16.481ms (16481us)
## GC elapsed maximum: 0.747ms (747us)
## GC elapsed median OK: 0.386ms (386us)
## Reply wait median: 0.338ms (338us)
## Reply wait maximum: 1.127ms (1127us)

## Half-close success: 10/10
## Reverse transfer bytes: 262144 (all trials)
## Reverse SHA/content match: true (all trials)
## Write after shutdown rejected: verified
## Half-close timeout: none

## R40.5～R40.7比較表

(see R40_7_TEST_RESULTS.md)

## Q1～Q13 回答

### Q1. Client側WS_CLOSE_RXは0/50から改善したか
**Yes**。0/50 → 45/50 (90%)。WS_WAIT_RX 45/47。

### Q2. Client側WS_WAIT_RXが発生した場合、Server側のどの終了処理と対応しているか
WS_WAIT_RXはGC_WS_CLOSE_OK (server flush/close完了) に対応。peer_gc ACK_BEFORE_PEER/PEER_BEFORE_ACK (24/31 OK cases)。

### Q3. Server側Peer Close受信とGC_WS_FLUSH_OKの関係
GC_WS_FLUSH_OK 50/50。Peer Close受信 (43/50 BOTH) の後にflushが完了。順序: PEER_CLOSE → FLUSH_START → FLUSH_OK → CLOSE_START → CLOSE_OK。

### Q4. Server側でClose応答をflushしたにもかかわらず、Clientが受信していないケース
5件 (NEITHER 5)。うち2件はWS_WAIT_ERR、3件はDISCONNECT_SKIP (Engine.IO Closing状態)。

### Q5. R40.6で9件発生したOtherProtocolはSendAfterClosingで説明できるか
**Yes**。SendAfterClosing 11件 (WriterTerminated 6 + TransportCancelled 5)。OtherProtocol 0件 (R40.7で分類改善)。

### Q6. Peer Close先行時にServer WriterがアプリケーションデータまたはEngine.IO Close packetを送信しようとしていないか
PEER_NO_ACK 19件のうち、SendAfterClosing 11件でWriterがCloseパケット送信を試みて発生。残り8件はNO_ERR_EVENT (Writer未到達)。

### Q7. WriterTerminatedとTransportCancelledは未送信データの存在を必ず意味するか
**No**。PEER_NO_ACK/PUMP_CLOSED 1件は未送信データなし。WriterTerminated/TransportCancelledのうちNO_ERR_EVENT 7件はデータ送信未試行。

### Q8. GC成功率が100%未満でも、正常なWebSocket終了として成立する経路はあるか
**Yes**。BOTH 43/50 (86%)で双方Close受信成功。GC_OK 31/50だが、GC失敗17件のうち12件 (PEER_BEFORE_ACK/ACK_BEFORE_PEER) ではPeer Closeが観測されており、WebSocket終了は成立している。

### Q9. Server側最後のflushとclose処理は、Reader終了やCancellationTokenの影響を受けていないか
OK。GC_WS_FLUSH_OK 50/50, GC_WS_CLOSE_OK 50/50, GC_WS_CLOSE_TIMEOUT 0。影響なし。

### Q10. Client側のClose応答待機時間は適切か
**Yes**。reply_wait_median_us=338, max=1127us (1.127ms)。1秒timeoutは十分。WS_WAIT_TIMEOUT 0/47。

### Q11. WS_WAIT_RX後のWS_SINK_ERRは存在するか
**No**。WS_SINK_ERR 0/50。AlreadyClosed等は発生せず。

### Q12. half-close専用試験で書き込み終了後の逆方向262144 bytesが完全に受信できたか
**Yes**。10/10 trials, 262144 bytes, match=true, peer_close=true。

### Q13. 従来条件との比較において、データ欠損、ハング、タスク残留、異常な終了遅延が発生していないか
- データ欠損: なし (transfer_ok 50/50, half-close 262144 bytes match)
- ハング: なし (WD TIMEOUT 0, WS_WAIT_TIMEOUT 0)
- タスク残留: なし (CLIENT_LAST_DROP 50/50, WS_LAST_DROP 50/50)
- 異常な終了遅延: なし (reply_wait_max 1.127ms)

## データ完全性の評価

- transfer_ok: 50/50 (100%)
- SHA256一致: 全件
- half-close: 262144 bytes完全受信 (10/10)
- データ欠損: なし

## WebSocket正常終了の評価

- BOTH: 43/50 (86%) — 双方Close受信成功
- GC_OK: 31/50 (62%) — ローカルWriter flush+ACK完了
- BOTH > GC_OK: 12件でPeer CloseがACKより先に到着 (PEER_BEFORE_ACK)
- NEITHER 5/50: うち2件はWS_WAIT_ERR、3件はDISCONNECT_SKIP (Engine.IO Closing状態)
- Close handshake完成度: 86% (BOTH) が実質的な正常終了率

## 残存不具合

1. GC成功率62% (31/50)。残り19件はWriterTerminated (9) + TransportCancelled (9) + PUMP_CLOSED (1)。
2. WS_CLOSE_RX 45/50 (90%)。5件でClient側がServerのCloseを受信できず (WS_WAIT_ERR 2 + DISCONNECT_SKIP 3)。
3. BOTH 43/50 (86%)。NEITHER 5件で双方Close受信なし。
4. SendAfterClosing 11件: Peer Close先行時にWriterがCloseパケット送信を試みて発生。

## R40.8の必要性と推奨案

R40.8候補:
- 案C: クライアント側受信pumpをClose handshake完了まで維持 (WS_CLOSE_RX 45→50)
- 案D: サーバー側でPeer Close受信時のWriter終了とClose応答処理を改善 (PEER_NO_ACK 19件の削減)
- 案E: Engine.IO CloseとWebSocket Closeの開始順序および終了責任の整理 (SendAfterClosing削減)

推奨: 案C + 案Dの組み合わせ。

## GitHub証跡ディレクトリURL

docs/results/R40_7_GC/ (56 entries including half-close/)
Branch: fix/r40-7-ws-handshake-measured
Commit: (pending push)
Final commit hash: (pending)
