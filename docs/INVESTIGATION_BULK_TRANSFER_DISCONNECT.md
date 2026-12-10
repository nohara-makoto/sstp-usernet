# Investigation: session disconnect during bulk transfer

- Date: 2026-12-09 (investigation continued with server-log evidence)
- Symptom: Windows SSTP connects; SSH/RDP work; large transfers disconnect
  the session.
- Status: **resolved** — root cause identified, reproduced (RED), fixed
  with bounded backpressure, verified (GREEN) locally including a
  30-minute idle test, a full musl static release build, and a Windows
  real-machine 1 GB bidirectional transfer test (see below). The agent
  did not deploy or restart anything; deployment was by the operator.

## Server-log evidence

Read-only `journalctl -u sstp-usernet` on the running server shows every
observed Windows session ending with the same reason while actively
transferring (host name/secrets omitted):

```text
sstp session ended session_id=0 ... duration_ms=200827  rx_frames=783  last_rx_age_ms=6  reason=writer queue full
sstp session ended session_id=1 ... duration_ms=25417   rx_frames=323  last_rx_age_ms=3  reason=writer queue full
sstp session ended session_id=2 ... duration_ms=1233299 rx_frames=8705 last_rx_age_ms=2  reason=writer queue full
sstp session ended session_id=3 ... duration_ms=229666  rx_frames=3239 last_rx_age_ms=4  reason=writer queue full
```

`last_rx_age_ms` near zero and hundreds/thousands of received frames rule
out idle/keepalive expiry: the session was actively receiving when it died.

## Root cause

In `src/serve.rs` `run_session`:

- Outbound PPP frames (router/NAT output) are received from `ppp_rx` and
  forwarded to the writer with `out_tx.try_send(frame)` where `out_tx`
  capacity is 64 (src/serve.rs:816, 902-904).
- On `Full`, the code executes `break Err("writer queue full")`, tearing
  down the **whole SSTP session**. The same pattern exists at lines
  885 (SSTP Echo Request), 1034 (LCP Echo Reply), 1070 (Protocol-Reject)
  and 1102 (SSTP Echo Response). Termination frames already use a separate
  queue (capacity 8) and are not affected.
- The writer (`writer_loop`) performs `write_all` + `flush` per frame with
  a 10 s timeout per call. Whenever the downstream TLS/TCP write blocks —
  slow consumer (Windows SSTP/rasman processing), WAN RTT/loss recovery,
  proxy buffering — more than 64 frames back up behind it during ordinary
  bulk transfer, and the transient congestion is treated as fatal.

Contrast with the NAT side: `src/usernet.rs` and `src/router.rs` use
`try_send` with drop-on-full for data frames (recoverable by TCP
retransmission for TCP; acceptable loss for UDP). Only the serve-loop
forwarding step escalates a full queue to session teardown.

## Why the existing 100 MiB test missed it

`tests/stability.rs` bulk test sends and reads promptly in stop-and-wait
batches: the receiver always drains immediately, so the writer never
blocks long enough for a >64-frame backlog, and its upload direction
barely traverses `out_tx`. A previous uncommitted upload-direction attempt
also could not saturate `out_tx`, because server->client backpressure is
governed by the client's PPP-layer receive window or by kernel socket
buffers (autotuned up to several MiB locally), not by the sender burst.

## Reproduction (RED, committed with this note)

`tests/gateway_stress.rs::writer_queue_saturation_must_not_tear_down_session`

- Bob pipelines a continuous ~53 MB UDP burst (40,000 × 1300 B payload,
  within the 1400 MRU) to Alice over the virtual router — server->client
  direction, the exact path that logged `writer queue full`.
- A reader task drains Alice's TLS stream at ~0.16 MB/s (slow consumer)
  while the burst runs; Alice's socket also has a small preset SO_RCVBUF.
  Kernel buffers absorb the first megabytes, after which the server writer
  blocks and the backlog exceeds 64 frames.
- After the burst, the reader drains at full speed and reports EOF vs.
  silence.

