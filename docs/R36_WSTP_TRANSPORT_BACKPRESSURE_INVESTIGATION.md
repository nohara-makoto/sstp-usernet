# R36 — WSTP common transport-layer fault isolation and Yamux suitability

Base: `414d2d0` (R35). Yamux PoC stays default-off. No SSTP/WSTP path was
broken; no upstream fork/mod; no new flow control; Adaptive Controller and
custom credit untouched. Stash (3 entries) untouched.

## P0 — Reproduction and observations (diagnostics)

Reproduced the 20MiB-pass / ~20MiB+ fail boundary with the R35 harness
(1MiB progress, strict sha256/position-dependent pattern, own PIDs/ports).
Added temporary diagnostics via the existing `wstp-diagnostics` feature
(on_binary FULL/CLOSED + cumulative bytes; no permanent control logic).

Observed (Full Duplex, 24MiB target):

| Path | Client rc | Server/front log at failure |
|---|---|---|
| Yamux | 124 (timeout) | server `[DIAG on_binary] CLOSED queue_capacity=256 cum_bytes=20657249` (~19.7MiB) |
| plain relay | 1 (error) | server `relay ended: peer closed connection without TLS close_notify (unexpected EOF)`; front `relay ended: message channel closed` |

Both stop in the ~19–20MiB region. The plain-relay log shows an **abrupt
close** (unexpected EOF / channel closed), not a graceful credit/window
exhaustion. Plain relay has **no flow control at all**, yet fails at the same
size, so this is not a window/credit exhaustion. The inbound mpsc is
`queue_capacity=256` messages with `max_message=65536` (≈16MiB of messages
plus TLS/Engine.IO/WS overhead ≈ 20MiB), consistent with a fixed Engine.IO
boundary capacity. The exact close origin (which side closes first, WS close
code, whether on_binary Full/Closed or a transport close) is **not fully
attributed** — this is the main remaining diagnostic item. engineioxide
on_binary is a candidate, not a proven sole cause.

## P1 — Transport comparison (same harness/pattern/size/timeout)

Raw TCP (new tests, `yamux_poc_smoke.rs`, plaintext, no Engine.IO/TLS):

| Path | 32MiB FD |
|---|---|
| plain relay (`relay_bidirectional`) | **PASS** (content-verified) |
| Yamux (`yamux_poc::run_session`) | **PASS** (content-verified) |

Engine.IO WebSocket (WSTP, TLS 1.3/RPK): plain and Yamux both **FAIL
>~20MiB** (plain rc=1 abrupt close; Yamux rc=124 stall after server inbound
CLOSED ~19.7MiB). 20MiB passes for all paths.

Interpretation: the failure is **not** the flow-control layer (Yamux/plain/
credit) and **not** raw TCP. Since the raw-TCP control is plaintext while the
Engine.IO path is TLS, TLS is not the common factor. The failure is in the
Engine.IO (or WSTP-over-Engine.IO) path. Raw WebSocket was attempted with
tokio-tungstenite but the diagnostic harness hit dual-version (0.21/0.30) and
futures/tokio compat trait issues; Raw WS is recorded **NOT RUN (test-tooling
blocker)**, not a product limitation. It would further separate WS framing
from Engine.IO framing; the raw-TCP vs Engine.IO-WS isolation already excludes
the flow-control layer.

## P2 — Yamux 0.14.1 flow control (source/API)

From `yamux` 0.14.1 (`Config`, `Connection::poll_new_outbound` /
`poll_next_inbound` / `poll_close`): stream receive window starts at 256KiB
and auto-tunes (~2x BDP, based on bytes read and RTT); connection total
receive window defaults to 1GiB (the PoC sets 4MiB, max 2 streams); window
updates are sent on consumption; the connection driver must be polled
continuously (the PoC runs a dedicated driver task); per-stream buffers are
bounded by the window; control frames/FIN/RST are processed by the driver;
half-close/close propagate via FIN/RST. Key point for this bug: the Yamux
window is **downstream** of the Engine.IO inbound queue and does not limit
engineioxide's read loop, which reads ahead independently. The PoC window
(4MiB) is far below the ~20MiB cumulative stall, and plain relay (no window)
also fails — Yamux window is not the limiting factor.

