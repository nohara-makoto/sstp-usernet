# R28 P1 — Root-cause the PoC deadlocks: wait-for graph and exact blockers (2026-12-19)

Status: root-caused and fixed for the isolated custom-TCP PoC. No production
wire/data-path change, no Engine.IO replacement/fork, no new own-code `unsafe`,
no auth/ACL/Crypto Binding/privilege weakening. R27 HEAD `a1410e5`, R26
`cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved. The failing PoC is
a custom TCP harness, not the actual Engine.IO transport; these findings are
not claimed as Engine.IO limitations.

## 1. Method

Inspected `r26_poc/r26_poc/connection.py`, `app.py`, `protocol.py`,
`run_case.py` before drawing conclusions. Reproduced each stall with tiny
cases (4 KiB/64 KiB/1 MiB, window 16 KiB/256 KiB, queue 16/32/64, chunk
1 KiB), logged every reader/writer/credit/EOF transition with a debug flag,
and built wait-for graphs from the blocked tasks and queues. Fixed one cause
at a time and re-ran the exact failing configuration plus the full matrix.

## 2. Confirmed root causes (not Engine.IO limitations)

### R1 — Writer blocked on DATA, starved CREDIT (upload hang; echo FIN delay)

Original `_writer_loop`:

```
try: mtype, payload = out_ctrl.get_nowait()
except QueueEmpty: mtype, payload = await out_data.get()   # blocks here
```

When `out_ctrl` had CREDITS but `out_data` was empty (upload: the server had
credits to grant but nothing to send), the writer parked on `out_data.get()`
and never drained `out_ctrl`. The server logged "send credit" (the credit was
queued) but never wrote it; the client waited forever for CREDIT while the
server waited for DATA that the client would send only after receiving the
credit. Wait-for graph:

```
server writer: waiting on out_data.get()  (out_ctrl non-empty)
client reader: waiting on link recv_message()  (CREDIT never written)
client sender: waiting on outbound credit (never granted)
=> circular, no timeout required to hang
```

A second, subtler variant: an `asyncio.wait` on both getters with cancellation
of the loser could cancel a getter that had already dequeued DATA, losing the
item (the DONE DATA vanished while the writer sent a CREDIT then FIN). Fix:
event-based `_next_outbound` that re-checks both queues without cancelling
getters, giving CREDIT priority while preserving per-queue DATA/FIN order.
Evidence: upload 200 KiB/1 MiB/32 MiB pass with exact DONE/hash; the DONE-loss
case no longer occurs.

### R2 — Echo queue smaller than the credit window: circular backpressure

The decoupled echo used an intermediate queue sized `queue//2` (elements) or
`window` (misread as an item count). When the queue filled, the echo reader
stopped calling `conn.read()` (no credits granted), and the echo writer
blocked on the peer's credits; if both sides' queues filled, both readers and
writers blocked:

```
server reader: blocked on echo q.put()  (q full) -> not reading uploads
server writer: blocked on conn.send()   (awaiting client dir=1 credits)
client reader: blocked on client echo q.put() (q full) -> not reading echoes
client writer: blocked on conn.send()   (awaiting server dir=0 credits)
=> circular; neither side grants credits
```

Fix: the echo queue is byte-bounded to roughly the send window
(`maxsize = window // chunk`), so a reader can drain a full window into the
queue and keep granting credits while the writer drains; memory stays bounded
by the window, not the total size. Evidence: echo 1 MiB/32 MiB at 16 KiB/64
KiB/256 KiB windows with queue 16/32/64/256 and chunk 1 KiB/4 KiB pass.

### R3 — Connection inbound buffer item-counted, single-slot hold overwrote DATA

The inbound path used `recv_q` (count `queue_elements`) plus a single
`_held_data` slot and an item-counted overflow. At a 256 KiB window with a
small queue, the connection buffered only ~64 KiB while the echo application
was briefly blocked; the reader overwrote `_held_data` (or dropped frames),
losing DATA while `received_total` still increased. The app saw truncation
(~711 KiB/982 KiB) and an early EOF. Wait-for/graph of the loss:

