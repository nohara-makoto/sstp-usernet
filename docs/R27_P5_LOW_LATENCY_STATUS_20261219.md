# R27 P5 — Low-latency / real-time evaluation: status (2026-12-19)

Status: **NOT RUN / BLOCKED in this pass.** No production wire/data-path
change; no Engine.IO replacement; no new unsafe/auth/ACL weakening. R26 HEAD
`cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved. The custom-TCP
PoC does not yet implement the interactive/bulk coexistence or simulated-RTT
harness required here; the real Engine.IO/inner-TLS path (P3) is not
implemented either.

## 1. Required scope (not yet executed)

- Persistent interactive traffic concurrently with bulk transfers.
- Interactive payloads 1, 16, 64, 256, 1024 bytes; intervals 5, 10, 16.7,
  33.3, 100 ms.
- Simulated RTTs 1, 10, 20, 50, 100 ms using isolated application-level test
  harnesses (no host route/DNS/firewall/network changes).
- Measure RTT p50/p95/p99/max, jitter, queue residence time, actual queue
  occupancy in bytes and elements, outstanding credits and credit-starvation
  duration, credit-update latency, throughput/CPU, RSS/PSS, task count, FD
  count; UDP datagram age/loss separately where applicable.
- Distinguish credit-window capacity, actual buffered data, in-flight data,
  and underlying transport latency/HOL blocking; evaluate prompt credit
  updates vs batching overhead.
- No custom congestion-control algorithms.

## 2. Why not run in this pass

The PoC is single-stream-per-connection (no native multi-stream interactive
concurrency), the real engineioxide/inner-TLS path is not implemented (P3),
and the PoC has unresolved backpressure/FIN blockers (P2). Running a
low-latency matrix now would produce unrepresentative/BLOCKED results. The
correct sequence is: fix the PoC real-path/single-stream correctness, add a
multi-stream or concurrent-connection interactive+bulk harness and an
app-level delay/RTT harness, then run the matrix on fixed binaries.

## 3. Explicit status

NOT RUN / BLOCKED. No latency/throughput/CPU/memory claims for interactive
or bulk-coexistence traffic. No host network modification. Any future results
must separate credit-window capacity, buffered bytes, in-flight bytes, and
transport latency/HOL, and report UDP age/loss separately from reliable TCP.