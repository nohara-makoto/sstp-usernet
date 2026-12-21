# R38 — engineioxide Heartbeat: root cause and experimental fix

Base: `0a97e7f` (`feature/unified-client`). Experimental engineioxide clone:
`/tmp/opencode/socketioxide-r38`, branch `r38-heartbeat`, based on
`engineioxide-v0.18.1` (release commit `cf4a60d` / `885e451` lineage). The
experimental patch is stored at `patches/R38-engineioxide-control-priority.patch`.
The default sstp build still uses crates.io `engineioxide 0.18.1`; this patch is
not applied by default.

## 1. Scope and conservation

- Allowed: local engineioxide 0.18.1/direct-related experimental modification,
  path override/patch for experiments, dedicated branch. No upstream fork
  publication, no external Issue/PR post (separate approval), no master/tag/
  release/deploy, no unsafe, no unrelated dependency updates.
- Preserved: SSTP/WSTP/plain/credit/Yamux(default-off)/adapter-split(default-off)/
  Long Polling/auth/ACL/TLS/half-close; stash 3; Adaptive Controller work.
- The experimental patch is WSTP-independent: it targets engineioxide's
  heartbeat/writer, not WSTP structures.

## 2. Upstream / version investigation (P0)

- engineioxide 0.18.1 = tag `engineioxide-v0.18.1`; release commit
  `cf4a60d` ("release engineioxide 0.18.1 and socketioxide 0.19.1 with #843");
  0.19.1 release commit `885e451`.
- Upstream latest stable: socketioxide `v0.19.2` (2026-12-18), default branch
  `main`, HEAD `2127232` ("release 0.19.2").
- **Upstream main still has the Ping-insert immediate failure**:
  `crates/engineioxide/src/socket.rs` `heartbeat_job_v4` still does
  `self.internal_tx.try_send(Packet::Ping).map_err(|_| Error::HeartbeatTimeout)?;`
  (main lines ~374-378). The fix is not yet upstream.
- PR #817 (merged 2026-11-01, commit `8ca90cd`, base `2fccd9c`) fixed the
  **Pong/Ping signal channel** (`heartbeat_tx`, capacity 1) being Full and being
  mapped to HeartbeatTimeout: it changed `ws.rs`/`polling.rs` to
  `socket.heartbeat_tx.try_send(()).ok()` and added
  `crates/engineioxide/tests/duplicate_pong.rs`. This is the **receive/ack-signal
  side**, not the Ping send into `internal_tx`. Relation: both are control-channel
  overflow aggregated to HeartbeatTimeout; #817 is a prerequisite/related fix,
  ours addresses the other channel.
- PR #805 (merged 2026-12-01) fixed `forward_to_socket` awaiting
  `tx.feed`/`flush` inside `select!`, which could park and hold `internal_rx`,
  blocking close/on_disconnect for a client that stops reading. Related to
  writer/lock/backpressure, not the Ping insert; 0.19.2 includes it, 0.18.1 does not.
- #849 "keep emitting heartbeats after a failed emission" (closed) is related to
  emit/heartbeat error handling; #172 (closed 2024) proposed `Permit`/try_reserve
  and better emit errors; #602 (volatile events, closed) and unmerged fork PR
  #744 concern buffer/volatile pressure, not this insert.
- No existing upstream issue/PR specifically for the Ping-send `internal_tx`
  Full → immediate HeartbeatTimeout was found in title searches. The issue/PR
  drafts below are therefore positioned as new, with #817/#805/#849 referenced.
