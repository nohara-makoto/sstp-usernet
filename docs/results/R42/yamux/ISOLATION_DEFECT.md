# R42 Yamux isolation defect (KILL of one CONNECT stalls another)

## Repro
- Chain: fd_async3 -> socks5 front (polling --yamux OR ws --yamux) -> wstp-e0 serve --mode relay-yamux (polling/ws) -> closing_echo (29200)
- 4 parallel 64MiB, kill conn0 at 2s, wait 90-200s.
- iso7 (polling+yamux): conn0 killed (27/21), conn1 64/64 eof, conn2 64/64 eof, **conn3 timeout (30/26, never completed in 200s+)**.
- iso9 (polling+yamux): conn0 killed, conn2 64/64 eof, conn3 64/64 eof, **conn1 timeout (stalled)**.
- iso10 (ws+yamux): conn1 64/64 eof, conn2/3 partial/reset (failed).
- Pattern: killing one connection causes **at least one other connection to stall/reset non-deterministically**. Not a permanent block of all (iso7/iso9: others completed; iso10: two failed). Which victim varies.

## Assessment
- **FAIL / BLOCKED**: Yamux relay does not reliably isolate a killed CONNECT. A second connection stalls/errors. This is a real defect in the yamux relay teardown path (front yamux client or server relay-yamux), not harness artifact (fresh 1MiB works after; the stalled in-flight stream never recovers).
- Root cause layer not yet pinpointed (front yamux stream teardown vs server relay-yamux vs yamux connection state). Needs R43/root-cause.

## Note
- No-yamux front + relay-yamux server gave ECONNRESET/0-byte (combo seems incompatible/needs front --yamux). The clean comparison is front --yamux vs no-yamux on echo/relay-yamux.
- EOF/close: closing_echo propagates EOF (full_eof event, ok=True) through polling+yamux and ws+yamux (data OK; close works).

## See also
- Static terminal-data check: docs/results/R42/YAMUX_ISOLATION_STATIC_CHECK.md
