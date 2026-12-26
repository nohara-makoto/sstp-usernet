# R42 Long Polling — Baseline Test Results (少数試行)

## Setup
- Binary: wstp-e0 (--features engineio-client), server `--transport polling --mode echo` (and `--mode relay` for closing_echo comparison), socks5 front `--transport polling`.
- Keys: RPK (srv/cli genkey). All local 127.0.0.1.
- Payloads: /home/makoto/wstp-work/payloads/payload-a.bin / payload-b.bin (manifest-verified prefix SHA). R42 64MiB runs use /tmp/scratchpad/r41_parallel_payloads/p0..p3 (64MiB, distinct seeds/sha).
- Evidence files: t64.json, t_recon.json, ws64.json (NDJSON), t64d.json (direct, incomplete), plus small-scale closing_echo runs (see §7). 64MiB no-Yamux comparison (direct vs polling relay vs WS relay, same payload): docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md.
- Old t64/t_recon re-classification: old baseline (cb68b2e) used serve echo + SOCKS front (different contract from the normal relay); t64→p0, t_recon→p1 verified; terminal data shows first-byte mismatch; classified INVALID/統合不 applicable for the normal relay path. See docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md (Old run re-classification).

## 1. Basic bidirectional + 64MiB + SHA (no-Yamux)

Terminal (`full_receiver_end`) values, all runs received the full 67108864 bytes but SHA mismatched at first byte (first_mismatch=0). These are **NOT PASS / UNVERIFIED** for data integrity. Do not conflate with Yamux results.

| run | file | sent SHA (terminal) | received SHA (terminal) | bytes | match | first_mismatch | EOF (peer_close) |
|---|---|---|---|---|---|---|---|
| t64 (polling, no-Yamux) | t64.json | b6054cd67b05cc51327529c95519e791b40ea48993ad231c2aac21d155ec73a4 | 984c664d16a83154a6a6dce8c2ec419fb0b2333859a22178a5dd4a66baefe323 | 67108864 | false | 0 | false (full_eof_timeout) |
| t_recon (polling, reconnect, p1) | t_recon.json | 1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf | b983573cd9e9ef21e9a7174e80b0e12aed0646cc87626e9afa75dc41a9bf3954 | 67108864 | false | 0 | false (full_eof_timeout) |
| ws64 (WebSocket, no-Yamux) | ws64.json | e2fdcc1029dc0c706bdf5e29f0a67c5a481cad771fcb1a663650d1b0af34353a | cd8d651731be5a62fca8d2a690d5b0b8a379b42d26452c2e33d72f3c53ceddb6 | 67108864 | false | 0 | false (full_eof_timeout) |

- `full_write_eof` reported ok=True on all three; `full_eof_timeout` (~2s/4s) occurred because the echo PoC server does not close after echo (DATA complete, EOF/close propagation is a separate open item, see §6).
- Abnormal notification: none of the three recorded a transport error; all completed the full 64MiB send/receive.
- Direct TCP baseline `t64d.json` did NOT complete (connect_ok absent, received=0); it is NOT a valid comparison and must not be cited as a passing direct reference.
- New direct 64MiB evidence (direct, size=67108864, same target contract): content verification PASS (bytes=67108864, SHA-256 match, first_mismatch=null) and EOF propagation observed; recorded in docs/results/R42/EVIDENCE_DIRECT_64M.md.
- Yamux paths (`t_direct`/`t_poll_yamux`/`t_ws_yamux` 1MiB and `yamux/t64.json` 64MiB) show match:true / full_eof; these are separate paths/sizes and do not retroactively validate the no-Yamux 64MiB runs. Note: the "direct 1MiB" entry is a plain direct TCP baseline, NOT via Yamux.

## 2. Yamux flow control
- Polling with inner TLS (RPK) — Yamux is on the WSTP relay side; this PoC echo path uses Engine.IO over WS/Polling with inner TLS. Yamux flow control tested separately (R42/R43) when using --yamux (feature yamux-poc). Not yet exercised in this echo baseline.

## 3. Abrupt server kill mid-transfer + reconnect
- Kill server (29300) mid-64MiB: client got ECONNRESET (correct abnormal).
- Restart server; reconnect with DIFFERENT payload (p1, sha 1400e20b...): claimed full 64MiB both sides, SHA match, data separation from p0 (PASS), but no terminal evidence is present in the committed logs for that separate reconnect run. `t_recon.json` itself terminates with a SHA mismatch. Treat the reconnect SHA PASS as UNVERIFIED unless a terminal NDJSON is committed and cited (see docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md for the evidence standard).
- Polling: abnormal reset OK; reconnect content SHA/separation remains UNVERIFIED.

## 4. Parallel 4x64MiB (data independence)
- 4 concurrent 64MiB polling transfers: all sent 64MiB and received 64MiB (64/64 each) — no cross-connection corruption observed at byte-count level at this scale (少数試行). Content SHA was not verified per-connection in this run (same mismatch caveat as §1 applies); byte counts and separation only.

