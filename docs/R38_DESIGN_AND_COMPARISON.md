# R38 — Design comparison, FL matrix, and judgments (status)

Base: `0a97e7f` (`feature/unified-client`). Experimental engineioxide clone:
`/tmp/opencode/socketioxide-r38` branch `r38-heartbeat` (base
`engineioxide-v0.18.1`, commit cf4a60d/885e451 lineage). Patch:
`patches/R38-engineioxide-control-priority.patch` (354 lines, experimental;
not applied to the default sstp build, which still uses crates.io 0.18.1).
No upstream post; no master/tag/release/deploy; stash 3 and product paths
preserved; no unsafe; no unrelated dependency updates.

## 1. Method comparison (A–H)

| | Description | State | Evidence |
|---|---|---|---|
| A | Unmodified 0.18.1 | baseline | HB-03/02 fail (immediate HeartbeatTimeout); logs |
| B | Bounded insert wait only | implemented | HB-03 pass (transient); HB-02 bounded wait→error (no survival) |
| C | Heartbeat control channel only | implemented (WS) + writer boundary in D | HB-02-D survival (control + Pong); writer selection under continuous replenishment not separately tested |
| D | Bounded normal drain only | not implemented separately | — |
| E | Flush condition improvement | per-batch flush prototype; optimized idle/timer/bounded NOT implemented | lock/slow-reader tests pass; performance NOT RUN |
| F | C + D (priority + bounded drain) | partial: control + one-PacketBuf boundary (D-ish) in WS; polling not | unit HB-02-D/03 pass; FL integration NOT RUN |
| G | F + priority flush after heartbeat | control/flush-after-control implemented; full F/G NOT RUN | — |
| H | Measured minimal best | TBD | requires FL/performance/E2E |

D is WebSocket-only for control priority; polling uses B (bounded wait on
`internal_tx`) and does not drain `control_rx`. The WS writer processes one
PacketBuf per iteration (no drain-to-empty), control first (`biased`), flushes
after control and (prototype) per normal batch; normal FIFO/PacketBuf atomicity
preserved. This addresses the drain-to-empty starvation risk, but the continuous
replenishment/FL-02/04 integration test is NOT RUN.

## 2. FL-01..FL-12 status

- FL-01 continuous normal data, queue never empty, sends progress: integration
  NOT RUN (unit HB tests use controlled drains, not continuous writer).
- FL-02 heartbeat selected with continuously non-empty normal queue: NOT RUN
  (needs controllable producer/Sink integration test).
- FL-03 heartbeat insert opportunity with normal queue full: unit HB-02-D PASS
  (control insert), but full transport/queue integration NOT RUN.
- FL-04 heartbeat sent without waiting for the whole backlog: unit HB-02-D PASS
  (control enqueue); writer selection/latency NOT RUN.
- FL-05 flush after heartbeat: code flushes after control; dedicated test NOT RUN.
- FL-06 normal FIFO/complete/PacketBuf atomicity: unit/batch reasoning + existing
  lock/slow-reader tests PASS; dedicated FL test NOT RUN.
- FL-07 lower AsyncWrite Pending then recovery: NOT RUN (needs test Sink).
- FL-08 permanent write failure finite-time error/task cleanup: NOT RUN.
- FL-09 flush failure propagation/no lingering task/session: NOT RUN (existing
  close/parked-writer tests pass but not this matrix).
- FL-10 low-rate/no-data flush: per-batch flush prototype; dedicated test NOT RUN.
- FL-11 control priority does not starve normal data: NOT RUN (needs fairness
  test; control is inserted between PacketBufs, normal order preserved by
  construction, but continuous load not measured).
- FL-12 shutdown/close/upgrade/cancel during continuous send: existing
  ws_slow_reader/duplicate_pong close tests PASS; the full FL matrix NOT RUN.

## 3. Performance / E2E (NOT RUN)

