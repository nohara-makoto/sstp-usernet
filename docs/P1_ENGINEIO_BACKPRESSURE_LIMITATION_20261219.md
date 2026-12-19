# P1 — Engine.IO receive-path backpressure investigation (2026-12-19)

Status: architectural limitation documented; no upstream fork/mod, no new
unsafe, no wire change. Candidate default queue restored to 256 (P0); 512
is high-load comparison and 4096 is experimental only. Increasing queue
capacity is explicitly **not** claimed to fix the root cause.

## 1. Question and answer

Can the engineioxide `on_binary` callback apply asynchronous backpressure to
the upstream transport (WebSocket TCP reads / HTTP Polling request handling)?

**No, not with the pinned upstream APIs (engineioxide 0.18.1 /
engineioxide-core 0.3.0).** The `on_binary` callback is synchronous and the
transport read loops call it fire-and-forget and keep reading. There is no
pause/resume/backpressure handle in the callback or the `Socket` API. The
bounded channel admission + close-on-full path is therefore not correct
backpressure: it stops accepting and drops/closes rather than propagating
demand to the transport.

Evidence (read-only inspection of the pinned dependencies):

- `engineioxide-0.18.1/src/transport/ws.rs` `forward_to_handler`: loops
  `while let Some(msg) = rx.try_next().await?`, and for
  `Message::Binary` calls `engine.handler.on_binary(data, socket.clone());`
  then continues (`Ok(())`). There is no await on a handler ack and no
  pause.
- `engineioxide-0.18.1/src/transport/polling.rs` request loop: iterates
  decoded packets and calls `engine.handler.on_binary(bin, socket.clone());`
  then continues; no backpressure gate.
- `engineioxide-0.18.1/src/socket.rs`: the documented channel is for
  **outbound** packets (`Channel to send PacketBuf to the connection`,
  managed by `EngineIo` per transport). `Socket::reserve()`/`Permit` and
  `emit_binary` are outbound emit APIs (return `TrySendError::Full`); they
  are not an inbound receive stream and cannot pause the transport.
- Grep for `pause`/`resume`/`backpressure`/a receive `Stream` for `Socket`
  found no usable inbound backpressure API (only a heartbeat comment).
- socketio-next 0.2.1 (front → server direction) **does** backpressure:
  `Socket::write` holds a writer mutex and awaits `transport.emit`;
  WebSocket emit awaits the sink `send`, Polling emit awaits the HTTP POST
  response. So the front's PipeStream/app backpressure propagates toward
  the server for the front→server direction. The missing direction is the
  **server receive path** (server→echo/relay → engineioxide `on_binary`).

## 2. Queue admission vs transport acceptance vs actual delivery

Three distinct stages, which the current code conflates only at the failure
mode:

1. **Queue admission** (handler → bounded `inbound` mpsc): `try_send` accepts
   or, when full, the current code closes the session (last-resort abnormal
   path). This is not flow control.
2. **Transport acceptance** (engineioxide WebSocket/polling read loop →
   `on_binary`): the transport keeps reading and invoking `on_binary`; it
   does not wait for admission. There is no credit/window.
3. **Actual delivery** (handler → relay → upstream TCP/TLS): the relay writes
   to the upstream; if the upstream is slow, the relay blocks and the
   admission queue fills. Without stage-2 backpressure, the only bounded
   choices are close-on-full (data loss/connection close) or unbounded
   buffering (forbidden).

Consequence: a slow upstream (or a fast producer burst) fills the bounded
admission queue; the current last-resort close truncates the reliable stream.
A larger queue only postpones the full to a larger transfer (P0/P3 evidence:
q512 ~2 MiB, q1024 ~4.7, q2048 ~6.6, q4096 passes 10/32 MiB — postponing,
not fixing).

## 3. AsyncWrite cancellation safety / partial writes (audit)

- `PipeStream::poll_write`: copies the buffer into a reserved `Bytes` before
  awaiting the permit; a cancelled retry presents the same buffer (the code
  errors if a different buffer is presented while a write is pending). The
  pending bytes are owned by the `Bytes`/`Permit`, so cancellation does not
  lose or duplicate queued bytes; a partial `poll_write` is not reported as
  full progress unless the permit sent the full buffer. This is the relevant
  cancellation-safety point for the front/server adapters.
- The relay `copy_idle_mode` uses `write_all`/`flush` with per-operation
  timeouts; `write_all` handles partial writes and retries the remainder.
- No silent drop of reliable stream bytes was introduced; the full-channel
  close is the existing last-resort path and is the defect this document
  frames. The R24 drain changes do not drop on clean shutdown (they drain and
  wait for peer close with a bounded cleanup deadline).

## 4. Architectural limitation and alternative designs (for review)

The pinned engineioxide API cannot provide correct bounded inbound
backpressure. Options, none of which is implemented here (all require
separate approval/review; no wire change in this R25):

1. **Different unmodified Engine.IO server version/crate** that exposes a
   receive stream/`AsyncRead`/pause handle. Evaluate a newer engineioxide
   release or an equivalent unmodified crate; if it provides inbound
   backpressure, adopt it without forking. (Highest preference if it exists
   and passes the matrix.)
2. **Minimal Engine.IO server over the existing transport** (axum +
   tungstenite/tokio) that owns the read stream and applies
   `AsyncRead`/`AsyncWrite` backpressure. Reimplementation of the minimal
   protocol/server (not a fork), with the existing WSTP relay/ACL/auth/
   Crypto Binding/SessionGate unchanged; significant, needs review/tests.
3. **In-band WSTP flow control/credit** (application-level window) with a
   versioned compatibility design and old-client behavior; wire change,
   separate approval.
4. **Bounded queue + close-on-full as a documented last resort** only for
   use cases where the client can retransmit/reconnect and the stream is not
   required to be lossless; not acceptable as the general fix for the
   reliable SSTP/WSTP stream requirement.

Until one of these is approved/implemented, the honest status is: the
R24 drain/half-close fixes are correct for the shutdown/response path, but
the q256 large-upload truncation remains a known, explained FAIL/BLOCKED
architectural limitation (not fixed by queue size). 4096 is experimental
comparison only and must not be claimed as the solution.

## 5. Evidence / reproduction

- P2 queue sweep (R24 binaries, WS, SOCKS5, EOF=no): q512 10 MiB FAIL
  (~2.03 MiB), q1024 PASS, q2048 PASS, q4096 PASS 10/32 MiB; 32 MiB fails
  at q1024 (~4.74 MiB)/q2048 (~6.62 MiB), passes q4096 — consistent with
  queue-size postponement, not root-cause removal.
- Front→server backpressure confirmed by reading socketio-next
  (`Socket::write` awaits `transport.emit`; WebSocket sink send / polling
  HTTP POST).
- Server receive path confirmed fire-and-forget in engineioxide
  `ws.rs`/`polling.rs`; no pause/resume; Socket reserve is outbound.
- No payloads/secrets logged; test-only harness.