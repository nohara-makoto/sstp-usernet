# P1/P2 WSTP large-transfer diagnosis (2026-12-19)

Status: root cause identified and a product fix implemented on
`feature/unified-client` (not yet merged to master; no master/tag/Release).
The R23 binaries/evidence are preserved. This document records the
layer-by-layer measurements, the first-loss points, the fix, and the
remaining BLOCKED items. No wire-protocol change was made.

## 1. Method

Test-only harness `wstp/tests/p2_halfclose.py` (plus `/echo-big` in
`wstp/tests/wstp_echo.py`) starts an echo, a WSTP relay server, and an
independent SOCKS5 or HTTP CONNECT front. For each cell it sends an HTTP
POST (upload) or `POST /echo-big?n=N` (download with a 0-byte upload),
optionally `shutdown(SHUT_WR)` after the body (app write EOF), and verifies
the full response hash. It records the echo-side `RECV_FULL`/`RECV_SHORT`
and the server/front logs. No payloads/secrets are logged.

Measurements used:

- sizes 1 KiB, 2, 2.5, 3, 4, 8, 10, 32 MiB;
- upload only, download only, EOF yes/no, both fronts (SOCKS5/HTTP CONNECT),
  WS and polling, queues 64/256/512/1024/2048/4096, symmetric and asymmetric
  front/server queues;
- `Connection: close` vs keep-alive on the download (upstream close after the
  response);
- R23 (before) and R24 (after, `/home/makoto/build/r24/target/debug`).

## 2. Root causes (three distinct defects)

### 2.1 Upload truncation at small queues: server inbound channel full -> socket close

With EOF=no (no app half-close), an upload still truncated. The truncation
point scaled with the bounded Engine.IO message channel:

| queue (front=server) | 10 MiB result | echo received |
|---|---|---|
| 512 | FAIL | ~2.03 MiB |
| 1024 | PASS | full |
| 2048 | PASS | full |
| 4096 | PASS | full |
| 4096, 32 MiB | PASS | full |

(32 MiB failed at 1024 ~4.74 MiB and 2048 ~6.62 MiB; 4096 passed 32 MiB.)

The server's `on_binary` uses a bounded `mpsc` and, when full, closes the
Engine.IO socket (`DisconnectReason::TransportError`) instead of applying
backpressure. The front then sees the session close and truncates the upload.
This is **not** an app-EOF/half-close issue: it occurs with EOF=no and at a
size/queue-dependent point. The sync Engine.IO callback has no pause/backpressure
API in the pinned upstream version, so the bounded channel is increased to
4096 (~16 MiB at 4 KiB frames) as the effective capacity; the external
capacity limits (max clients/flows/ICMP/UDP) are unchanged. The full-channel
close remains only a last-resort abnormal path.

### 2.2 Download tail drop / unclean close on upstream close

Download-only with the upstream closing after the response (`Connection: close`)
truncated the tail (~0.3-0.9 MiB, flaky) and the server/front logged
`peer closed connection without sending TLS close_notify` (unexpected EOF).
The echo had `RESP_DONE` with the full body, so the loss was after the echo:
the server's outbound pump closed the socket immediately after draining,
and the PipeStream shutdown did not notify the pump to drain queued frames
before the abrupt close. Two fixes:

- `PipeStream::poll_shutdown` now notifies `shutdown_notify` before returning,
  so the outbound pump drains the remaining queue (previously a channel
  `None` closed the pump immediately, dropping frames).
- The server outbound pump, after the queue drains, waits (bounded 10 s) for
  the peer/socket to close before closing, so the flushed frames are delivered
  instead of dropping the tail on an abrupt close.

After the fix, download `close` 8/10/32 MiB on both fronts passes 6/6 at
queue 4096 (WS).

### 2.3 App EOF truncating the response: front terminated the transport on write EOF

With app write EOF=yes, the upload body could be fully forwarded but the
response was lost (`eof in headers` / reset) because the front relay called
`shutdown()` on the Engine.IO/TLS stream, ending the session before the echo
responded. The C1 note that "half-close is the cause" was true for this
symptom but incomplete: the 2.1 upload truncation happened with EOF=no, and
2.2 was a separate download close/drain defect.

