# R40.8 Peer Close Review

## ビルド構成

- Reviewer HEAD: `3b96a57386971990c69ccffad111c7538d18fceb`
- Base commit (R40.7): `8b08f634273726a6a8886a7edf4c32c66bfcc3bc`
- Work branch: `fix/r40-8-peer-close-measured`
- Server fork: `/home/makoto/wstp-work/forks/socketioxide-r40-8` (R40.7 + incremental patch)
  - Base blob socket.rs: `c590d81f0365d9b56037c5f3b0ee953807589855` (first 7: c590d81)
  - After patch socket.rs: `5ea825aa93152acc1d308c44a654dd2f10114ac9`
  - Base blob ws.rs: `fbcbff127274550587ab75f0e1a40430f38f7d35`
  - After patch ws.rs: `a010980fee15d5de158e3e8a7f80259ea0c23050`
- Client fork: `/home/makoto/wstp-work/forks/socketio-next-r40-8` (fresh 0.2.1 + R40.8 patch)
  - Client crate SHA256: `531274aab6255d34cd71a3b9b2807d739ce0ce0e874fbaf5bcb01c7e95e0286b`
- Binary: `/home/makoto/wstp-work/builds/target/release/wstp-r40-8`
- Binary SHA256: `97ba731ef9af03a94c8ede89d08ac26214e61aa080caf6087154dccdca258391`

## P1～P9 評価

### P1. Client Engine.IO Close処理
OK。EIO_CLOSE_RX 0/50 in PAUSE=0 (R40.7 had 3). WS_AFTER_EIO 0/50. Engine.IO Close受信時のWebSocket切断処理が改善。

### P2. Peer Close処理とFIFO計測
OK。GC_FIFO_END 50/50 with queued=0, pending=0, markers=0, uncertain=0, peer=false (PAUSE=0). SendAfterClosing 5 (was 11). GC_TAIL 3 started, 0 timeout.

### P3. Engine.IO Close送信省略
OK。GC_EIO_CLOSE_OMITTED 0/50. GC_PEER_STOP 0/50. Peer Close先行時のEngine.IO Close送信省略が適切に動作。

### P4. WS_WAIT_ERR詳細分類
OK。WS_WAIT_ERR 0/50 (PAUSE=0). WS_WAIT_TIMEOUT 0. reply_error: {} (no errors).

### P5. Server側Close受信継続
OK。GC_TAIL_START 3, GC_TAIL_TIMEOUT 0, GC_TAIL_DATA 0, GC_TAIL_ERR 0. GC_TAIL_EOF 0. Reader終了後のClose受信継続が動作。

### P6. セッション全体の自動分類
OK。fifo_state: NO_DATA_OBSERVED 50/50. session_result: GC_AND_WS_OK 35, WS_OK_PEER_NO_ACK 6, GC_UNRESOLVED 4, CLOSE_INCOMPLETE_OR_ERROR 5.

### P7. PAUSE=0 ×50
OK。transfer_ok 50/50, gc_ok 35/50 (70%), BOTH 50/50, SendAfterClosing 5.

### P8. PAUSE=20 ×12
OK。transfer_ok 12/12, gc_ok 5/12 (41.67%), BOTH 12/12, SendAfterClosing 2.

### P9. Half-close ×10 + EIO_FIRST
OK。10/10 passed (262144 bytes, match=true, peer_close=true). EIO_FIRST passed (EIO_CLOSE_RX → WS_AFTER_EIO → WS_CLOSE_CALL → WS_SEND_OK → WS_CLOSE_RX → WS_WAIT_RX → WS_SINK_OK → OK).

## コンパイルエラー・修正

なし（コンパイル成功、全テストPASS）。

## GitHub evidence directory

docs/results/R40_8_GC/
Branch: fix/r40-8-peer-close-measured
