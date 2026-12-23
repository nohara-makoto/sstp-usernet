# R39 P3 Engine.IO Internal Send Queue Lifecycle

## Engine.IO version

- engineioxide 0.18.1 (crates.io official), fork at
  `/home/makoto/wstp-work/forks/socketioxide-r38` (cf4a60da) with R38 control
  priority + metrics + (P3-G) graceful close.

## Close path in engineioxide 0.18.1 (official)

`Socket::close(reason)`:
1. `self.send(Packet::Close).ok();` — best-effort enqueue of the close packet
   into `internal_tx` (mpsc, capacity `max_buffer_size`). Errors (Full/Closed)
   are ignored.
2. `(self.close_fn)(self.id, reason)` → `Engine::close_session(sid, reason)`:
   - removes socket from map
   - cancels `cancellation_token`
   - spawns a task that waits for the transport task to release `internal_rx`
     lock, then `buffered_rx.close()`, then `handler.on_disconnect`.

The writer task (the WS forward task) drains `internal_rx.buffered_rx` and
writes to the transport. On cancellation it stops. The close packet enqueued
in step 1 may or may not be drained before cancellation.

## Key finding: close() is immediate-cancel

engineioxide 0.18.1 `close()` does NOT await the drain of `internal_tx`. It
cancels the transport task immediately. Any data packets enqueued before
close (the PipeStream drain) may be lost if the writer is cancelled before
draining them. This is the root cause of the truncation: the adapter's
PipeStream drain (cbd3f8b) ensures the adapter pump drains, but the
engineioxide internal queue (between the adapter's emit and the transport's
write) is not drained by close().

## Completion conditions (must not be conflated)

1. Yamux side write completes (PipeStream pump drain)
2. PipeStream drain completes (poll_shutdown returns)
3. engineioxide internal queue enqueue completes (emit returns Ok)
4. engineioxide internal queue dequeue completes (writer recv)
5. writer feed completes (emit_ws_message)
6. transport flush completes (flush_ws)
7. peer Engine.IO receive completes
8. peer Yamux receive completes
9. peer application receive completes

`Socket::closed()` (internal_tx.closed()) only resolves after close_session
closes buffered_rx — i.e. after the transport task releases the lock. It does
NOT guarantee that enqueued data was written to the transport.

## WebSocket vs Long Polling

- WebSocket: forward_to_socket drains internal_rx and writes to the WS sink.
  close() cancels the token → forward task stops → in-flight data may be lost.
- Long Polling: pending poll requests hold internal_rx lock; close_session's
  spawned task waits for the lock, then closes buffered_rx. In-flight data in
  a pending poll response may be lost if the poll is cancelled.

## P3 measurement status

The internal queue depth (enqueue/dequeue/feed/flush) is not directly
exposed by engineioxide 0.18.1. The fork's ws-metrics feature counts
normal_recv/control_recv/normal_sent. For P3 we rely on:
- `R39_METRICS` jsonl (stream_write/stream_read, driver_close_ok/forced).
- PipeStream drain (cbd3f8b) oneshot completion as the adapter-side drain
  marker.
- engineioxide close() as the immediate-cancel marker.

The truncation is reproduced when close() cancels the writer before it drains
the enqueued data. The PipeStream drain alone does not prevent this because
the engineioxide internal queue is a separate buffer.

## Implication for P3-G

A graceful close must drain the engineioxide internal queue before cancelling
the transport task. The fork's `close_gracefully(reason, drain_deadline)` does
this by polling `internal_tx.capacity() == max_capacity()` (queue empty) with
a bounded deadline, then calling the normal close().
