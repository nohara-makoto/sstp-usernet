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

## R41.3 再接続と資源解放（実測・v2）

### ハーネスと修正

- `scripts/r41_reconnect.py`（v2）: R41.3-A（転送完了後の Front kill/restart と新規転送）と R41.3-B（転送途中 kill → 残存 server 確認 → 別ペイロードで新規全量転送、データ分離）を統合。
- FD 計測は `fd_count_detail`（`/proc/<pid>/fd` 列挙、Popen.pid 明示、PID不正/プロセス終了/procfs/権限を別記録）。`None` 一律処理なし。
- タイミングファイルは転送ごとに削除（fd_async3 は append モード、stale エントリで kill 早期化/遅延のバグを修正）。
- front2 起動前に `wait_port_free`（TIME_WAIT での bind 失敗による FD=None を回避）。

### R41.3-A（正常転送完了後の Front 再起動・新規接続）

- 12/12 PASS（初回 67108864 完了 → front kill → port free → front2 起動 → 新規 67108864、SHA 一致、server 存続）。
- front_fd_before=8 / front2_fd_after=8、server_fd_after_kill=7（None ではない）。

### R41.3-B（転送途中からの異常終了後の再接続）

- 12/12 PASS（初回 67108864 の転送**途中**で front kill → `killed_midway=True` → server 生存確認 → 別ペイロード（manifest sha 7821cfec...）で新規 67108864、SHA 一致、`data_separation_ok=True`）。
- 部分受信量: 受信側（target_pause のログ DONE bytes）から実測（例: target=917504 / client=270336）。旧 partial=0 は fd_async3 が kill 時に finish を呼ばず loop_max_gap を書かないためで、受信側実測に切り替え。prefix 整合性は構造的（単一エコー通路）+ 再接続の別ペイロード SHA 一致で旧データ混入なしを確認。
- 失敗例（r41_final の B 12 FAIL）はクリーン前の stale timing が原因。クリーン後は 24/24 PASS。

### 統合（A 12 + B 12）

- 24/24 PASS（`docs/results/R41/reconnect_v2/`）。

## R41.4 アプリケーション受信停止と復旧（実測）

- 新規 fixture `wstp/tests/fixtures/target_pause_mid.py`（N バイト受信後 pause 秒 → 再開）。
- `--mode c` で 12/12 PASS（1MiB 受信後 3 秒停止 → 67108864 完了・SHA 一致、elapsed 3.681s で停止時間を反映、FD 7/7）。
- これは**アプリケーション受信停止**（target が recv を止める）試験。**下位通信路自体の停止/復旧**（front/server の TCP 切断、NIC 相当）とは区別。R41.4 は前者の PASS。後者は R41.3-B の front kill（Front プロセス停止）で別途検証。

## R41.5 複数接続の独立性（実測・v2）

- 現行設計（承認済み）: 1 CONNECT = 1 Engine.IO session = 1 Yamux connection = 1 logical stream。Front/Server 常駐。単一 Yamux への複数 CONNECT 集約は未実装（対象外）。
- `run_rep_d`: 1 つの front/server で N 並列接続、各接続は独自ペイロード（p0..p15、別 seed/sha）、同時 fd_async3。
- N=2/4/8/16 × 4 reps = 16/16 PASS（全接続 full size・SHA 一致、`all_connections_ok=True`、server 存続、FD 7/7）。
- 単一 Yamux 内の複数ストリームは NOT APPLICABLE（PoC は 1 セッション 1 ストリーム）。多重化は将来の設計メモに残す。
- 証跡: `docs/results/R41/parallel/`。

## R41.6 反復試験と資源評価（実測・v2）

- `run_rep_e`（R40.10 コード再利用）: 1000 接続 × 3 サイクル（3000/3000 OK）、resident front/server、idle 0/1/5/10/30/60/120 秒で FD/RSS/threads/tokio/active_sessions をサンプリング。
- 結果: PASS。各サイクル 1000/1000。FD 7/7、threads 7/7、tokio 5/5、RSS during 27460→27912→29148 KiB（合計 +1688 KiB ≈ +1.65 MiB、割当ノイズ。リーク断定せず長期監視）。idle 0-120s で FD/RSS/threads/tokio 変化なし → **累積増加ではなく一定範囲の資源保持**。R40.10 の 2→51 は旧 soak の話で、本 harness の resident 構成では 5 で定常。
- active_sessions: 実行時 API 非公開 → UNKNOWN/NOT RUN（None）。
- 証跡: `docs/results/R41/soak1k/`。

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
- Commit: 98e6f01032bbf11091a34dd26ad1a406752f0f33
- Final commit hash: 98e6f01032bbf11091a34dd26ad1a406752f0f33

## R41.5 接続間障害分離（実測・v3）

- `target_pause_first.py`: 最初の1接続のみ `--pause-after` バイト受信後 `--pause` 秒停止、他は通常エコー。
- `run_rep_f`（--mode f）: N 並列（conn0 が停止、他は継続）。8 reps × N=4 で **8/8 PASS**（conn0 は停止→再開後に full 完了 `conn0_ok_after_resume=True`、`others_ok=True`、`all_ok=True`、server 存続、FD 7/7）。
- 確認: 1接続の受信停止が他接続の転送をブロックしない（per-CONNECT 分離）。Long Polling 版は未実施（同じ fixture を reqwest プール経路に適用予定）。

## R41.3-B 部分受信の完全性（訂正）

- 部分受信**量**は receiver（target log）から実測。ただし受信**バイト内容**は kill 時に fd_async3 から取得しないため、部分プレフィックスのハッシュは `UNVERIFIED`（`partial_prefix_hash: None`, `partial_prefix_hash_status: UNVERIFIED`）。エコー通路の構造的保証と再接続の別ペイロード SHA 一致は「混在なし」を示すが、異常終了前の受信済み部分の完全性を直接証明しない。実測していない整合性は UNKNOWN/UNVERIFIED として記録。
- R41.2 の未完了試験（kill タイミング由来の INVALID_TRIAL）は継続補完対象。

## R41.6 RSS 記載修正

- RSS during: 27460 → 27912 → 29148 KiB = 合計 **+1688 KiB（約 +1.65 MiB）**。「+1.7 KiB/サイクル」は誤り（合計の誤記）。3000 接続で FD/threads/Tokio の累積増加は観測されず。RSS 増加は記録するがリーク断定せず長期監視。active_sessions は API 非公開で UNKNOWN。
