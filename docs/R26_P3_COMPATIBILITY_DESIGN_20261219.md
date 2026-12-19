# R26 P3 — Compatibility and protocol-version negotiation design (2026-12-19)

Status: design only. The production WSTP/Engine.IO wire is **unchanged** in
R26; the isolated P4 PoC implements a separate experimental protocol. Any
production wire change, integration, or enablement requires a subsequent
review/approval. No upstream fork/mod, no new own-code `unsafe`, no auth/ACL/
Crypto Binding weakening, no production wire change without approval.

This document specifies explicit version negotiation, legacy compatibility,
fail-closed behavior, the proposed wire format, state machines, invariants,
and error handling for the credit-based stream-control layer from P2.

## 1. Principles

1. **Explicit negotiation, never silent downgrade.** A connection uses the
   credit protocol only when both endpoints explicitly advertise and agree
   on a supported version/capability set. Otherwise it uses the explicitly
   selected legacy behavior (only when the deployment opts in) or fails
   closed.
2. **Fail closed.** Unsupported, ambiguous, invalid, or mismatched
   negotiation, invalid credits, oversized frames, unknown/expired streams,
   or window violations abort the affected stream/connection with RESET and
   a bounded cleanup; they never silently continue with reduced guarantees.
3. **Authentication/authorization boundaries unchanged.** The control layer
   rides the existing authenticated/encrypted WSTP session (inner TLS 1.3 /
   RPK, Engine.IO transport). It adds no new authentication bypass, no new
   egress permission, and no weakening of ACL/Crypto Binding. Control
   messages are integrity-protected by the existing TLS session and subject
   to the same ACL/egress policy as the underlying target.
4. **Legacy limitations are documented separately.** A legacy connection
   retains the R25 bounded-queue/close-on-full behavior and its known
   limitations; it is not described as credit-based or memory-bounded by
   credits. New connections that negotiate the credit protocol get the new
   guarantees only when the transport can pause reads.
5. **No wire change without approval.** R26 is design + isolated PoC. The
   production binary remains on the current wire/behavior until a reviewed
   implementation and candidate manifest exist.

## 2. Protocol version and capability negotiation

### 2.1 Versions

