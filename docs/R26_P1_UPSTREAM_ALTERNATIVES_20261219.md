# R26 P1 — Upstream alternatives for Engine.IO receive-side backpressure (2026-12-19)

Status: investigation complete for this revision. No upstream fork/mod, no
new own-code `unsafe`, no production wire change. The R25 limitation stands:
with the pinned `engineioxide 0.18.1` / `engineioxide-core 0.3.0`, the
synchronous `on_binary` callback is invoked fire-and-forget by the inbound
WebSocket/polling loops, and there is no pause/resume/backpressure handle.

This note compares the candidates checked for an *unmodified* Engine.IO
implementation that provides receive-side asynchronous backpressure, and
records the evidence and the resulting options for R26 P2/P4/P7.

## 1. Candidates checked

| Candidate | Role | Latest checked | Maintenance / freshness | License | API for inbound data | Receive backpressure? |
|---|---|---|---|---|---|---|
| `engineioxide` | Engine.IO server (Tower service) | 0.18.1 (max/stable; updated 2026-12-05) | Active repo `Totodore/socketioxide`; 0.18.1 is the latest published Engine.IO release | MIT | `EngineIoHandler::on_binary(&self, Bytes, Arc<Socket>)` synchronous callback | **No** (R25 evidence; source below) |
| `engineioxide-core` | Shared Engine.IO core/payload | 0.3.0 | Same repo | MIT | Packet/payload types; outbound encoder uses an mpsc channel | No inbound stream/pause API |
| `socketioxide` | Socket.IO server (not Engine.IO) | 0.19.2 (updated 2026-12-18) | Active, newer than engineioxide | MIT (repo) | Socket.IO handlers/events; outbound `Socket::reserve`/Permit and emit `TrySendError` when full | Not applicable to Engine.IO; its full-channel behavior is on the outbound emit path, not inbound pause |
| `engineio` (plain crate) | Engine.IO client/server | 404 on crates.io API | — | — | — | Not available as checked |

Method: crates.io API for latest/stable/version/updated dates and repository
links; docs.rs for the public API; the unpacked registry source for
`engineioxide 0.18.1` / `engineioxide-core 0.3.0`; GitHub issue/PR search
for `backpressure`, `flow control`, `slow consumer`, and `receive` in
`Totodore/socketioxide`. No upstream source was modified.

## 2. Evidence in the pinned engineioxide 0.18.1

Source paths below are from
`~/.cargo/registry/src/*/engineioxide-0.18.1` (and `engineioxide-core-0.3.0`).

- The inbound WebSocket loop calls the handler directly and awaits the next
  inbound message; there is no pause/resume around the callback:
  `src/transport/ws.rs` around line 238:
  `engine.handler.on_binary(data, socket.clone());` followed by the next
  `rx.try_next().await`.
- The inbound polling loop does the same:
  `src/transport/polling.rs` around line 205:
  `engine.handler.on_binary(bin, socket.clone());`.
- `Socket::reserve()` / `Permit` is an **outbound** send permit
  (`src/socket.rs`, `mpsc::Permit` for the outbound writer channel). It is
  not an inbound receive pause and cannot stop the peer from writing.
- `engineioxide-core`'s payload encoder uses a bounded mpsc channel for the
  outbound path (e.g., a 10-item packet channel in tests); this is not an
  inbound credit/pause API.
- The repository test `tests/ws_slow_reader.rs` covers a **parked outbound
  writer** and session cleanup/disconnect behavior, not inbound
  backpressure. It does not provide a receive stream or pause handle.
- `on_binary` is synchronous (`fn on_binary(self: &Arc<Self>, data: Bytes,
  socket: Arc<Socket<...>>)`), so the handler cannot yield to the read loop
  and apply flow control; it can only enqueue/accept/decide. The R25 adapter
  enqueues into a bounded queue and closes on full, which is a bounded-buffer
  policy, not transport backpressure.

GitHub issue/PR search found no open or closed implementation of inbound
backpressure/flow control/slow-consumer handling; the results were unrelated
(dependency bumps, outbound send-error handling, packet ordering, volatile
events). The repository changelog has no inbound flow-control feature.

