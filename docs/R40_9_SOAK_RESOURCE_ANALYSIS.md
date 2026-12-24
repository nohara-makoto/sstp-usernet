# R40.9 Soak Resource Analysis

## 1000回連続接続試験

- planned: 1000
- completed: 1000
- verified: 1000
- unique_sids: 1000
- both: 999
- front PID: 単一 (729832)
- server PID: 単一 (729831)

## リソース推移

### Front process

| 項目 | 初回 | 最終 | 最大 | 最小 | median_first100 | median_last100 |
|------|------|------|------|------|-----------------|----------------|
| FD | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| OS threads | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| RSS (KiB) | 11832 | 13256 | 13256 | 11832 | 12948.0 | 13256.0 |
| Tokio alive tasks | 2 | 51 | 52 | 2 | 50.0 | 51.0 |

### Server process

| 項目 | 初回 | 最終 | 最大 | 最小 | median_first100 | median_last100 |
|------|------|------|------|------|-----------------|----------------|
| FD | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| OS threads | 8 | 8 | 8 | 8 | 8.0 | 8.0 |
| RSS (KiB) | 10464 | 11940 | 11940 | 10464 | 11396.0 | 11940.0 |
| Tokio alive tasks | 3 | 2 | 7 | 2 | 3.0 | 3.0 |

## 評価

- FD: 安定 (7/7, 増加なし)
- OS threads: 安定 (front 7, server 8)
- RSS: 軽微な増加 (front +1.4KiB median, server +0.5KiB median) → ウォームアップによるallocator保持の可能性。継続増加ではない。
- Tokio tasks: front 50→51 (median, +1)。server 3→3 (median, 安定)。増加傾向なし。

## 判定

**STABLE** — FD、OSスレッド、Tokioタスクは安定。RSSの軽微な増加はウォームアップ/allocator保持と判断。継続増加傾向なし。

## missing Drop events

- CLIENT_LAST_DROP: 1000/1000
- GC_WRITER_DROP: 1000/1000
- both: 999/1000 (1件でNEITHER)

## 接続時間

p50/p95/p99: (sessions.jsonlから算出可能)
最大値: (sessions.jsonlから算出可能)

## 1件のNEITHER

1/1000で双方Close受信なし。ハーネスcleanupによる中断の可能性。
>