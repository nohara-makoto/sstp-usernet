# R28 P2 — Minimal deterministic credit state machine, fixes, and regression tests (2026-12-19)

Status: minimal state machine implemented and self-tested; PoC fixes applied;
deterministic regression suite PASS. No production wire/data-path change, no
Engine.IO replacement/fork, no new own-code `unsafe`, no auth/ACL/Crypto
Binding/privilege weakening. R27 HEAD `a1410e5`, R26 `cbcfa5e`, R25 candidate
`fc1cce9`, R24 evidence preserved.

## 1. Minimal state machine (`r26_poc/r26_poc/credit_state.py`)

Isolated from transport/TLS/echo/network timing. Independent per-direction
accounts (`TwoDirectionCredit` for A->B and B->A):

- `window`: authorized byte capacity (and optional `max_frame`,
  `max_frames`, `max_total` budgets).
- `sent`: cumulative DATA submitted by the sender.
- `received`: cumulative DATA received (peer side).
- `released`: cumulative capacity released/granted by the receiver
  (`<= sent`).
- `last_grant`: last cumulative grant (duplicate/stale detection).
- `available = window - (sent - released)`; `outstanding = sent - released`,
  both in `[0, window]`.
- `frames_sent` against `max_frames`; `fin_sent`/`reset` terminal flags.
- `asyncio.Event` (not a sleep) for `send_wait` resumption; `try_send`
  returns `False` for normal exhaustion (a wait condition, not an error);
  `grant` rejects duplicate/stale cumulative updates and grants above
  `sent`; `try_send` rejects send-after-FIN/reset, negative/over-max frames,
  frame-budget, and overflow.

Invariants checked after every mixed operation:

```
0 <= available <= window
0 <= outstanding <= window
sent >= released
released == last_grant
outstanding == sent - released
available == window - outstanding
```

Self-test covers: initial capacity/exhaustion/replenishment; duplicate and
stale grants (must not double count); grant > sent invalid; frame/oversize/
`max_total` overflow; FIN/RESET terminal; simultaneous directional
exhaustion and recovery (one direction's grant must not affect the other);
`send_wait` resuming after grant without sleep/unbounded queue; mixed
operations with invariant checks. Result: `CREDIT_STATE_SELF_TEST PASS`.

Deterministic negative/edge cases are in the self-test and the regression
suite; the transport-level tests use fixed binaries and loopback only.

## 2. PoC fixes applied (each with a regression)

1. **Writer starvation (R1)**: event-based `_next_outbound` with CREDIT
   priority and no cancelled getters (also fixes the earlier lost-DONE bug
   from cancelling a dequeued getter). Upload credit return now works.
2. **Echo queue >= send window (R2)**: echo queue byte-bounded
   (`window // chunk`), preventing circular reader/writer backpressure.
3. **Non-drop byte-capped inbound buffer (R3)**: `recv_q` + overflow up to
   the inbound window; a frame beyond the window is a credit violation and
   aborts; no overwrite/drop.
4. **EOF only after draining (R4)**: EOF when both buffers are empty.
5. **`read()` returns DATA (R5)**: restored the missing `return data` and
   removed the stray block in `_writer_loop`; this was the direct R28
   echo-truncation blocker.
6. **Harness**: echo client always half-closes; matrix runner accepts
   upload/download count semantics correctly.
7. **No polling sleep**: `read()` waits on an event set by the connection
   reader on every inbound frame and by FIN/RESET/abort (with a clear/re-check
   to avoid lost wakeups), satisfying R28 P2's no-arbitrary-sleep requirement.

## 3. Deterministic regression suite (`r26_poc/r26_poc/test_regressions_r28.py`)

Maps each R26/R27 failure to a test:

| Test | Targets | Result |
| --- | --- | --- |
| credit_state self-test | invariants/duplicates/overflow/FIN/RESET/directions | PASS |
| echo 1 MiB w256K q32 c1k fast/slow | R3/R4/R5 (previously recv=0/truncated) | PASS (sent=recv=1 MiB) |
| upload 1 MiB w16K q16 | R1 (previously hung; credit return) | PASS (sent=1 MiB, DONE hash) |
| credit_bounded echo 1 MiB w16K q16 | R27 compliant non-pausing BLOCKED | PASS (1 MiB) |
| nofire_bounded 32 MiB slow discard | R27 P6 non-compliant fail-closed | PASS (`credit_violation`, RSS ~23.4 MB, queue 4) |

Full suite: `REGRESSION SUMMARY: PASS` (6/6 checks). The larger representative
matrices are in `r26_poc/evidence/r28/` (see P3).

## 4. Explicit status

- PASS: minimal unidirectional credit stream (echo/upload/discard/download/
  EOF-upstream) at 4 KiB–256 KiB windows, 1 KiB frames, 1 MiB/32 MiB, fast/
  slow, exact hashes, RSS ~23.3–23.7 MB flat, queue ~0–1; non-pausing bounded
  receiver (`credit_bounded`) 12/12; non-compliant fail-closed bounded;
  credit state machine; deterministic regressions.
- P4 (full duplex/lifecycle) PARTIAL: unidirectional, EOF-dependent upstream
  (response after peer FIN), download, and echo PASS. Independent simultaneous
  bidirectional sources/sinks, RESET/abrupt failure, persistent cancellation,
  task ownership, absolute shutdown deadlines, and recovery are implemented as
  code paths (RESET/close/abort exist) but NOT yet covered by deterministic
  tests in this pass; NOT RUN.
- P5 (actual Engine.IO/inner-TLS four-transport credit path) NOT IMPLEMENTED /
  NOT RUN; the custom-TCP PoC is supporting evidence only, not proof of the
  real path.
- P6 full negative matrix NOT RUN beyond the non-compliant fail-closed case
  (unauthorized expansion, duplicate/invalid credits as transport tests,
  overflow, oversized frames/fragmentation, invalid SETTINGS/version,
  RESET/cancellation, abrupt failure, multi-session fairness, recovery).
- No production wire/auth/ACL/Crypto Binding/privilege change; no master/tag/
  Release/production/soak/host network change.