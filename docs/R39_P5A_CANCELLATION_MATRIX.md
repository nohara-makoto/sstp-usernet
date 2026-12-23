# R39 P5-A Cancellation Matrix

## P5 core (implemented in e55b7fc)

- Session-level CancellationToken added to run_session, engine_server SessionData,
  adapter PipeStream.session_token, relay/cli/socks5.
- Structured join: driver and relay joined (no detach); token.cancelled() select
  in both; Cancelled -> CloseReason::Cancelled.
- Normal EOF does NOT cancel the session (half-close preserved).
- Abnormal paths (HeartbeatTimeout, transport error, TCP reset, TLS fatal,
  Engine.IO disconnect, explicit close, parent task drop, driver/writer error)
  cancel the token -> finite recovery.

## Verified

- default build: cargo build --release --locked RC=0.
- x3 build: RC=0.
- 64 MiB PAUSE=20 x12: 12/12 full/EOF/sha b5a34f77..., driver_close_ok 12/0.
- P5-B hold 30: C closes on relay end; D+ waits for peer close (no leak
  beyond the hold window).

## Cancellation matrix (status)

| # | Case | Status |
|---|---|---|
| 01 | one-direction write Pending + cancel | NOT RUN (needs harness) |
| 02 | both-direction write Pending + cancel | NOT RUN |
| 03 | HeartbeatTimeout | NOT RUN |
| 04 | transport/TCP reset/TLS fatal | NOT RUN |
| 05 | Engine.IO disconnect | NOT RUN |
| 06 | Y2 budget/entry wait + cancel | NOT RUN |
| 07 | PipeStream drain wait + cancel | NOT RUN |
| 08 | server peer close wait + cancel | NOT RUN (D+ cancel during hold) |
| 09 | parent task drop | NOT RUN |
| 10 | normal half-close reverse continuation | Verified (P2/P4) |
| 11 | reconnect 100x | NOT RUN |
| 12 | partial session failure (multi-session) | NOT RUN |
| 13-20 | graceful-close-specific | NOT RUN (G not wired) |

## P5 unit test

`run_session_cancelled_token_returns_quickly`: **VERIFIED** (1 passed, 0 failed,
x3 build with yamux-poc feature, 2026-12-24). Previously UNVERIFIED (0/27).

## Conclusion

P5 core is in place and the normal path is verified. The abnormal-path
matrix (01-09, 11-12) and the graceful-close matrix (13-20) require dedicated
harness runs; they are NOT marked PASS. The P5 core does not regress the
verified normal path.
