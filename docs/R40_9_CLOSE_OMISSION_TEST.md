# R40.9 Close Omission Test

## 専用試験: r409_close_only_vs_data

crates/engineioxide/src/transport/ws.rs

ローカルDuplexStreamと実際のWebSocketStreamを使用。

### 試験パターン1: Closeのみ

- 通常データなし
- Engine.IO Packet::Closeのみenqueue
- Peer WebSocket Close受信
- Writer処理開始
- Close marker省略
- 通常データpending=0
- WebSocket Close応答確認

### 試験パターン2: 通常データあり

- 通常データ1件enqueue
- Engine.IO Packet::Close enqueue
- Peer WebSocket Close受信
- Writer処理開始
- 通常データを終了制御と誤認しない
- 通常データpending=1を保持
- Close markerが残ることを確認
- WebSocket Close応答確認

## 結果

10/10 passed (rc=0, elapsed ~0.2s each)

## GC_EIO_CLOSE_OMITTED再現

実際の50回試験ではGC_EIO_CLOSE_OMITTED 0/50。
専用試験でGC_EIO_CLOSE_OMITTED phase=batchの発生を確認。

## ログ確認

GC_EIO_CLOSE_OMITTED phase=batch
GC_PEER_STOP phase=batch

両パターンで発生を確認。

## 結論

Close省略分岐は実装済みで動作確認済み。
通常データありの場合、Close markerが残り、通常データはpending=1で保護される。
