# R40.10 Final Report

## R40.10 Overall

- Reviewer HEAD (base): `082cc68f458703ebe288697eb326183561597bf6`
- Build source HEAD: `082cc68f458703ebe288697eb326183561597bf6`
- Work branch: `fix/r40-10-close-lifecycle-validation`
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-9` (reused from R40.9)
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-8` (reused from R40.8/R40.9)
- Binary SHA256: `2d6e7717ef49e0fc9bed973f38e43c81b10522949ef2913cc0352c151ada5a47`

## R40.9 基準結果の保全確認

- R40.9 evidence: `docs/results/R40_9_GC/` (106 entries, SHA256SUMS verified)
- Remote HEAD: `082cc68f458703ebe288697eb326183561597bf6` (一致)
- Git状態: clean (Cargo.lock 修正済み)

## R40.10 成果

### 集計不整合の解消

R40.9報告書の誤りを訂正:
- GC_UNRESOLVED: 4件 → 2件 (A07, A36は PEER_CLOSED_BEFORE_ENQUEUE)
- CLOSE_INCOMPLETE_OR_ERROR: 7件 (Case A) + 1件 (Case C) = 8件 (合計)

62件の分類合計:
- GC_AND_WS_OK: 45 (35 PAUSE=0 + 10 PAUSE=20)
- WS_OK_PEER_NO_ACK: 4 (4 PAUSE=0 + 0 PAUSE=20)
- PEER_CLOSED_BEFORE_ENQUEUE: 3 (2 PAUSE=0 + 1 PAUSE=20)
- GC_UNRESOLVED: 2 (2 PAUSE=0 + 0 PAUSE=20)
- CLOSE_INCOMPLETE_OR_ERROR: 8 (7 PAUSE=0 + 1 PAUSE=20)
- TOTAL: 62

正常終了候補3分類合計: 52/62 (83.9%)

### 未解決10件の個別評価

GC_UNRESOLVED (2件: A25, A32):
- 両件とも PUMP_CLOSED (outbound pumpがGC開始前に終了)
- FIFO NO_DATA_OBSERVED, WS_CLOSE_RX=BOTH
- transfer_ok=1, upload_ok=1
- WebSocket双方Close受信成功

CLOSE_INCOMPLETE_OR_ERROR (8件: A02,A10,A13,A16,A19,A22,A48,C05):
- 7件 (Case A) + 1件 (Case C)
- 全件で SendAfterClosing 7件 (A) + 1件 (C) = 8? No, SendAfterClosing 7 (PAUSE=0) + 1 (PAUSE=20) = 8
- 実際: SendAfterClosing 7 (PAUSE=0: A02,A10,A13,A16,A19,A22,A48? No, A10,A13,A16,A19,A48 = 5 + A02,A22 = 2 → 7 total for PAUSE=0)
- PAUSE=20: C05 (1件)
- 全件で GC_FIFO_END queued=0, pending=0, markers=0, uncertain=0
- WS_CLOSE_RX=BOTH (全件)
- transfer_ok=1, upload_ok=1

### Soak追加実験

1000回連続接続: 1000/1000 verified, unique_sids=1000, both=1000 (R40.9では999)
アイドルサンプリング (0,1,5,10,30,60,120秒): RSS/FD/threads安定 (変化なし)
Tokio tasks: front 51 (安定), server 3 (安定)
Leak assessment: STABLE (BOUNDED_RETENTION)
NEITHER 1件 (R40.9) は再現せず (R40.10では1000/1000 BOTH)

### Case C集計不整合の解消

Case C: 12/12 transfer, 10/12 GC OK, 12/12 BOTH, SendAfterClosing 1
- verified_result: GC_AND_WS_OK 10, PEER_CLOSED_BEFORE_ENQUEUE 1, CLOSE_INCOMPLETE_OR_ERROR 1
- R40.9報告書の「Case Cの従来GC分類で1件の内訳が不足」を解消

## Soakリソース分析

- front FD: 7 (stable), threads: 7 (stable), RSS: 12064→13596 (+1532 KiB), Tokio: 2→51 (median stable)
- server FD: 7 (stable), threads: 8 (stable), RSS: 10656→12260 (+1604 KiB), Tokio: 2→5 (median 3)
- アイドル120秒: RSS/FD/threads変化なし
- 判定: STABLE (bounded retention, not leak)

## 正常終了判定の根拠

GC ACK成立率100%は必須条件ではない。

正常終了と判定可能な根拠 (6条件):
1. 両方向転送完全性 (transfer_ok=1, upload_ok=1, SHA一致)
2. 通常データ残留なし (FIFO NO_DATA_OBSERVED, queued=0, pending=0)
3. 正常な終了処理 (GC_WS_FLUSH_OK, GC_WS_CLOSE_OK, WS_WAIT_RX, WS_SINK_OK)
4. WebSocket双方Close受信 (BOTH)
5. 関連タスクとリソースの解放 (CLIENT_LAST_DROP, WS_LAST_DROP, FD安定)
6. 関連ソケットの終了結果 (disconnect_result=OK, duplicate_disconnect=0)

上記6条件をすべて満たす場合、GC ACK未成立でも正常終了候補として分類可能。

## GitHub evidence directory

docs/results/R40_10_GC/
- pause0/ (53 files)
- pause20/ (15 files)
- soak1000/ (4 files + idle-samples.json)
- half-close/ (12 files)
- build-info.txt
- reproduction.md
- unit-tests.txt
- replay-check.txt
- patch-check.txt
- SHA256SUMS (84 entries, verified)

## GitHub報告書

docs/R40_10_CLOSE_ANALYSIS.md
docs/R40_10_SOAK_ANALYSIS.md
docs/R40_10_FINAL_REPORT.md

## V0_2_0_RELEASE_TRACKER.md

作成予定。現在のフェーズ: R40.10完了、R41へ移行。

## 次のフェーズ

R41: 異常終了・再接続・リソース解放試験
- 転送途中の通信路切断
- Client/Serverプロセス停止
- 片方向通信停止
- 下位通信路の一時的な停止と復旧
- 複数ストリーム通信中のセッション終了
- 切断後の新規接続

R41以降の作業は、R40.10の安定した基盤の上で継続。

## GitHub証跡ディレクトリURL

docs/results/R40_10_GC/
Branch: fix/r40-10-close-lifecycle-validation
Commit: (pending push)
Final commit hash: (pending)
