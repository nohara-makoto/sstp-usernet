# R27 P2 — Correct the existing PoC: fixes, remaining BLOCKED, deterministic tests (2026-12-19)

Status: partial fixes applied to `r26_poc/`; several R27 failures remain
BLOCKED with diagnostics. No production wire/data-path change; no Engine.IO
replacement; no new unsafe/auth/ACL weakening. R26 HEAD `cbcfa5e`, R25
candidate `fc1cce9`, R24 evidence preserved.

## 1. Fixes applied

- Added bounded non-pausing receiver modes:
  - `credit_bounded`: sender enforces credits; receiver reads continuously
    into a bounded queue and aborts only on a true credit violation
    (DATA arrives when the peer already has the full inbound window
    outstanding), not on an ordinary full queue.
  - `nofire_bounded`: fire-and-forget sender + bounded non-pausing receiver,
    same window-based violation/fail-closed behavior.
- Fixed `received_total` accounting for all modes (the bounded branch
  increments; the pausing/unbounded branches increment before handling).
  A prior accounting omission caused spurious "connection closed while
  waiting for credit" aborts in credit mode.
- Decoupled echo with a sentinel: reader reads/grants client credits, writer
  sends echoes with server credits, sentinel half-closes after draining; this
  targets the read/echo send deadlock and final FIN. (It also exposed a
  queue-full/backpressure deadlock in small-queue credit runs; see below.)
- `nofire_bounded` 32 MiB discard with a slow reader now demonstrates
  bounded fail-closed: server aborts `credit_violation: DATA beyond
  authorized inbound window` at the 64 KiB window, peak RSS ~23.4 MB / PSS
  ~12.4 MB, queue occupancy ~4–5 buffers, vs the old unbounded nofire 32 MiB
  ~57.7 MB / ~1,702 buffers. This is a deterministic negative/security test
  for non-compliant peers (P6).

## 2. Remaining BLOCKED / failing (not claimed fixed)

- **Greater-than-window upload path** (`credit` upload 300,000 > 262,144):
  server reads/grants 262,144 and logs credits, but the upload client path
  does not process/return the credits in that pass and blocks at the window
  (client result None/timeout). The concurrent echo path processes credits;
  the upload client/collector path is the suspect. FIX REQUIRED.
- **`credit_bounded` compliant non-pausing echo** (1 MiB/32 MiB, window
  64 KiB/queue 16, chunk 16 KiB, decoupled echo): stalls with server credits
  to ~114–245 KiB then transport EOF/client timeout. Backpressure/queue
  interaction deadlock. FIX REQUIRED before the P1 hypothesis can be called
  green for a non-pausing receiver.
- **Decoupled echo regression in small credit runs**: with small queue/echo
  queue capacities, the decoupled echo deadlocks (e.g., credit 1 MiB
  window 16 KiB/queue 8 after the decoupled change; server credits to
  32 KiB then EOF). The interleaved echo passed small/medium credit runs
  earlier. Need a single robust echo topology (bounded queue + no full-queue
  abort + correct sentinel/backpressure) rather than switching per case.
- **Final FIN/result/hash completion for large transfers**: the decoupled
  sentinel targets this, but large credit runs remain BLOCKED/timeout in this
  pass; the final result/hash assertion must complete deterministically.
- **Audit tasks**: concurrent read/write task ownership, cancellation
  propagation, persistent cancellation state, absolute shutdown deadlines,
  FIN ordering after all preceding DATA, reverse traffic after local FIN,
  EOF-dependent upstream, simultaneous bidirectional exhaustion, and deadlocks
  where exhausted DATA credits block CREDIT/FIN. These need explicit tests;
  not all are green in this pass.
- No arbitrary sleep is used as delivery proof; bounded drains use absolute
  deadlines (existing engine_server/adapter behavior), but the PoC harness
  still needs deterministic final-FIN/result completion.

## 3. Deterministic tests to add/keep (status)

Added/available:
- Non-compliant fire-and-forget sender + bounded non-pausing receiver ->
  bounded `credit_violation` at the window, bounded RSS/queue (PASS;
  `nofire_bounded` 32 MiB slow).
- Bounded queue capacity vs window: queue capacity must be >= inbound window
  or the test must use a wait (not abort) path; document/assert.
- Window-based violation (outstanding >= inbound window + DATA) vs ordinary
  full queue (wait, no disconnect) — code path added; needs a deterministic
  compliant/non-compliant pair test.

Still to add/pass:
- Greater-than-window upload with credit return (FIX).
- credit_bounded compliant large/small echo (FIX deadlock).
- Final FIN/result/hash completion for 1 MiB/10 MiB/32 MiB (FIX).
- Bidirectional credit exhaustion, FIN ordering, reverse after local FIN,
  EOF-dependent upstream, cancellation/RESET/recovery, absolute deadlines,
  persistent cancellation state, task ownership audit (tests; implement as
  the PoC is fixed).

## 4. Explicit status

PASS: bounded non-pausing fail-closed for a non-compliant sender
(`nofire_bounded` 32 MiB slow), bounded violation logic, accounting fix.
BLOCKED: >window upload credit return, credit_bounded compliant non-pausing
echo, decoupled-echo small credit deadlock, large final FIN/result/hash, the
remaining FIN/reverse/EOF/bidirectional/cancellation tests. No claim that the
PoC is fully corrected; P1 remains BLOCKED for the compliant non-pausing
end-to-end case until the FIX items pass.