- Node.js precedent: socket.io #2666 (2016) proposed (solution 3) automatic
  chunking so Ping/Pong can flow with higher priority; it was closed
  administratively, not a technical rejection. socket.io #5450 / commit
  `da008a5` (engine.io 6.6.11) refreshes the ping timeout once per heartbeat
  cycle when another packet arrives while waiting for a Pong (timeout-grace
  rescue), while still requiring a Pong for dead-client detection. These are
  independent ideas: priority/chunk prevention (#2666) vs timeout grace
  (#5450/da008a5). engineioxide keeps bounded memory and does not mimic an
  unbounded array.

## 3. Root cause (0.18.1, confirmed)

`heartbeat_job_v4` (`crates/engineioxide/src/socket.rs`):

1. ticks every `ping_interval`;
2. `self.internal_tx.try_send(smallvec![Packet::Ping])` on the **same bounded
   channel as normal data** (`capacity = max_buffer_size`);
3. any `try_send` error (Full or Closed) maps immediately to
   `Error::HeartbeatTimeout` — no wait, no priority, no distinction;
4. only after a successful insert does it log `waiting for pong` and wait on
   `heartbeat_rx` for the client Pong.

Therefore a full normal-data queue causes an immediate false
HeartbeatTimeout even if the client is healthy. The log sequence distinguishes
it: `emitting ping` without `waiting for pong` → insert failure; with
`waiting for pong` but no `pong received` → Pong wait/transmission/reception
delay. R37b reproduced this with TRACE logs (0.204s: emitting ping → heartbeat
error, no waiting for pong; pump_full>0, overflow=0, fast-reading client).

The writer side (`transport/ws.rs` 0.18.1 and main) receives one
`PacketBuf`, then drains with
`std::iter::from_fn(|| buffered_rx.try_recv().ok())` until empty, then flushes.
Under continuous replenishment this inner drain can delay the outer `select!`
and any control channel added only there; this is the reason for the D writer
boundary change (one PacketBuf per iteration, control checked first).

## 4. Implemented experimental changes (B + D, WS)

### B — bounded insert wait (minimal)

- `heartbeat_insert` awaits `internal_tx.reserve()` (or `control_tx.reserve()`
  for WS) for a finite `HEARTBEAT_INSERT_WAIT` (500 ms), then fails with
  HeartbeatTimeout. Closed is distinguished in logs (`heartbeat insert closed`);
  the wait is finite, cancel-safe (timeout cancels the reserve future), and not
  a sleep/busy loop. No data drop, no heartbeat disable.
- HB-03 (transient Full, writer drains) PASS pre-fix FAIL / post-B PASS.
- HB-02 (persistent Full) with B: bounded wait then error (finite-time
  processing), but it does **not** survive persistent saturation. B alone is
  insufficient for the priority case.

### D — dedicated control channel + single-writer priority (WS prototype)

- Socket gains a small bounded `control_tx`/`control_rx` (capacity 8) for
  heartbeat Ping/Pong on WebSocket. `heartbeat_insert` uses `control_tx` for
  WS and `internal_tx` (B) for polling, so polling keeps working with B while
  WS gets the separate queue. Control capacity can be tuned (1–8) considering
  duplicates/version/cancel.
- WS writer (`run_forward_task`) keeps the single writer and:
  - checks `control_rx` first in a `biased` select;
  - processes **one PacketBuf per iteration** (no `try_recv` drain-to-empty),
    preserving normal FIFO and PacketBuf atomicity (control is inserted between
    PacketBufs, never inside one);
  - flushes immediately after control; the prototype flushes after each normal
    batch for low-latency/FL-10 correctness. An optimized idle/timer flush and
    bounded drain are separate variants (F/G/H) to measure; per-batch flush is
    not assumed final.
- HB-02-D (persistent internal_tx Full, control Ping + client Pong) PASS:
  the heartbeat survives via the control channel. HB-03 PASS.
- Compat: `duplicate_pong` 4/4 (incl. #817 and still-times-out-without-pong),
  `ws_slow_reader` 4/4 (incl. #805 parked-writer/close/heartbeat), existing WS
  lock-wait tests PASS. Full suite with `--features __test_harness` was green
  for lib/these integration tests at the time of writing.

### Not yet done / limitations

- D is WebSocket-only: the polling writer does not drain `control_rx`, and the
  heartbeat for polling uses `internal_tx` + B. A polling D/equivalent is a
  required follow-up before an upstream PR (WS-only must not be presented as
  the whole Engine.IO fix).
- The unit tests exercise control insert/survival, not the WS writer's selection
  under continuous replenishment. FL-02/FL-04 (continuous queue, heartbeat
  selected, Ping not behind the whole backlog) need an integration test with a
  controllable sink/producer; NOT RUN yet.
- FL-05..FL-12, performance (flush counts/bytes, write counts, CPU/RSS,
  throughput, p50/p95/p99), and WSTP P7 E2E (plain relay 20/24/32/64MiB FD,
  repeated, then 256MiB/1GiB, A/B unmodified vs D) are NOT RUN.
- The 20MiB WSTP causal link is not experimentally confirmed with D. R37b
  confirmed engineioxide Ping insert Full under backpressure; whether that is
  the 20MiB plain-relay boundary (vs #805-style writer parking/flush/backlog)
  requires P7 with timestamps/reason logging. `engineio_msgtest` still does not
  log the server DisconnectReason; add it and re-run the 4KiB slow-reader case.

## 5. Minimal repro / regression

- `crates/engineioxide/src/socket.rs` unit tests `hb03_*` and
  `hb02_persistent_full_control_survival` construct a Socket with
  `max_buffer_size=2`, fill the normal queue, and exercise the heartbeat with a
  controllable drain/Pong. HB-03 fails pre-fix (immediate error), passes with
  B/D; HB-02-D passes with D (survival via control). The tests are
  WSTP/transport independent and deterministic with the controlled drain.
- For upstream, a test in `crates/engineioxide/tests/` using the repo's
  `fixture.rs` (mock WS/polling) is preferred; the current unit tests validate
  the logic and should be ported/extended with the integration FL tests.

## 6. A–H comparison status

- A unmodified 0.18.1: HB-03/02 fail (immediate timeout); reproduced.
- B bounded insert wait: HB-03 pass; HB-02 bounded error (no survival).
- C control channel only: control insert/survival in HB-02-D; writer priority
  under continuous replenishment NOT separately tested.
- D bounded drain only: not implemented separately.
- E flush conditions: per-batch flush prototype; optimized bounded/idle/timer
  NOT implemented/measured.
- F/G/H: not fully assembled. H (best minimal) is TBD after FL/performance/E2E.

## 7. Upstream submission candidates (not posted)

1. Ping insert Full immediate timeout (B and/or C/D).
2. Continuous drain bounded/fairness (one PacketBuf/iteration or bounded
   messages/bytes/time; control at boundaries).
3. Heartbeat priority channel + flush (D/G), including polling.

Each needs its own repro, regression tests, compatibility (WS/polling, v3/v4,
upgrade/close/shutdown, half-close, batch atomicity, FIFO), resource bounds, and
performance. Keep diagnostics/experimental switches out of the upstream patch;
rebase onto the target upstream commit (0.19.2/main includes #817/#805) and
run its CI/test suites. The sstp patch is experimental (0.18.1, WS-only D,
per-batch flush) and is not the final upstream patch.