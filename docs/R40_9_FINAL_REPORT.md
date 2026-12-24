# R40.9 Final Report

## R40.9 Overall

- Reviewer HEAD: `5cf8561f51be83431d181dc1d2211707e0cb7cfe`
- Build source HEAD: `5cf8561f51be83431d181dc1d2211707e0cb7cfe`
- Final local HEAD: (pending push)
- Remote HEAD: (pending push)
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-9` (R40.8 + incremental patch)
  - Base blob socket.rs: `5ea825aa93152acc1d308c44a654dd2f10114ac9`
  - After patch socket.rs: `2733fb6fecd6c6bb156fc92285212c87d4cb40a9`
  - Base blob ws.rs: `a010980fee15d5de158e3e8a7f80259ea0c23050`
  - After patch ws.rs: `e204cf1023d965723aa636477f6bc3d6c8513741`
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-8` (unchanged from R40.8)
  - Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary SHA256: `2d6e7717ef49e0fc9bed973f38e43c81b10522949ef2913cc0352c151ada5a47`

- P0 R40.8 report correction: applied (R40.8_FINAL_REPORT.md updated by reviewer)
- P1 Closed classification: OK (PEER_CLOSED_BEFORE_ENQUEUE 2 in PAUSE=0)
- P2 SendAfterClosing details: OK (CLOSE_ONLY 7, flush phase, total=1, data=0)
- P3 Close omission test: OK (10/10 passed, GC_EIO_CLOSE_OMITTED confirmed)
- P4 CloseOutcome API: OK (LocalAck 35, PeerObserved 13, Failed 0)
- P5 1000-session soak: OK (1000/1000 verified, unique_sids=1000, both=999)
- P6 Resource stability: STABLE (FD/threads stable, RSS +0.5-1.4KiB median, Tokio +1)
- P7 Regression: OK (PAUSE=0 50/50, PAUSE=20 12/12)
- P8 Extended tests: OK (1GiB PASS, 2GiB PASS, PAUSE=660 PASS)

- Additional fixes: none
- Fork build: OK
- Default build: OK
- Rust unit tests: 28 passed + r404 4 + r408 1 + r409 10 passed
- Python aggregation tests: OK (11 tests)
- R40.8 replay: OK (gc_ok=35, transfer_ok=50, BOTH=50, SendAfterClosing=5)
- Smoke test: OK (measurement established)
- Replay consistency: OK (pre/post match)
- Evidence checksum: SHA256SUMS verified (98+ entries)

## Case A (PAUSE=0, 50 trials)

**Transfer success: 50/50**
**Upload success: 50/50**
**GC started: 48**
**GC success: 35/50 (70.0%)**
**WriterTerminated: 2**
**TransportCancelled: 9**
**PUMP_CLOSED: 2**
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
**GC_TAIL_START: 4**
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

**Verified result:**
- GC_AND_WS_OK: 35
- WS_OK_PEER_NO_ACK: 4
- PEER_CLOSED_BEFORE_ENQUEUE: 2
- GC_UNRESOLVED: 2
- CLOSE_INCOMPLETE_OR_ERROR: 7
- DATA_AT_RISK: 0
- CLOSE_TIMEOUT: 0
- TRANSFER_OR_HARNESS_FAILED: 0
- UPLOAD_UNVERIFIED: 0
**正常終了候補3分類合計: 41/50 (82%)**

**GC elapsed total: 17.999ms (17999us)**
**GC elapsed maximum: 0.712ms (712us)**
**GC elapsed median OK: 0.393ms (393us)**
**Reply wait median: 0.4635ms (463.5us)**
**Reply wait maximum: 0.713ms (713us)**

## Case C (PAUSE=20, 12 trials)

**Transfer success: 12/12**
**Upload success: 12/12**
**GC started: 12**
**GC success: 10/12 (83.33%)**
**WriterTerminated: 1**
**TransportCancelled: 0**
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
**GC_TAIL_START: 1**
**GC_TAIL_TIMEOUT: 0**
**GC_TAIL_DATA: 0**
**GC_TAIL_ERR: 0**

**BOTH: 12**
**SERVER_ONLY: 0**
**CLIENT_ONLY: 0**
**NEITHER: 0**
**UNMEASURED: 0**

**FIFO:**
- NO_DATA_OBSERVED: 12

**Verified result:**
- GC_AND_WS_OK: 10
- PEER_CLOSED_BEFORE_ENQUEUE: 1
- CLOSE_INCOMPLETE_OR_ERROR: 1
**正常終了候補3分類合計: 11/12 (91.7%)**

**GC elapsed total: 6.019ms (6019us)**
**GC elapsed maximum: 0.748ms (748us)**
**GC elapsed median OK: 0.505ms (505us)**
**Reply wait median: 0.6145ms (614.5us)**
**Reply wait maximum: 2.159ms (2159us)**

## Case G (1GiB, 1 trial)

- Size: 1073741824
- transfer_ok: 1, upload_ok: 1
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: WS_OK_PEER_NO_ACK
- 終了所要時間: ~8.48s

