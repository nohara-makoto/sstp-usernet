# R28 P3 — Minimal deterministic credit stream: results and status (2026-12-19)

Status: P3 minimal unidirectional/echo stream PASS for the required small
configurations; P4 lifecycle PARTIAL; P5 real Engine.IO NOT IMPLEMENTED/NOT
RUN; P6 partial. No production wire/data-path change, no Engine.IO
replacement/fork, no new own-code `unsafe`, no auth/ACL/Crypto Binding/
privilege weakening. R27 HEAD `a1410e5`, R26 `cbcfa5e`, R25 candidate
`fc1cce9`, R24 evidence preserved. Custom TCP loopback PoC only; the real
engineioxide/inner-TLS path is not implemented.

## 1. Required P3 configuration and results

Representative configurations first, not a large Cartesian matrix. Runner:
`r26_poc/run_matrix_r28.py`; per-case JSON and summaries in
`r26_poc/evidence/r28/`.

| Batch | Configurations | Result |
| --- | --- | --- |
| p3-small | windows 4 KiB/16 KiB; 1 MiB/32 MiB; echo/upload; queues 16/64; chunk 1 KiB; fast and slow (slow at 1 MiB) | **24/24 PASS** |
| p3-windows | windows 8 KiB/32 KiB/256 KiB; 1 MiB/32 MiB; echo/upload; queue 32; fast | **12/12 PASS** |
| p3-bounded | `credit_bounded` (compliant sender, non-pausing bounded receiver) windows 4/16/64 KiB; 1 MiB/32 MiB; echo/upload; queue 16 | **12/12 PASS** |
| lifecycle | `eof_upstream`, `discard`, `download` 1 MiB/32 MiB, window 16 KiB, queue 16 | **6/6 PASS** |
| non-compliant fail-closed | `nofire_bounded` 32 MiB slow discard, window 64 KiB, queue 16 | PASS/fail-closed: `credit_violation`, RSS ~23.4 MB, queue ~4 |
| state machine | `credit_state.py` self-test | PASS |
| regressions | `test_regressions_r28.py` | 6/6 PASS |

Exact byte counts and SHA-256: every PASS case has `result.ok` with matching
sent/recv hashes (upload verified via the server DONE total/hash; echo/download
via client hashes). Bounded memory: server RSS ~23.3–23.8 MB and queue
occupancy 0–1 for 1 MiB and 32 MiB alike (independent of total size); the
non-compliant fail-closed case was ~23.4 MB / queue 4 at 32 MiB. Slow consumers
(5 ms/read) pass at 1 MiB/16 KiB and 256 KiB/q32.

Key fixes this round (see P1/P2): event-based outbound waiter with CREDIT
priority and no lost items; echo queue byte-bounded to the send window; non-drop
byte-capped inbound buffer; EOF only after draining; restored `read()`'s
return of DATA; harness echo half-close and per-behavior runner acceptance.
Previously failing configurations now pass: echo/upload 256 KiB/q32/chunk 1
KiB (previously ~711K/982K truncation or 0-byte echo), upload 16 KiB/q16
(previously hung), and `credit_bounded` 4–64 KiB/1–32 MiB (previously BLOCKED).

Runner artifacts corrected (not stream failures): upload reports the DONE
response length in `received`, download reports `sent=0` (only a GO frame);
the runner now uses per-behavior acceptance.

## 2. P4 — Full duplex and stream lifecycle: PARTIAL

PASS (lifecycle batch): EOF-dependent upstream (server responds only after the
client FIN), discard, download (reverse GO), and echo; 1 MiB/32 MiB at 16
KiB/q16.

NOT RUN / NOT YET TESTED in this pass: independent concurrent bidirectional
sources/sinks on one connection (multiple streams), simultaneous directional
credit exhaustion and recovery, RESET/abrupt failure/cancellation, persistent
cancellation and task ownership, absolute shutdown deadlines, FD/queue/task
reconciliation after abrupt close, and reverse traffic after a local FIN in a
fully independent full-duplex setup. Code paths exist (RESET/close/abort and
connection cleanup) but deterministic tests are the next gate; they are not
claimed. Reintroducing echo is green, and it does not show circular
backpressure in the tested configurations.

## 3. P5 — Actual Engine.IO experimental path: NOT IMPLEMENTED / NOT RUN

The isolated real engineioxide/inner-TLS four-transport (WS/WSS/HTTP(S)
polling) credit path is not implemented in this pass. The custom-TCP PoC is
supporting evidence for the credit state machine and buffer/backpressure
fixes, not proof of the actual Engine.IO path. No Engine.IO fork/replace; no
production wire/enablement.

## 4. P6 — Security/resource bounds: PARTIAL

PASS: non-compliant fire-and-forget sender + bounded non-pausing receiver
fails closed at the window with bounded RSS/queue independent of total size.
NOT RUN: unauthorized credit expansion, duplicate/invalid/stale credits as
transport-level tests, integer overflow/replay, oversized DATA/excessive
fragmentation/frame-count exhaustion, invalid SETTINGS/version, RESET/
cancellation/abrupt failure, multi-session fairness, recovery after disconnect,
and real-engineioxide security negatives (P3 not implemented). Existing TLS
1.3/RPK, ACLs, Crypto Binding, and privileges are unchanged.

## 5. P7/P8 and explicit status

P7 (small buffers/low-latency matrix) and P8 (independent regression/review)
are larger downstream gates; the representative small matrices above are the
R28 P3/P4 start, not the full R27 P4/P5/P6 matrices. Low-latency/interactive
coexistence and simulated RTT are NOT RUN (no harness yet; see R27 P5).

- PASS: minimal credit stream (echo/upload/discard/download/EOF-upstream) at
  the required small windows/sizes with exact hashes and bounded memory;
  non-pausing bounded receiver; non-compliant fail-closed; state machine;
  deterministic regressions; lifecycle unidirectional/EOF-upstream/download.
- PARTIAL: P4 independent full-duplex/reset/abrupt/cancellation/deadlines
  (not tested); P6 full negatives (only fail-closed PASS).
- NOT RUN / NOT IMPLEMENTED: P5 real Engine.IO/inner-TLS four-transport;
  P7 full low-latency/coexistence matrix; P4 multi-stream/reset/abrupt/
  cancellation/deadline tests; any production wire/master/tag/Release/
  production/soak/host-network change.