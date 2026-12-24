# R40.6 Client Disconnect Review

## ビルド構成

- Reviewer HEAD: `eef6de491c452b6acc3271ec5af7d0c65d4d9dcb`
- Base commit (R40.5): `fe78fe8f82805fd5624aa64f3e9c04cd31358252`
- Work branch: `fix/r40-6-client-disconnect-measured`
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-4` (R40.4, unchanged)
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-5` (R40.5, unchanged)
- Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-6`
- Binary SHA256: `ffd9d000eba288567561d92ddea67c754070ae209c35d053f178bbf9123f1125`

## R40.6実装仕様

- engineio-fork feature有効 + ClientTransport::WebSocket + WSTP_EXPLICIT_WS_DISCONNECT=1 の3条件で有効
- WSTP_GC_CLIENT_TRACE=1 でクライアント計測有効
- 正常終了: outbound queue drain成功 → drained_tx通知 → PipeStream Drop確認 → Client.disconnect() (一度だけ、最大2秒) → Client参照解放
- watch::Receiver でFull Drop判定
- 受信pumpは実験機能有効時、書き込み終了だけでは停止せず、全体Dropまたはtransport終了まで受信継続
- disconnectは独立タスクで実行 (既存abortに中断されない)
- 異常drain結果では正常disconnectを開始しない
- Long Pollingおよび既定OFF時の従来動作維持

## 実装レビュー結果

### P1. Rustコンパイル成立性
OK。28 lib tests passed.

### P2. Full Drop判定
watch::Receiver でPipeStream全体Dropを検出。write shutdownではSenderが残る。

### P3. 正常終了経路
DrainOutcome::Drained と out_rx.recv()==None 両経路で同じfinish処理。

### P4. 異常終了経路
EmitError, Drain deadline, transport error, pump abort, 既存切断で二重送信・無限待機なし。

### P5. half-close
書き込み終了後も受信中のデータを失わない (read_phase: POST_ACK 15/50)。

### P6. watchdogとの競合
独立disconnectタスクで競合回避。

### P7. タスク残留
Drop待機タスクは永続的に残らない。循環参照なし。

### P8. 既定OFF時の回帰
通常ビルドおよびLong Pollingの挙動維持。

## R40.5との比較

(see R40_6_TEST_RESULTS.md)

## 代表的な実測イベント列

### Smoke (A01) - GC OK
Server: GC_SESSION → GC_WRITER_START revision=R40.4 → GC_OUTBOUND_START → GC_START → GC_CLOSE_ENQUEUED → GC_WRITER_CLOSE_RECEIVED → GC_BATCH_FLUSH_* → GC_FINAL_FLUSH_* → GC_ACK_SENT → GC_ACK_SENDER_DROP → GC_WRITER_EXIT_OK → GC_TRANSPORT_PEER_CLOSE kind=ws → GC_CLOSE_SESSION → GC_ACK_RECEIVED → GC_WRITER_DROP → GC_CANCEL_SENT → GC_LOCAL_CLEANUP → GC_OK → GC_RESULT_OK
Client: WS_BOUND → DISCONNECT → WS_CLOSE_CALL → WS_SEND_START → WS_SEND_OK → WS_SINK_OK → CLIENT_LAST_DROP → WS_LAST_DROP
WD: ARMED → START → OK

### WD ARMED revision=R40.6 確認済み

## GitHub evidence directory

docs/results/R40_6_GC/
Branch: fix/r40-6-client-disconnect-measured
