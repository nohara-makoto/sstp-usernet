# R27 P4 — Small-buffer correctness: status (2026-12-19)

Status: partial. Small-buffer operation is a primary requirement; this pass
does **not** claim a green full matrix. No production wire/data-path change;
no Engine.IO replacement; no new unsafe/auth/ACL weakening. R26 HEAD
`cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved.

## 1. Configurations required by P4

Byte windows: 4, 8, 16, 32, 64, 128, 256 KiB (512 KiB/1 MiB/4 MiB high-BDP
comparison only). Max DATA frames: 1, 2, 4, 8, 16 KiB. Queue element
capacities: 8, 16, 32, 64 (where safe), with logical byte windows kept
distinct from queue element counts. Staged sizes: 1 MiB, 10 MiB, 32 MiB,
128 MiB, 1 GiB; representative small configurations first; avoid an
unnecessarily large Cartesian product.

## 2. Evidence in this pass

- Non-compliant sender + bounded non-pausing receiver (`nofire_bounded`,
  32 MiB discard, slow reader, window 64 KiB, queue 16, frame/chunk 16 KiB):
  **PASS/fail-closed** — server aborted `credit_violation` at the window,
  peak RSS ~23.4 MB / PSS ~12.4 MB, queue occupancy ~4–5 buffers; bounded,
  independent of the 32 MiB total. This shows small-buffer/bounded behavior
  for a violation case.
- Compliant sender + pausing receiver (`credit`, interleaved echo): earlier
  R26/R27 runs passed 1 MiB/256 KiB-class with integrity (e.g., 1 MiB
  window 256 KiB/queue 256/chunk 16 KiB; 32 MiB credits progressed to the
  full size) but the large final FIN/result/hash harness completion was
  BLOCKED in R26, and the decoupled echo introduced small-queue
  backpressure deadlocks in this pass (credit 1 MiB window 16 KiB/queue 8
  stalled after ~32 KiB of server credits). The small-buffer **full matrix
  (4–256 KiB windows × 1–16 KiB frames × 8–64 queue elements)** and the
  10/128 MiB/1 GiB staged runs were **NOT RUN / BLOCKED** in this pass.
- Compliant sender + non-pausing receiver (`credit_bounded`): 1 MiB/32 MiB
  echo stalls (server credits to ~114–245 KiB, then EOF/timeout); BLOCKED.
  This is the key P1/P2 non-pausing compliant case and is not green.

## 3. Requirements status

- No dependence on large buffers for correctness: not established for the
  non-pausing compliant path; the pausing path has small-buffer passes but
  not the full matrix.
- Sustained transfers many times larger than the window: 32 MiB credit
  credits progressed but final result/harness BLOCKED; 128 MiB/1 GiB NOT RUN.
- Exact byte/hash integrity: small pausing-path passes observed; large final
  hash/result BLOCKED; non-pausing compliant BLOCKED.
- No silent loss / no normal queue-overflow disconnects: the bounded
  violation path fail-closes on true violations; normal exhaustion must wait
  (the credit_bounded deadlock shows this is not yet correct in the PoC).
- Prompt credit recycling / bounded memory independent of total size:
  non-compliant fail-closed bounded (PASS); compliant non-pausing memory
  not established due to the stall; pausing path small passes.
- Staged 1 MiB/10 MiB/32 MiB/128 MiB/1 GiB: 1 MiB partial, 32 MiB credits
  but final result BLOCKED, 10/128 MiB/1 GiB NOT RUN.

## 4. Explicit status

PARTIAL/BLOCKED. The non-compliant bounded fail-closed case passes; the
compliant non-pausing path and the full small-buffer/staged matrix are BLOCKED
/ NOT RUN. No P4 green claim. Fix the credit_bounded echo/backpressure and
final-FIN/result completion, then run the representative small matrix first
(4/16/64/256 KiB windows × 4/16 KiB frames × 8/32/64 queue elements, 1 MiB,
then 10/32 MiB), and only expand to 128 MiB/1 GiB with fixed binaries and
metrics. Do not create a large Cartesian matrix prematurely.