Fix: the client fronts use `relay_bidirectional_half_close`, which on the app
read EOF stops that direction but keeps the transport/reverse open, and only
closes after both directions settle (transport EOF half-closes the app write).
The response is then delivered. The message transport cannot represent a TCP
FIN without ending the session, so the upstream FIN is not propagated in this
mode; faithful TCP FIN propagation needs the separate protocol-FIN design
(no wire change here). Raw TCP peers that require a FIN before responding may
hang until they close/time out; this is a documented limitation of the
existing-wire fix.

## 3. Before/after (R23 -> R24, WS, queue 4096, both fronts unless noted)

| Scenario | R23 | R24 |
|---|---|---|
| upload 10 MiB EOF=no, SOCKS5 | fail (truncate ~3 MiB / reset) | pass |
| upload 10 MiB EOF=yes, HTTP | fail (response lost) | pass |
| upload 32 MiB EOF=no, SOCKS5 | not run at this size in C1 | pass (p2, q4096) |
| download 10 MiB close, both fronts | fail (tail/unclean close) | pass 6/6 (8/10/32 MiB, close) |
| upload ws q4096 sizes 1 KiB..32 MiB, EOF yes/no, both fronts | 10 MiB POST fail | 32/32 pass (p2) |

The 10 MiB-only WSTP matrix (both fronts, pars 1-16, repeats, WS, q4096)
reported PASS/FAIL at the time of writing; the full 100-cell matrix has a
harness anomaly (rep3 `rc=97` curl proxy-class failures) that is being
separated from the product result; the p2 fixed target passes the 10/32 MiB
cases. See §5.

## 4. Product changes (R24 candidate)

- `wstp/src/adapter.rs`: `DEFAULT_QUEUE_CAPACITY` 256 -> 4096 (bounded,
  documented); `poll_shutdown` notifies the pump so it drains before close.
- `wstp/src/engine_server.rs`: outbound pump waits for the peer close after a
  clean drain (bounded 10 s) instead of closing immediately; non-draining
  channel close enters the drain path.
- `wstp/src/relay.rs`: `copy_idle_mode(..., shutdown_on_eof)` and
  `relay_bidirectional_half_close` (app EOF keeps the transport/reverse).
- `wstp/src/socks5.rs`, `wstp/src/http_connect.rs`: use the half-close relay.
- `wstp/src/cli.rs`: default-queue comment (4096).
- Test-only: `wstp/tests/p2_halfclose.py`, `/echo-big` in
  `wstp/tests/wstp_echo.py`, matrix default queue 4096.

No wire-protocol change, no upstream fork/mod, no new `unsafe`, no auth/ACL/
Crypto Binding change, no privilege change.

## 5. Remaining / BLOCKED / next

- Full 100-cell matrix: the 10 MiB-only matrix passes (29/0 at last check);
  the full matrix run showed harness `rc=97` (curl proxy-class) rep3 failures
  and an earlier http preflight abort. These are being separated from the
  product result; the p2 fixed target (ws/polling, q4096, sizes/EOF/fronts)
  passes the 10/32 MiB cases. Re-run the full matrix cleanly before claiming
  846/846; `MISSING_RESULT`/harness failures are not PASS.
- Polling p2: a 2 MiB single cell passed, but the polling matrix run showed
  many 2 MiB+ connect/502 failures; needs a clean re-run/isolation (possibly
  harness/stack state), not attributed to the fix yet.
- Raw TCP FIN propagation is not implemented (existing-wire limitation);
  protocol-FIN design only, no wire change, separate review.
- q64/256/512 large-transfer close-on-full: mitigated by the 4096 effective
  target; the bounded-channel last resort remains at very small queues.
- 32 MiB keep-alive download showed connection-establishment anomalies
  (socks5 code=1 / HTTP 502) in one run while close 32 MiB passed; re-run
  to confirm (possible harness/stack state).
- R24 release/musl build, manifest, fmt/clippy/tests, resilience/latency,
  Windows CI, and the P6/P7 documents are in progress.