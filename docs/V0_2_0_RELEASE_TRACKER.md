# V0.2.0 Release Tracker

**規範更新 2026-12-31 16:30:** U4の設計審査は [OpenBSDの忠実な移植規範](V0_2_0_L2SW_REDESIGN.md) に従う。旧静的実装・新規自作試作・旧試験の維持は受入条件としない。元ソースとの関数/不変条件対応、差分理由、許諾、独立コアでの実測をR3/R4に要求する。下記の旧Phase/試験記録は履歴であり、現行R3〜R6の規範は上書きしない。

## 2026-12-31 U4 必須設計ゲート更新

[新L2SW設計要件](V0_2_0_L2SW_REDESIGN.md) と [新ロードマップ](V0_2_0_ROADMAP.md) を正式要求に追加する。これは仕様ブランチの受入要件の記録であり、実装の進捗は開発ブランチ `fix/r41-abnormal-close-reconnect` の同トラッカーで更新する。下記の旧フェーズ記録は履歴として維持する。

| 項目 | 現時点の受入状態 |
|---|---|
| U4-R0 現行構造・依存関係調査 | 着手指示／未判定 |
| U4-R1 基本設計・コア/adapter分離監査 | 未判定 |
| U4-R2 再利用・置換・廃止仕分け | 未判定 |
| U4-R3 新 L2SW 実装 | 未判定 |
| U4-R4 L2-00〜10 のコア単体受入 | NOT RUN（新設計について） |
| U4-R5 VXLAN・各コネクタ統合 | NOT RUN（新設計について） |
| U4-R6 L2-11 非特権 OCI 総合受入 | NOT RUN（新設計について） |

L2-00〜11 の個別合格は新設計に対する実証拠に基づいて記録する。旧静的 MAC 前提の試験数や単一 VTEP での L3 往復を新 L2SW の合格としない。既存 U0〜U5、LOC-01〜09 と独立した SSTP/WSTP/SOCKS5 成果・未達の記録を保全し、U4 の再設計と総合受入完了まで v0.2.0 正式リリースを保留する。

## 旧フェーズ記録（仕様ブランチの履歴）

## 現在のフェーズ

R40.10 完了 → R41へ移行

## 完了済みフェーズ

| フェーズ | ブランチ | コミット | 状態 |
|---------|---------|---------|------|
| R40.2 | fix/r40-2-measured-retry | 11cf9ba | 完了 |
| R40.3 | fix/r40-3-writer-lifecycle-measured | 36f7aba | 完了 |
| R40.4 | fix/r40-4-close-cancellation-measured | 155d69f | 完了 |
| R40.5 | fix/r40-5-client-close-measured | fe78fe8 | 完了 |
| R40.6 | fix/r40-6-client-disconnect-measured | 9428cc1 | 完了 |
| R40.7 | fix/r40-7-ws-handshake-measured | 8b08f63 | 完了 |
| R40.8 | fix/r40-8-peer-close-measured | ab59f8d | 完了 |
| R40.9 | fix/r40-9-close-outcomes-measured | 082cc68 | 完了 |
| R40.10 | fix/r40-10-close-lifecycle-validation | (pending) | 完了 |

## 実行中の試験

なし (R40.10 soak完了)

## PASS / FAIL / BLOCKED / NOT RUN

- R40.9 PAUSE=0: PASS (50/50 transfer, 35/50 GC, BOTH 50/50)
- R40.9 PAUSE=20: PASS (12/12 transfer, 10/12 GC, BOTH 12/12)
- R40.9 1GiB: PASS
- R40.9 2GiB: PASS
- R40.9 PAUSE=660: PASS
- R40.9 Half-close: 10/10 PASS
- R40.9 EIO_FIRST: 1/1 PASS
- R40.9 Close omission: 10/10 PASS
- R40.9 Soak: 1000/1000 PASS
- R40.10 Soak: 1000/1000 PASS, BOTH 1000/1000, idle stable

## 未解決事項

1. GC成功率70% (35/50)。残り30%はWriterTerminated/TransportCancelled/Closed/PUMP_CLOSED。
2. SendAfterClosing 7件 (PAUSE=0), 1件 (PAUSE=20)。
3. GC_UNRESOLVED 2件 (PUMP_CLOSED)。
4. CLOSE_INCOMPLETE_OR_ERROR 7件 (PAUSE=0) + 1件 (PAUSE=20)。
5. GC_TAIL_START 4件 (Peer Close後の追加Close受信試行)。
6. Front Tokio task +1 (51 vs 2-3) — bounded retention, not leak.

## 対応するコミット

- R40.9: 082cc68f458703ebe288697eb326183561597bf6
- R40.10: (pending)

## 証跡ディレクトリ

- R40.9: docs/results/R40_9_GC/
- R40.10: docs/results/R40_10_GC/

## 次に実行すべき具体的作業

R41: 異常終了・再接続・リソース解放試験
- 転送途中の通信路切断
- Client/Serverプロセス停止
- 片方向通信停止
- 下位通信路の一時的な停止と復旧
- 複数ストリーム通信中のセッション終了
- 切断後の新規接続

## 再開に必要な情報

