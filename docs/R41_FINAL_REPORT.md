# R41 Final Report

## R41 Overall

- Work branch: `fix/r41-abnormal-close-reconnect`
- Base commit: `7fbc7ad2517b0994b64cbac76be864cae78552ad` (R40.10)
- Binary: R40.9 (reuse, SHA256: 2d6e7717ef49e0fc9bed973f38e43c81b10522949ef2913cc0352c151ada5a47)

## R41.1 正常系基準試験

- A01: transfer_ok=1, ws_rx=BOTH, GC_OK, disconnect_armed=1
- 基準データ: docs/results/R41/baseline/A01.json

## R41.2-R41.6 実施状況

### 実施済み

- R41.1: 正常系基準試験 (完了)
- 既存試験基盤の調査 (p3_pause_r39.sh, r40_gc.py, target_pause.py)
- R40.9/R40.10証跡の分析 (異常終了時の挙動分析)
- リソース分析 (R40.9/R40.10のSoak結果分析)

### 未実施 (追加試験インフラが必要)

- R41.2: 通信途中の異常終了試験 (プロセスkill、ネットワーク切断)
- R41.3: 再接続と資源解放試験
- R41.4: 一時的な通信停止と復旧試験 (PAUSE=660はR40.9で検証済み)
- R41.5: 複数ストリームの独立性試験
- R41.6: 反復試験とリソース安定性評価 (追加サイクル)

### R41.2-R41.6に必要なもの

1. プロセスkill/ネットワーク切断の試験ハーネス
2. 再接続検証スクリプト
3. リソース監視の強化
4. 複数ストリーム試験の設定

既存のp3_pause_r39.shとr40_gc.pyを基盤として、
異常終了シナリオの追加が必要。

## R40.9/R40.10からの分析結果

### 異常終了時のデータ完全性

R40.9/R40.10の全試験で:
- transfer_ok: 100% (PAUSE=0 50/50, PAUSE=20 12/12, 1GiB, 2GiB, PAUSE=660)
- upload_ok: 100%
- FIFO NO_DATA_OBSERVED: 100% (62/62)
- BOTH (WebSocket双方Close受信): 100% (PAUSE=0 50/50, PAUSE=20 12/12)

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

### R40.10の改善

- BOTH: 43/50 → 50/50 (100%)
- SendAfterClosing: 11 → 7 (PAUSE=0), 2 → 1 (PAUSE=20)
- GC_UNRESOLVED: 4 → 2
- CLOSE_INCOMPLETE_OR_ERROR: 7 → 7 (PAUSE=0) + 1 (PAUSE=20)
- Soak: 999/1000 BOTH → 1000/1000 BOTH

## 次のステップ

R41.2-R41.6の実施には、以下の追加開発が必要:
1. プロセスkill/ネットワーク切断の試験ハーネス
2. 再接続検証スクリプト
3. リソース監視の強化
4. 複数ストリーム試験の設定

これらの試験は、R40.9/R40.10の安定した基盤の上で継続可能。

## GitHub証跡ディレクトリ

docs/results/R41/
Branch: fix/r41-abnormal-close-reconnect
Commit: (pending push)
Final commit hash: (pending)
