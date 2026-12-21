# R39 — socketio-next 0.2.1 FIFO/writer/Pong measurement and WSTP pump stall

Status: measurement complete for the socketio-next client path (20 MiB 1 rep,
24 MiB 3 reps). The instrumented library and harness are experimental builds
under `/tmp/opencode` and are preserved for comparison; they are **not** product
changes and were not committed. The repo changes are the delayed-FIN full-duplex
fixture, the independent transfer classifier, and this/related docs.

Question: with official socketio-next 0.2.1 (one writer Mutex per emit, FIFO
tokio::sync::Mutex), is a Pong channel / extra priority needed, or is the large
transfer failure elsewhere?

## Method

* Instrumented copy: `/tmp/opencode/socketio-next-r39` (socketio-next 0.2.1 +
  measurement-only stderr logs, `SOCKETIO_MEASURE=1`). It logs
  `ping_rx`, `write_wait` (after acquiring the Socket writer Mutex), `ws_emit`
  (transport sender-Mutex wait + send/flush), and `write_hold` (the Socket
  writer hold). Pong tasks record their spawn instant and the time to lock
  acquisition (`pong_spawn_to_wait_ns`). No product behavior change.
* Instrumented WSTP front: `/tmp/opencode/r38-harness` with `WSTP_MEASURE=1`
  logs the inbound pump's per-packet kind/capacity and any `in_tx.send` wait
  over 1 ms (`WSTP_MEASURE`). This is the WSTP-side pipe from the Engine.IO
  client to the tunnel, not socketio-next.
* Binary: `/tmp/opencode/r38-bin/wstp-e0-x3m-measure` — engineioxide D
  (`ws-control-priority` + per-PacketBuf flush) with metrics, and the
  instrumented socketio-next front. The instrumented component is the socketio-next
  client; the server variant is engineioxide D.
* Test: portable WSTP harness, noncredit Full Duplex, position-dependent
  payload, streaming SHA-256, external TMO separate from Engine.IO heartbeat.
  20 MiB, TMO 60, 1 rep; 24 MiB, TMO 90, 3 reps (the harness was run with the
  delayed-upload-FIN fixture). The 24 MiB results: 2 content PASS, 1 truncation
  at 9,715,712 bytes with server `relay ended: message channel closed`.

## Results

20 MiB (1 rep, 30 s class transfer, 2 heartbeat intervals):

| metric | value |
|---|---|
| socketio-next write events | 2566 (2564 binary data + 2 Pong) |
| writer `write_wait` max / avg | 910 ns / 166 ns |
| transport `ws_emit` sender-lock wait max / avg | 750 ns / 115 ns |
| transport `ws_emit` send/flush hold max / avg | 127,142 ns / 35,758 ns |
| Pong count / spawn→lock wait max | 2 / 37,330 ns |
| Pong writer `write_wait` max | 260 ns |
| Pong writer hold max | 77,422 ns |
| FIFO windows with another writer wait between Pong acquire/release | 0 |
| WSTP pump `in_tx.send` stalls >1 ms | 1 (9,126 ms, capacity 0) |

24 MiB (3 reps, ~31 s each; 2 content PASS, 1 truncation):

| rep | data | writes | pongs | FIFO violations | write_wait max | ws send hold max | Pong spawn→wait max | Pong write_wait max | WSTP stalls >1 ms / max |
|---|---|---|---|---|---|---|---|---|---|
| 1 | PASS 25,165,824 | 3078 | 2 | 0 | 1,070 ns | 147,072 ns | 1,171,908 ns | 340 ns | 1 / 11,550 ms |
| 2 | PASS 25,165,824 | 3078 | 2 | 0 | 31,990 ns | 180,103 ns | 790,012 ns | 520 ns | 1 / 11,528 ms |
| 3 | FAIL got 9,715,712 (EOF) | 3077 | 1 | 0 | 15,060 ns | 150,923 ns | 20,400 ns | 190 ns | 1 / 11,552 ms |

The 24 MiB runs each contain one WSTP inbound `in_tx.send` stall of ~11.5 s with
channel capacity 0. Rep 3 truncates at 9.7 MB and the server logs
`relay ended: message channel closed`; the same stall is present in the passing
reps, so the stall alone is not sufficient to fail, but it dominates the timing
and coincides with the rep-3 session close.

## Findings

1. **FIFO / writer Mutex**: zero FIFO violations in all reps. A Pong that is
   waiting does not get overtaken by later normal writes; the writer lock
   hold is short (max ~1–32 µs write_wait, ~150–180 µs transport send/flush).
   The existing FIFO `tokio::sync::Mutex` is sufficient for the socketio-next
   writer/Pong path. A Pong channel or writer priority is not justified by
   these measurements.
2. **Pong latency**: Pong spawn→lock acquisition max ~1.17 ms (one run), Pong
   writer wait max ~0.5 µs, Pong hold max ~77–150 µs. This is far below the
   Engine.IO heartbeat/timeout scale and does not explain the 24/32 MiB
   failures.
3. **Ping recognition / receive-channel Full**: the WSTP pump never sees the
   Engine.IO Ping (socketio-next handles it and emits Pong directly); the
   ping_rx count is 1–2 per run. The ~11.5 s stall is in the WSTP inbound pump
   forwarding **data** into a full tunnel channel (`in_tx` capacity 0), not in
   socketio-next Ping recognition or Pong emission. The Pong still goes
   through the socketio-next writer (spawn→wait ≤ ~1.2 ms), so the client-side
   Ping/Pong path is not stalled by the WSTP data-channel Full.
4. **Where the large-transfer problem is**: the ~11.5 s WSTP tunnel/inbound
   channel stall, the 24 MiB flakiness, the rep-3 `message channel closed`
   truncation, and the deterministic 32 MiB reset all sit in the WSTP
   tunnel/PipeStream/server message-channel path (front or server), not in
   socketio-next's per-emit Mutex/Pong handling. The plain upload EOF
   non-propagation is a separate known limitation (see
   `R39_PLAIN_EOF_SOURCE.md`).

## Conclusion

Do not add a socketio-next Pong channel or writer-priority change on the
basis of these measurements. The existing FIFO Mutex and per-emit writer are
not the bottleneck. Continue with the WSTP tunnel/inbound-channel backpressure
and the server message-channel close investigation, and keep the plain EOF
propagation separate. The 32 MiB / 256 MiB / 1 GiB expansion remains blocked
until the WSTP tunnel/message-channel issue is explained/fixed; the engineioxide
D vs official comparison on DATA_ONLY is reported separately (see
`R39_PLAIN_EOF_SOURCE.md` and the final matrix summary).

Caveats: measurement-only logging, not a product change; the instrumented
socketio-next/harness live in `/tmp/opencode` for comparison; the X0
instrumented-server build was not completed (the X3 build uses engineioxide D,
but the instrumented component is the socketio-next client, which is the same
library in the X0 build); heartbeat counts are low (1–2) because the ping
interval/run length; 32 MiB was not measured with instrumentation because the
WSTP tunnel fails there.