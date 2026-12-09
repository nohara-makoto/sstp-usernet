# Investigation: session disconnect during bulk transfer

- Date: 2026-12-09 (investigation continued with server-log evidence)
- Symptom: Windows SSTP connects; SSH/RDP work; large transfers disconnect
  the session.
- Status: root cause identified and reproduced locally (RED). **No product
  fix applied** — fix direction below awaits approval. Running server and
  deployment were not touched.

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

## Fix direction (NOT applied, pending approval)

Do not merely enlarge the queue or extend timeouts. The minimal correct
direction is to stop treating transient writer congestion as fatal for
data frames, e.g.:

1. For the `ppp_rx -> out_tx` data path, apply backpressure: `await` the
   send (raced against session-close/shutdown and writer-end signals so
   teardown stays prompt), letting the existing `ppp_tx` drop-on-full in
   router/NAT become the bounded-loss point. TCP segments dropped there
   are recovered by smoltcp retransmission; UDP loss is normal.
2. Apply the same non-fatal treatment (bounded wait or drop) to the
   occasional control replies (LCP Echo Reply, Protocol-Reject, SSTP Echo
   Response/Request) instead of session teardown.
3. Keep the existing fatal handling for a truly stuck writer (`write_frame`
   timeout / writer-ended), which is the genuine failure mode.

Acceptance after a fix: the RED test above turns GREEN (stream stays open;
drain ends in silence, not EOF), plus the stability/keepalive suites and a
30-minute idle test still pass, followed by Windows re-verification.
