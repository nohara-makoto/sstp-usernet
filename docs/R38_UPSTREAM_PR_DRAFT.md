Title: fix(engineio): avoid immediate HeartbeatTimeout when the outgoing packet queue is full

Motivation
The heartbeat sends Ping on the same bounded channel as normal data and maps any
insert error to HeartbeatTimeout. Under sustained traffic the queue can be full
while the client is healthy, causing a false disconnect. #817 fixed the separate
heartbeat_tx full-signal case; this addresses the Ping insert path.

Root cause
`heartbeat_job_v4` (and v3's Pong insert) calls `internal_tx.try_send(Ping/Pong)`
and maps Full/Closed to `Error::HeartbeatTimeout` without waiting or priority.
The writer drains `buffered_rx` to empty before returning to the outer select,
so a control channel added only there may not get a turn under continuous
replenishment.

Proposed solution (experimental, to be refined for upstream)
- Preferred: a small bounded control channel (capacity ~1–8) for heartbeat
  Ping/Pong on WebSocket, with the existing single writer selecting control
  first at PacketBuf boundaries, processing one normal PacketBuf per iteration
  (no drain-to-empty), preserving normal FIFO and PacketBuf atomicity, flushing
  after control (and with a policy for normal batches; per-batch flush is a
  prototype, an idle/timer flush is a follow-up).
- Minimal alternative: a bounded async wait for an `internal_tx` slot before
  failing (finite deadline, Closed distinguished, cancel-safe), which fixes
  transient Full but not priority under persistent saturation.
- Polling must be covered (control channel and/or bounded wait); WebSocket-only
  is not presented as the complete Engine.IO fix.

Alternatives considered
- Immediate error (current), longer timeout only (does not fix insert Full),
  unbounded queue/tasks (rejected: memory/boundedness), busy/fixed-sleep retry
  (rejected), splitting an in-flight message (out of scope), bypassing the
  transport (ordering/flush risks).

Backward compatibility
No wire-protocol change. Internal queue/channel and error mapping may need care:
keep Close/upgrade/shutdown order, half-close, v3/v4, WS/polling, binary packet
batch atomicity, and normal FIFO. Heartbeat remains enabled; dead clients still
time out. Public API behavior for emit errors should remain compatible (or be
covered separately, cf. #172).

Resource usage
Bounded control queue (small, fixed), bounded insert wait, no unbounded queues/
tasks, no busy loop. Memory impact is bounded and small relative to the existing
max_buffer_size.

Test coverage
- Unit: transient Full insert waits and succeeds; persistent Full with control
  survives with client Pong; pre-fix FAIL/post-fix PASS; Closed/distinct logs.
- Existing: duplicate_pong (#817 + still-times-out-without-pong), ws_slow_reader
  (#805 parked writer/close/heartbeat), WS lock-wait tests.
- Needed: continuous-replenishment/FL tests (heartbeat selection, flush, FIFO,
  batch atomicity, Pending recovery, shutdown/cancel), polling coverage, v3/v4,
  performance (flush/write counts, CPU/RSS/throughput/latency), and E2E if
  claimed.

Performance impact
To be measured. The prototype flushes per normal batch for low-latency/FL-10;
this may increase syscalls/flush counts versus drain-to-empty. An idle/timer
flush and bounded drain variants must be compared (throughput, CPU, p95/p99
heartbeat/normal latency, RSS) before choosing defaults. No numbers are asserted
here.

Remaining limitations
The experimental patch is WebSocket-only for control priority; polling uses a
bounded wait (and needs the same treatment). Continuous-replenishment writer
selection, FL-05..FL-12, E2E, and performance are not yet fully validated.
The 20MiB WSTP correlation is not asserted by this PR alone; a separate E2E
analysis is required.

Base / rebase
Target the upstream commit/base the maintainers choose (e.g. current main
0.19.x, which includes #817/#805). The sstp experimental patch is based on
engineioxide-v0.18.1 and includes tests; rebase, remove experiment-only
diagnostics/switches, keep the regression tests, and run upstream CI/features
(v3/v4, WS/polling, upgrade/close). `git apply --check` against the stated base.

Test commands (experimental)
cargo test -p engineioxide --features __test_harness
(plus the new FL/E2E tests when added)