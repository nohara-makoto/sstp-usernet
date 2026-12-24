# R40.3 Writer Lifecycle 計測・DrainTimeout 原因特定

## ビルド構成

- Reviewer HEAD: `4c5e47c780c158cea6134a5e2e1bc4283235c3f3`
- Base commit (R40.2): `11cf9ba9e5682dce955849c4ba245bd635b6b796`
- Work branch: `fix/r40-3-writer-lifecycle-measured`
- Fork: `/home/makoto/wstp-work/forks/socketioxide-r40-3` (base `cf4a60d`, R38 + cumulative R39 patch)
- Applied patches (in order):
  1. `patches/R38-engineioxide-control-priority.patch`
  2. `patches/R39-engineioxide-graceful-close.patch` (R40.3 cumulative version)
- Cargo features: `x3m,yamux-poc,client-bin`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-3`
- Binary SHA256: `2834b02d7a39c7868ec277859978fdc8363f3511ae718a15f4df9814d1c6098f`
- Default build regression: OK
- `git diff --check`: OK
- `test_r40_gc.py`: OK

## Reviewer版からの変更箇所

なし（コンパイルエラーなし、計測コード変更なし）。

## 50件の実測結果

| 項目 | 値 |
|------|----|
| planned | 50 |
| transfer_ok | 50/50 (100%) |
| gc_ok | 0/50 (0%) |
| harness_ok | 50 |

### Outcomes

| outcome | 件数 |
|---------|------|
| Closed | 4 |
| DrainTimeout | 20 |
| EVENT_ERROR | 26 |

### 追加集計項目

| 項目 | 値 |
|------|----|
| timed_writer_sessions | 50 |
| timeout_last_stage | CLOSE_ENQUEUED: 15, BATCH_FLUSH_START: 5 |
| timeout_early_exit | WRITER_CANCELLED: 15, WRITER_EXIT_ERR: 5 |
| timeout_sender_held | true: 20 |
| early_exit_with_sender | 20 |
| pump_closed | 11 |
| median_gc_us | null (GC成功0件) |

## 仮説A～Eの評価

### 仮説A: WriterがCloseを処理する前にCancellationToken等で終了している
**支持**。`GC_WRITER_CANCELLED phase=forward` が15件観測され、Writerがdeadline前にキャンセルされている。
`GC_CLOSE_ENQUEUED` より前に `GC_WRITER_CANCELLED` が発生しているケースが多数。

### 仮説B: Writer終了後もSocketがoneshot Senderを保持しているため、Receiverに切断が伝わらずdeadlineまで待機する
**強く支持**。`timeout_sender_held=true` が20件（DrainTimeout全件）、`early_exit_with_sender=20`。
`GC_TIMEOUT_STATE sender_held=true cancelled=true tx_closed=true` の順序が実測された。

### 仮説C: Writerは生存しているが、通常データの送信またはflush処理で停止している
**一部支持**。5件で `BATCH_FLUSH_START` が最終段階（flush停止）。
しかし15件は `CLOSE_ENQUEUED` が最終段階（Writer未検出）。

### 仮説D: クライアント先行切断によりtransport側のclose_sessionが先に実行されている
**支持**。`GC_TRANSPORT_READ_ERR` → `GC_CLOSE_SESSION reason=TransportError` が多数観測。
peer closeがWriter終了より先に発生。

### 仮説E: WSTP outbound pumpがgraceful close呼び出し以前に終了している
**一部支持**。`pump_closed=11`（PUMP_SOCKET_CLOSED/PUMP_EMIT_CLOSED観測）。
11件でpumpがGC開始前に終了。

## 代表的な実測timeline

### DrainTimeout (A01)
```
GC_SESSION (315648269)
GC_WRITER_START (315825722)
GC_TRANSPORT_READ_ERR (806034290)
GC_CLOSE_SESSION reason=TransportError (806065151)
GC_CANCEL_SENT (806106601)
GC_WRITER_CANCELLED phase=forward (806159028)
GC_WRITER_DROP (806175788)
GC_OUTBOUND_START (806229358)
GC_START (806250168)
GC_CLOSE_ENQUEUED (806261469)
GC_INTERNAL_RX_CLOSED (806287749)
GC_ACK_DEADLINE (10806954612)
GC_TIMEOUT_STATE sender_held=true cancelled=true tx_closed=true (10807003963)
GC_LOCAL_CLEANUP (10807022223)
GC_RESULT_ERR reason=DrainTimeout elapsed_us=10000794 (10807045403)
GC_ACK_SENDER_DROP (10807065294)
GC_INTERNAL_RX_DROP (10807086514)
```

順序: CLOSE_ENQUEUED → INTERNAL_RX_CLOSED → ACK_DEADLINE → TIMEOUT_STATE(sender_held=true) → LOCAL_CLEANUP → RESULT_ERR → ACK_SENDER_DROP → INTERNAL_RX_DROP

この順序は仮説B（Writer先行終了 + Sender残留）を強く支持する。

### Writer先行キャンセル (A08)
```
GC_SESSION
GC_WRITER_START
GC_TRANSPORT_READ_ERR
GC_CLOSE_SESSION reason=TransportError
GC_CANCEL_SENT
GC_WRITER_CANCELLED phase=forward
GC_WRITER_DROP
GC_INTERNAL_RX_CLOSED
GC_PUMP_SOCKET_CLOSED
GC_INTERNAL_RX_DROP
```
Writerがtransport read errorでキャンセルされた後、pumpもsocket closed。GCは開始されず（transport error経路）。

## 未確認事項

- GC成功ケースは0件（全件でtransport errorまたはDrainTimeout）。正常完了時のtimelineは取得できなかった。
- プロセス終了までにdropイベントを観測できなかったケースあり（未観測として扱う）。
- INTERNAL_RX_CLOSED と INTERNAL_RX_DROP の区別: チャネルcloseとReceiver dropは別イベントとして記録済み。

## 結論

仮説B（Writer先行終了 + oneshot Sender残留）が強く支持される。
20件のDrainTimeout全てで `sender_held=true` かつ `early_exit_with_sender=20`。
Writerはtransport read errorでキャンセルされるが、close_gracefullyのoneshot Senderは残留し、
deadlineまで待機してからDrainTimeoutとなる。

## GitHub evidence directory

docs/results/R40_3_GC/ (53 files)
Branch: fix/r40-3-writer-lifecycle-measured
