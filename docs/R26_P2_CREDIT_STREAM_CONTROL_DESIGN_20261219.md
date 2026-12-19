# P2 — WSTP credit-based stream control design (2026-12-19)

Status: design only. Production wire unchanged; production integration requires
a subsequent review. Isolated PoC (P4) models the design; it does not modify
the production Engine.IO/WSTP wire. No upstream fork/mod, no new own-code
`unsafe`, no auth/ACL/Crypto Binding change.

## 1. Goal and the central constraint

Provide application-level, directional, byte-based flow control for WSTP
streams, inspired by InfiniBand credits and SSH channel windows, so a slow
consumer cannot cause unbounded server/transport memory and a fast producer
cannot silently outrun the receiver.

**Central constraint (P2/P4 requirement):** logical byte credits alone do
not bound transport memory. The Engine.IO receive path in the pinned
engineioxide 0.18.1 reads continuously and invokes `on_binary` without a
pause/backpressure handle (P1/R25). Therefore a credit layer only bounds the
application/queue memory if it is integrated with a transport that can
*stop reading* when the credit window is exhausted (or if the transport has
its own bounded receive queue that the credit layer controls). The design
therefore specifies a **credit-aware transport boundary**: the transport must
pause reads when the peer's credit window is exhausted and must not accept
data beyond the negotiated window + its own bounded capacity. The PoC models
both a credit-aware transport (credits bound the transport queue) and a
non-credit-aware transport (continuous read; credits do NOT bound it), to
prove the requirement and the integration gap.

Memory bound (per direction, per session), with all layers accounted for:

```
transport_in_flight <= min(credit_window, transport_bounded_capacity,
                          engineio_frame_buffer + tls_record_buffers)
app_released_bytes <= credit_window  (credit returned only on capacity release)
global_in_flight <= sum(session windows) + global_headroom <= global_budget
```

TLS record expansion and Engine.IO fragmentation/frame limits are included in
`transport_bounded_capacity` and the frame accounting; a credit is denominated
in *application bytes* but the transport must reserve the expanded/fragmented
bytes (or the window must be defined in transport-byte units with an explicit
conversion). The design chooses **application-byte credits with a transport
reserve factor** and requires the transport to not admit more than the
converted bound; otherwise the credit must be transport-byte-denominated.

## 2. Candidate protocol messages (design)

Opcodes/control types (isolated PoC/proposal; not the production wire):

- `SETTINGS`: initial credit window (per direction), max frame size, per-session
  and global memory budgets, protocol version, capabilities (FIN/RESET/ACK).
- `DATA`: payload with an explicit length; admitted only if the sender has
  credits and the transport has bounded capacity; no silent drop.
- `CREDIT` / `WINDOW_UPDATE`: return N application bytes of credit for the
  named direction, only when the receiver actually released bounded receive
  capacity (queue slot/byte freed, upstream write acknowledged/flushed per
  policy). Cumulative or delta with sequence/ack to avoid ambiguity.
- `FIN`: directional half-close (no data after it in that direction); the
  reverse direction stays open; the peer maps to an upstream FIN/TCP
  half-close when the transport supports it, or a defined EOF.
- `RESET`: abort the session/flow; bounded cleanup; no ambiguous retransmission
  of unacknowledged data (or an explicit idempotent recovery if the design
  chooses one; default: no silent resend).
- Optional `ACK`/`PING` for liveness/fairness (bounded control capacity).

## 3. Invariants and accounting

- Independent directional byte credits: send credits for A->B and B->A are
  separate; a credit in one direction never expands the other.
- Credit returned only when bounded receive capacity is actually released:
  on dequeuing a data item from the bounded queue and (for backpressure-
  critical transports) after the upstream write is accepted/flushed per the
  configured policy; not on send admission, not on a timeout, not speculatively.
- Explicit maximum frame size: `DATA`/`CREDIT`/control frames rejected if
  oversized (RESET/error); the max frame is negotiated and bounded by the
  transport's max frame and the memory budget.
- Per-session and global memory budgets: per-session in-flight bytes/frames
  and a global budget across sessions; exceeding a budget applies backpressure
  (credits) or RESET/abort for abuse, never unbounded growth.
- Bounded control-message capacity independent of exhausted data credits:
  control/CREDIT/FIN/RESET have a separate bounded queue/channel so a
  credit-exhausted data path cannot deadlock control (e.g., FIN/RESET/errors).
- No credit overflow/duplicate credit accounting/unauthorized window
  expansion: credits are monotonically tracked per direction with generation/
  sequence; updates above the max window or for an unknown/expired session
  are rejected/ignored with an error; duplicate/suppressed credits are
  detected (sequence/ack) and not double-counted; the receiver never grants
  more than its configured max window.
