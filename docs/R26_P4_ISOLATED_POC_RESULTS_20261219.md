# R26 P4 — Isolated credit-based stream control PoC results (2026-12-19)

Status: **partial / experimental harness**. The PoC is isolated, loopback-only,
and does not modify the production WSTP/Engine.IO wire or binaries. It models
the P2 credit protocol and the P1 integration gap; it is not production
Engine.IO integration and is not a throughput replacement. Full P4 coverage is
**not claimed green**; see BLOCKED.

Location: `/home/makoto/sstp-client/r26_poc/` (Python 3 stdlib + the
development-only `websockets`/`aiohttp` are not required for the TCP path;
the TCP path uses only the standard library). Run with
`python3 -m r26_poc.app server/client ...` from `r26_poc/`, or the harness
`/tmp/opencode/run_case.py` used for these runs (development-only).

## 1. What the PoC implements

- Length-prefixed experimental protocol: SETTINGS, DATA, CREDIT (cumulative,
  direction), FIN (directional), RESET; frame lengths validated before
  allocation; SETTINGS negotiation with version/caps/window/max-frame/queue
  validation; fail-closed on invalid/unsupported settings.
- Credit-aware mode: per-direction byte credits granted only when the
  application releases buffered receive capacity; sender blocks at the credit
  window; bounded receive queue + bounded lookahead; directional FIN;
  RESET/abort cleanup; metrics (peak queue/hold/sent/released/credit, RSS/PSS
  via `/proc`).
- Non-credit-aware (`nofire`) mode: fire-and-forget sender and continuous
  reader into an unbounded receive buffer, modeling the pinned engineioxide
  receive path where the application credit layer cannot pause transport
  reads. This mode is used to prove the P2 integration gap, not as a
  production mode.
- TCP loopback transport only in this run. WebSocket/WSS/HTTP Polling/
  HTTPS Polling adapters, cancellation/RESET/invalid-credit/oversized-frame
  scenarios, and 128 MiB/1 GiB runs were **not implemented/completed** in
  this pass (see BLOCKED).

## 2. Results (loopback, credit window 256 KiB, queue 256, chunk 16 KiB
unless stated; dummy/test credentials only)

| Test | Mode | Size | Result | Evidence |
|---|---|---|---|---|
| Echo integrity | credit | 256 KiB | **PASS** | client sent/received 262,144, hash match, 0.101 s |
| Upload + server hash | credit | 256 KiB | **PASS** | client sent 262,144; server `DONE 262144 <sha>` matched client hash |
| Download + hash | credit | 256 KiB | **PASS** | client received 262,144, hash matched deterministic stream |
| Non-credit-aware memory gap | nofire | 32 MiB discard, slow reader | **PASS (gap demonstrated)** | client sent 33,554,432; server peak RSS 57,708 KB / PSS 46,639 KB vs ~23 MB baseline; peak receive queue+hold 1,702 buffers (~27 MiB at 16 KiB) while the app read slowly. This shows logical credits do not bound transport/queue memory when reads are not paused. |
| Echo credit exhaustion/replenishment | credit | 1 MiB / 32 MiB | **BLOCKED (final harness completion)** | client/server logs show credits advancing to the full size (e.g., 33,456,128 = 32 MiB in both directions) but the client did not print/complete the final result within the harness timeout; the data path credits/bytes reached the full size, yet the final FIN/result/hash assertion did not complete. Treated BLOCKED, not PASS. |
| Upload above window (300,000 > 262,144) | credit | 300,000 | **BLOCKED (harness/client credit path)** | server logged `send credit cum=16,384..262,144 dir=0` and read 262,144; the upload client did not log/process the server credits in that path and blocked at the window. The concurrent echo path did process credits to full size, so this is a PoC app/harness path issue, not evidence that credits are semantically impossible. |
| 128 MiB / 1 GiB | credit/nofire | — | **NOT RUN** | time/harness scope in this pass; not claimed. |
| WS/WSS/HTTP Polling/HTTPS Polling | — | — | **NOT IMPLEMENTED** | TCP transport only in this pass; the P4 four-transport requirement is not met by this PoC run. |
| Cancellation/RESET/invalid credit/oversized frame recovery | — | — | **NOT RUN** | not implemented in this pass; no claim. |
| Window sweep (P5) | credit | 256 KiB | run separately | see P5 note/results; 1 MiB+ echo final-completion issue applies. |

## 3. What is proven / not proven

Proven (isolated model):
- The credit protocol can enforce a byte window and exact integrity at
  small/medium scale (256 KiB echo/upload/download), with credits granted on
  release and cumulative accounting.
- The non-credit-aware transport mode grows unbounded receive memory with
  transfer size (32 MiB: RSS ~57.7 MB, queue occupancy ~1,702 buffers), while
  the credit-aware path bounds its queue at the configured window/queue in the
  passing cases. This is the P2/P1 integration-gap evidence: logical byte
  credits alone do not bound the actual Engine.IO/transport receive memory
  unless the transport can pause/read-admission control.

Not proven / BLOCKED:
- Full P4 matrix (32/128 MiB/1 GiB, four transports, cancellation/RESET/
  invalid credits/oversized frames, fairness, all scenarios) is not green.
- The 1 MiB+/32 MiB echo runs completed the byte/credit progression but did
  not complete the harness's final FIN/result assertion within the timeout;
  this is a PoC harness/finalization issue and is not claimed as a product
  result.
- The >window upload client path did not process server credits in this pass;
  the concurrent echo path did, so the cause is being treated as a PoC app
  path/harness defect, not a product claim.
- No production wire/behavior change; no upstream fork/mod; no new own-code
  `unsafe`; no auth/ACL/Crypto Binding change.

## 4. Reproduction (development-only)

From `/home/makoto/sstp-client/r26_poc`:

```bash
# credit echo 256 KiB (should PASS)
python3 -m r26_poc.app server --port 19000 --mode credit --window 262144 \
  --queue 256 --behavior echo --metrics /tmp/srv.json &
python3 -m r26_poc.app client --port 19000 --mode credit --window 262144 \
  --queue 256 --behavior echo --size 262144 --chunk 16384 --eof-after \
  --metrics /tmp/cli.json
```

The development harness `/tmp/opencode/run_case.py` starts the server/client,
captures the client JSON result and `/proc` metrics, and terminates the
processes. The PoC writes diagnostic progress/credit logs; these are not
product logs and contain no secrets (loopback/test data).

## 5. Recommendation before any production integration

Fix the PoC harness finalization/final-FIN and the >window upload client
path, implement the four transport adapters and the negative scenarios, then
rerun the full P4 matrix. Do not use this partial PoC as evidence for
production credit integration. Production still requires the P1 pause-capable
read boundary (custom Engine.IO server or future upstream API) or an approved
in-band flow-control wire design; the current pinned engineioxide cannot
pause.