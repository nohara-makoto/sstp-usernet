# R42 Long Polling + Yamux (yamux-poc + --yamux) Baseline

## Setup
- Binary: wstp-e0 built `--features yamux-poc` (sha below). 
- Chain: fd_async3 -> socks5 front `--transport polling --yamux` (29402) -> wstp-e0 serve `--mode relay-yamux --transport polling` (29302) -> echo_target (29200).
- Note: the relay-yamux + socks5 --yamux path is the Yamux relay; it works with polling (verified). 
  (p1_regressions_payload.sh uses ws for yamux; polling+yamux also verified here.)
- Binary SHA256: b0ff33d121be99afde7efaf9cc0adc295a62044eb07e1ba8eb73e22c87b6604c (yamux-poc build)

## Results (少数試行)
- 64MiB full polling+yamux: SENT 64MiB, RECV 64MiB, SHA match, ok=True (eof False = echo_target doesn't close; data OK).
- 4 parallel 64MiB polling+yamux: all 64/64 (independence at this scale).
- Runtime TCP during 4x64MiB: 12 ESTABLISHED to 29302 (per-CONNECT HTTP/yamux pools, distinct local ports), 4 to 29200 (one per CONNECT to target). Distinct local ports -> not a single shared TCP.
- Isolation (kill conn0 mid-transfer, 64MiB): run A -> conn0 27/21 MiB (killed), conn2 64/64, conn1/3 timed out (stall). run B -> conn0 8/4, conn2 64/64, conn1/3 completed. **Non-deterministic: killing one connection occasionally stalls others in the yamux relay** - needs investigation (yamux relay head-of-line / stream teardown), not yet a clean PASS.

## OPEN
- Isolation in yamux relay: non-deterministic stall when one CONNECT is killed (possible yamux head-of-line / shared-relay issue). Must be characterized/fixed before Yamux isolation PASS.
- EOF/close: echo_target doesn't close (data OK; close behavior separate).
- Yamux flow control / heartbeat / half-close not yet isolated with yamux relay (data path works).

## Isolation re-test (150s timeout, 64MiB, polling+yamux)
- Run: conn0 killed at 2s (reached 28/22 MiB), conn1/2/3 eventually all completed 64/64 within 150s.
- Earlier 90s run: conn1/3 appeared "timeout" at 90s but complete later. So **isolation functionally holds, but killing one CONNECT introduces a teardown/latency delay on others (yamux relay head-of-line/backpressure during stream teardown)**. Not a permanent block; needs latency characterization.
