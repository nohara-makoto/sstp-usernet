Title: Engine.IO v4: a full outgoing packet queue causes immediate HeartbeatTimeout under sustained traffic

Summary
On Engine.IO v4 WebSocket (and the shared heartbeat path), when the outgoing
packet queue (`internal_tx`, capacity `max_buffer_size`) is full of normal data,
the server heartbeat's `try_send(Packet::Ping)` fails and is immediately mapped
to `Error::HeartbeatTimeout`, closing a session whose client may be healthy.
The heartbeat does not wait for a slot and does not use a separate control
path. This is distinct from the previously fixed extra-Pong/Ping signal channel
(`heartbeat_tx`, capacity 1) in #817.

Environment
- engineioxide 0.18.1 (crates.io; tag engineioxide-v0.18.1, release commit
  cf4a60d/885e451). Also observed on current main (0.19.x, 2026-12-18): the
  Ping insert code is still `internal_tx.try_send(Ping).map_err(|_| HeartbeatTimeout)`.
- Transport: WebSocket (polling shares the same `internal_tx` for the heartbeat
  insert; polling also has the bounded-queue behavior).
- Engine.IO protocol v4. Any application that sends normal data faster than the
  transport drains can reproduce it; no WSTP/SSTP/SOCKS/Yamux/custom credit
  requirement.

Affected versions
0.18.1 and current upstream main (the insert code is unchanged on main).
#817 (merged 2026-11-01) fixed the `heartbeat_tx` full-signal mapping, not this
`internal_tx` Ping insert.

Minimal reproduction
A standalone engineioxide test (no WSTP) with `max_buffer_size` small (e.g. 2),
a handler that fills the outgoing queue with normal packets and a controllable
writer/drain, and the heartbeat job. With the queue full and no immediate drain,
the heartbeat logs `emitting ping` and then `heartbeat error` without logging
`waiting for pong`; the session closes with HeartbeatTimeout. A variant with a
bounded drain after ~150ms shows the insert succeeds only if the caller waits
for a slot (current code fails immediately). The sstp R38 experimental patch
contains unit tests (`hb03_*`, `hb02_persistent_full_control_survival`) and a
WS control-channel/writer prototype; they are WSTP-independent. A minimal
upstream test can be added in `crates/engineioxide/tests/` using the existing
`fixture.rs` (mock WS/polling) or a focused unit test in `socket.rs`.

Expected behavior
Under sustained normal traffic, a full outgoing queue must not immediately
false-time-out the heartbeat. Either the heartbeat waits a bounded time for a
slot, uses a dedicated control channel with single-writer priority at packet
boundaries, or otherwise preserves liveness detection while keeping memory
bounded. A client that never responds must still be disconnected within a finite
time.

Actual behavior
`emitting ping` → (no `waiting for pong`) → `heartbeat error` (HeartbeatTimeout)
→ session closed. Observable counters: internal queue Full, normal-data backlog,
control channel not involved. If the queue drains shortly, the current code
still fails at that tick; it does not retry.

Relevant source
- `crates/engineioxide/src/socket.rs`: `heartbeat_job_v4` (Ping insert via
  `internal_tx.try_send`, immediate `Error::HeartbeatTimeout`), `heartbeat_job_v3`
  (Pong insert on client Ping), `Socket::internal_tx`, `reserve`/Permit (same
  channel, no dedicated control slot).
- `crates/engineioxide/src/transport/ws.rs` / `polling.rs`: writer drains
  `buffered_rx` with `try_recv` until empty, then flushes; heartbeat_tx signal
  handling (#817). The drain-to-empty loop can delay outer/control processing
  under continuous replenishment (separate fairness issue).
- `heartbeat_tx` (capacity 1) #817: extra Pong/Ping while one is queued is now
  ignored; this issue is the other control path (Ping into `internal_tx`).

Observed logs (TRACE/DEBUG, same SID, monotonic)
```
emitting ping
waiting for pong
pong received
...
emitting ping
heartbeat error (heartbeat timeout)
heartbeat job completed
```
The failing tick has `emitting ping` and no `waiting for pong`, proving the
insert failed before waiting; a Pong-wait problem would show `waiting for pong`.

Root cause analysis
The heartbeat shares the normal-data bounded channel and treats any insert
error as an immediate timeout. There is no priority, bounded wait, or separate
control path. This is an implementation/protocol-design issue in engineioxide,
not evidence that the client is dead. Whether the same mechanism explains a
specific large-transfer stall requires end-to-end timestamps and the server
disconnect reason; this issue does not assert that it does.

Suggested improvement
Prefer a dedicated small bounded control channel for heartbeat Ping/Pong with a
single writer that checks control at PacketBuf boundaries and limits normal
drain per iteration (or otherwise guarantees control opportunities without
waiting for the queue to empty), plus a bounded wait as a fallback/minimal fix.
Keep normal FIFO and PacketBuf atomicity; do not split an in-flight message;
do not introduce unbounded queues/tasks or busy loops; handle polling and v3/v4,
close/upgrade/shutdown; preserve dead-client detection. A bounded insert wait
alone is a smaller fix but does not provide priority under sustained saturation.

Related
#817 (heartbeat_tx full signal), #805 (parked writer/close), #849 (heartbeats
after failed emission), #172 (Permit/emit errors), #602/#744 (volatile/buffer
pressure, not this). Node.js #2666 (priority/chunking precedent) and #5450 /
da008a5 (timeout-grace refresh) are related prior art; they are independent
ideas and are not being copied verbatim.

Facts vs inferences
Facts: the code uses shared `internal_tx` and maps insert errors immediately;
#817 changed the other channel; main still has this insert. Inference: a
dedicated/bounded design would avoid this false timeout; the exact effect on a
given large transfer requires the E2E measurements in this issue's follow-up.