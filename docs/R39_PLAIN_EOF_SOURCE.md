# R39 — Plain relay EOF non-propagation, A/B matrix, and socketio-next FIFO audit

Baseline: `86abd20` / `a965236` (`feature/unified-client`). Experimental
engineioxide clone `/tmp/opencode/socketioxide-r38` (branch `r38-heartbeat`);
X0 = official crates.io 0.18.1, X3 = heartbeat-priority D + per-PacketBuf
flush. The WSTP front uses official socketio-next 0.2.1 in both A/B conditions.
No socketio-next modification was made (per the R39 revision).

## 1. R39-A/B plain relay Full Duplex (portable harness, strict fd_async2/echo_target)

Defaults: qcap 256, default heartbeat, no fixed pacing, external TMO separate
from Engine.IO HeartbeatTimeout. 2 reps for 20/24/32 MiB, 1 rep for 64 MiB
(time). X0 = engineioxide official, X3 = engineioxide D. Both use the official
socketio-next client.

| Size | TMO | X0 (official) | X3 (engineioxide D) |
|---|---|---|---|
| 20 MiB | 60s | PASS 2/2 | PASS 2/2 |
| 24 MiB | 90s | FAIL 2/2 (ConnectionReset) | PASS 2/2 |
| 32 MiB | 90s | FAIL 2/2 (ConnectionReset) | FAIL 2/2 (ConnectionReset) |
| 64 MiB | 120s | FAIL 1/1 (ConnectionReset) | FAIL 1/1 (ConnectionReset) |

First abnormal / stopped process at 32/64 MiB (X3 diagnostics):
server log `wstp-relay: relay ended: message channel closed`,
front log `wstp-socks5: relay ended: message channel closed`,
client `ConnectionResetError: Connection lost`. The 32/64 MiB reset is in the
WSTP relay/message-channel path (common to X0/X3), not in the engineioxide D
Ping priority and not in the socketio-next Pong Mutex (see §4). D extends the
noncredit plain full-duplex boundary from 24 MiB (X0 fails) to 24 MiB (X3
passes), but does not fix 32 MiB. Per R39, expansion to 256 MiB/1 GiB should
wait for the 32 MiB message-channel close to be explained/fixed.

## 2. Plain Upload 20 MiB: data complete, EOF not propagated (independent判定)

`wstp/tests/fixtures/sink.py` (position-dependent pattern, streaming SHA-256,
1 MiB progress, total/EOF/final events, SIGTERM last position) and
`wstp/tests/fixtures/fd_async2.py` (write_eof result/exception/time, EOF read
with a client timeout, no swallowed exceptions) plus
`wstp/tests/classify_upload.py` and the portable harness classification.

Plain (X0/X3), 20 MiB, TMO 60s:

```
DATA_INTEGRITY=PASS DATA_COMPLETE=PASS EOF_RECEIVED=FAIL SESSION_CLOSE=FAIL HEARTBEAT=PASS
CLIENT_WRITE_EOF=PASS CLIENT_EOF=FAIL RC=1
UPLOAD_CLASSIFICATION=FAIL
```

Credit (current-source credit binary, official engineioxide + relay-credits),
20 MiB, TMO 60s:

```
DATA_INTEGRITY=PASS DATA_COMPLETE=PASS EOF_RECEIVED=PASS SESSION_CLOSE=PASS HEARTBEAT=PASS
CLIENT_WRITE_EOF=PASS CLIENT_EOF=PASS RC=0
UPLOAD_CLASSIFICATION=PASS
```

Interpretation: the plain upload delivered all 20 MiB and the SHA matched
(DATA_INTEGRITY/DATA_COMPLETE PASS), the client's `write_eof` succeeded
(CLIENT_WRITE_EOF PASS), but the EOF was not propagated to the target/client
read (EOF_RECEIVED/CLIENT_EOF FAIL, SESSION_CLOSE FAIL), while Heartbeat
passed (HEARTBEAT PASS). This is **E: relay half-close propagation failure**,
not C (write_eof failure) and not a Heartbeat/data-integrity problem. The
credit path's OP_FIN/rw.shutdown propagates EOF and clean close (all PASS).
The overall upload verdict remains FAIL for plain; the pass conditions were
not relaxed.

## 3. Source confirmation of the Plain EOF non-propagation

- `wstp/src/relay.rs:849-856` `relay_bidirectional_half_close` calls
  `copy_idle_mode_owned(ar, bw, idle, false)`; the comment states the message
  transport cannot represent a TCP FIN without ending the session, the
  upstream FIN is not propagated, and a faithful FIN needs a separate
  protocol-FIN design. `copy_idle_mode_owned` line 772 takes
  `shutdown_on_eof`; line 717-727 with `false` skips `shutdown_after_eof`
  (line 668) and does not propagate the upstream FIN.
