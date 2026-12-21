# R37 — Logical session vs physical session; unit update and handover design

Base: `85e5bc0`. Goal: continuous logical stream while respecting per-library
unit/capacity/session-lifetime limits; update units, and planned physical
session handover (make-before-break) where needed. Max 2 physical sessions per
logical session in PoC. No disabling limits, no unbounded sessions/queues,
no data drop treated as success, no custom ACK/retransmit/sequence unless
existing APIs provably cannot guarantee a safe seam (then report, don't build).

## 1. Units and what updates them

| Layer | Unit | Auto-updates? | Who | Continuation need |
|---|---|---|---|---|
| TLS | record (≤16KiB), KeyUpdate | library auto | rustls | none (records transparent) |
| WS | frame (<16MiB), message (<64MiB) | library auto (fragmentation) | tungstenite | none within a WS connection |
| Engine.IO | packet (≤ max_payload), message | library assembly | engineioxide/socketio-next | packet complete; session separate |
| HTTP Polling | request (≤ max_payload, +Base64) | library per request | engineioxide | request complete; session separate |
| WSTP | message (≤64KiB) | adapter (current: error if oversize; 8KiB callers) | WSTP adapter | byte stream continuity |
| Engine.IO session | session | **explicit only** | app/front | physical session |
| WSTP logical session | logical stream | **explicit** | app | what the app sees |

Distinguish: TLS record update (transparent), WS frame/message update
(transparent), Engine.IO packet update (transparent within session), HTTP
Polling request update (transparent within session), **Engine.IO session
update (physical, explicit)**, **WSTP logical session continuation (explicit)**.

Current WSTP: one physical Engine.IO+TLS session per CONNECT, relayed for the
CONNECT duration; the logical stream == that physical session. There is no
mid-session physical rotation today.

## 2. P2 — Physical session lifecycle and API availability

- Engine.IO planned close/re-establish: socketio-next client has reconnect
  semantics (Socket.IO-level); engineioxide manages server sessions. Whether
  they expose a *clean, ordered* mid-stream session handover (drain old,
  prepare new, switch, clean close) with a safe byte seam was **not
  confirmed** in this pass (source audit remaining). Do not assume byte
  streams auto-continue across a reconnect.
- Pre-preparation / temporary coexistence / old send+receive completion /
  switch target / old clean end / upper TCP keep / internal TLS keep / safe
  authenticated-peer association: design targets; feasibility depends on
  whether the client can hold two Engine.IO sessions and seam the byte
  streams. With the current per-CONNECT architecture, the upstream is dialed
  per physical session, so a mid-stream handover either (a) preserves one
  upstream across sessions (not in the current design/APIs) or (b) re-dials
  the upstream per session (breaks stateful upstream; OK only for stateless
  targets like echo/HTTP in a PoC).
- Internal TLS: each Engine.IO session has its own TLS; a new session means a
  new TLS. "Internal TLS state continuity" across physical sessions is **not**
  provided by current architecture (expected; TLS is per session).

## 3. P3 — Make-before-break design (if session limit confirmed)

1. Physical session A carries the logical stream.
2. Monitor A: cumulative bytes, cumulative packets, elapsed time, library
   update conditions (queue usage is separate from cumulative capacity).
3. Before A's limit, prepare B: connect + auth + ready (max 2 physical).
4. Stop new data to A; drain A's queued/in-flight data to a safe boundary.
5. Switch the logical stream to B at a seam where no partial unit is lost
   (the seam must be defined; see BLOCKED).
6. Cleanly end A; repeat as needed.

Failure → explicit error, no data loss, no silent drop. Queue saturation must
not be "solved" by dropping or blindly moving data to a new session.

**BLOCKED (mid-stream seam):** a safe seam that preserves a *stateful upstream*
and an ordered byte stream across two independent Engine.IO/TLS sessions is
not provided by the current architecture/public APIs. It requires either
upstream-preserving multi-session multiplexing (not present) or an explicit
ordering/sequence policy at the seam (custom; forbidden unless justified).
Therefore mid-stream handover is **BLOCKED pending reviewer decision**, not
built. The feasible near-term path is rotation at **CONNECT boundaries**
(new logical session per CONNECT is already the current model) plus the P1
adapter unit-split (isolated experimental adapter), not mid-stream surgery.

## 4. P2/P3 conclusion

- Unit-level continuity (TLS/WS/Engine.IO packet/HTTP request): library
  automatic within a session; WSTP ≤64KiB holds for current 8KiB callers.
- Physical-session rotation at CONNECT boundaries: current model.
- Mid-stream physical-session handover preserving stateful upstream: BLOCKED
  (no existing API guarantee; needs upstream-preserving multiplexing or a
  seam/ordering policy → reviewer decision).
- Logical session == physical session today; separation is a design target,
  not implemented.