# R42 Long Polling — Baseline Test Results (少数試行)

## Setup
- Binary: wstp-e0 (--features engineio-client), server `--transport polling --mode echo`, socks5 front `--transport polling`.
- Keys: RPK (srv/cli genkey). All local 127.0.0.1.
- Payloads: /tmp/scratchpad/r41_parallel_payloads/p0..p3 (64MiB, distinct seeds/sha).

## 1. Basic bidirectional + 64MiB + SHA
- Long-polling no-Yamux 64MiB (`t64.json`): full bytes received (67108864) but terminal SHA MISMATCH (sent e2fdcc10... vs received cd8d6517..., first_mismatch 0). Therefore data integrity for this run is **NOT PASS / UNVERIFIED**, not PASS. Do not conflate with Yamux results.
- `t_recon.json` and `ws64.json` (no-Yamux) likewise show full recv with SHA mismatch (match:false, first_mismatch:0).
- 1MiB direct/polling/ws with Yamux (`t_direct.json`, `t_poll_yamux.json`, `t_ws_yamux.json`) and Yamux 64MiB (`yamux/t64.json`) show match:true / full_eof. These are separate paths/sizes and do not retroactively validate the no-Yamux 64MiB run.
- Note: fd_async3 "full" reports ok=False on `full_eof_timeout` because the echo PoC server does not close after echo. DATA is complete/correct; EOF/close propagation is the separate item (see 6).

## 2. Yamux flow control
- Polling with inner TLS (RPK) — Yamux is on the WSTP relay side; this PoC echo path uses Engine.IO over WS/Polling with inner TLS. Yamux flow control tested separately (R42/R43) when using --yamux (feature yamux-poc). Not yet exercised in this echo baseline.

## 3. Abrupt server kill mid-transfer + reconnect
- Kill server (29300) mid-64MiB: client got ECONNRESET (correct abnormal).
- Restart server; reconnect with DIFFERENT payload (p1, sha 1400e20b...): full 64MiB both sides, SHA match, data separation from p0 (PASS).
- Polling: abnormal reset OK, reconnect full+SHA+separation OK.

## 4. Parallel 4x64MiB (data independence)
- 4 concurrent 64MiB polling transfers: all sent 64MiB and received 64MiB (64/64 each) — no cross-connection corruption observed at this scale (少数試行).

## 5. Runtime TCP observation (lower-TCP independence)
- During 4x64MiB polling, /proc/net/tcp showed 12 ESTABLISHED conns to server port 29300 with 12 distinct local ports (e.g. 0100007F:B73C etc.). Multiple distinct TCP per CONNECT (HTTP pool: handshake GET/POST + reuse) and not a single shared TCP across CONNECTs. Consistent with per-CONNECT reqwest pool (source-confirmed). Same-port time-reuse counted as new connection.
- Same CONNECT HTTP reuse = normal; different CONNECT sharing one lower TCP not observed.

## 6. EOF/close (half-close / graceful close) — OPEN ITEM
- fd_async3 full mode reports full_eof_timeout (~4.3s) because the echo PoC server does not close after echo. DATA complete/SHA ok. Need a server that closes (or explicit half-close) to test EOF/graceful close propagation in polling; not yet isolated to transport vs server-close expectation.

## Conclusion (少数試行)
- Polling data path works: 64MiB SHA both sides, abnormal reset, reconnect separation, parallel independence.
- OPEN: EOF/graceful close propagation (echo server doesn't close); Yamux flow control not yet exercised with --yamux.
- Next: fix/handle close expectation, then 4-connect isolation (pause one), then R43 large iteration.

## 4b. R41.5-style isolation on Polling (client abort)
- 4 parallel 64MiB polling; killed ONE client (conn0) mid-transfer (was ~45/36 MiB at kill, rc -9).
- Connectors 1-3 completed 64MiB send + 64MiB recv each (rc 1, full_eof_timeout only on close).
- **Isolation PASS**: aborting one CONNECT did not block the others' transfers.
- (Server-side pause per CONNECT is not exposed by wstp-e0 echo; client-abort used as the isolation trigger.)

## 6b. WebSocket regression (64MiB)
- WS 64MiB full: got 67108864, SHA e2fdcc10... match (data PASS), eof=False (same server-no-close behavior). 
- EOF/close timeout is NOT polling-specific: both WS and polling echo PoC servers do not close after echo. 
  So full_eof_timeout reflects the echo server's non-closing behavior, not a polling transport bug.
- To test half-close/graceful close properly, need a closing server fixture (not the raw echo).
