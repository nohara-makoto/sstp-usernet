# R40.8 Final Report

## R40.9レビュー時の訂正

[実測コミットの証跡](https://github.com/nohara-makoto/sstp-usernet/tree/ab59f8dc30d528339c57171fef36a5e63612fb5d/docs/results/R40_8_GC) の個別ログを再集計した。ビルド元と実測コミットを区別する。

| 項目 | A | C |
|---|---:|---:|
| GC成功 | 35 | 5 |
| WriterTerminated | 6 | 3 |
| TransportCancelled | 5 | 2 |
| Closed | 4 | 2 |
| 双方Close受信 | 50 | 12 |
| SendAfterClosing | 5 | 2 |

Closedの6件（A14、A27、A31、A34、C01、C02）はGC_UNRESOLVEDのまま保持した。
SendAfterClosingの7件（A02、A15、A21、A39、A48、C05、C07）は終了制御だけの競合か追加計測する。
転送成功はクライアント受信側の64 MiBとSHA一致を指す。FIFO計測はX3通常送信経路に限る。

## R40.8 Overall

- Reviewer HEAD: `3b96a57386971990c69ccffad111c7538d18fceb`
- Build source HEAD: `3b96a57386971990c69ccffad111c7538d18fceb`
- Final local HEAD: ab59f8dc30d528339c57171fef36a5e63612fb5d
- Remote HEAD: ab59f8dc30d528339c57171fef36a5e63612fb5d
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-8` (R40.7 + incremental patch)
  - Base blob socket.rs: `c590d81f0365d9b56037c5f3b0ee953807589855`
  - After patch socket.rs: `5ea825aa93152acc1d308c44a654dd2f10114ac9`
  - Base blob ws.rs: `fbcbff127274550587ab75f0e1a40430f38f7d35`
  - After patch ws.rs: `a010980fee15d5de158e3e8a7f80259ea0c23050`
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-8` (fresh 0.2.1 + R40.8 patch)
  - Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary SHA256: `97ba731ef9af03a94c8ede89d08ac26214e61aa080caf6087154dccdca258391`

- P1 EIO Close → WS Close: OK (EIO_CLOSE_RX 0/50 in PAUSE=0, EIO_FIRST passed)
- P2 Peer Close / FIFO: OK (GC_FIFO_END 50/50, queued=0, pending=0, markers=0, uncertain=0, peer=true 22件、false 28件。Case C は true 9件、false 3件)
- P3 Close omission: UNVERIFIED (GC_EIO_CLOSE_OMITTED 0, GC_PEER_STOP 0)
- P4 WS_WAIT_ERR: OK (WS_WAIT_ERR 0/50, reply_error {}, WS_LATE_DATA 0)
- P5 Server tail reader: OK (GC_TAIL_START 3, GC_TAIL_TIMEOUT 0, GC_TAIL_DATA 0, GC_TAIL_ERR 0)
- P6 Session classification: OK (GC_AND_WS_OK 35, WS_OK_PEER_NO_ACK 6, GC_UNRESOLVED 4, CLOSE_INCOMPLETE_OR_ERROR 5)
- P7 PAUSE=0 ×50: completed (50/50 transfer, 0 errors)
- P8 PAUSE=20 ×12: completed (12/12 transfer, 0 errors)
- P9 Half-close ×10 + EIO_FIRST: 10/10 + 1/1 passed

- Additional fixes: none
- Fork build: OK
- Default build: OK
- Rust unit tests: 28 passed + r404 4 + r408 1 passed
- Python aggregation tests: OK (9 tests)
- R40.7 replay: OK (gc_ok=31, transfer_ok=50, BOTH=43, SendAfterClosing=11)
- Smoke test: OK (measurement established)
- Replay consistency: OK (pre/post match)
- Evidence checksum: SHA256SUMS verified (85 entries)

## Case A (PAUSE=0, 50 trials)

**Transfer success: 50/50**
**GC started: 50**
**GC success: 35/50 (70.0%)**
**GC success / started: 35/50 (70.0%)**
**Closed: 4**

**WriterTerminated: 6**
**TransportCancelled: 5**
**PUMP_CLOSED: 0**
**DrainTimeout: 0**
**Unmeasured: 0**

**ResetWithoutClosingHandshake: 0/50**

**WS_AFTER_EIO: 0**
**DISCONNECT_SKIP: 0**
**WS_SEND_OK: 50**
**WS_WAIT_RX: 50**
**WS_WAIT_TIMEOUT: 0**
**WS_WAIT_ERR: 0**
**WS_LATE_DATA: 0**

**Server WS Close received: 50**
**GC_EIO_CLOSE_OMITTED: 0**
**GC_PEER_STOP: 0**
**GC_TAIL_START: 3**
**GC_TAIL_TIMEOUT: 0**
**GC_TAIL_DATA: 0**
**GC_TAIL_ERR: 0**

**BOTH: 50**
**SERVER_ONLY: 0**
**CLIENT_ONLY: 0**
**NEITHER: 0**
**UNMEASURED: 0**

**FIFO:**
- NO_DATA_OBSERVED: 50
- QUEUED_DATA: 0
- FLUSH_UNCONFIRMED: 0
- UNKNOWN: 0

**Session result:**
- GC_AND_WS_OK: 35
- WS_OK_PEER_NO_ACK: 6
- GC_UNRESOLVED: 4
- CLOSE_INCOMPLETE_OR_ERROR: 5
- DATA_AT_RISK: 0
- CLOSE_TIMEOUT: 0
- TRANSFER_OR_HARNESS_FAILED: 0
**正常終了2分類合計: 41/50 (82%)**

**GC elapsed total: 20.932ms (20932us)**
**GC elapsed maximum: 0.883ms (883us)**
**GC elapsed median OK: 0.471ms (471us)**
**Reply wait median: 0.4405ms (440.5us)**
**Reply wait maximum: 1.834ms (1834us)**

## Case C (PAUSE=20, 12 trials)

**Transfer success: 12/12**
**GC started: 12**
**GC success: 5/12 (41.67%)**
**Closed: 2**

**WriterTerminated: 3**
**TransportCancelled: 2**
**PUMP_CLOSED: 0**
**DrainTimeout: 0**
**Unmeasured: 0**

**ResetWithoutClosingHandshake: 0/12**

**WS_AFTER_EIO: 0**
**DISCONNECT_SKIP: 0**
**WS_SEND_OK: 12**
**WS_WAIT_RX: 12**
**WS_WAIT_TIMEOUT: 0**
**WS_WAIT_ERR: 0**
**WS_LATE_DATA: 0**

**Server WS Close received: 12**
**GC_EIO_CLOSE_OMITTED: 0**
**GC_PEER_STOP: 0**
**GC_TAIL_START: 0**
**GC_TAIL_TIMEOUT: 0**

**BOTH: 12**
**SERVER_ONLY: 0**
**CLIENT_ONLY: 0**
**NEITHER: 0**

**FIFO:**
- NO_DATA_OBSERVED: 12

**Session result:**
- GC_AND_WS_OK: 5
- WS_OK_PEER_NO_ACK: 3
- GC_UNRESOLVED: 2
- CLOSE_INCOMPLETE_OR_ERROR: 2
**正常終了2分類合計: 8/12 (66.7%)**

**GC elapsed total: 6.449ms (6449us)**
**GC elapsed maximum: 0.817ms (817us)**
**GC elapsed median OK: 0.626ms (626us)**
**Reply wait median: 0.583ms (583us)**
**Reply wait maximum: 1.083ms (1083us)**

## Half-close + EIO_FIRST

- Half-close: 10/10 passed (262144 bytes, match=true, peer_close=true, write-after-shutdown rejected, no timeout)
- EIO_FIRST: 1/1 passed (EIO_CLOSE_RX → WS_AFTER_EIO → WS_CLOSE_CALL → WS_SEND_OK → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → OK)

## R40.5～R40.8比較表

| 項目 | R40.5 | R40.6 | R40.7 | R40.8 (A) |
|------|-------|-------|-------|-----------|
| Transfer SHA OK | 50/50 | 50/50 | 50/50 | 50/50 |
| GC started | 41 | 50 | 49 | 50 |
| GC OK | 15/50 | 33/50 | 31/50 | 35/50 |
| WriterTerminated | 18 | 9 | 9 | 6 |
| TransportCancelled | 8 | 8 | 9 | 5 |
| PUMP_CLOSED | 9 | 0 | 1 | 0 |
| DrainTimeout | 0 | 0 | 0 | 0 |
| ResetWithoutClosingHandshake | 50 | 0 | 0 | 0 |
| Client DISCONNECT | 0 | 50 | 50 | 50 |
| WS Close called | 0 | 50 | 47 | 50 |
| WS Close send OK | 0 | 50 | 47 | 50 |
| WS sink close OK | 0 | 50 | 47 | 50 |
| Server WS Close received | 0 | 48 | 43 | 50 |
| Client WS Close received | 0 | 0 | 45 | 50 |
| Both WS Close received | 0 | 0 | 43 | 50 |
| Client last drop | 50 | 50 | 50 | 50 |
| WS last drop | 50 | 50 | 50 | 50 |
| DROP_NO_CALL | 50 | 0 | 0 | 0 |
| GC total elapsed | 8.659ms | 16.037ms | 16.481ms | 20.932ms |
| GC max elapsed | 0.548ms | 0.496ms | 0.747ms | 0.883ms |
| Median GC OK | 336us | 370us | 386us | 471us |
| SendAfterClosing | N/A | N/A | 11 | 5 |
| WS_WAIT_ERR | N/A | N/A | 2 | 0 |
| WS_WAIT_TIMEOUT | N/A | N/A | 0 | 0 |
| BOTH | 0 | 0 | 43 | 50 |
| NEITHER | 50 | 2 | 5 | 0 |
| GC_AND_WS_OK | N/A | N/A | N/A | 35 |
| WS_OK_PEER_NO_ACK | N/A | N/A | N/A | 6 |
| GC_UNRESOLVED | N/A | N/A | N/A | 4 |
| CLOSE_INCOMPLETE_OR_ERROR | N/A | N/A | N/A | 5 |
| 正常終了2分類合計 | N/A | N/A | N/A | 41/50 (82%) |
| FIFO queued>0 | N/A | N/A | N/A | 0 |
| GC_TAIL_DATA | N/A | N/A | N/A | 0 |
| SendAfterClosing | N/A | N/A | 11 | 5 |

## Q1～Q20 回答

### Q1. R40.7のEIO_CLOSE_RX → DISCONNECT_SKIPは解消されたか
通常試験での再現なし。EIO_CLOSE_RX 0/50, DISCONNECT_SKIP 0/50 (R40.7 had 3 each). WS_AFTER_EIO 0 (EIO_FIRST専用試験では発生)。

### Q2. WS_AFTER_EIO経路でWebSocket Close送信とClose応答受信が成立したか
**Yes** (EIO_FIRST試験で確認)。EIO_CLOSE_RX → WS_AFTER_EIO → WS_CLOSE_CALL → WS_SEND_OK → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → OK。

### Q3. SendAfterClosingは11/50から減少したか
**Yes**。11 → 5 (PAUSE=0)。Case Cでも2件発生。全7件でCloseを含むバッチのflush開始を観測。送信対象がCloseだけだったかは未確定。

### Q4. GC_EIO_CLOSE_OMITTEDは何件か
**0件**。省略経路は未通過。通常データとの区別は専用試験が必要。

### Q5. queued > 0のケースはあるか
queued=0 全62件。

### Q6. pending > 0のケースはあるか
pending=0 全62件。

### Q7. uncertain > 0のケースはあるか
uncertain=0 全62件。

### Q8. WriterTerminated, TransportCancelled, PUMP_CLOSEDとFIFO残留状態の関係
全件でFIFO残留なし (NO_DATA_OBSERVED 50/50)。WriterTerminated/TransportCancelledはFIFO残留なしでも発生。

### Q9. WebSocket双方Close受信が成立しても、通常データ残留またはflush未確認となるケースはあるか
**No**。BOTH 50/50 かつ NO_DATA_OBSERVED 50/50。flush未確認 0件。

### Q10. Server側GC_TAIL_STARTにより、R40.7のCLIENT_ONLYが改善したか
**Yes**。CLIENT_ONLY 2→0, BOTH 43→50。GC_TAIL_START 3件 (tail reader activated)。

### Q11. GC_TAIL_TIMEOUT, GC_TAIL_EOF, GC_TAIL_ERRの発生件数と原因
- GC_TAIL_TIMEOUT: 0
- GC_TAIL_EOF: 0
- GC_TAIL_ERR: 0
- GC_TAIL_DATA: 0
- GC_TAIL_START: 3 (ローカル終了時に未観測だったPeer Closeを追加受信)

### Q12. WS_WAIT_ERRの具体的なエラー種別
**0件** (PAUSE=0)。WS_WAIT_ERR 0/50。reply_error {}。

### Q13. WS_LATE_DATAまたはGC_TAIL_DATAは存在するか
**No**。WS_LATE_DATA 0, GC_TAIL_DATA 0。

### Q14. PAUSE=20でデータ欠損、DrainTimeout、異常なGC遅延が再発していないか
**No regressions**。transfer_ok 12/12, DrainTimeout 0, GC total 6.449ms。比較対象は今回の転送SHAとDrainTimeoutに限る。

### Q15. PAUSE=0とPAUSE=20で、セッション正常終了率に差があるか
- PAUSE=0: GC_AND_WS_OK 35/50 (70%), BOTH 50/50 (100%)
- PAUSE=20: GC_AND_WS_OK 5/12 (41.7%), BOTH 12/12 (100%)
BOTHは同等 (100%)。GC_AND_WS_OKはPAUSE=20で低い。試行数と条件が異なり、因果は未確定。

### Q16. half-close 10回すべてで逆方向262144 bytesの完全受信が成立したか
**Yes**。10/10, 262144 bytes, match=true, peer_close=true, no timeout。

### Q17. EIO_FIRST専用試験は成功したか
**Yes**。EIO_CLOSE_RX → WS_AFTER_EIO → WS_CLOSE_CALL → WS_SEND_OK → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → OK。

### Q18. 既定OFFの通常ビルドに回帰はないか
**No regression**。default build OK, git diff --check OK。

### Q19. 今回の修正で新たなタスク残留、デッドロック、Client参照残留、FDリークの可能性はないか
各試験は完了し、Case AでClientとWebSocketの最終Dropを50件観測した。
同一プロセスでのFD、RSS、Tokioタスク数の長期推移は未計測。リークの有無は未判定。

### Q20. R40.8をWS限定の実験構成として次の拡張試験へ進められるか
**Yes**。PAUSE=0 50/50 transfer, BOTH 50/50, NO_DATA_OBSERVED 50/50, DrainTimeout 0, half-close 10/10 + EIO_FIRST passed。WS限定の実験構成として十分。

## データ完全性の評価

- transfer_ok: 50/50 (100%, PAUSE=0), 12/12 (PAUSE=20)
- SHA256一致: 全件
- half-close: 262144 bytes完全受信 (10/10)
- FIFO残留: 0 (NO_DATA_OBSERVED 62/62)
- データ欠損: なし

## WebSocket正常終了の評価

- BOTH: 50/50 (100%, PAUSE=0), 12/12 (PAUSE=20) — 全試験で双方Close受信成功
- GC_AND_WS_OK: 35/50 (70%) + 5/12 (41.7%)
- WS_OK_PEER_NO_ACK: 6/50 + 3/12 — Peer Close先行でGC ACK不成立だがWebSocket終了は成立
- 正常終了2分類合計: 82% (PAUSE=0), 66.7% (PAUSE=20)

## 残存不具合

1. GC成功率70% (35/50)。残り15件はWriterTerminated (6) + TransportCancelled (5) + Closed (4)。
2. SendAfterClosing 5件: Case Cを含め7件。エラーとPeer Closeのログ順は一定でない。R40.7の11件から改善。
3. GC_UNRESOLVED 4件: GC ACK不成立で未解決。
4. CLOSE_INCOMPLETE_OR_ERRORはAで5件、Cで2件。全件SendAfterClosingで、双方Close受信は成立。
5. GC_TAIL_START 3件: A11、A20、A50でローカル終了後にPeer Closeを受信。GC_TAIL_TIMEOUT 0。

## R40.9の必要性と推奨案

R40.8でBOTH 50/50 (100%)を達成。残存課題:
- GC_AND_WS_OK 35/50 (70%) → Peer Close先行ケース (WS_OK_PEER_NO_ACK 6) のGC ACK改善
- SendAfterClosing 5件の削減
- PAUSE=20でのGC_AND_WS_OK率向上 (41.7%)

推奨: R40.9でPeer Close先行時のGC ACK処理改善とSendAfterClosing削減。

## GitHub証跡ディレクトリURL

docs/results/R40_8_GC/ (85 entries including pause0/, pause20/, half-close/)
Branch: fix/r40-8-peer-close-measured
Commit: ab59f8dc30d528339c57171fef36a5e63612fb5d
Evidence commit: ab59f8dc30d528339c57171fef36a5e63612fb5d