- `0` (legacy): the current R25 WSTP behavior (Engine.IO payload relay with
  the adapter's bounded queue/close-on-full). No credit guarantees.
- `1` (credit-based): the P2 message set (SETTINGS, DATA, CREDIT/WINDOW_UPDATE,
  FIN, RESET) with directional byte credits and the invariants in this doc.

Negotiation is explicit and per connection, before any stream data is
exposed. The first control exchange after the existing authenticated
connection is a two-way capability/settings exchange. Until it completes
successfully, the connection is `NEGOTIATING` and carries no application
data (control-only, bounded).

### 2.2 Exchange

Proposal (versioned, for review; not the production wire):

1. Endpoint A sends `SETTINGS` with:
   - protocol version (0 or 1),
   - supported versions/capabilities (credit, FIN, RESET, max frame, budgets),
   - initial and maximum byte windows for each direction,
   - maximum frame size, queue/control capacity, per-session and global
     memory budgets,
   - role/transport hints if needed (the transport is already established).
2. Endpoint B validates and replies with its `SETTINGS`/negotiation result:
   - agree on the highest common version and the intersection of required
     capabilities,
   - choose per-direction windows as the minimum of the offered/supported
     values, capped by the negotiated maximum,
   - echo a nonce/transaction id to correlate the exchange and prevent
     stale/duplicate negotiation messages.
3. Both sides move to `OPEN` only after both settings are valid and applied.
   If either cannot accept the other's proposal or the common version is not
   supported, it sends a definitive error/RESET and closes/aborts the
   affected scope; it does not silently pick another version.

Rules:

- Both peers must send their proposal; one-sided silence/timeout is a
  failure (RESET/close), not an implicit legacy choice.
- A client that supports v1 but receives only a v0-capable server must not
  silently run v1-in-v0 semantics; it either uses the explicitly configured
  legacy fallback (operator opt-in) or fails closed.
- A server that receives a v1 proposal from a client in a deployment where
  legacy-only is enforced rejects v1 with a clear error (policy fail-closed),
  unless the operator has explicitly enabled mixed/legacy compatibility for
  that endpoint.
- No version rollback after `OPEN`; a later unsupported/invalid control
  message is an error, not a negotiation downgrade.
- Legacy clients/servers that do not implement v1 continue to use the
  current behavior only where the deployment explicitly permits mixed
  mode. Mixed mode is a separate, documented limitation and is not the
  default for new deployments.

### 2.3 Why not implicit downgrade

The current R25 wire has no credit semantics. Treating a v1 peer as v0, or
assuming credits when only a queue bound exists, would hide the P1/P2
limitation and could violate the memory-bound/FIN guarantees. Explicit
negotiation keeps the legacy limitation visible and fail-closed.

## 3. Proposed wire format (experimental, for review)

Framing above the established transport: length-prefixed messages with a
type byte; lengths are validated before allocation. The PoC uses this exact
shape; production adoption would require a reviewed mapping onto Engine.IO
v3/v4 and all four transports.

Message types (candidate):

| Type | Payload (candidate) | Purpose |
|---|---|---|
| SETTINGS | version u8, supported versions/caps, initial window dir0 u64, initial window dir1 u64, max window u64, max frame u32, queue/control capacity u32, per-session budget u64, global budget u64, flags u64, nonce u64 | Negotiate version/capabilities/windows/budgets |
| DATA | stream u64, payload bytes | Application data; admitted only with send credits and transport capacity |
| CREDIT | stream u64, direction u8, cumulative credits u64, nonce u64 | Grant bytes in one direction only when bounded receive capacity is released |
| FIN | stream u64, direction u8 | Directional half-close; no data after it in that direction |
| RESET | stream u64, reason u32, optional message | Abort flow/session with bounded cleanup; no silent retransmission |

Rules:

- Directional byte credits: direction 0 and direction 1 are independent; a
  credit in one never expands the other.
- Credits are denominated in application bytes; the transport must account
  for TLS record expansion, Engine.IO fragmentation/frame overhead, and
  intermediate buffers, or define window units in transport bytes with an
  explicit conversion. The PoC models a credit-aware transport whose bounded
  capacity includes these layers; a non-credit-aware transport is shown
  not to be bounded by logical credits.
- Maximum frame size is negotiated and enforced before allocation; oversized
  DATA/control is rejected/RESET without a large allocation.
- Cumulative credits with nonce/sequence prevent duplicate accounting; stale
  credits are ignored/rejected as policy requires; credits above the
  negotiated maximum are rejected; no unauthorized window expansion.
- FIN is ordered and terminal for its direction; the reverse direction
  remains open; no data after FIN in that direction.
- RESET aborts the flow/session; unacknowledged data is not silently
  retransmitted (the application retries or an explicit recovery design is
  used separately).
- Control messages (CREDIT/FIN/RESET/SETTINGS) have bounded capacity and
  priority independent of exhausted data credits; they cannot be starved by
  DATA buffering, and a bounded overflow/pause applies (documented bound).

## 4. State machines (summary)

Connection: `NEW -> NEGOTIATING -> OPEN -> CLOSING -> CLOSED`; any invalid
transition/control -> `ERROR -> CLOSED` with bounded cleanup. Version
mismatch/unsupported -> `ERROR`/RESET, no silent fallback.

Per-direction sender: `IDLE -> OPEN (credits available) -> EXHAUSTED (0
credits, wait) -> OPEN (credit granted)`; `FIN_SENT -> FIN_WAIT (reverse
still open) -> CLOSED`. No DATA after FIN; credit exhaustion blocks the
sender (bounded wait/absolute deadline), it does not drop.

Per-direction receiver: `READING (grants credits as capacity is released) ->
EXHAUSTED (pause transport/read) -> READING`; `FIN_RECEIVED -> HALF_OPEN
(reverse open) -> CLOSED`. FIN is terminal for that direction.

Stream: `OPEN -> FIN_SENT/FIN_RECEIVED (half-open) -> CLOSED` or
`RESET/ERROR -> CLOSED`. RESET is terminal for that stream; the connection
can remain open for other streams if the policy supports multiplexing (the
PoC primarily uses one stream per connection; the design allows multiple
streams with per-stream budgets and fair scheduling).

Session/connection cleanup: RESET/timeout/abrupt transport close -> cancel
tasks, close queues/FDs, release credits/IP/state, and notify the app with
a bounded error; no ambiguous retransmission; absolute deadlines for bounded
drains/cleanup (delivery is proven end-to-end, not by a fixed sleep).

## 5. Invariants

- I1 Directional credits: credits are per direction; one direction's credit
  never grants capacity in the other.
- I2 Release-based credits: a credit is returned only when bounded receive
  capacity is actually released (queue slot/byte freed to the app, and for
  transport-critical paths after the configured write/flush policy), not on
  send admission, timeout, or speculatively.
- I3 Maximum frame/budget: frames/budgets are negotiated and enforced
  before allocation; oversized/invalid messages fail closed.
- I4 No overflow/duplicate/unauthorized expansion: cumulative credits are
  monotonic per direction, duplicates/stale values are detected, grants are
  capped by the negotiated maximum, and window expansion beyond the maximum
  is rejected.
- I5 No silent loss/ambiguous retransmission: DATA is admitted with
  credits; RESET/abnormal does not silently resend; FIN is ordered/terminal;
  the application owns retry/idempotency unless an explicit recovery design
  is approved.
- I6 Control independence: control messages have bounded capacity/priority
  and are not starved by exhausted data credits within the documented bound.
- I7 Fairness: multiple sessions/streams compete fairly; credit grants and
  global budgets do not favor a session; the PoC tests starvation/fairness.
- I8 Directional FIN/reverse: FIN in one direction leaves the reverse
  open; EOF-dependent upstream responses work when the transport maps FIN
  correctly; the reverse direction continues until its own FIN.
- I9 Bounded abnormal termination: RESET/loss/crash leads to bounded cleanup
  (queues/tasks/FDs), absolute deadlines, and no unbounded waits.
- I10 Auth/ACL unchanged: the control layer runs inside the existing
  authenticated/encrypted session and cannot create egress or bypass ACL;
  control messages are TLS-protected and subject to the same policy.
- I11 Transport-bound: logical credits bound the actual receive queue only
  when the transport can pause/read-admission control. The PoC proves the
  distinction; a non-credit-aware transport is not claimed to be bounded.

## 6. Error handling and fail-closed cases

| Condition | Behavior |
|---|---|
| Unsupported/unknown protocol version | Negotiation error/RESET; no downgrade; clear log (no secrets) |
| Missing/duplicate/mismatched SETTINGS or nonce | RESET/close; fail closed |
| Invalid credit (stale, duplicate, overflow, > max, unknown stream) | Ignore stale per policy / RESET stream or connection; never apply twice or expand beyond max |
| DATA without credits / window violation | Sender must not send; receiver treating one as valid resets/fails closed (no admission) |
| Oversized frame/length before allocation | Reject/RESET without large allocation; connection policy |
| Unknown/expired stream or RESET for a live stream | Defined no-op/error; no cross-stream leakage; bounded cleanup |
| FIN after DATA ordering violation / DATA after FIN | RESET/stream error; fail closed |
| Transport cannot pause (non-credit-aware) | Do not claim credit memory bound; either use a pause-capable transport or apply the documented last-resort bounded queue/close policy with the limitation visible |
| Timeouts/abrupt close/reset | Bounded cleanup, absolute deadlines, resource release, app notified; no silent success |
| Auth/ACL/Crypto Binding failure | Existing fail-closed path; control layer does not bypass; connection not opened for data |

Logs: non-sensitive metadata only (versions, reasons, counters, bounded
errors); no credentials, NT hashes, keys, payloads, or credit secrets.
Rate-limit repeated errors.

## 7. Legacy compatibility matrix

| Endpoint A \ B | v1 credit | v0 legacy (opt-in mixed) | Unsupported/invalid |
|---|---|---|---|
| v1 credit | Negotiate v1; full guarantees if transport pause-capable; else do not claim credit bound | Only with explicit operator mixed-mode config; v1 side must not silently use v0 semantics; documented legacy limitation; otherwise fail closed | RESET/error; no data |
| v0 legacy | Only with explicit mixed-mode config; legacy behavior/limitations; no v1 guarantees; otherwise fail closed | Current R25 behavior (bounded queue/close-on-full), limitations documented | RESET/error |
| Unsupported/invalid | RESET/error | RESET/error | RESET/error |

Default new deployments: v1 if both support it and the transport is
pause-capable; no mixed mode unless explicitly configured. Legacy
deployments retain current behavior; the credit guarantee is not claimed for
them. Mixed-mode connections are separated from new-protocol guarantees in
docs/metrics.

## 8. Transport/Engine.IO compatibility accounting

- All four Engine.IO transports (WebSocket, WebSocket+TLS, HTTP long-polling,
  HTTPS long-polling) must be exercised in the PoC. Polling request/response
  boundaries and buffering are part of the capacity model; a pause-capable
  polling transport must hold/withhold long-polls or bound queues rather
  than accepting unbounded requests.
- TLS record expansion, Engine.IO fragmentation/frame limits, frame-count
  limits, and intermediate socket/HTTP/Engine.IO buffers are included in
  the effective bounded capacity; the PoC measures/configures rather than
  assumes. A credit denominated in application bytes must be converted to
  transport-byte reservations or the window must be defined in transport
  units.
- The production pinned engineioxide cannot pause (P1); the PoC models a
  pause-capable transport and a non-credit-aware transport. Production v1
  adoption requires a pause-capable read boundary (option 2 in P1) or a
  future upstream API.

## 9. Security analysis

- Control messages are inside the existing TLS 1.3 session; integrity/
  confidentiality are inherited; no separate plaintext control channel.
- Credits/limits are per authenticated session; a peer cannot expand its
  window beyond the negotiated maximum or affect other sessions beyond the
  global budget/fairness policy.
- Duplicate/stale/oversized/invalid controls fail closed; RESET reasons are
  non-sensitive; no secrets in logs or error messages.
- DoS controls: max streams/connections, global memory budget, control rate,
  frame/size limits, absolute deadlines; exhaustion applies backpressure or
  bounded abort, not unbounded growth.
- Auth/ACL/Crypto Binding remain unchanged; the credit layer does not
  authenticate the application payload or grant egress. The existing
  inner TLS/RPK and ACL protections are preserved.

## 10. Acceptance/ test requirements for any future production adoption

- Version negotiation: v1/v1 succeeds; v1/v0 fails closed or uses explicit
  mixed mode; unsupported/invalid/mismatched fails closed; no silent
  downgrade; legacy opt-in only.
- Credit exhaustion/replenishment; bidirectional exhaustion; slow consumer;
  sustained transfers > window (32 MiB/128 MiB/1 GiB in PoC scale); exact
  integrity; directional FIN/EOF-dependent upstream; cancellation/RESET/
  recovery; invalid credits/oversized frames; multiple sessions/fairness.
- All four transports; TLS/fragmentation/buffering accounted; measured peak
  RSS/PSS, queue occupancy, outstanding credits, throughput; a larger queue
  must not be presented as a root-cause fix.
- Existing SSTP 846/846 and WSTP regressions preserved; production data path
  unchanged until a reviewed candidate manifest and approval.
- Explicit PASS/FAIL/BLOCKED; no mock-only claim for real underlay/compat.