Throughput, latency (p50/p95/p99/max), CPU, RSS, flush count/interval/bytes/
duration/errors, lower write count/bytes, queue utilization/continuous Full,
heartbeat generation→insert→send→Pong latency, normal backlog/residence, task/
session recovery. Fixed pacing/buffer growth/heartbeat extension not used as
fixes. WSTP P7 A (unmodified) vs D (or best) on plain relay first, then credit/
Yamux regression; 20/24/32/64MiB FD repeated (≥10 if possible), then 256MiB/1GiB,
slow/pause/high-RTT/parallel/durability; U/D/FD with actual sent/received bytes,
SHA256/pattern/loss/dup/order/tail/half-close, ping counts/latency, Full counts.
The 20MiB causal link is NOT established; R37b confirmed engineioxide Ping
insert Full under backpressure, and #805-style writer parking/flush/backlog are
separate hypotheses. `engineio_msgtest` does not log the server DisconnectReason
yet; add it and re-run the 4KiB slow-reader case with timestamps.

## 4. Node.js prior art (independent)

- #2666 (2016): solution 3 chunking + priority Ping/Pong; closed
  administratively. Precedent for priority/interleaving, not splitting an
  in-flight message (out of scope) or unbounded arrays.
- #5450 / `da008a5` (engine.io 6.6.11): refresh ping timeout once per cycle on
  another inbound packet while waiting for a Pong (grace rescue), still require
  a Pong for dead detection. Independent of priority insert/send; evaluate
  separately, do not extend only the server past the client timeout, and do not
  turn normal traffic into indefinite silence tolerance.
- Do not mimic Node.js unbounded arrays; keep Rust bounded memory.

## 5. Upstream submission candidates (not posted)

1. Ping insert Full immediate timeout (B and/or C/D).
2. Continuous drain bounded/fairness (one PacketBuf or bounded messages/bytes/
   time; control at boundaries).
3. Heartbeat priority channel + flush (D/G), including polling.

