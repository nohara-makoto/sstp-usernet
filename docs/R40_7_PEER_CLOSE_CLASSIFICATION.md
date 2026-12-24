# R40.7 Peer Close Classification

## GC結果別のTransport Error集計

read_kind: NONE (50/50) — Transport Read Errorは発生しない（R40.6から改善）

## peer_gc 分類

| 分類 | 件数 |
|------|------|
| ACK_BEFORE_PEER/OK | 12 |
| PEER_BEFORE_ACK/OK | 12 |
| NO_PEER_OBSERVED/OK | 7 |
| PEER_NO_ACK/WriterTerminated | 9 |
| PEER_NO_ACK/TransportCancelled | 9 |
| PEER_NO_ACK/PUMP_CLOSED | 1 |

## peer_order

| 分類 | 件数 |
|------|------|
| ACK_BEFORE_PEER | 12 |
| PEER_BEFORE_ACK | 12 |
| PEER_NO_ACK | 19 |
| NO_PEER_OBSERVED | 7 |

## peer_writer

| 分類 | 件数 |
|------|------|
| ACK_BEFORE_PEER/OK/NO_ERR_EVENT | 12 |
| PEER_BEFORE_ACK/OK/NO_ERR_EVENT | 12 |
| NO_PEER_OBSERVED/OK/NO_ERR_EVENT | 7 |
| PEER_NO_ACK/PUMP_CLOSED/NO_ERR_EVENT | 1 |
| PEER_NO_ACK/TransportCancelled/NO_ERR_EVENT | 4 |
| PEER_NO_ACK/TransportCancelled/SendAfterClosing | 5 |
| PEER_NO_ACK/WriterTerminated/NO_ERR_EVENT | 3 |
| PEER_NO_ACK/WriterTerminated/SendAfterClosing | 6 |

## handshake 分類

| 分類 | 件数 |
|------|------|
| BOTH/RX/OK/OK | 43 |
| CLIENT_ONLY/RX/OK/OK | 2 |
| NEITHER/ERR/OK/OK | 2 |
| NEITHER/NOT_STARTED/OK/OK | 3 |

## ws_rx

| 分類 | 件数 |
|------|------|
| BOTH | 43 |
| CLIENT_ONLY | 2 |
| NEITHER | 5 |
| SERVER_ONLY | 0 |
| UNMEASURED | 0 |

## close_by_result

| 分類 | 件数 |
|------|------|
| OK/NONE/WS_SEND_OK/BOTH | 24 |
| OK/NONE/WS_SEND_OK/CLIENT_ONLY | 2 |
| OK/NONE/WS_SEND_OK/NEITHER | 2 |
| OK/NONE/DISCONNECT_SKIP/NEITHER | 3 |
| TransportCancelled/NONE/WS_SEND_OK/BOTH | 9 |
| WriterTerminated/NONE/WS_SEND_OK/BOTH | 9 |
| PUMP_CLOSED/NONE/WS_SEND_OK/BOTH | 1 |

## disconnect_by_transport

| 分類 | 件数 |
|------|------|
| OK/WS_SEND_OK/BOTH/NONE | 43 |
| OK/WS_SEND_OK/CLIENT_ONLY/NONE | 2 |
| OK/WS_SEND_OK/NEITHER/NONE | 2 |
| OK/DISCONNECT_SKIP/NEITHER/NONE | 3 |

## WriterTerminated/TransportCancelled時のPeer Close先行

GC失敗17件 (WriterTerminated 9 + TransportCancelled 8) すべてでPeer Close受信イベントが存在 (PEER_NO_ACK)。
SendAfterClosing 11件 (PEER_NO_ACK/TransportCancelled 5 + PEER_NO_ACK/WriterTerminated 6)。

## SendAfterClosing / ReceivedAfterClosing

- SendAfterClosing: 11件 (Writer attempting to send after peer close)
- ReceivedAfterClosing: 0件

## データ完全性

- transfer_ok: 50/50 (100%)
- 全試験でSHA256一致
- 半閉鎖専用試験: 262144 bytes完全受信 (10/10)

## 判定

- GC_OK 31/50 (62%): ローカルWriterのflushとACK完了
- BOTH 43/50 (86%): 双方Close受信成功
- NEITHER 5/50: 双方Close受信なし (2 CLIENT_ONLY + 3 DISCONNECT_SKIP)
- NEITHER/ERR (WS_WAIT_ERR 2) + NEITHER/NOT_STARTED (3) = 5 NEITHER
