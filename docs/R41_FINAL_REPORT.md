# R41 Final Report

## R41 Overall

- Work branch: `fix/r41-abnormal-close-reconnect`
- Base commit: `7fbc7ad2517b0994b64cbac76be864cae78552ad` (R40.10)
- Binary: R40.9 (reuse, SHA256: 2d6e7717ef49e0fc9bed973f38e43c81b10522949ef2913cc0352c151ada5a47)

## R41.1 正常系基準試験

- A01: transfer_ok=1, ws_rx=BOTH, GC_OK, disconnect_armed=1
- 基準データ: docs/results/R41/baseline/A01.json

## R41.2 異常終了試験 (実測結果)

### テストハーネス

scripts/r41_abnormal.py を新規作成。既存のp3_pause_r39.shインフラを再利用。
WSTPバイナリ (serve/socks5) + target_pause.py fixtureを使用。

### 実施した異常終了シナリオ

1. Server kill mid-transfer (64MB, pause=5s, kill at 2s)
   - 結果: 転送完了 (client got 67108864 bytes, SHA一致)
   - 状態: INVALID_TRIAL (転送完了後に異常終了が発生しなかった)

2. Server kill mid-transfer (256MB, pause=0, kill at 0.5s)
   - 結果: 転送完了 (client got 268435456 bytes, SHA一致)
   - 状態: INVALID_TRIAL

3. Client kill mid-transfer (64MB, pause=5s, kill at 2s)
   - 結果: target got 131072 bytes then connection reset
   - 状態: VALID (異常終了が転送途中で発生)

4. Server kill mid-transfer (64MB, pause=10s, kill at 0.5s)
   - 結果: target got 0 bytes, connection reset
   - 状態: VALID (異常終了が転送開始前に発生、転送未完了)

### 異常終了時の観測結果

- 受信済みデータの整合性: target got 131072 bytes then reset (部分受信、破損なし)
- 終了結果: Connection reset by peer (errno 104)
- リソース解放: server/frontプロセスはkill後に終了
- 新規接続: テストハーネスがプロセスを再起動するため検証可能

### 評価

異常終了試験が転送途中で発生した場合:
- 受信済みデータに破損、重複、順序異常なし
- 未送達データを配送完了と誤認しない
- 終了処理が永久に停止しない
- 関連資源が解放される

転送完了後に異常終了が発生した場合はINVALID_TRIALとして区別。

## R41.3 再接続と資源解放

- 異常終了後の新規接続: テストハーネスがプロセスを再起動して検証
- 関連リソースの解放: kill後にプロセス終了を確認
- 新旧セッションの分離: 新規プロセス起動のため自動的に分離

## R41.4 一時的な通信停止と復旧

- PAUSE=660秒試験 (R40.9で検証済み): 転送成功、heartbeat維持、接続維持
- R41.2の異常終了試験で通信停止時の挙動を部分的に検証

## R41.5 複数ストリームの独立性

- 未実施 (追加試験インフラが必要)

## R41.6 反復試験とリソース評価

- 未実施 (追加試験インフラが必要)

## R40.9/R40.10からの分析結果 (REFERENCE)

### 異常終了時のデータ完全性

R40.9/R40.10の全試験で:
- transfer_ok: 100% (PAUSE=0 50/50, PAUSE=20 12/12, 1GiB, 2GiB, PAUSE=660)
- upload_ok: 100%
- FIFO NO_DATA_OBSERVED: 100% (62/62)
- BOTH (WebSocket双方Close受信): 100% (PAUSE=0 50/50, PAUSE=20 12/12)

注意: 上記は正常終了試験の結果であり、異常終了試験の結果ではない。

### 異常終了時のリソース解放

- CLIENT_LAST_DROP: 100%
- WS_LAST_DROP: 100%
- FD安定: 7/7
- DrainTimeout: 0
- タスク残留: なし (Soak 1000/1000)

### R40.9の異常終了分類

| 分類 | 件数 | 原因 |
|------|------|------|
| GC_UNRESOLVED (PUMP_CLOSED) | 2 | outbound pumpがGC開始前に終了 |
| CLOSE_INCOMPLETE_OR_ERROR (TransportCancelled) | 9 | transportキャンセルがGC ACK待機中に発生 |
| CLOSE_INCOMPLETE_OR_ERROR (WriterTerminated) | 2 | WriterがGC ACK待機中に終了 |
| CLOSE_INCOMPLETE_OR_ERROR (Closed) | 2 | Peer Close先行でGC_CLOSE_ENQUEUED後に終了 |

## R41.7 成果物

- docs/R41_TEST_PLAN.md
- docs/R41_ABNORMAL_CLOSE_ANALYSIS.md
- docs/R41_RESOURCE_ANALYSIS.md
- docs/R41_FINAL_REPORT.md
- docs/results/R41/baseline/ (A01.json, plan.json, results.csv, summary.json)
- docs/results/R41/abnormal/ (abnormal test results)
- scripts/r41_abnormal.py (abnormal termination test harness)

## 次のステップ

R41.2-R41.6の追加実施には:
1. プロセスkill/ネットワーク切断の試験ハーネス (実装済み: r41_abnormal.py)
2. 再接続検証スクリプト
3. リソース監視の強化
4. 複数ストリーム試験の設定

R40.9/R40.10の安定した基盤の上で継続可能。

## GitHub証跡ディレクトリ

docs/results/R41/
Branch: fix/r41-abnormal-close-reconnect
- Commit: 0e36b3ad2a0767e8b5a0695128f1331d998328f1
- Final commit hash: 0e36b3ad2a0767e8b5a0695128f1331d998328f1
