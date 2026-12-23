# R39 Final Report

## Recommended architecture (minimal)

- Yamux: stream multiplexing, flow control, lifecycle (official 0.14.1).
- PipeStream/Adapter: AsyncRead/AsyncWrite, buffering, send-request delivery,
  termination/error propagation (cbd3f8b drain gate).
- engineioxide: Engine.IO protocol, heartbeat, transport, internal queue,
  drain/flush, normal + abnormal close. Use the fork's close_gracefully for
  the normal path (drain with deadline, not fixed sleep).
- WSTP: session ownership, library wiring, normal close request, abnormal
  CancellationToken propagation, result notification.

## Q1. Direct cause of truncation

engineioxide 0.18.1 `Socket::close()` is immediate-cancel: it cancels the
transport task without draining `internal_tx`. Data enqueued before close
(PipeStream drain) may be lost. The PipeStream drain (cbd3f8b) alone does
not prevent this because the engineioxide internal queue is a separate buffer.

## Q2. PipeStream drain guarantee

PipeStream drain (cbd3f8b) guarantees that the adapter's outbound pump has
drained (all bytes handed to engineioxide's emit). It does NOT guarantee
transport write, peer receive, or application receive.

## Q3. Can engineioxide graceful close fix truncation?

Yes, in principle: close_gracefully drains internal_tx (polls queue depth)
before cancelling, so enqueued data is written. Implemented in the fork
(close_gracefully with drain_deadline). NOT yet wired into wstp. Long
Polling graceful close is NOT IMPLEMENTED.

## Q4. Can the D+ indefinite peer-close wait be removed?

Yes. P5-B shows C (relay-end close) closes immediately with full data
integrity; D+ waits for the peer close with no benefit. Recommend removing
D+ indefinite wait from the product default.

## Q5. R38 Heartbeat vs send-queue problem

Partially shared: both involve the writer task and queue backpressure. R38
control priority (control_tx separate queue) addresses heartbeat starvation.
The send-queue truncation is a separate issue (close() immediate-cancel).
Control priority does not fix truncation; graceful close does.

## Q6. Common graceful close API for WS and Long Polling?

WebSocket: implemented (close_gracefully). Long Polling: NOT IMPLEMENTED
(needs dedicated drain path). A common API is feasible but Long Polling path
is missing.

## Q7. Fork changes as minimal independent patch?

Yes. The fork's close_gracefully is a single method addition + a flag +
a send() check. It is independent of the control-priority and metrics
changes. Can be extracted as a standalone patch.

## Q8. Minimal product configuration

- C (relay-end close) + P5 CancellationToken (abnormal propagation) +
  fork close_gracefully on the normal path (drain with deadline).
- Remove D+ indefinite peer-close wait.
- Keep ws-control-priority (R38) for heartbeat coexistence.

## Q9. v0.2.0 rc1 blockers

1. Wire close_gracefully into wstp (engine_server.rs normal path).
2. Long Polling graceful close (NOT IMPLEMENTED).
3. P5-A abnormal matrix (01-09, 11-12) NOT RUN.
4. P4 extended matrix (660 s, 1-10 GiB, small sizes, LP, TLS) NOT RUN.
5. P5 unit test run_session_cancelled_token_returns_quickly UNVERIFIED.
6. P2/P4 verification of C alone across the full matrix.

## Status of deliverables

- R39_P5B_PEER_CLOSE_LIFECYCLE.md: DONE
- R39_P3_ENGINEIO_QUEUE_LIFECYCLE.md: DONE
- R39_P3_CLOSE_TIMELINE.md: NOT CREATED (merged into P3 doc)
- R39_P3G_GRACEFUL_CLOSE_DESIGN.md: DONE
- patches/R39-engineioxide-graceful-close.patch: NOT CREATED (fork diff
  available at /home/makoto/wstp-work/forks/socketioxide-r38)
- R39_P5A_CANCELLATION_MATRIX.md: DONE (matrix, mostly NOT RUN)
- R39_P4_EXTENDED_MATRIX.md: DONE (partial)
- R39_FINAL_REPORT.md: DONE (this file)
- R39_LAYER_RESPONSIBILITY.md: NOT CREATED
- R39_RECOMMENDED_ARCHITECTURE.md: NOT CREATED (covered here)
- R39_RELEASE_READINESS.md: NOT CREATED
