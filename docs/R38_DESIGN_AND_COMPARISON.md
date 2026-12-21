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