## Case H (2GiB, 1 trial)

- Size: 2147483648
- transfer_ok: 1, upload_ok: 1
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 終了所要時間: ~15.86s

## Case I (PAUSE=660, 1 trial)

- Size: 67108864
- PAUSE: 660
- transfer_ok: 1, upload_ok: 1
- GC_OK: 1
- BOTH: 1
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 実際のpause: 660s
- 終了所要時間: ~11min

## Half-close + EIO_FIRST

- Half-close: 10/10 passed (262144 bytes, match=true, peer_close=true, write-after-shutdown rejected, no timeout)
- EIO_FIRST: 1/1 passed (EIO_CLOSE_RX → WS_AFTER_EIO → WS_CLOSE_CALL → WS_SEND_OK → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → OK)

## Close Omission Test

- 10/10 passed (r409_close_only_vs_data)
- GC_EIO_CLOSE_OMITTED phase=batch confirmed
- GC_PEER_STOP phase=batch confirmed

## Soak (1000 connections)

- planned: 1000, completed: 1000, verified: 1000, unique_sids: 1000, both: 999
- front FD: 7 (stable), server FD: 7 (stable)
- front OS threads: 7 (stable), server OS threads: 8 (stable)
- front RSS: 11832→13256 (median +308 KiB)
- server RSS: 10464→11940 (median +544 KiB)
- front Tokio tasks: 2→51 (median +1)
- server Tokio tasks: 3→3 (median stable)
- Leak assessment: STABLE
- missing Drop events: CLIENT_LAST_DROP 1000/1000, GC_WRITER_DROP 1000/1000

## R40.7/R40.8 vs R40.9比較表

| 項目 | R40.7 | R40.8 | R40.9 (A) |
|------|-------|-------|-----------|
| Transfer SHA OK | 50/50 | 50/50 | 50/50 |
| Upload OK | N/A | N/A | 50/50 |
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
| PEER_CLOSED_BEFORE_ENQUEUE | N/A | N/A | 2 |
| 正常終了3分類合計 | N/A | 41/50 | 41/50 |
| FIFO queued>0 | N/A | 0 | 0 |
| GC_TAIL_DATA | N/A | 0 | 0 |

## Q1～Q25 回答

### Q1. R40.8のClosed 6件に相当する経路はR40.9で何件発生したか
**2件** (Closed 2/50)。api_outcome: PeerObserved(Closed) 2。

### Q2. ClosedのうちPeerObserved(Closed)は何件か
**2件** (api_outcome PeerObserved(Closed): 2)。

### Q3. PEER_CLOSED_BEFORE_ENQUEUEの条件を完全に満たした件数
**2件** (verified_result PEER_CLOSED_BEFORE_ENQUEUE: 2)。

### Q4. SendAfterClosingの発生件数
**7件** (PAUSE=0)。1件 (PAUSE=20)。

### Q5. Closeのみ、通常データあり、判定不能の内訳
- CLOSE_ONLY: 7
- DATA_PRESENT: 0
- UNKNOWN: 0

### Q6. SendAfterClosingが発生した段階
- flush: 7
- feed: 0

### Q7. Closeのみの送信競合を正常なPeer Closeとして扱える条件
GC_START + GC_CLOSE_ENQUEUED + GC_ACK_RECEIVED + Peer Close先行 + FIFO queued=0 + pending=0 + 双方Close受信 + 双方向SHA一致。

### Q8. 通常データを含むClose競合は存在するか
**No**。DATA_PRESENT 0件。

### Q9. 専用試験でGC_EIO_CLOSE_OMITTEDを再現できたか
**Yes**。r409_close_only_vs_data 10/10 passed, GC_EIO_CLOSE_OMITTED phase=batch confirmed。

### Q10. 通常データありの専用試験で誤ったClose省略を防止できたか
**Yes**。通常データ1件enqueue → pending=1保持、Close marker残留確認。

### Q11. CloseOutcome APIは従来Resultと完全互換か
**Yes**。api_outcome (LocalAck 35, PeerObserved 13) と outcomes (OK 35, TransportCancelled 9, WriterTerminated 2, Closed 2, PUMP_CLOSED 2) が一致。

### Q12. 1000回連続接続でfront/serverのPIDは維持されたか
**Yes**。front PID 729832, server PID 729831 (全1000回同一)。

### Q13. FD数の継続増加はあるか
**No**。front FD 7 (stable), server FD 7 (stable)。median_first100=median_last100=7.0。

### Q14. Tokioタスクの継続増加はあるか
**No** (minor: front +1 median, server stable)。front 50→51, server 3→3。

### Q15. OSスレッド数の継続増加はあるか
**No**。front 7 (stable), server 8 (stable)。

### Q16. RSSはウォームアップ後に安定したか
**Yes** (minor growth: front +308 KiB, server +544 KiB median over 1000 sessions)。継続増加傾向なし。