Result on current code (two consecutive runs): **FAIL (RED)** — Alice's
stream reaches EOF after draining ~1.82 MB, i.e. the session was torn down
mid-burst. Test runtime ~16 s. A supporting helper
(`connect_rcvbuf`/`handshake_rcvbuf` in `tests/common/mod.rs`) was added;
`tests/router_integration.rs::two_sessions_internal_ipv4` still passes.

## Fix direction (applied)

Do not merely enlarge the queue or extend timeouts. The minimal correct
direction is to stop treating transient writer congestion as fatal:

1. All `out_tx` sends in `run_session` (data path, SSTP Echo Request/
   Response, LCP Echo Reply, Protocol-Reject) now go through a
   `send_to_writer!` macro: `await` the send for backpressure, raced
   against writer-end, fatal NAT base-task end, and server shutdown
   (`notify`), so teardown can never stall behind a full queue. Bounded
   capacity is unchanged (64); while the session loop waits, the bounded
   `ppp_tx` queue fills and router/NAT drop-on-full is the bounded-loss
   point (TCP recovers via retransmission; UDP loss is normal).
2. Control frames are waited on, never dropped.
3. A genuinely stuck writer still ends the session in finite time via the
   existing per-write deadline (`write_frame` timeout -> writer ended).

## Resolution / verification (2026-12-10)

- The pre-existing stress test deleted in 047358b was restored to
  `tests/gateway_stress.rs`; the reproducer moved to
  `tests/writer_backpressure.rs` and was strengthened: after congestion
  clears it requires real traffic on the same session (ICMP Echo reply),
  and a second test verifies continuous GatewayLocal TCP transfer
  (~2 MB patterned stream, byte-exact echo) plus session liveness.
- RED re-verified against pre-fix code with the final test design
  (session torn down, EOF after ~1.9 MB drained); GREEN with the fix.
  (One test-design lesson: the throttled reader must run on its own
  runtime thread — on the shared test runtime the producer loop can
  starve the reader's timers until the writer's flush deadline fires,
  which would mask the exact behaviour under test.)
- Full regression suite passed post-fix: lib tests, keepalive (9),
  fault-injection incl. stalled-writer finite termination (9),
  session teardown (10), gateway relay (9), restored gateway stress (1),
  icmp echo (6), router integration, stability incl. 100 MiB bidirectional
  bulk and 120 reconnect cycles (4), protocol/auth suites, MS-MRU/TLS
  generation, flow limits, CLI PTY; 30-minute idle test passed (1802 s).
- musl release built and verified static-pie (no PT_INTERP):
  `x86_64-unknown-linux-musl`, 7,504,448 bytes,
  SHA-256 `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`.

## Windows real-machine verification (2026-12-10, commit `4553ca4`)

The fixed binary above (SHA-256
`e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`) was
verified on a real Windows machine with the built-in SSTP client
(deployment performed by the operator; details anonymized):

- SSTP connection, SSH and RDP: **PASS**.
- 1 GB file transfer in both directions: **PASS**; round-trip `diff`
  empty; SHA-256 identical before/after
  (`fd1da0903eaa864efdc34034f3060dc72972ba495a75d057af6d579038cb198d`);
  displayed download speed 5.22 MB/s.
- Server journal (read-only check after the test): the session ran
  ~22 minutes with ~1.6M received frames and ended via client-initiated
  LCP Terminate with `reason=closed`. Zero `writer queue full` and zero
  `nat fatal` session endings since the fixed binary started. (One
  stack-runner teardown warning was logged after the client's Terminate,
  during ordered shutdown of the already-closing session; the session
  end reason remained `closed`.)
- This closes the original defect (bulk-transfer disconnect) on real
  hardware. Still unmeasured on Windows: pure long-idle (local 30-minute
  test passed), and external ICMP Echo remains unavailable in this
  server environment (Ping Socket permission denied at startup, logged
  as a warning; TCP/UDP unaffected).