## P3 — Bounded receive buffer hypothesis

Hypothesis: a finite Engine.IO-boundary buffer ≥ the peer-admitted in-flight
amount could avoid `on_binary` Full without adding async backpressure to the
sync callback.

成立 conditions (necessary, not sufficient):
- buffer capacity ≥ peer-admitted in-flight (Yamux connection window + WS/Engine.IO
  frame/TLS overhead) AND the consumer keeps draining it;
- the producer (engineioxide read loop) is rate-limited by the consumer.

不成立 conditions (observed):
- engineioxide's read loop reads ahead independently of the WSTP/Yamux consumer,
  so the mpsc/buffer can still fill when the consumer lags; a **message-count**
  queue does not bound bytes (256 × 64KiB ≈ 16MiB, but small messages reduce
  byte capacity while large messages keep it high);
- plain relay (no flow control, network in-flight can be large) fails ~20MiB,
  so no small fixed buffer covers the true in-flight without risking unbounded
  memory under a fast sender/slow consumer;
- TLS handshake, Engine.IO control packets, and abnormal input also need
  separate finiteness (not covered by the DATA window).

The PoC's 4MiB Yamux window does not prevent the ~20MiB cumulative stall,
confirming the cap is the Engine.IO boundary, not the Yamux window. A minimal
fix without an upstream async receiver is **not clearly evident**: true
backpressure requires pausing engineioxide's read (upstream async handler /
body-based receive control, R42 P2/P3), otherwise a byte-budgeted buffer can
only avoid Full by being large enough for the worst-case in-flight (memory
risk) or must close on full (observable, not silent — still not a fix for slow
consumers). P4 is therefore deferred.

## P4 — Large/long tests

**NOT RUN** — no minimal fix was evidenced; Yamux does not resolve >20MiB.
Acceptance criteria are documented for when a boundary fix exists (1MiB/20/24/
32/64/256MiB/1GiB × upload/download/FD, receiver pause/resume, slow receiver,
simultaneous FD, half-close, 50/200ms RTT, 30min+, multi-connection total
memory; bounded unconsumed data/memory, no silent drop, clean resume).

## P5 — Long Polling

**NOT RUN** (after WS; not evaluated; Long Polling not removed).

## Assessment

- Yamux 1:1 ≤20MiB: **PASS** (end-to-end strict content; raw TCP 32MiB PASS).
- >~20MiB FD: **FAIL** for Yamux, plain, and credit — cause is the shared
  Engine.IO/WSTP boundary, not Yamux. Yamux adoption for large FD is **blocked**
  on that boundary.
- Yamux adoption: **CONDITIONAL GO** for the 1:1 path (≤20MiB); formal default
  adoption and any credit removal wait for the R42 boundary fix + regressions.
- The PoC remains default-off; credit/plain paths intact.

## PASS / FAIL / NOT RUN / BLOCKED

- P0 reproduction/observations: PASS (with close-origin attribution BLOCKED).
- P1 raw TCP isolation: PASS (32MiB both paths). Engine.IO WS fail: CONFIRMED.
  Raw WS: NOT RUN (test-tooling blocker).
- P2 Yamux source/API: PASS (documented).
- P3 hypothesis analysis: PASS (conditions documented); minimal fix: BLOCKED
  (needs upstream async receiver / byte-budgeted buffer design).
- P4 large/long: NOT RUN. P5 Long Polling: NOT RUN.

## Remaining

Attribute the ~20MiB close origin (which side, WS close code, Full/Closed vs
transport close); implement/evaluate R42 bounded byte buffer + upstream async
receiver (no fork, no silent drop, no custom flow control); then P4/P5 and
regressions. Yamux PoC stays default-off.

Repro: build with `--features yamux-poc,wstp-diagnostics`; run the R35 harness
at 20/24MiB FD; raw TCP 32MiB via `cargo test --features yamux-poc
--test yamux_poc_smoke`.