```
connection reader: overflow/hold full, prior_outstanding < window
                  -> overwrote _held_data (DATA dropped)
echo reader: blocked on full echo q (not draining recv_q)
=> DATA silently lost, hashes fail, stream truncated
```

Fix: a byte-accurate, non-drop inbound buffer — `recv_q` plus an overflow
deque that can hold the full inbound window; a frame that would exceed the
authorized inbound window is a credit violation and aborts fail-closed. No
overwrite, no drop. Evidence: echo/upload 1 MiB/32 MiB at 256 KiB window,
queue 32, chunk 1 KiB pass; non-compliant `nofire_bounded` still aborts
`credit_violation` with bounded RSS (~23.4 MB) and queue ~4.

### R4 — EOF returned while DATA remained in held/overflow

`read()` returned `None` when FIN arrived and the *old* `hold`/overflow was
not fully drained, truncating a stream that still had buffered DATA (observed
at the 256 KiB/1 MiB configuration). Fix: EOF only when `recv_q` and overflow
are both empty; the new buffer checks both and never returns EOF with pending
DATA. Evidence: slow 256 KiB/q32 echo passes; the previously truncated
1 MiB/256 KiB case passes.

### R5 — `read()` consumed DATA but did not return it (the R28 blocker)

After the inbound-buffer refactor, `read()` incremented `local_released` and
queued the CREDIT but the `return data` ended up inside `_writer_loop`'s
exception block (a patch placement error), so `read()` fell through and the
caller eventually saw EOF. The echo reader "released" every byte but received
none; the writer got the sentinel and EOF'd; the client got 0 echoes / early
FIN. This is a plain control-flow defect in the PoC, not a transport or
credit-semantics limitation. Wait-for:

```
echo reader: read() released DATA, did not return it, then returned EOF
echo writer: got sentinel, eof'd, sent no DATA
client: received FIN with 0/N bytes, closed
```

Fix: restored `return data` in `read()` and removed the stray block.
Evidence: echo 4 KiB/64 KiB/1 MiB/32 MiB at 256 KiB/q32 pass; the full
regression suite (including the previously failing 256 KiB/q32 echo and
upload) passes.

### R6 — Harness defects (not product)

- The echo client only half-closed when `--eof-after` was set, so FIN/FIN
  completion never arrived; fixed by always half-closing after sending in
  echo mode.
- The matrix runner required `received == size` for uploads (the upload
  client correctly reports the DONE response length) and `sent == size` for
  downloads (the client sends only a GO frame); fixed per-behavior
  acceptance. These were false failures, not stream failures.

## 3. Wait-for graph summary (blocked tasks/queues/state)

| Failure | Blocked task | Waits on | Missing/unblockable resource |
| --- | --- | --- | --- |
| R1 upload hang | server writer | `out_data.get()` while `out_ctrl` has CREDIT | CREDIT write (starved) |
| R1b DONE loss | writer getter | cancelled after dequeue | DATA item lost |
| R2 echo deadlock | both echo readers | echo q.put() (q full) | credits (peers not reading) |
| R2 echo deadlock | both echo writers | conn.send() (peer credits 0) | queue drain (readers blocked) |
| R3 256K truncation | connection reader | overflow/hold full | app drain (echo reader blocked on q) |
| R3 256K truncation | echo writer | conn.send() (peer credits 0) | queue drain |
| R4 early EOF | app reader | EOF with pending DATA | none (bug) |
| R5 echo 0 bytes | echo reader | read() returned None after release | `return data` missing |
| R5 echo 0 bytes | echo writer | sentinel/EOF | DATA never returned to app |

No shared lock was held across `.await` in these paths; the failures were
queue/ownership/control-flow defects, not a lock deadlock. No notification
registration loss was found after the event-based waiter replacement (the old
cancelled-getter path lost an item, not a wakeup).

## 4. Explicit status

ROOT-CAUSED AND FIXED for R1–R6 in the custom-TCP PoC. P1 reassessment
(R26) stands: a compliant sender with a bounded/fail-closed receiver does not
require a pause-capable receiver; the previous failures were PoC defects.
No production wire/data-path change; the real Engine.IO/inner-TLS path remains
NOT IMPLEMENTED (R28 P5).