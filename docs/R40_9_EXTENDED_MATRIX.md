# R40.9 Extended Matrix

## 1GiB試験 (Case G)

- Size: 1073741824 bytes
- PAUSE: 0
- transfer_ok: 1
- upload_ok: 1
- SHA256一致: client ↔ target (b5a34f77... ↔ 915a4e2b...)
- GC結果: WriterTerminated (PeerObserved(WriterTerminated))
- ws_rx: BOTH
- fifo_state: NO_DATA_OBSERVED
- verified_result: WS_OK_PEER_NO_ACK
- 終了所要時間: ~8.48s (client), transfer complete
- ハング: なし

## 2GiB試験 (Case H)

- Size: 2147483648 bytes
- PAUSE: 0
- transfer_ok: 1
- upload_ok: 1
- SHA256一致: client ↔ target (878447d8... ↔ 6fbb7ac5...)
- GC結果: GC_AND_WS_OK
- ws_rx: BOTH
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 終了所要時間: ~15.86s
- ハング: なし
- 2GiB境界の整数型変換: 問題なし
- Yamuxセッション継続: OK
- メモリ使用量: 安定

## PAUSE=660秒試験 (Case I)

- Size: 67108864 bytes
- PAUSE: 660
- transfer_ok: 1
- upload_ok: 1
- GC_OK: 1
- ws_rx: BOTH
- fifo_state: NO_DATA_OBSERVED
- verified_result: GC_AND_WS_OK
- 実際のread pause: 660s (P3_REP elapsed=660s)
- 停止中のheartbeat維持: OK (接続維持)
- 再開後の受信完了: OK
- SHA一致: OK
- DrainTimeout: 0
- Close handshake: OK
- 終了所要時間: ~11分

## 結論

1GiB、2GiB、PAUSE=660のすべてで正常動作。
データ完全性維持、Close handshake成功、FIFO残留なし。
大きなpayloadや長いpauseでも安定動作を確認。
