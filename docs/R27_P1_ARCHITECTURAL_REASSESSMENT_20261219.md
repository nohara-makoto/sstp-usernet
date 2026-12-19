# R27 P1 — Reassessment of the architectural conclusion (2026-12-19)

Status: reassessment and partial experiment. No production wire/data-path
change, no Engine.IO replacement/fork, no new unsafe, no auth/ACL/Crypto
Binding/privilege weakening. R26 HEAD `cbcfa5e`, R25 candidate `fc1cce9`,
R24 commits/manifests/evidence preserved.

## 1. Corrected reading of R26

The R26 `nofire` experiment used a **fire-and-forget sender** (the harness
did not enforce credits) and a receiver with an **unbounded buffer**. That
demonstrates buffering without effective flow control. It does **not** prove
that a compliant WSTP sender enforcing byte/frame credits before submitting
DATA requires a pause-capable Engine.IO receiver. A compliant sender keeps
in-flight data at or below the authorized window; a receiver with a bounded
queue and fail-closed overflow handling can remain safe even if it keeps
reading, provided the sender is compliant and the accounting includes all
layers. The open question is end-to-end over the real Engine.IO path, not
the old unbounded/nofire model.

## 2. Distinctions required by R27

1. **Flow control between compliant WSTP peers.** Sender-side credits must
   bound DATA and control submissions; normal exhaustion is sender waiting,
   not disconnection. Receiver release credits only when bounded capacity is
   actually freed (application/transport write policy), accounting for TLS
   records, Engine.IO fragmentation/frame counts, queue elements, and
   intermediate buffers.
2. **Local transport buffering and framing overhead.** TLS record expansion,
   Engine.IO packet/fragment framing, socket/HTTP/polling buffers, and the
   adapter queue are part of the effective bound. A byte-credit window alone
   is insufficient if arbitrary fragmentation can exhaust a bounded message
   queue; frame/count budgets and a reserve/conversion are required.
3. **Malformed/non-compliant peers.** A peer that submits beyond credits or
   sends oversized/invalid frames/controls must fail closed with bounded
   memory (reset/close), never unbounded allocation or cross-session impact.
   The receiver can detect a violation when DATA arrives with the full
   inbound window outstanding (or invalid credits/frames/settings) and reset.
4. **Underlying TCP congestion control.** Credits are application-level
   authorization; TCP congestion/flow control is separate and must not be
   replaced or weakened. Credit exhaustion is not a congestion collapse.

## 3. Hypothesis and partial evidence

Hypothesis: a compliant WSTP sender enforcing bounded byte and frame credits
before submitting DATA can operate safely over the existing unmodified
engineioxide receive callback without receive-side pause/resume, with the
receiver bounded/fail-closed.

Partial PoC evidence (custom TCP model, loopback, fixed binaries):
- **Non-compliant sender + bounded non-pausing receiver (`nofire_bounded`,
  32 MiB discard, slow reader, window 64 KiB, queue 16): PASS/fail-closed.**
  The server aborted `credit_violation: DATA beyond authorized inbound
  window`, peak RSS ~23.4 MB / PSS ~12.4 MB, queue occupancy ~4–5 buffers —
  bounded, no 32 MiB growth. This shows a non-pausing bounded receiver can
  fail closed on a violating sender and does not need to pause for safety.
- **Compliant sender + non-pausing receiver (`credit_bounded`, 1 MiB/32 MiB
  echo): BLOCKED/stalled.** The server logged credits to ~114–245 KiB and
  then transport EOF/client timeout; the non-pausing bounded receiver with
  the decoupled echo queue produced backpressure deadlocks/stalls in this
  PoC pass. This is a PoC/integration defect, not evidence that the
  architecture is impossible; it must be fixed before the hypothesis is
  claimed green.
- **Compliant sender + pausing receiver (`credit`, interleaved echo):**
  1 MiB/256 KiB-class runs pass with integrity; 32 MiB progressed credits to
  the full size but the final FIN/result/hash harness completion was BLOCKED
  in R26; the decoupled echo (sentinel) regressed small credit runs with a
  queue-full/backpressure deadlock in this pass. The PoC has structural
  backpressure/FIN issues to resolve (P2).

The old R26 unbounded `nofire` 32 MiB run (server RSS ~57.7 MB, queue ~1,702
buffers) remains the no-flow-control counterexample; it is not the compliant
sender case.

## 4. Accounting required before a green claim

- TLS handshake/record overhead: include record expansion and handshake
  buffering in the effective in-flight/transport bound; do not count only
  application bytes.
- Engine.IO fragmentation/frame limits: bound both bytes and message/frame
  counts; a byte window alone must not allow fragmentation to exhaust a
  bounded message queue. Use max frame, queue element counts, and a reserve
  or transport-byte-denominated window with explicit conversion.
- Outstanding DATA and control messages: control capacity/priority bounded
  independently; control must not be starved by exhausted data credits, but
  control cannot bypass bytes already queued in an ordered stream. Define
  the ordered-stream/control interaction explicitly and test it.
- Intermediate transport buffers: engineioxide inbound queue, adapter channel,
  TLS/socket/HTTP/polling buffers; measure/configured bound, not assume.
- Per-session and global memory budgets: enforce with absolute deadlines and
  fail-closed cleanup; global budget across sessions, fairness.
- Credit violations/malicious peers: window-based violation detection,
  oversized frames/settings, duplicate/invalid credits, integer overflow,
  RESET/abrupt failure; bounded fail-closed and resource recovery (P6).
- Normal credit exhaustion: sender waits; no disconnect. Only protocol
  violations/overflow/abuse fail closed.

## 5. Conclusion / non-claims

The R26 conclusion that a pause-capable receiver is mandatory is **not
supported by the nofire experiment alone**. The preferred architecture —
WSTP-owned credits over unmodified Engine.IO, sender-enforced, receiver
bounded/fail-closed — remains viable and is the direction. However, the
end-to-end compliant/non-pausing PoC is **BLOCKED** by PoC backpressure/FIN
defects, and the real Engine.IO/inner-TLS four-transport integration is NOT
IMPLEMENTED in this pass. No Engine.IO replacement is proposed; no production
wire change. Request PoC fixes and a real-path demonstration before any
architecture change/review beyond the current direction.