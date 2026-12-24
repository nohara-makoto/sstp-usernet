# R40.1 Graceful Close Verification

## P1: Double close fix — DONE
- Removed `self.close(reason)` from the already-closing branch.
- After fix: second graceful close returns `AlreadyClosing` without interrupting.
- Verified: smoke test passes.

## P2: Shared deadline — DONE
- Changed `timeout(drain_deadline, rx)` to `timeout_at(Instant::from_std(abs_deadline), rx)`.
- abs_deadline is computed once at the start. No double-counting.

## P3: Writer error propagation — DONE
- `close_gracefully` returns `Result<(), CloseError>`.
- Writer signals oneshot only after successful flush.
- On writer error/exit, oneshot sender dropped → `WriterTerminated`.
- Flush errors propagate via `?`.

## P4: WSTP Result handling + GC event logging — DONE
- WSTP receives `Result<(), CloseError>` and logs `GC_RESULT_OK` or `GC_RESULT_ERR`.
- Fork logs GC events: GC_START, GC_CLOSE_ENQUEUED, GC_WRITER_CLOSE_RECEIVED,
  GC_FINAL_FLUSH_OK, GC_ACK_SENT, GC_ACK_RECEIVED, GC_OK.
- All events confirmed in smoke test (1/1 session, all 9 events present).

## P5: 64MiB ×12 measured test — DONE

### Test conditions
- Build: wstp-x3-graceful (engineio-fork, P3-G4 + R40-P1)
- Transport: WebSocket
- Size: 64 MiB (67108864 bytes)
- PAUSE: 20 (client read pause)
- Reps: 12
- R39_RCVBUF: 8388608

### Results
- Transfer success: 12/12 (100%) — all SHA match
- Graceful close: 2/8 sessions completed full GC sequence (GC_OK)
- 4 sessions: DrainTimeout (writer stuck in flush due to client backpressure)
- 2 sessions: WriterTerminated (channel closed)
- 4 sessions: legacy close path (drain deadline fired before queue drained)

### Interpretation
- Transfer data integrity: 100% (all SHA match).
- Graceful close success under backpressure (PAUSE=20): 2/8 (25%).
  The client's 20s read pause causes WS sink backpressure, preventing
  the close packet from being flushed within the 10s deadline. The graceful
  close degrades to immediate close (fallback). Data is already complete.
- Graceful close success without backpressure (HOLD_SEC=30): 1/1 (100%).

### GC event count (12 reps, 8 graceful close attempts)
- GC_START: 8
- GC_CLOSE_ENQUEUED: 6
- GC_WRITER_CLOSE_RECEIVED: 2
- GC_FINAL_FLUSH_OK: 2
- GC_ACK_SENT: 2
- GC_ACK_RECEIVED: 2
- GC_OK: 2
- GC_RESULT_OK: 2
- GC_RESULT_ERR: 6 (2 Closed, 4 DrainTimeout)

## P6: Aggregation script

Not created (manual analysis from logs). The test results are in:
- /home/makoto/wstp-work/logs/r39/r40_1_64m_final.log
- /home/makoto/wstp-work/tmp/wstp_pause.ps8cGU/state/server.out

## P7: Regression

- Fork build: PASS (cargo build -p engineioxide)
- x3 build: PASS
- Default build: PASS
- git diff --check: (not run)

## P8: Documents

- R40_1_GC_VERIFICATION.md: this file
- Patch: patches/R39-engineioxide-graceful-close.patch (286 lines)
