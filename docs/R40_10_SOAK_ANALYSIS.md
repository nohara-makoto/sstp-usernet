# R40.10 Soak Analysis

## 1000回連続接続試験 (R40.10再実行)

- planned: 1000
- completed: 1000
- verified: 1000
- unique_sids: 1000
- both: 1000 (R40.9では999)
- front PID: 759370 (単一)
- server PID: 759369 (単一)

## リソース推移

### Front process

| 項目 | 初回 | 最終 | 最大 | 最小 | median_first100 | median_last100 |
|------|------|------|------|------|-----------------|----------------|
| FD | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| OS threads | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| RSS (KiB) | 12064 | 13596 | 13596 | 12064 | 13286.0 | 13596.0 |
| Tokio alive tasks | 2 | 51 | 52 | 2 | 51.0 | 51.0 |

### Server process

| 項目 | 初回 | 最終 | 最大 | 最小 | median_first100 | median_last100 |
|------|------|------|------|------|-----------------|----------------|
| FD | 7 | 7 | 7 | 7 | 7.0 | 7.0 |
| OS threads | 8 | 8 | 8 | 8 | 8.0 | 8.0 |
| RSS (KiB) | 10656 | 12260 | 12260 | 10656 | 11598.0 | 12260.0 |
| Tokio alive tasks | 2 | 5 | 7 | 2 | 3.0 | 3.0 |

## アイドルサンプリング (0,1,5,10,30,60,120秒後)

| delay | front_rss | server_rss | front_fd | server_fd | front_threads | server_threads |
|-------|-----------|------------|----------|-----------|---------------|----------------|
| 0 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 1 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 5 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 10 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 30 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 60 | 13596 | 12260 | 7 | 7 | 7 | 8 |
| 120 | 13596 | 12260 | 7 | 7 | 7 | 8 |

## 評価

### FD: STABLE
front/serverともに7で全1000回安定。増加なし。

### OS threads: STABLE
front 7, server 8で全1000回安定。

### RSS: BOUNDED_RETENTION
front: 12064→13596 (+1532 KiB, +12.7%)。median_first100=13286, median_last100=13596 (+310 KiB)。
server: 10656→12260 (+1604 KiB, +15.0%)。median_first100=11598, median_last100=12260 (+662 KiB)。
アイドル120秒後もRSS変化なし (13596/12260)。
継続増加傾向なし。ウォームアップ/allocator保持と判断。

### Tokio tasks: BOUNDED_RETENTION
front: first=2, last=51, peak=52, median_first100=51, median_last100=51。
server: first=2, last=5, peak=7, median_first100=3, median_last100=3。

front Tokio task数は50-52で安定 (接続ごとの一時タスクではなく、固定サイズのプール)。
server Tokio task数は2-7で安定。

アイドル時Tokio task数は計測不可 (GCイベント不在)。ただし、FD/threads/RSSが120秒間安定していることから、タスクも安定と推定。

### BOTH: 1000/1000 (R40.9では999/1000)
R40.9の1件のNEITHERは再現せず。改善。

### missing Drop events: 0/1000
CLIENT_LAST_DROP 1000/1000, GC_WRITER_DROP 1000/1000。

## 判定

**STABLE** — FD、OSスレッド、Tokioタスク数は安定。RSSの軽微な増加はウォームアップ/allocator保持。アイドル120秒後もRSS変化なし。継続増加傾向なし。

Tokio task数51は固定サイズのタスク群 (bounded retention) であり、リークではない。

## R40.9との比較

| 項目 | R40.9 | R40.10 |
|------|-------|--------|
| planned | 1000 | 1000 |
| completed | 1000 | 1000 |
| verified | 1000 | 1000 |
| unique_sids | 1000 | 1000 |
| both | 999 | 1000 |
| front FD | 7 | 7 |
| server FD | 7 | 7 |
| front threads | 7 | 7 |
| server threads | 8 | 8 |
| front RSS (last) | 13256 | 13596 |
| server RSS (last) | 11940 | 12260 |
| front tokio (median last100) | 51.0 | 51.0 |
| server tokio (median last100) | 3.0 | 3.0 |
| idle RSS change (120s) | N/A | 0 (stable) |
