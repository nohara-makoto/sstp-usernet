# R26 P4 isolated credit-based stream control PoC (experimental)

Isolated, loopback-only experimental harness for the R26 credit-based stream
control design. It is **not** the production WSTP/Engine.IO wire, not linked
into any product binary, and not enabled by any product CLI. No upstream
fork/mod, no new own-code `unsafe`, no auth/ACL/Crypto Binding change.

## Contents

- `r26_poc/protocol.py` — experimental SETTINGS/DATA/CREDIT/FIN/RESET framing
  and negotiation helpers.
- `r26_poc/connection.py` — credit-aware vs fire-and-forget (`nofire`)
  connection, directional cumulative credits, bounded queue/lookahead, FIN,
  RESET/abort, `/proc` metrics (RSS/PSS, queue/hold/sent/credit peaks).
- `r26_poc/app.py` — TCP loopback server/client with echo, upload (server
  hash/DONE), download (deterministic stream), and discard behaviors;
  credit and nofire modes.
- `run_case.py` — development harness: starts server/client on loopback,
  captures the client JSON result and metrics, and terminates processes.

The TCP path uses the Python standard library only. `websockets`/`aiohttp`
are not required for the TCP runs (they were considered for future WS/polling
adapters).

## Run (from this directory)

```bash
python3 run_case.py --mode credit --window 262144 --queue 256 \
  --behavior echo --size 262144 --chunk 16384 --eof-after --tag demo
```

Modes: `credit` (credits gate sends; reads pause when the bounded queue is
full) and `nofire` (fire-and-forget sender/continuous reader into an
unbounded buffer, modeling the pinned engineioxide receive path without a
pause handle). Behaviors: `echo`, `upload`, `download`, `discard`.
`--slow-read-ms` slows the server application (slow-consumer test).

## Current results (see docs/R26_P4_ISOLATED_POC_RESULTS_20261219.md)

- PASS: 256 KiB credit echo/upload/download with hash integrity; nofire
  32 MiB discard completes and demonstrates the memory gap (server peak RSS
  ~57.7 MB / queue occupancy ~1,702 buffers vs ~23 MB baseline) because the
  non-credit-aware read path is not paused.
- BLOCKED/NOT RUN in this pass: 1 MiB+/32 MiB echo final FIN/result/hash
  assertion within the harness timeout despite credits/bytes reaching the
  full size; >window upload client path not processing server credits
  (server logs credits, client logs none) while the concurrent echo path
  does; WS/WSS/HTTP Polling/HTTPS Polling adapters; cancellation/RESET/
  invalid-credit/oversized-frame scenarios; 128 MiB/1 GiB. The full P4
  matrix is not claimed green.

The PoC writes diagnostic progress/credit logs; they contain no secrets
(loopback/test data). Do not use this partial PoC as evidence for production
credit integration. Production requires a pause-capable Engine.IO read
boundary (custom unmodified server or future upstream API) or an approved
in-band flow-control wire design.
