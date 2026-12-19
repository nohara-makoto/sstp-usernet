# R27 P6 — Security and resource bounds: status (2026-12-19)

Status: partial. One negative class passes in the custom-TCP PoC; the full
P6 list and the real Engine.IO/inner-TLS path are NOT RUN/BLOCKED. No
production wire/data-path change; no Engine.IO replacement; no new
unsafe/auth/ACL/Crypto Binding/privilege weakening. R26 HEAD `cbcfa5e`,
R25 candidate `fc1cce9`, R24 evidence preserved.

## 1. PASS / evidenced

- Non-compliant fire-and-forget sender + bounded non-pausing receiver
  (`nofire_bounded`, 32 MiB discard, slow reader, window 64 KiB, queue 16):
  **bounded fail-closed** — server aborted `credit_violation: DATA beyond
  authorized inbound window` at the window; peak RSS ~23.4 MB / PSS ~12.4 MB,
  queue occupancy ~4–5 buffers, independent of the 32 MiB total. This is the
  key non-compliant-peer/resource-bound evidence: a violating sender cannot
  cause unbounded allocation in this model, and the receiver does not need
  to pause to fail closed.
- The PoC connection code has window-based credit-violation detection,
  oversized-message/unknown-stream/abort paths, bounded queues, and absolute
  cleanup deadlines in the surrounding WSTP adapter/engine_server (existing
  R24/R25 work), but the deterministic test matrix below is not all green.

## 2. NOT RUN / BLOCKED (P6 list)

- Unauthorized credit expansion / window expansion beyond the negotiated
  maximum: code intent exists; deterministic positive/negative test NOT RUN.
- Duplicate/invalid/stale credit updates, integer overflow, credit cumulative
  nonce/replay: NOT RUN as deterministic tests (the PoC logs/stale handling
  exists but is not a covered matrix).
- Oversized DATA frames, excessive fragmentation, frame-count exhaustion:
  the PoC has max-frame/length checks and the real Engine.IO adapter has
  max-message checks, but the P6 fragmentation/frame-count matrix is NOT RUN.
- DATA beyond authorized credits: the `nofire_bounded` window-violation test
  PASSes (above); a compliant-vs-non-compliant pair and invalid-credit
  cases need deterministic coverage.
- Invalid SETTINGS/version negotiation, RESET/cancellation, abrupt transport
  failure: the PoC has RESET/abort paths but these scenarios are NOT RUN in
  this pass; the real engineioxide path (P3) is NOT IMPLEMENTED.
- Multiple concurrent sessions/fairness, resource recovery after disconnect:
  NOT RUN in this pass (single-stream PoC; the real WSTP has multi-session
  tests but the credit-path negatives are not executed).
- Real-engineioxide/inner-TLS security negatives: NOT RUN because P3 is not
  implemented.

## 3. Preserved boundaries

Existing TLS 1.3/RPK authentication, ACLs, Crypto Binding, and privilege
boundaries are preserved; R26/R27 added no product auth/ACL/Crypto Binding
or privilege change. A non-compliant peer must not cause unbounded allocation
or compromise other sessions; the PoC's bounded fail-closed result is
consistent with that goal, but the full matrix and real-path verification
remain outstanding.

## 4. Explicit status

PARTIAL: non-compliant sender bounded fail-closed PASS. Full P6 negative
matrix and real-engineioxide security tests NOT RUN/BLOCKED. No production
wire/auth/ACL/Crypto Binding/privilege change; no Engine.IO replacement.