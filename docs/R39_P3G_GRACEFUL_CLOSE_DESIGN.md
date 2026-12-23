# R39 P3-G Graceful Close Design

## Goal

Add a graceful close to engineioxide that drains the internal send queue
before cancelling the transport task, so that data enqueued before close is
written to the transport.

## Implementation (fork)

`Socket::close_gracefully(reason, drain_deadline)` in the fork
(`/home/makoto/wstp-work/forks/socketioxide-r38`, commit cf4a60da + P3-G
patch):

1. Set `graceful_closing = true` (rejects new emits with Closed).
2. Best-effort enqueue `Packet::Close`.
3. Drain wait: poll `internal_tx.capacity() == max_capacity()` (queue empty)
   with a bounded deadline (`drain_deadline`). Sleeps 10 ms between polls.
   Not a fixed sleep — it polls the actual queue depth.
4. Call `close(reason)` (normal close: cancel + close buffered_rx + on_disconnect).

## State machine

OPEN -> DRAINING -> CLOSING -> CLOSED
Abnormal: OPEN/DRAINING/CLOSING -> ABORTED -> CLOSED

- DRAINING: new emits rejected (graceful_closing flag); drain in-flight.
- CLOSING: transport closed, on_disconnect notified.
- ABORTED: cancellation/transport error during drain; still closes.

## Compatibility

- `close()` (immediate) is unchanged for abnormal paths (HeartbeatTimeout,
  transport error, TCP reset, etc.).
- `close_gracefully()` is an additional method; existing callers unaffected.
- Heartbeat and control packets continue during drain (control_tx separate
  queue, not blocked by graceful_closing).

## Heartbeat coexistence

- DRAINING does not block control packets (control_tx is a separate bounded
  channel polled by the writer with biased select).
- Heartbeat timeout still fires if the peer stops responding; close_gracefully
  does not disable heartbeat.

## WebSocket vs Long Polling

- WebSocket: forward task drains internal_rx during the drain wait (not
  cancelled until close()). Close packet is enqueued before the wait, so it
  is drained. Then close() cancels + closes buffered_rx.
- Long Polling: pending poll requests hold internal_rx lock; close_gracefully
  should acquire the lock (await) before draining, like close_session. The
  current implementation calls close() which spawns the lock-acquire task.
  For Long Polling, a dedicated drain path is needed (NOT IMPLEMENTED).

## Comparison configurations

- C: traditional C alone (relay-end close, no peer-close wait)
- D+: server peer close indefinite wait
- G: C + engineioxide graceful close (close_gracefully)
- G-D: G + R38 control priority (fork ws-control-priority)

## G evaluation (P3-G)

Goal: determine whether G makes the D+ indefinite peer-close wait unnecessary.
Expected: G drains the internal queue before close, so the data enqueued
before close is written. The C relay-end close already closes immediately;
G adds the drain guarantee. If G achieves full data integrity without the
D+ wait, D+ is not needed.

## P3-G2 barrier (updated)

The capacity-polling approach (internal_tx.capacity() == max_capacity()) only
guarantees dequeue, not write/flush. P3-G2 replaces it with a Notify drain
barrier: the forward task signals drain_notify after it has drained remaining
packets AND flushed (try_recv drain + flush_ws, then notify_waiters). close_gracefully
awaits drain_notify.notified() bounded by the deadline, then close(). This gives
a real writer-completion acknowledgment (notify fires after flush, not dequeue).

The forward task checks socket.graceful_closing after each recv batch and, when
set, performs a try_recv drain + flush + notify + break Ok. This prevents the
capacity-polling race where cancellation fires mid-flush.

## Status

- Fork builds (cargo build -p engineioxide OK).
- P3-G2 implementation: close_gracefully + drain_notify barrier in fork.
- NOT YET wired into wstp (wstp still calls socket.close()). Wiring requires
  wstp to call close_gracefully instead of close on the normal path.
- Long Polling graceful close: NOT IMPLEMENTED.
- Real WS end-to-end measurement: NOT RUN.