- No silent data loss or ambiguous retransmission: DATA is admitted only with
  credits; on RESET/abnormal, unacknowledged data is not silently retransmitted
  (the session is aborted; the application must retry at its level, or an
  explicit idempotent recovery is designed separately). FIN is ordered and
  terminal for its direction; no data after FIN.
- Fair scheduling between sessions: the transport/engine schedules sessions
  fairly (e.g., round-robin/DCE) when multiple sessions compete for the
  transport/read/write; credit grants do not favor a session; global budget
  allocation is bounded/fair. (Exact scheduler is implementation-defined; the
  PoC tests starvation/fairness with multiple sessions.)
- Correct directional FIN and reverse-direction communication: FIN on one
  direction does not close the other; reverse data continues until its FIN;
  EOF-dependent upstream responses work when the transport maps FIN correctly.
- Bounded abnormal termination: RESET/session loss/crash leads to bounded
  cleanup (queues/tasks/FDs), no unbounded waits; absolute deadlines.
- Preserve existing inner TLS 1.3/RPK authentication and ACL: the control
  layer rides the existing authenticated/acepted session; no new auth bypass;
  control messages are integrity-protected by TLS and subject to the same ACL
  (the WSTP CONNECT/egress policy applies to the underlying target; control
  does not grant new egress).
- Compatibility with all four Engine.IO transports (WS, WSS, HTTP Polling,
  HTTPS Polling): the credit layer is above the Engine.IO message framing and
  must work with each transport's framing/polling semantics; polling's
  request/response boundaries and TLS/fragmentation are accounted for; the
  transport must support the pause/backpressure needed (P1 alternative/custom
  server) for the guarantee.

## 4. Integration with Engine.IO / TLS / fragmentation / buffering

The design must be integrated at a boundary that can pause the transport
read. With engineioxide 0.18.1, the `on_binary` callback cannot pause; the
options are (P1/P2 alternatives):
1. A different unmodified Engine.IO server version/crate with a receive
   stream/pause (if one exists; the current max 0.18.1 does not).
2. A minimal Engine.IO server over the existing transport that owns the read
   stream and applies the credit window before invoking the handler (not a
   fork; significant; review).
3. Keep engineioxide but place the credit layer above and accept that app
   credits bound the application queue, not the Engine.IO/transport buffer —
   which does **not** meet the P2 requirement; documented as insufficient.

The PoC models a credit-aware transport (pauses when the window is exhausted)
and a non-credit-aware transport (continuous read) to prove the distinction
and the integration gap. TLS record expansion (e.g., +overhead per record),
Engine.IO fragmentation (max payload/frame splitting), frame-count limits,
and intermediate buffers (socket/HTTP/Engineioxide/transport) are included
in the capacity accounting; the design requires the effective transport
bounded capacity to be measured/configured, not assumed.

## 5. State machines (summary)

Sender (per direction): IDLE -> OPEN (credits available) -> EXHAUSTED (0
credits, waiting) -> OPEN (credit granted) ; FIN sent -> FIN_WAIT (reverse
still open) -> CLOSED. Receiver (per direction): READING (credits granted as
capacity releases) -> EXHAUSTED (pause transport) -> READING ; FIN received
-> half-open (reverse open) -> CLOSED. Session: OPEN -> RESET/ERROR ->
CLOSED (bounded cleanup). Transitions are guarded by credits/budgets/valid
control; invalid credit/oversized frame/unknown session -> error/RESET (fail
closed), no silent downgrade.

## 6. Compatibility and versioning (see P3 for the full design)

Explicit protocol version negotiation; legacy behavior preserved where safe;
no silent downgrade; fail closed on unsupported/invalid negotiation; auth/
authz boundaries unchanged; legacy limitations (e.g., no credit window on
legacy transports/versions) separated from new guarantees. The PoC is
isolated and does not change the production wire.

## 7. What the PoC will prove / not prove

Prove (isolated): credit exhaustion/replenishment, bidirectional exhaustion,
slow consumers, sustained > window (32 MiB/128 MiB/1 GiB scaled/in-memory),
exact integrity, directional FIN/EOF-dependent upstream, cancellation/RESET/
recovery, invalid credits/oversized frames, multiple sessions/fairness, and
the credit-aware vs non-credit-aware transport memory distinction; report
peak RSS/PSS, queue occupancy, outstanding credits, throughput.
Not prove: production Engine.IO integration (requires the P1 alternative/custom
server and a separate review), production wire deployment, or performance
under the real engineioxide transport (which cannot pause). The PoC is an
isolated protocol/state harness, not a production throughput claim.