# R26 P5 — Window/performance evaluation (2026-12-19)

Status: small-scale window sweep **PASS**; large-scale/BDP/latency/control
overhead evaluation **BLOCKED / NOT RUN** in this pass due to the PoC large
finalization/final-FIN and >window upload client-path issues (see P4). No
production performance claim. No host network configuration changes; the
PoC uses loopback and an application-level delay harness only (the delay
harness itself was not completed at scale).

## 1. Byte-window sweep (distinguished from queue element count)

Configuration: PoC credit mode, TCP loopback, echo, 256 KiB payload,
chunk 16 KiB, queue elements fixed at 256, eof-after, client/server fixed
R25-adjacent PoC binaries. The byte window was varied independently of the
queue element count (256 elements).

| Byte window | Result | Sent/recv | Elapsed | Server peak RSS | Peak queue+hold |
|---|---|---|---|---|---|
| 64 KiB | **PASS** | 262,144 / 262,144 | 0.103 s | 23,424 KB | 0 |
| 256 KiB | **PASS** | 262,144 / 262,144 | 0.101 s | 23,396 KB | 0 |
| 512 KiB | **PASS** | 262,144 / 262,144 | 0.100 s | 23,380 KB | 0 |
| 1 MiB | **PASS** | 262,144 / 262,144 | 0.105 s | 23,452 KB | 0 |
| 4 MiB | **PASS** | 262,144 / 262,144 | 0.102 s | 23,468 KB | 0 |

Observations:
- At 256 KiB payload, all byte windows pass; the 64 KiB window still
  exercises credit exhaustion/replenishment (payload > window) and completes
  with integrity. At this small size, window choice does not materially change
  elapsed/throughput or memory; this is not a BDP/latency conclusion.
- The queue element count (256) was held constant while the byte window
  varied, so the sweep distinguishes byte-window size from queue element
  count as required.
- Throughput at this size is ~2.5 MiB/s wall (256 KiB / ~0.1 s), dominated by
  harness/process startup and small-message overhead, not a steady-state
  bandwidth measurement.

## 2. Not run / BLOCKED (P5 full scope)

- 32 MiB, 128 MiB, 1 GiB window sweeps: **BLOCKED/NOT RUN**. The PoC large
  echo runs progressed credits/bytes to the full size (32 MiB log shows
  credits to 33,456,128 in both directions) but the harness final
  FIN/result/hash assertion did not complete within the timeout; the >window
  upload client path did not process server credits in that pass. These are
  PoC harness/app-path issues, not product performance claims.
- Bandwidth-delay product (BDP), credit-update batching, control-message
  overhead, and interactive latency under load: **NOT RUN**. A proper
  app-level delay/BDP harness (no host network changes) and control-message
  accounting were not completed. The PoC logs credit cumulative values but
  does not yet report batching/control-byte overhead or latency percentiles.
- Queue element count sweep (separate from byte window): **NOT RUN** at scale;
  the P5 scope distinguishes the two, and the small sweep held queue=256.
- Throughput/latency under the four Engine.IO transports: **NOT RUN** (TCP
  only in the PoC).

## 3. Interpretation

The small sweep shows the credit layer works across byte windows 64 KiB–4 MiB
with fixed queue elements and exact integrity, and that a larger byte window
is not required for correctness at 256 KiB. It does **not** establish that a
larger queue/window fixes the P1 receive-path limitation (R25 evidence:
postponement only) and does not replace the required large-scale/BDP/latency
evaluation. Any production window choice requires the full P5 run on a
pause-capable transport with fixed binaries and explicit metrics.

## 4. Reproduction (development-only)

From `/tmp/opencode` with the PoC on `PYTHONPATH=/home/makoto/sstp-client/r26_poc`:

```bash
python3 run_case.py --mode credit --window 65536 --queue 256 --behavior echo \
  --size 262144 --chunk 16384 --eof-after --tag win65536
# repeat with --window 262144 / 524288 / 1048576 / 4194304
```