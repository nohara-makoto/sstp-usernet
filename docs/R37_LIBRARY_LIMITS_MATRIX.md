# R37 — Library limits matrix (actual path vs standard)

Base: `85e5bc0`. Confirmed by Cargo.toml/features, Cargo.lock, `cargo tree`
(normal, features yamux-poc,engineio-client,relay-credits), and the actual
WSTP config construction. `rust_engineio` is repro-only and **not** on the
WSTP path; the client is `socketio-next`, the server is `engineioxide`.

Legend: Confirmed = read from Cargo.lock/source/config; Unconfirmed = not
verified in this pass (requires source audit); "no limit" is never assumed.

## Dependency versions (actual path)

| Crate | Version | Path |
|---|---|---|
| socketio-next | 0.2.1 | Engine.IO client (WSTP client front) |
| engineioxide / engineioxide-core | 0.18.1 / 0.3.0 | Engine.IO server |
| tokio-tungstenite / tungstenite | 0.30.0 / 0.30.0 | WS transport (via engineioxide + socketio-next) |
| rustls / tokio-rustls | 0.23.48 / 0.26.6 | inner TLS (RPK) + outer TLS |
| hyper | 1.13.1 | HTTP (engineioxide/axum stack) |

tungstenite 0.21 / tokio-tungstenite 0.21 are in Cargo.lock but **not** on the
WSTP path (repro-only); R36's Raw WS harness tooling used them and hit the
dual-version/compat issue.

## Limit matrix

| Area | Library/ver | Reference | Standard value | WSTP effective | Unit | On exceed | Auto-update | Caller action | Re-establish? | Status |
|---|---|---|---|---|---|---|---|---|---|---|
| Engine.IO server buffer | engineioxide 0.18.1 | config API | max_buffer_size default | 128 (WSTP `engine_max_buffer`) | packets | overflow behavior per upstream | no | ensure bounded | no | Confirmed (WSTP sets 128) |
| Engine.IO server payload | engineioxide | config API | max_payload 100KB | 1MiB (`engine_server.rs`) | HTTP request/msg | reject/error | no | keep ≤ limit | no | Confirmed (1MiB) |
| Engine.IO WS read buffer | engineioxide | WS config | ws_read_buffer_size 4KiB | default (not overridden) | WS read buffer | — | no | — | no | Unconfirmed effective |
| Engine.IO WS max frame/message | engineioxide | WS config | 16MiB / 64MiB | default | WS frame/message | close/error | no | — | no | Unconfirmed effective |
| Engine.IO ping/upgrade | engineioxide | config | 25s/20s/10s | default | timers | disconnect | no | — | no | Unconfirmed effective |
| Engine.IO client (socketio-next 0.2.1) | socketio-next | source/API | single-packet max, WS msg/frame units, internal queues, session lifetime/cumulative limits, reconnect/session-update APIs, multiple sessions | **not enumerated** | packet/msg/session | per upstream | no/unknown | audit | depends | **Unconfirmed — source audit required** |
| WS frames/messages | tungstenite 0.30 | spec/API | max frame 16MiB, max message 64MiB, r/w buffer 128KiB, max write buffer unbounded (default) | via engineioxide/socketio-next (own config) | frame/message | close/error | no | keep under limits | no | Standard confirmed; effective config Unconfirmed |
| TLS records | rustls 0.23 / tokio-rustls 0.26 | RFC/rustls | plaintext record ≤16KiB, send buffer ~64KiB | inner TLS per session | record | error/fail | KeyUpdate automatic (library) | — | new TLS per session | Standard confirmed; per-session TLS state |
| WSTP adapter message | WSTP adapter.rs | source | DEFAULT_MAX_MESSAGE 64KiB, DEFAULT_QUEUE_CAPACITY 256 | same | Engine.IO binary message | write >64KiB: hard error; recv >64KiB: close; queue Full/Closed: close | no | keep writes ≤64KiB | no | Confirmed |
| WSTP relay copy buffer | WSTP relay.rs | source | 8KiB copy buffer | 8KiB | copy chunk | — | — | — | no | Confirmed (so >64KiB write is latent) |

## Key notes (reviewer corrections incorporated)

- 256 × 64KiB = 16MiB is the **theoretical queue capacity**, not a cumulative
  session limit. The ~19–20MiB failure is not proven to be this value; close
  origin is still BLOCKED (R36).
- `PipeStream::poll_write` currently **errors** on a write > `max_message`
  (fail-closed) instead of splitting. The relay copy buffer is 8KiB, so this
  is **latent** on current paths, but it is inconsistent with the adapter doc
  ("splitting allowed") and inappropriate for a general byte-stream adapter.
  Decision (R37): defer the shared-adapter split to an **isolated experimental
  adapter** to preserve the working paths; design = pending-offset chunking
  (resume on retry, no dup/loss). Not merged to the shared adapter this turn.
- "No limit" vs "could not confirm": unconfirmed rows are marked explicitly.

## P1 continuity within limits (assessment)

- Communication units to keep complete: TLS record (≤16KiB, library handles),
  WS frame (<16MiB), WS message (<64MiB), Engine.IO packet (≤ max_payload),
  HTTP Polling request (≤ max_payload, +Base64), WSTP message (≤64KiB).
- Current relays copy 8KiB and the WSTP adapter writes ≤64KiB, so existing
  paths stay within limits. The gap is the general byte-stream contract
  (oversize write) and session-lifetime/rotation (P2–P4), not current chunk
  sizes.
- Auto vs explicit: TLS KeyUpdate is library-automatic; WS frame/message
  fragmentation is library-automatic; Engine.IO packet/message assembly is
  library-side; **Engine.IO session rotation and WSTP logical-session
  continuation are explicit (not automatic)** and require the P2/P3 design.

## Not claimed

- No claim that a limit does not exist where unconfirmed.
- No claim that ~20MiB is the queue ceiling (R36 correction).