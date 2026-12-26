# R42 Yamux Long Polling — Handoff (safe checkpoint)

- Date: 2026-12-26
- Branch: fix/r41-abnormal-close-reconnect
- HEAD: 6b2edb7d8762f72c3ee5d01ce6613ef743269abc (remote matches)
- Base: fd668c0401caea7fcc70b30332ddcd8ca1c99ea8 (R42 start)

## Completed (Yamux 有効, Long Polling)
- 64MiB full polling+yamux: SHA match, ok=True
- 4 parallel 64MiB: all 64/64
- runtime TCP: 29302 12 ESTABLISHED (distinct local ports), 29200 4 (per-CONNECT)
- EOF/close: closing_echo fixture added; full_eof event + ok=True in polling+yamux and ws+yamux
- ws+yamux data regression

## DEFECT (FAIL/BLOCKED) — Yamux isolation
- Killing one CONNECT stalls/resets another non-deterministically (iso7 conn3, iso9 conn1 timeout; iso10 ws conn2/3 failed). Fresh transfers OK after.
- Root-cause layer not pinned (front yamux client teardown vs server relay-yamux).

## Open items
- Yamux teardown defect root-cause/fix (R43 pre-req)
- Yamux flow control / heartbeat isolated individually
- Closing/framing for half-close (closing_echo works; need keepopen half-close variant)
- R43 large iteration (PAUSE=0x50, PAUSE=20x12, 1/2GiB, PAUSE=660, half-close repeat, 1000-conn durability) + WS regression
- R41 leftovers: R41.2 INVALID_TRIAL retest; R41.3-B partial-data byte completeness (UNVERIFIED)

## Env for cron re-entry
- binary: /home/makoto/wstp-work/builds/target/release/wstp-e0 (yamux-poc build)
- harness: /home/makoto/wstp-work/repo-r41/wstp/tests/fixtures/fd_async3.py, closing_echo.py, target_pause.py
- scratch: /tmp/scratchpad/r42_lp/yamux/ (iso7/iso9/iso10 logs+json)
