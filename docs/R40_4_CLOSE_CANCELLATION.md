# R40.4 Writer終了時のACK待機修正・Transport Error詳細計測・50回再試験

## ビルド構成

- Reviewer HEAD: `0fe29d63bcc79e1321e196b721ee1d93346f8df5`
- Base commit (R40.3): `36f7aba02460856979c192ff6885e62e4bb096f7`
- Work branch: `fix/r40-4-close-cancellation-measured`
- Fork: `/home/makoto/wstp-work/forks/socketioxide-r40-4` (base `cf4a60d`, R38 + cumulative R39 patch)
- Applied patches (in order):
  1. `patches/R38-engineioxide-control-priority.patch`
  2. `patches/R39-engineioxide-graceful-close.patch` (R40.4 cumulative version)
- Rust focused tests: 4 passed (r404_writer_already_gone, r404_ack_and_exit_races, r404_real_deadline, r404_read_error_types)
- Python test_r40_gc.py: OK
- Cargo features: `x3m,yamux-poc,client-bin`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-4`
- Binary SHA256: `ded2e4f5c417573857f007fe92e1be20dcb1153f106833459f209f27c8e9f9f7`
- Default build regression: OK
- `git diff --check`: OK

## Reviewer版からの変更箇所

なし（コンパイルエラーなし、計測コード変更なし）。

## R40.3との比較

| 項目 | R40.3 | R40.4 |
|------|-------|-------|
| Transfer SHA OK | 50/50 | 50/50 |
| GC OK | 15/50 | 14/50 |
| GC started | 39 | 41 |
| DrainTimeout | 20 | 0 |
| Closed | 4 | 0 |
| PUMP_CLOSED | 11 | 9 |
| WriterTerminated | 0 | 23 |
| TransportCancelled | 0 | 4 |
| Early exit with sender | 20 | 0 |
| GC total elapsed | 200.031s | 7.465s |
| GC max elapsed | 10.003s | 0.538s |
| Median GC OK | 338us | 336.5us |

注: R40.3のGC total elapsedには20件の10秒待機が含まれる。R40.4では不要な待機が解消され、GC total elapsedが7.465sに削減。

## 50件の実測結果

| 項目 | 値 |
|------|----|
| planned | 50 |
| transfer_ok | 50/50 (100%) |
| gc_ok | 14/50 (28.0%) |
| gc_started | 41 |
| harness_ok | 50 |
| gc_elapsed_samples | 41 |
| gc_total_us | 7465 |
| gc_max_us | 538 |
| median_gc_us | 336.5 |

### Outcomes

| outcome | 件数 |
|---------|------|
| OK | 14 |
| PUMP_CLOSED | 9 |
| TransportCancelled | 4 |
| WriterTerminated | 23 |

DrainTimeout: 0件（R40.3の20件から完全解消）

### 追加集計項目

| 項目 | 値 |
|------|----|
| timed_writer_sessions | 50 |
| writer_cancelled | 34 |
| writer_errors | 2 (AlreadyClosed: 2) |
| writer_revision | R40.4: 50 |
| pump_closed | 9 |
| early_exit_with_sender | 0 |
| stop_phase | enqueue: 25, ack: 2 |
| timeout_last_stage | {} (DrainTimeout 0件) |
| timeout_early_exit | {} |
| timeout_sender_held | {} |

## Transport Read Error 集計

| read_kind | 件数 |
|-----------|------|
| ResetWithoutClosingHandshake | 50 |

io_kind: {} (Io以外)
os_code: {}

read_phase:
- NO_ACK: 36
- POST_ACK: 14

read_by_result:
- OK/ResetWithoutClosingHandshake/POST_ACK: 14
- PUMP_CLOSED/ResetWithoutClosingHandshake/NO_ACK: 9
- TransportCancelled/ResetWithoutClosingHandshake/NO_ACK: 4
- WriterTerminated/ResetWithoutClosingHandshake/NO_ACK: 23

gc_ok_no_read_error: 0（全GC成功ケースでTransport Read Errorも発生）

## 原因分析

### Q1. DrainTimeoutの減少
20件 → 0件。Writer終了後の不要な10秒待機が完全に解消。

### Q2. Writer終了後のACK deadline待機
残存なし。`timeout_sender_held` は空（DrainTimeout 0件）。

### Q3. WriterTerminatedとTransportCancelledの件数
- WriterTerminated: 23
- TransportCancelled: 4
- 合計27件がWriter終了による高速識別

### Q4. Sender残留
0件。`early_exit_with_sender=0`。GC_ACK_SENDER_DROPはWriter終了時に即時実行。

### Q5. Transport Read Errorの最多種別
`ResetWithoutClosingHandshake` が50/50 (100%)。ConnectionReset, UnexpectedEof等は0件。

### Q6. Transport Read ErrorとACK受信の関係
- POST_ACK: 14件（GC成功後にtransport error発生）
- NO_ACK: 36件（GC前にtransport error発生）

### Q7. GC正常成功後のTransport Read Error
全14件のGC成功でTransport Read Errorも発生（POST_ACK）。GC成功とTransport Errorは独立して記録。

### Q8. Writer側エラーとtransport read errorの関係
Writer errors: 2 (AlreadyClosed)。Transport read errorは全てResetWithoutClosingHandshake。同一種別ではない。

### Q9. 正常WebSocket Close受信 vs Close handshakeなし
全50件がResetWithoutClosingHandshake（Close handshakeなしの切断）。正常WebSocket Close受信は0件。

### Q10. データ転送の回帰
なし。transfer_ok = 50/50 (100%)。SHA256照合全件成功。

### Q11. SenderをClose要求に同梱する設計変更の必要性
今回の修正（CancellationToken + Pending guard）でSender残留が0件になったため、設計変更の緊急性は低下。ただし、Writer先行終了時のGC識別は引き続き必要。

### Q12. クライアント側の終了処理の必要性
サーバー側のTransport Errorは全てResetWithoutClosingHandshake（Close handshakeなしの切断）。これはクライアント側が正常なWebSocket Close handshakeを送信していないことを示唆。クライアント側の終了処理改善が次の調査候補。

## 代表的なタイムライン

### GC正常完了 (POST_ACK, 14件中1件)
GC成功後にTransport Read Error (ResetWithoutClosingHandshake) が発生。GC elapsed ~336us。

### WriterTerminated (23件)
Writer終了を検出して待機解除（GC_STOP phase=enqueue cause=WriterTerminated）。elapsed ~169us等。

### TransportCancelled (4件)
Transportキャンセルを検出して待機解除（GC_STOP phase=enqueue cause=TransportCancelled）。

### PUMP_CLOSED (9件)
GC開始以前のoutbound pump終了。

## 不要な待機時間の削減効果

R40.3: GC total elapsed = 200.031s（20件の10秒待機含む）
R40.4: GC total elapsed = 7.465s
削減: 192.566s (96.3%削減)

GC max elapsed: 10.003s → 0.538s

## 残存問題

1. GC成功率は28% (14/50)。Transport Read Error (ResetWithoutClosingHandshake) が全件で発生し、GC成功後にも発生する。
2. 全50件でResetWithoutClosingHandshakeが観測される。クライアント側のClose handshakeが送信されていない可能性。
3. PUMP_CLOSED 9件: GC開始以前のpump終了。

## 次の調査候補

- クライアント側のWebSocket Close handshake送信
- ResetWithoutClosingHandshakeの具体的な原因特定
- GC成功率向上のためのclient-side終了処理改善

## GitHub evidence directory

docs/results/R40_4_GC/ (54 files)
Branch: fix/r40-4-close-cancellation-measured
Commit: 36f7aba... → (pending)