## 5. Runtime TCP observation (lower-TCP independence)
- During 4x64MiB polling, /proc/net/tcp showed 12 ESTABLISHED conns to server port 29300 with 12 distinct local ports (e.g. 0100007F:B73C etc.). Multiple distinct TCP per CONNECT (HTTP pool: handshake GET/POST + reuse) and not a single shared TCP across CONNECTs. Consistent with per-CONNECT reqwest pool (source-confirmed). Same-port time-reuse counted as new connection.

## 6. EOF/close (half-close / graceful close) — OPEN ITEM
- fd_async3 full mode reports full_eof_timeout (~4.3s) because the echo PoC server does not close after echo. For no-Yamux 64MiB, data integrity is NOT PASS (SHA mismatch, see §1); small-scale 1MiB content SHA matches (§7 and docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md). EOF/close propagation remains an open item and is separate from content integrity.
- Small-scale closing_echo comparison (see §7) confirms: direct TCP propagates peer close (FULL_EOF received=True); polling and WS relays do NOT propagate close within 2s (FULL_EOF received=False, timeout) for a 1MiB payload, even though content SHA matches. This is a known open item, not a data-integrity failure.

## 7. Small-scale closing_echo comparison (1MiB, isolated local fixture)

Source: closing_echo.py (closes after client EOF). Harness: fd_async3.py full mode. Evidence: /tmp/scratchpad/smallclose_* and smallclosews_* (not committed; rerun reproducible).

| path | bytes sent | bytes recv | SHA (sent) | SHA (recv) | match | first_mismatch | FULL_EOF (peer_close) | elapsed |
|---|---|---|---|---|---|---|---|---|
| direct TCP (closing_echo) | 1048576 | 1048576 | 32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da | same | true | none | true | 0.01s |
| polling relay (no-Yamux) | 1048576 | 1048576 | 32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da | same | true | none | false (timeout, 2.20s) | 2.20s |
| WS relay (no-Yamux) | 1048576 | 1048576 | 32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da | same | true | none | false (timeout, 2.17s) | 2.17s |

Conclusion: for a small known payload, no-Yamux polling/WS relays preserve content (SHA match) but do not propagate the peer close within the observed window; direct TCP does. This distinguishes the open EOF item (transport/close propagation) from a content-corruption defect at small scale. It does not explain the 64MiB first_mismatch=0 mismatch, which remains unresolved and is not reproduced at 1MiB; further controlled investigation required before any minimal fix.

## 4b. R41.5-style isolation on Polling (client abort)
- 4 parallel 64MiB polling; killed ONE client (conn0) mid-transfer (was ~45/36 MiB at kill, rc -9).
- Connectors 1-3 completed 64MiB send + 64MiB recv each (rc 1, full_eof_timeout only on close).
- **Isolation PASS (byte-count level)**: aborting one CONNECT did not block the others' transfers. Content SHA not verified per-connection.

## 6b. WebSocket regression (64MiB)
- WS 64MiB full: got 67108864, SHA e2fdcc10... received cd8d6517... (match:false, first_mismatch:0) — NOT PASS/UNVERIFIED (same as §1).
- EOF/close timeout is NOT polling-specific: both WS and polling echo PoC servers do not close after echo.
  So full_eof_timeout reflects the echo server's non-closing behavior, not a polling transport bug.
- To test half-close/graceful close properly, need a closing server fixture (not the raw echo); §7 provides that at 1MiB only. Do not mix §7's small payload (`32305c...`) with §1's 64MiB payloads (`b605...`/`e2fd...`); the 64MiB EOF item remains unmeasured with a closing fixture.

## Conclusion (少数試行)
- no-Yamux polling/WS 64MiB: full bytes received but terminal SHA MISMATCH (match:false, first_mismatch:0) on t64/t_recon/ws64. Data integrity NOT PASS / UNVERIFIED. Cause of mismatch unresolved (not reproduced at 1MiB in §7).
- no-Yamux 1MiB closing_echo: content SHA matches; peer close not propagated (open item).
- Abnormal reset (server kill): ECONNRESET correct. Reconnect with a DIFFERENT payload (p1): full 64MiB was claimed on both sides, but terminal NDJSON is not committed and `t_recon.json` itself mismatches; treat SHA/separation as UNVERIFIED, not PASS. See docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md for the evidence standard.
- Parallel 4x64MiB: byte-count independence observed (content SHA not verified).
- EOF/graceful close propagation: open (transport does not propagate peer close; direct does).
- Yamux flow control not yet exercised with --yamux in this echo baseline.
- Next: isolate the 64MiB mismatch (fixture contract vs relay) with controlled small-scale runs and per-connection SHA; then 4-connect isolation (pause one); then R43 large iteration.