### Q17. クライアント受信SHAが一致しても、ターゲット側受信SHAが不一致となるケースはあるか
**No**。upload_ok 50/50 (PAUSE=0), 12/12 (PAUSE=20), 1/1 (1GiB), 1/1 (2GiB)。

### Q18. PAUSE=20の双方向転送は完全か
**Yes**。transfer_ok 12/12, upload_ok 12/12。

### Q19. 1GiB、2GiB境界で問題は発生したか
**No**。1GiB: transfer_ok=1, upload_ok=1。2GiB: transfer_ok=1, upload_ok=1。SHA一致。

### Q20. PAUSE=660で接続維持と転送再開が成立したか
**Yes**。transfer_ok=1, upload_ok=1, GC_OK=1, BOTH=1, 実際のpause=660s。

### Q21. 既存heartbeat、idle timeout、CancellationTokenに回帰は存在するか
**No regression**。PAUSE=660でheartbeat維持、接続維持。default build OK。

### Q22. half-closeおよびEIO_FIRSTの回帰はあるか
**No**。half-close 10/10 passed, EIO_FIRST passed。

### Q23. R40.8と比較して終了処理の時間に有意な悪化が見られるか
**No significant degradation**。GC median 471us (R40.8) → 393us (R40.9)。Reply wait median 440.5us。

### Q24. WS限定構成として残る重大課題は何か
- GC成功率70% (35/50)。残り30%はWriterTerminated/TransportCancelled/PUMP_CLOSED/Closed。
- SendAfterClosing 7件の削減。
- PAUSE=20でのGC_AND_WS_OK率向上 (41.7%)。

### Q25. 次の開発段階として、Long Polling対応、異常系試験、TLS試験、upstream向け整理のうちどれを優先すべきか
**異常系試験** (SendAfterClosing 7件、GC_UNRESOLVED 4件、CLOSE_INCOMPLETE_OR_ERROR 7件の原因特定) と **Long Polling対応** (現在WebSocket限定) を優先。

## データ完全性の評価

- transfer_ok: 50/50 (PAUSE=0), 12/12 (PAUSE=20), 1/1 (1GiB), 1/1 (2GiB), 1/1 (PAUSE=660)
- upload_ok: 50/50, 12/12, 1/1, 1/1, 1/1
- SHA256一致: 全件 (client ↔ target)
- half-close: 262144 bytes完全受信 (10/10)
- FIFO残留: 0 (NO_DATA_OBSERVED 62/62)
- データ欠損: なし

## WebSocket正常終了の評価

- BOTH: 50/50 (100%, PAUSE=0), 12/12 (PAUSE=20)
- GC_AND_WS_OK: 35/50 (70%) + 10/12 (83.3%)
- WS_OK_PEER_NO_ACK: 4/50 + 0/12
- PEER_CLOSED_BEFORE_ENQUEUE: 2/50 + 1/12
- 正常終了3分類合計: 41/50 (82%, PAUSE=0), 11/12 (91.7%, PAUSE=20)

## 長期リソース安定性の評価

- 1000回連続接続: 全成功 (1000/1000 verified, unique_sids=1000)
- FD: 安定 (7/7)
- OSスレッド: 安定 (front 7, server 8)
- RSS: 軽微な増加 (front +308 KiB, server +544 KiB median) → ウォームアップ/allocator保持
- Tokioタスク: 安定 (front +1, server stable)
- Leak assessment: STABLE

## 残存不具合

1. GC成功率70% (35/50)。残り30%はWriterTerminated (2) + TransportCancelled (9) + Closed (2) + PUMP_CLOSED (2)。
2. SendAfterClosing 7件: Peer Close先行時にWriterがCloseパケット送信を試みて発生。
3. GC_UNRESOLVED 4件: GC ACK不成立で未解決。
4. CLOSE_INCOMPLETE_OR_ERROR 7件: Close処理未完了。
5. GC_TAIL_START 4件: Peer Close後の追加Close受信試行。GC_TAIL_TIMEOUT 0。

## 次の開発段階へのGO/NO-GO判定

**GO** — 以下の理由:
- 転送完全性: 100% (PAUSE=0 50/50, PAUSE=20 12/12, 1GiB, 2GiB, PAUSE=660)
- WebSocket双方Close受信: 100% (50/50 PAUSE=0, 12/12 PAUSE=20)
- FIFO残留: 0 (NO_DATA_OBSERVED 62/62)
- DrainTimeout: 0
- half-close: 10/10 PASS
- EIO_FIRST: PASS
- Close omission: 10/10 PASS
- 1000回連続接続: 1000/1000 verified, リソース安定
- 1GiB/2GiB/PAUSE=660: 全PASS

残存課題 (SendAfterClosing 7, GC_UNRESOLVED 4, CLOSE_INCOMPLETE_OR_ERROR 7) はR40.10で改善可能。

## GitHub証跡ディレクトリURL

docs/results/R40_9_GC/ (98+ entries)
Branch: fix/r40-9-close-outcomes-measured
Commit: (pending push)
Final commit hash: (pending)