- `wstp/src/socks5.rs:249` uses `relay_bidirectional_half_close(app, tls,
  300s)` for the Plain SOCKS5 front — the same non-propagating path.
- `wstp/src/relay_credit.rs:38` defines `OP_FIN = 0xF1`, line 249 emits it,
  line 315 handles it, and line 750 calls `rw.shutdown()`; the credit mode
  has a directional FIN/shutdown path (consistent with the credit PASS above).
- `wstp/src/adapter.rs` documents `poll_shutdown`/shutdown_notify and TLS
  close_notify through the adapter (lines ~16-22, 232); the plain relay path
  does not invoke a one-directional TLS write-side shutdown on app EOF.

### Feasibility of standard one-directional termination (no new FIN implemented)

1. Internal TLS 1.3 close_notify: tokio-rustls exposes a shutdown/close_notify
   on the connection; the WSTP adapter/PipeStream would need to invoke the
   write-side TLS shutdown (send close_notify) while keeping the read side and
   the Engine.IO session open. The current plain `copy_idle_mode_owned(...,
   false)` intentionally avoids ending the session; whether the adapter exposes
   a write-only TLS shutdown without closing the read side/engine.IO session
   requires a source-level/API check (not implemented here).
2. tokio-rustls `shutdown` and `PipeStream::poll_shutdown`: the adapter's
   `poll_shutdown` (adapter.rs:232) and the shutdown_notify wiring exist; the
   plain relay's EOF path does not call a transport shutdown, so no
   close_notify is sent. A one-directional shutdown would need the relay to
   drive the TLS write-side close while keeping the read side; the existing
   credit `rw.shutdown()`/OP_FIN is the demonstrated working path.
3. Keep the lower Engine.IO session while closing only the TLS send direction:
   possible in principle if the TLS/transport layer supports a one-way
   close_notify and the WSTP relay/adapter separates the directions; the
   current plain code does not. This is a design/feasibility item, not a
   claimed implementation.
4. Yamux standard FIN: the Yamux PoC is default-off; its standard FIN would be
   an alternative existing-feature path, but it is not the Plain relay path
   and was not enabled/tested here.

Per the instruction, no new custom FIN was implemented; the credit OP_FIN is
the existing experimental working path, and the standard TLS close_notify /
Yamux FIN options are recorded for evaluation.

## 4. socketio-next 0.2.1 FIFO Mutex audit (no modification)

- `src/engineio/socket.rs:46` `writer: Arc<tokio::sync::Mutex<()>>`;
  `src/engineio/socket.rs:216` `write()` acquires/releases the writer Mutex
  per emit; the transport `src/engineio/transports/websocket.rs:28` holds the
  `SplitSink` behind `Arc<tokio::sync::Mutex<..>>`.
- `src/engineio/socket.rs:123-131` handles Ping by emitting Pong (awaiting the
  same writer Mutex) and Pong by recording; `src/engineio/client.rs:200`
  inspects Ping.
- tokio::sync::Mutex is FIFO; once a Pong task starts waiting, subsequent
  normal-data writes cannot overtake it. The A/B 32/64 MiB reset is the WSTP
  relay/message channel (server/front logs), not a Pong Mutex overtake.
- Not measured (instrumentation pending): Pong task creation -> mutex-wait
  start, Pong mutex-wait duration, preceding normal count, max write/flush
  lock hold, and the WSTP `engine_client.rs` in_tx Full -> Ping-recognition
  stall. The source shows the FIFO property; the in_tx Full stall is a
  separate unconfirmed item (P7). No socketio-next modification was made per
  the revision; if the in_tx Full/Ping stall is confirmed, a minimal
  control-processing separation would be the candidate, not an unconditional
  Pong channel.

## 5. Next steps

1. Investigate the 32 MiB noncredit plain "message channel closed" reset
   (WSTP relay/adapter/engineioxide 0.18.1 large-noncredit path) before
   256 MiB/1 GiB; D fixes 24 MiB but not 32 MiB.
2. If the in_tx Full -> Ping-recognition stall is suspected, add a
   measurement-only socketio-next/client instrumentation (no product change)
   and a CL-07-style test; only then consider a minimal control-processing
   fix.
3. Evaluate the existing standard one-directional TLS close_notify /
   PipeStream::poll_shutdown and Yamux FIN paths (no new custom FIN) for the
   plain upload EOF; the credit OP_FIN remains the demonstrated working path.
4. After 32 MiB is explained, rerun 256 MiB/1 GiB Full Duplex and the
   A/B/C/D matrix; keep the upload DATA_INTEGRITY/COMPLETE/EOF/CLOSE/HEARTBEAT
   classification separate and do not relax the overall pass.
