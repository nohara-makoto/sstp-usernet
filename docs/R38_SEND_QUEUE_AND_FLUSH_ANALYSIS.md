# R38 — Send queue, drain/flush behavior, and heartbeat priority (analysis)

Base: `0a97e7f`. Experimental engineioxide 0.18.1 clone at
`/tmp/opencode/socketioxide-r38`, branch `r38-heartbeat`; patch:
`patches/R38-engineioxide-control-priority.patch`.

## 1. Upstream/0.18.1 writer structure (confirmed)

`transport/ws.rs::run_forward_task` (0.18.1 and main) roughly:

```
loop {
  select! (biased) {
    items = buffered_rx.recv() => {
      let Some(packets) = items else { break };
      let rem = std::iter::from_fn(|| buffered_rx.try_recv().ok()).flatten();
      for packet in packets.into_iter().chain(rem) { emit_ws_message(...).await; }
    }
    volatile ... 
  }
  tx.flush().await.ok();
}
```

So after one `PacketBuf`, it repeatedly `try_recv`s until empty and writes all
of them in the same iteration, then flushes once. Under continuous
replenishment the queue may not empty, delaying the outer `select!`/control
checks. A control channel added only as a biased outer arm can starve behind
this drain loop. **Flush not running ≠ send stopped**: the sink/tungstenite
write buffer and WouldBlock handling may still progress; flush is not the same
as write completion.

## 2. Send path stages (do not conflate)

For each packet: Engine.IO queue enqueue → `buffered_rx.recv/try_recv` →
`emit_ws_message` → `SinkExt::feed`/`poll_ready`/`start_send` (SplitSink pending
slot) → tungstenite buffer (`write_buffer_size`, `max_write_buffer_size`,
`write_out_buffer`) → lower `AsyncWrite`/WouldBlock → `poll_flush`/flush →
transport write → peer receive → Pong/liveness. Enqueue, dequeue, feed, buffer
insert, write, flush, peer receive, and Pong confirmation are distinct. The
experimental tests observe enqueue/queue Full, control insert, and (unit-level)
heartbeat/Pong; end-to-end feed/write/flush/byte counters are NOT RUN yet.

Effective settings to verify in the real path (not assumed): engineioxide
`max_buffer_size` (WSTP 128), tungstenite 0.30 `write_buffer_size` 128KiB /
`max_write_buffer_size` usize::MAX defaults, tokio-tungstenite 0.30,
`futures_util::SinkExt`, rustls/tokio-rustls as applicable. This analysis does
not assert values without reading the resolved dependency versions/build.

## 3. Continuous replenishment: what to measure (not yet fully done)

Planned/required metrics (mean/p50/p95/p99/max): drain PacketBuf/message/byte
counts and duration per iteration; select! return count/max interval; explicit
flush count/interval/bytes/duration/errors; lower write count/bytes; queue
utilization/max/continuous Full time; heartbeat generation→insert→send→Pong
latency; normal data max backlog/residence. Use light counters + separate TRACE
runs (logging affects timing). A controllable test Sink/AsyncWrite and barriers
are needed for determinism. **NOT RUN in this round** (the unit tests do not
exercise the WS writer; integration FL/performance/E2E pending).

## 4. Implemented experimental D (WS)

- Control channel capacity 8; single writer; `biased` control first; one
  PacketBuf per iteration (no drain-to-empty); control between PacketBufs only
  (atomicity/FIFO preserved); flush after control, and per normal batch in the
  prototype (FL-10 low-rate correctness). An idle/timer flush and bounded drain
  are separate variants to measure; per-batch flush is not final.
- Polling: heartbeat uses `internal_tx` + B (bounded wait); the polling writer
  does not drain `control_rx`. D is WS-only; polling D/equivalent is required
  before upstream.
- Tests: HB-02-D/03 pass (control insert/survival under persistent/transient
  normal-full); existing `duplicate_pong`, `ws_slow_reader`, WS lock tests pass.
  The writer boundary/flush changes compile and pass the lock/slow-reader tests.

## 5. Flush/drain variants to compare (not all implemented)

- F0 current drain-to-empty + flush per iteration.
- F1 bounded PacketBuf/message count per iteration (candidates 8/16/32/64).
- F2 bounded bytes per iteration (32/64/128/256KiB).
- F3 bounded time/unflushed time (1/5/10ms), avoiding per-message timers.
- F4 combination.
- F5 priority flush after heartbeat.
- E: flush conditions (queue empty, count/bytes/time limit, control arrived/
  fed, shutdown/upgrade/close, transport state) and select! return vs flush as
  independent parameters. Per-message flush only as a comparison case; measure
  CPU/syscall/throughput. For long Pending lower writes, time limits need
  cancellation safety and actual wait verification, not just elapsed checks.

No product default is fixed without measurement. The prototype's per-batch flush
is a correctness/low-latency starting point, not a claimed optimum.

## 8. Node.js precedent (independent)

- #2666 (2016): solution 3 = automatic chunking so Ping/Pong can flow at higher
  priority; closed administratively. Design precedent for priority/interleaving,
  not a mandate to split an in-flight message (out of scope here).
- #5450 / commit `da008a5` (engine.io 6.6.11): refresh the ping timeout once
  per heartbeat cycle when another packet arrives while waiting for a Pong
  (timeout-grace rescue), while still detecting clients that never Pong. This is
  independent of priority insertion/send. engineioxide may evaluate a bounded
  grace/refresh separately; it must not turn normal-data flow into indefinite
  silence tolerance or weaken dead-client detection, and must not extend only
  the server while the client disconnects first.

## 9. Status / next

Implemented: B bounded insert wait; D WS control channel + single-writer
boundary/flush prototype; unit HB-02-D/03 and existing compat tests pass.
Not run: FL-01..FL-12 integration (especially continuous replenishment,
heartbeat selection/Flush/FIFO/atomicity/Pending recovery/shutdown), performance,
WSTP P7 A/B (plain relay 20/24/32/64MiB FD repeated, then 256MiB/1GiB) with
timestamps/reason logging, and the causal link to the 20MiB boundary. Next:
add server DisconnectReason logging to `engineio_msgtest`; build a controllable
Sink/producer FL-02/04 test; measure F0-F5/E; run WSTP A/B; then choose the
minimal upstream patch (likely separate PRs for insert/priority and drain/flush,
with polling D).