- Server fork: /home/makoto/wstp-work/forks/socketioxide-r40-9
- Client fork: /home/makoto/wstp-work/forks/socketio-next-r40-8
- Binary: /home/makoto/wstp-work/builds/target/release/wstp-r40-9 (SHA256: 2d6e7717...)
- Worktree: /home/makoto/wstp-work/repo-r40-10
- Branch: fix/r40-10-close-lifecycle-validation
- R40.9 evidence: docs/results/R40_9_GC/
- R40.10 evidence: docs/results/R40_10_GC/
- Soak results: 1000/1000 verified, both 1000/1000, STABLE
- Idle sampling: RSS/FD/threads stable at 0-120s

## R41 Status (final)

- R41.1 PASS, R41.2 partial (abnormal harness; some INVALID_TRIAL due to kill timing), R41.3-A PASS, R41.3-B conditional PASS (now with receiver-side partial measurement, 12/12), R41.4 app-receive-stop PASS (12/12), R41.5 parallel independence PASS (N=2/4/8/16, 16/16), R41.6 soak PASS (1000x3, 3000/3000, FD 7/tokio 5 stable), R41.7 HOLD pending R42.
- Branch fix/r41-abnormal-close-reconnect. Commits include receiver-side partial, parallel, soak, consistency checks.
- R42: Long Polling current-state assessment + baseline tests (in progress).

## R42 Long Polling baseline (少数試行)

- R42 Long Polling no-Yamux 64MiB (`t64.json`/`t_recon.json`/`ws64.json`): full bytes received but terminal SHA MISMATCH (match:false, first_mismatch:0). Data integrity for these runs is **NOT PASS / UNVERIFIED**, not PASS. Do not conflate with Yamux results.
- Yamux path: 1MiB polling/ws via --yamux (`t_poll_yamux`/`t_ws_yamux`) and 64MiB (`yamux/t64.json`) show match:true / full_eof. The `t_direct` 1MiB entry is a plain direct TCP baseline and is NOT via Yamux; separate paths/sizes.
- Abnormal server kill mid-64MiB: client ECONNRESET (correct). Reconnect with DIFFERENT payload (p1): full 64MiB both sides claimed, SHA match and data separation from p0, but the claimed SHA PASS is UNVERIFIED (no terminal NDJSON cited; `t_recon.json` itself mismatches). See docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md.
- Parallel 4x64MiB: all 64/64 (independence at this scale, byte-count only; content SHA not verified per-connection). Runtime /proc/net/tcp: 12 distinct ESTABLISHED to server (per-CONNECT HTTP pools, not one shared TCP).
- R41.5-style isolation (kill one client mid-transfer): conn0 partial (~45/36 MiB), conns 1-3 full 64/64 -> isolation PASS.
- OPEN: EOF/graceful close propagation (echo PoC server does not close -> full_eof_timeout; data OK). Yamux flow control not yet exercised with --yamux.
- R41.2 INVALID_TRIAL retest + R41.3-B partial-data byte-level completeness remain OPEN (tracker).

## R42 64MiB no-Yamux comparison (direct vs polling/WS relay) + direct 64MiB evidence

- Direct 64MiB (payload p0, existing run): bytes=67108864, SHA match, FULL_EOF received=true. Recorded: docs/results/R42/EVIDENCE_DIRECT_64M.md.
- no-Yamux 64MiB comparison (payload p1; p0 on-disk files regenerated, so p1 is used for equal terms): direct preserves full 64MiB content + EOF propagation; polling relay preserves full 64MiB content but no EOF within the window (full_eof_timeout ~4.53s); WS relay fails (client ConnectionResetError / relay crypto error). Recorded: docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md.
- Yamux iso7/9/10 terminal data static check (no new runs): recorded docs/results/R42/YAMUX_ISOLATION_STATIC_CHECK.md.
- Old t64/t_recon re-classification: old baseline (cb68b2e) used serve echo + SOCKS front (different contract from the normal relay); t64→p0, t_recon→p1 verified; terminal data shows first-byte mismatch; classified INVALID/統合不 applicable for the normal relay path. Recorded: docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md (Old run re-classification).

## R42 Yamux 有効（yamux-poc + --yamux, Long Polling）— 初期
- 64MiB full polling+yamux: SENT/RECV 64MiB, SHA 一致, ok=True（eof False=echo_target 非 close, データOK）
- 4 parallel 64MiB: 全て 64/64。runtime TCP: 29302 に12（distinct local port）、29200 に4（CONNECT/ごと）
- Isolation（conn0 kill 64MiB）: 150s で conn1/2/3 全て 64/64 完了。90s では一部遅延→完成。**kill 中に他が遅延（yamux relay teardown/backpressure）、恒久ブロックは未観測**（要特性化）
- OPEN: Yamux teardown 遅延の特性化/修正、close するフィクスチャで half-close/graceful close 確定、Yamux フロー制御/Heartbeat の個別検証

## R42 Yamux isolation — DEFECT (R42 review point)
- Yamux relay (socks5 --yamux + server relay-yamux, polling/ws, closing_echo): killing one CONNECT causes ≥1 other connection to stall/reset non-deterministically (iso7: conn3 timeout; iso9: conn1 timeout; iso10 ws: conn2/3 failed). FAIL / BLOCKED. Root-cause layer not pinned (front yamux teardown vs server relay-yamux). Clean data path (64MiB SHA, 4 parallel, EOF via closing_echo) PASS.
- See docs/results/R42/yamux/ISOLATION_DEFECT.md (iso7/iso9/iso10).