Separate PRs are reasonable if each has its own repro/tests/impact. Do not split
a change that is not independently valid. The experimental patch is 0.18.1 /
WS-only D / per-batch flush / includes unit tests; the upstream patch must be
rebased onto the chosen base (current main 0.19.x includes #817/#805), exclude
experimental switches/diagnostics, include regression tests, pass `git apply
--check`, and run upstream CI/features (v3/v4, WS/polling, upgrade/close).
Issue/PR drafts are prepared (`R38_UPSTREAM_ISSUE_DRAFT.md`,
`R38_UPSTREAM_PR_DRAFT.md`) but not submitted (external posting needs separate
approval).

## 6. P12 judgments

- A (reproduce/resolve Ping insert Full): reproduce PASS; resolve CONDITIONAL
  (B transient + D WS unit survival; integration/polling/E2E NOT RUN).
- B (20MiB WSTP FD resolved): NOT RUN / CONDITIONAL (mechanism isolated in
  engineioxide; WSTP E2E not run; other causes not excluded).
- C (no fixed pacing, large transfers): NOT RUN.
- D (normal heartbeat maintained): PASS in unit/existing tests (heartbeat
  enabled, no timeout extension/invalidation; B/D tests).
- E (integrity/memory bounded): PASS for unit/existing compat tests; full
  FL/E2E NOT RUN; bounded control/waits by construction.
- F (WS/polling compatibility): WS existing tests PASS; polling D NOT RUN
  (polling uses B); full matrix NOT RUN.
- G (upstream Issue ready): PASS draft prepared, not submitted.
- H (upstream PR ready): PASS draft prepared, not submitted; rebase/CI/full
  tests/performance NOT RUN.

## 7. Next steps

1. Add controllable Sink/producer FL-02/04/05/06/11 tests; continuous
   replenishment, heartbeat selection/latency, flush after heartbeat, FIFO/
   atomicity, starvation-freedom.
2. FL-07/08/09/10/12 with a test AsyncWrite/Sink and shutdown/upgrade/cancel.
3. Performance F0–F5/E; choose bounded drain/flush defaults by measurement.
4. Polling D/equivalent and v3/v4/upgrade/close/half-close matrix.
5. `engineio_msgtest` DisconnectReason logging; re-run 4KiB slow-reader; WSTP
   P7 A/D plain relay 20/24/32/64MiB FD repeated, then 256MiB/1GiB, then
   credit/Yamux regression; timestamps/reason/counters; only then judge B/C.
6. Rebase the upstream patch, run upstream CI/features, finalize Issue/PR
   drafts; external submission only after separate approval.
## 8. R38 additional instruction — X0–X3 independent comparison (plain relay)

追加指示（毎PacketBuf flush の実効ペーシング交絡を排除する独立比較）の
実装と結果。単体PASSを実通信PASSにしない。plain relay の共通停止により、
20MiB の X0–X3 判定はこの run では INVALID/INCONCLUSIVE。

### 8.1 Builds / linkage / P0 tests

- X0: official crates.io engineioxide 0.18.1,
  `/home/makoto/sstp-client/target/release/wstp-e0`
  (`cargo tree -i engineioxide` = crates.io 0.18.1, no patch).
- X1: clone r38-heartbeat, heartbeat priority OFF + per-PacketBuf flush
  (`x1m`).
- X2: priority ON + conventional batch (drain-to-empty then one flush;
  final `x2m`).
- X3: priority ON + per-PacketBuf flush (`x3m`).
- Harness `/tmp/opencode/r38-harness` (copy of wstp + `[patch.crates-io]
  engineioxide = path`), features x1m/x2m/x3m/x3c2m. `cargo tree -i
  engineioxide` shows the clone path for X1–X3 and crates.io for X0.
  Binaries `/tmp/opencode/r38-bin/wstp-e0-x{1,2,3}m`, X0 official.
- P0 HB-03: HB-03-B polling persistent-full bounded wait + multiple cycles
  PASS. HB-02-D direct-read unit kept. HB-03-D real-writer integration
  (`hb03d_real_writer.rs`) PASS with priority (first Ping 18.7ms, 120 Pong,
  ~23MiB, 57k Full, no disconnect) and FAIL with HeartbeatTimeout without
  priority (first_ping=None, 19k Full). Flush/feed errors now propagate and
  close the writer/session; comments aligned with per-packet vs batch features.
  The clone diff (including metrics/experiment switches and the real-writer
  test) is `patches/R38-engineioxide-control-priority.patch`; the upstream
  candidate must filter these experiment-only items.

### 8.2 Plain relay FD result (20/24/32/64MiB)

Plain WSTP relay (`--mode relay`) + SOCKS5 front + echo target,
`fd_async2.py` full-duplex, 1 rep per size, default/qcap 4096.
X0–X3 at 1MiB and 20MiB all stall/reset below 1MiB. Server metrics show
`hb_ok=1` then no heartbeat, `normal_full=0` (X1/X3), `normal_max` ~70–132,
`flushes` 6–135; X2 batch also stalls. 64KiB/256KiB show early
"message channel closed"/reset in some runs (flaky/setup). The official X0
stalls identically, so the plain-relay 20MiB failure is not caused or fixed
by the engineioxide priority/flush changes in this harness. The X0–X3
comparison is INVALID/INCONCLUSIVE for the 20MiB question because of a
common plain-relay stall (WSTP plain relay/SOCKS5/target or harness), not a
variant result. The credit-mode control with the harness x3c2m also failed
(BrokenPipe at 20MiB); the known-good `maxtotalfix`/credit baseline is not
available in this harness, so the credit control is not conclusive either.

### 8.3 Required next step

Repair/validate the plain-relay harness (restore known-good `maxtotalfix`/
source fix; verify the 64KiB/1MiB threshold; investigate the
`hb_ok=1`-then-stop / "message channel closed" path — likely WSTP plain
relay/SOCKS5/target, not the engineioxide queue). Then rerun X0–X3
20/24/32/64MiB FD with metrics/strace and judge B/C only then. Do not
record D as resolving the plain-relay 20MiB failure from this run. The
common stall must be fixed/attributed before the X0–X3 matrix is meaningful.

## 9. HB-03-D data integrity (R38 additional) — PASS (experimental clone)

New tests in `crates/engineioxide/tests/hb03d_real_writer.rs` (clone
`/tmp/opencode/socketioxide-r38`, branch `r38-heartbeat`). They require
`--features ws-control-priority` (method D). Without priority the downstream
test fails with HeartbeatTimeout (negative control), confirming the priority
path is exercised.

- Downstream (server -> client): 32 MiB / 8192 messages, 220 heartbeat
  cycles, `pump_full` ~909k, client/server SHA-256/count/message-count equal,
  sequential mismatch `None`, no close/disconnect reason, 10.9 s.
- Bidirectional: 24 MiB A (server -> client) + 24 MiB B (client -> server),
  independent seeds/patterns/counters/SHA-256 per direction, 193 heartbeat
  cycles, `pump_full` ~288k, both directions equal/SHA/mismatch `None`,
  no close/disconnect reason, 9.6 s. A is sent by the server while B is sent
  by the client; the server counts/compares B and the client counts/compares A.
- Selftest: missing chunk, duplicate chunk, reordered chunks, one-byte flip,
  and extra trailing byte are all detected; two Full retries then one Ok leave
  the sender count at 0 then 64 (no double-count).
- Implementation: position-dependent xorshift pattern, streaming SHA-256
  (test dev-dependency `sha2`; the upstream regression can use the same
  position-dependent sequential comparison without adding a dependency per
  item 12), Ping/Pong control excluded from hashes, Full retry records only
  on Ok, drain phase before comparison, comparison before the final close,
  multi-thread runtime for the bidirectional writer/read loop.
- The patch `patches/R38-engineioxide-control-priority.patch` includes the
  sha2 dev-dependency; the upstream candidate must filter it and use the
  sequential-only variant for the upstream regression.

## 10. WSTP harness restoration / portable copy (supporting; not the HB-03-D focus)

The existing Git-managed harness was reused. A portable copy,
`wstp/tests/p1_regressions_portable.sh`, uses independent ports and per-test
PID management (no fixed ports/`fuser -k`) while keeping the essential
conditions (defaults 20 MiB / TMO 40 / qcap 256 / CRED_WIN 2 MiB, credit +
noncredit suites, strict `fd_async2`, content/sha verification, selftest).

- Credit control 20 MiB with the current-source credit binary (official
  engineioxide + `relay-credits,credits`): credit full/upload/download all
  PASS.
- Non-credit 20 MiB with the current-source credit binary and with the
  official X0 binary: download PASS and full-duplex PASS; upload (half-close/
  EOF read-until-EOF) TIMEOUTs at 40 s. This is the pre-existing noncredit
  large/half-close issue, not a <1 MiB stall. X0 official is plain-only (no
  `relay-credits`), so the credit control uses the credit-capable
  current-source binary.
- The old `/tmp/opencode/r38-harness` <1 MiB stall was not reproduced with
  the portable harness + strict `fd_async2` + dynamic ports; it was associated
  with the old `/tmp` client/fixture, fixed ports/stale processes, and the old
  x3m runner. The existing harness is authoritative.
- 414d2d0 vs aaa6cae binary comparison, P3 measurement fixes (per-SID,
  Full/Closed split, heartbeat stage counters), X4/C reservation, and the
  256 MiB/1 GiB matrices are NOT RUN / pending; the latest instruction
  prioritized HB-03-D integrity independently of the WSTP harness.
