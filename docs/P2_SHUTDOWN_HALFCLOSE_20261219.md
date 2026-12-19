# P2 — Shutdown and half-close correctness re-evaluation (2026-12-19)

Status: R24 shutdown changes re-reviewed; the q256 default is restored (P0).
The FIN-dependent upstream test demonstrates that the existing wire does not
propagate TCP FIN in the half-close-preserving mode; a versioned protocol-FIN
design is outlined for review (no wire change without approval). No upstream
fork/mod, no new unsafe, no wire change here.

## 1. Bounded drains use absolute deadlines; the wait is not delivery proof

- The engineioxide outbound pump drain uses `drain_deadline` (an absolute
  `std::time::Instant`) and a per-frame timeout; the adapter
  `drain_emit_bounded` takes an absolute deadline. Races/retries do not reset
  the deadline to "now + grace" repeatedly except for the bounded transition.
- The post-drain peer-close wait now uses an absolute
  `tokio::time::Instant::now() + 10s` (`sleep_until`) and is explicitly a
  **cleanup bound, not proof of delivery**: delivery is proven by end-to-end
  final-data/hash tests and by the peer closing after receiving the drained
  frames. The old relative `sleep(10s)` was replaced to avoid a sliding
  deadline and to make the cleanup bound explicit. If the peer never closes,
  the socket is closed at the absolute deadline (bounded abnormal cleanup).

## 2. Shutdown notification races / Drop before waiter registration

- The pumps keep one `Notified` future pinned/enabled across iterations
  (W9) so a `notify_waiters` is not lost between loop iterations.
- `PipeStream::poll_shutdown` drops the write sender and notifies the
  shutdown notification; the outbound pump then drains the remaining queue
  (R24) before the bounded cleanup/close.
- `PipeStream::drop` (session end without an explicit shutdown) closes the
  write sender; the R24 non-draining channel-`None` path enters the drain
  path, so a Drop-before-registration is covered by the channel-close/drain
  path rather than relying only on the notification. The pumps also hold the
  client/stream clones and observe `sock.closed()`/channel close, so task
  ownership is deterministic: the pump owns the socket, the relay owns the
  stream halves, and both are bounded/abortable. Residual risk: a very early
  Drop before the pump task first polls depends on the channel-close path
  (covered) and the bounded cleanup; a dedicated unit test for the exact
  first-poll window is recommended as a follow-up (the integration
  resilience/abrupt tests exercise the practical path).

## 3. TLS 1.3 directional close_notify / rustls

- rustls TLS 1.3 `close_notify` is a directional, session-level alert: the
  writer flushes pending records and sends `close_notify` for its write
  direction; the reader observes EOF only after the peer's close_notify (and
  buffered data). The code's `shutdown_after_eof` flushes and calls
  `shutdown()` on the opposite writer (write-side close_notify) when
  propagating an EOF; the read side then sees the peer's close_notify/EOF.
- The half-close-preserving relay intentionally does **not** call TLS
  shutdown on app EOF: it keeps the transport/reverse open to deliver the
  response. Because Engine.IO/TLS cannot represent a TCP half-close without
  ending the session, this also means no upstream TCP FIN is sent. That is
  the correctness gap measured below; it is not a TLS close_notify misuse.

## 4. EOF-dependent upstream test (response only after FIN)

Added `/echo-fin` (WSTP echo): reads the request body, then waits for the
request-side FIN (read EOF) with a 5 s timeout, and only then responds 200
with the body; on timeout it logs `NO_FIN_TIMEOUT` and responds 408.

Test: `p2_halfclose.py --fin-upstream` sends the body, half-closes (EOF yes),
and expects a 200 with the body.

Results (R25 debug, WS, q256, both fronts):

| size | SOCKS5 | HTTP CONNECT | echo log |
|---|---|---|---|
| 1 KiB | FAIL 408 | FAIL 408 | `NO_FIN_TIMEOUT` |
| 1 MiB | FAIL 408 | FAIL 408 | `NO_FIN_TIMEOUT` |

The echo received the full body (`RECV_FULL`) but never saw the FIN, so it
did not respond. Conclusion: **the existing wire does not propagate TCP FIN
in the half-close-preserving mode** (which is required to keep reverse
traffic and avoid the R24 app-EOF response loss). The normal relay
(propagate FIN) truncates the upload on app EOF, so neither mode is correct
for both FIN propagation and lossless reverse traffic.

Control: `/echo` (Content-Length, responds without waiting for FIN) with
EOF=yes 1 MiB q256 both fronts **PASS** (200, full response) — reverse
traffic is preserved after a normal HTTP half-close when the upstream does
not require FIN.

## 5. Versioned protocol-FIN compatibility design (for review; not implemented)

If FIN propagation is required (the FIN-dependent upstream test shows it is
for correct semantics), propose a separate, versioned WSTP control extension:

- A new control opcode/attribute (e.g., `FINEOF`/`HALF_CLOSE`) on the
  inner byte stream, with a version/capability negotiation in the existing
  WSTP handshake; old clients/servers treat unknown control as a defined
  no-op/error per the version, never as a silent data drop.
- Semantics: propagate a write-side FIN without closing the read direction;
  the peer maps it to a TCP half-close/FIN on the upstream; the reverse
  direction stays open; the session remains usable for further data if the
  protocol allows (or closes cleanly when both sides are done).
- Preserve auth/Crypto Binding/session keys; the FIN control is not
  authentication material; bind it to the established session.
- Tests: FIN-dependent upstream (respond after FIN), reverse after half-close,
  old/new/mixed versions, abrupt disconnect, duplicate/reordered FIN,
  cancellation, and the q256/512/4096 queue matrix; no silent drops.
- Approval gate: wire change, version negotiation, old-client behavior,
  security review, and a new R26 manifest before measuring. Not done here.

## 6. Retained R24 fixes and P0/P3 interaction

- The R24 drain (notify before close; post-drain bounded cleanup) and the
  half-close relay (app EOF keeps reverse) remain, with the default queue
  restored to 256 (P0). The q256 large-upload truncation remains the P1
  architectural limitation (no inbound backpressure in the pinned
  engineioxide API); q4096 is experimental only and postpones, not fixes
  (P3 queue matrix: q64 ~0.39 MiB, q256 ~1.22 MiB, q512 ~2.0 MiB fail;
  q4096 passes 10 MiB).
- The post-drain wait is a cleanup bound; delivery proof is the end-to-end
  hash/final-data tests (the FIN and reverse tests above, the P2/P3 suites).