## 3. Comparison for the P2 requirement

The P2 requirement is: application-level byte credits must bound the actual
Engine.IO receive queue, including TLS/fragmentation/intermediate buffers.
A library is suitable only if it can **stop reading** (or otherwise refuse
admission) when the credit window is exhausted, and expose that boundary to
the credit layer.

| Criterion | engineioxide 0.18.1 | socketioxide 0.19.2 | Custom minimal Engine.IO server over the transport |
|---|---|---|---|
| Inbound backpressure handle | None | Not applicable (Socket.IO; outbound reserve only) | Yes, if the server owns the read stream and awaits the credit window before reading/enqueuing |
| Maintenance/freshness | Active; latest 0.18.1 (2026-12-05) | Active; latest 0.19.2 (2026-12-18), but Socket.IO not Engine.IO | Project-controlled; must track Engine.IO protocol/transport details |
| Dependency footprint | axum/tower/tokio/tokio-tungstenite/bytes/futures/core | Similar Socket.IO stack plus Socket.IO features | Minimal transport + protocol; can reuse existing crates without forking |
| License | MIT | MIT (repo) | Project license; no upstream modification |
| Windows support | Platform-independent async/Tower stack; Windows support depends on the host/server stack | Same class | Same; transport/TLS choices apply |
| musl static linking | Pure Rust async stack; app-level TLS/provider and build tools determine the final static link | Same class | Same; no native fork |
| Integration effort for credits | High/impossible with the pinned API: the callback cannot pause | Not applicable | Moderate: own the read loop and credit gate; must preserve Engine.IO framing/transports |
| Risk | Cannot meet the P2 memory-bound guarantee without a design change | Does not address Engine.IO | Custom server is a larger component; needs its own tests/security review |

Conclusion: **no unmodified Engine.IO implementation/version checked provides
receive-side asynchronous backpressure.** The R25 limitation is not resolved
by a newer published Engine.IO crate. `socketioxide 0.19.2` is a Socket.IO
server and does not provide the Engine.IO inbound pause needed here.

## 4. Options for R26 (design/PoC only; production requires review)

1. **Different unmodified Engine.IO version/crate with a receive stream** —
   none found among the checked candidates. Re-check if a future release
   adds a receive stream/pause API; do not assume it exists.
2. **Minimal Engine.IO server over the existing transport that owns the read
   stream** — not a fork; the server reads frames/requests, applies the
   credit window before enqueuing/release, and only then pulls the next
   message. This can meet the P2 bound but is a significant component and
   must preserve Engine.IO v3/v4 framing, polling request/response semantics,
   TLS, heartbeats, and the four transports. Recommended production path if
   the credit protocol is approved.
3. **Keep engineioxide and place credits above it** — insufficient: the
   read loop continues and the Engine.IO/transport buffer is not bounded by
   application credits. The R25 adapter's bounded queue + close-on-full is a
   last-resort policy, not backpressure. The P4 PoC models this gap.
4. **In-band credit control over the existing transport without changing the
   Engine.IO inbound behavior** — still requires a transport/read boundary
   that can pause; by itself it does not bound the Engine.IO receive queue.
   Useful only with option 2 or a future upstream pause API.

R26 P4 therefore implements an isolated credit/state harness with a
credit-aware transport (reads pause when capacity is exhausted) and a
non-credit-aware transport (continuous read / fire-and-forget sender) to
prove the memory bound and the integration gap. It does not modify the
production Engine.IO/WSTP wire or the pinned library.

## 5. Explicit non-claims

- No claim that a new upstream Engine.IO version exists or will provide the
  API.
- No claim that `socketioxide 0.19.2` is an Engine.IO backpressure solution.
- No claim that the PoC is production Engine.IO integration or a throughput
  replacement; it is an isolated protocol/state/model harness.
- No upstream fork/mod, no new own-code `unsafe`, no auth/ACL/Crypto Binding
  change, no production wire change.