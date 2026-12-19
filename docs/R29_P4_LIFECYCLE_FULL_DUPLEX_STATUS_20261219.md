# R29 P4 — Lifecycle and independent full-duplex: status (2026-12-19)

Status: **P4 GREEN for the isolated custom-TCP credit PoC** (11/11 matrix and
10/10 regression checks), including independent full-duplex, RESET/abrupt
recovery, and persistent multi-cycle cancellation/recovery. No production
wire/data-path change, no Engine.IO replacement/fork, no new own-code `unsafe`,
no auth/ACL/Crypto Binding/privilege weakening. R28 HEAD `9e59dc2`, R27
`a1410e5`, R26 `cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved.
This is the custom-TCP PoC, not the real Engine.IO path (P5).

## 1. What was added

- `app.py` server `fullduplex`: independent sender (M) and receiver (N) tasks;
  the M bulk flows immediately and independently, with only a small `NDONE`
  tail after the peer's upload FIN. This tests simultaneous directional
  exhaustion/recovery without echo coupling.
- `app.py` client `fullduplex`: independent sender/receiver; verifies the M
  hash, the N hash sent, and the server's `NDONE <N> <hash>` tail.
- `Connection.reset()` (sends a versioned RESET frame, then aborts) and
  `TCPLink.abort_linger()` (SO_LINGER 0 → RST) for deterministic failure
  injection.
- Client `reset_recover` / `abrupt_recover`: first connection partial upload +
  RESET or RST (with a reverse-direction drain so the upload is not
  credit-starved by echoes), then a second full echo on the same server,
  verifying the first connection was aborted server-side and the second
  succeeds (cleanup/recovery/reuse).
- Client `multi_recover` (`--cycles N --recover-mode reset|abrupt`): N cycles
  of partial + RESET/RST + recovery echo, then a final full-size echo; the
  server must abort every first connection and keep serving/cleaning up.
- `run_case.py --cycles/--recover-mode` forwarded to the client only; matrix
  runner checks the full server log for the first abort line(s) and the
  multi-cycle abort count (the tail alone can scroll the first abort out).

## 2. Results

P4 matrix (`run_matrix_r28.py p4`, evidence in `r26_poc/evidence/r28/summary_p4.json`):

| Cases | Result |
| --- | --- |
| fullduplex 1 MiB/32 MiB, w16K/q16, fast and slow (1 MiB) | PASS |
| fullduplex 1 MiB/32 MiB, w256K/q32 | PASS |
| reset_recover 1 MiB/32 MiB (first RESET abort + second full echo) | PASS |
| abrupt_recover 1 MiB/32 MiB (first RST abort + second full echo) | PASS |
| multi_recover 3 cycles reset and 3 cycles abrupt (persistent cancellation/recovery, final full echo) | PASS |

**11/11 PASS.** Deterministic `test_regressions_r28.py` now includes P4 and
reports **10/10 PASS**: fullduplex, reset_recover (with `abort reason=reset`
in the full server log), abrupt_recover (with `abort reason=transport_eof`),
and multi_recover 3 cycles (≥3 reset aborts, final full echo, hashes exact).

Key fixes from this stage: the recovery first connection needed a reverse
drain (otherwise echo data starved its upload and it blocked before
RESET/RST); `run_case` now forwards cycle/recovery args to the client only;
the runner checks the full server log (not just the 2 KB tail) for the first
abort and the multi-cycle count. RSS stayed ~23.4–23.8 MB and queue ~0–1
across 1 MiB/32 MiB, independent of total size.

## 3. Covered vs not covered

Covered (PoC): independent directional credits and simultaneous
exhaustion/recovery on one full-duplex stream; DATA ordering and FIN after
preceding DATA; reverse traffic after local FIN; EOF-dependent upstream;
RESET and abrupt failure; persistent multi-cycle cancellation/recovery; task
cleanup and a second connection on the same server (resource reuse); bounded
memory independent of size.

Not yet covered / follow-up: multiple independent streams multiplexed over a
single connection with per-stream credit isolation (the PoC is single-stream
per connection; directional independence is tested within one stream, and
multi-connection fairness/reuse is tested via recovery); explicit PoC
absolute shutdown deadlines (the harness uses per-case timeouts; the product
has absolute deadlines); task/FD/queue high-water metrics for recovery; and
any real Engine.IO/inner-TLS credit behavior (P5). The R28 list's
"persistent cancellation and task ownership" is addressed at the PoC
connection/app level (multi-cycle recovery, second connection, abort evidence);
strict per-stream multiplexing and product deadline/task-metric instrumentation
remain future work.

## 4. Gate for P5

P4 is GREEN for the PoC credit state machine and lifecycle. P5 (isolated real
Engine.IO + inner TLS/RPK credit path and four-transport validation) proceeds
as a separate, default-off experimental implementation; the custom-TCP P4
result is supporting evidence, not proof of the Engine.IO path.