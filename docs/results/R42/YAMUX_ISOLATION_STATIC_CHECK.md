# R42 Yamux isolation — static terminal-data check

Purpose: statically verify the terminal data (bytes, SHA-256 match,
first mismatch, EOF/close observation) of the Yamux isolation runs
(iso7/iso9/iso10) against the recorded claims, and organize the
normal-run local regression. Requested by review 8089680276
(item 3). No new runs were performed for this check.

Method: extracted, from the existing iso NDJSON evidence files
(/tmp/scratchpad/r42_lp/yamux/iso*_*.json), each connection's
`full_receiver_end` facts (bytes, sha256, match, first_mismatch) and
whether a `full_eof` (peer close observed) or `full_eof_timeout`
event exists. Connections without a `full_receiver_end` record did
not complete the 64MiB transfer within the observation window.

Payload mapping (full 64MiB, size=67108864):

| payload | sha256 (prefix) |
|---|---|
| p0 | b6054cd67b05cc51327529c95519e791b40ea48993ad231c2aac21d155ec73a4 |
| p1 | 1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf |
| p2 | e2fdcc1029dc0c706bdf5e29f0a67c5a481cad771fcb1a663650d1b0af34353a |
| p3 | 62012e5bded0ed3e7e693b7807fd5fa172d86d99ce17aa4304f9ce3576412135 |

## iso7 (polling + yamux; kill conn0)

| conn | payload | terminal record | verdict |
|---|---|---|---|
| conn0 | p0 | none | no full_receiver_end (killed mid-transfer) |
| conn1 | p1 | bytes=67108864, sha256=p1, match=true, first_mismatch=null, eof=full_eof | 64/64, SHA match, EOF observed |
| conn2 | p2 | bytes=67108864, sha256=p2, match=true, first_mismatch=null, eof=full_eof | 64/64, SHA match, EOF observed |
| conn3 | p3 | none | no full_receiver_end (never completed in the observation window) |

## iso9 (polling + yamux; kill conn0; conn1 stalled)

| conn | payload | terminal record | verdict |
|---|---|---|---|
| conn0 | p0 | none | no full_receiver_end (killed mid-transfer) |
| conn1 | p1 | none | no full_receiver_end (stalled) |
| conn2 | p2 | bytes=67108864, sha256=p2, match=true, first_mismatch=null, eof=full_eof | 64/64, SHA match, EOF observed |
| conn3 | p3 | bytes=67108864, sha256=p3, match=true, first_mismatch=null, eof=full_eof | 64/64, SHA match, EOF observed |

## iso10 (ws + yamux)

| conn | payload | terminal record | verdict |
|---|---|---|---|
| conn0 | p0 | none | no full_receiver_end |
| conn1 | p1 | bytes=67108864, sha256=p1, match=true, first_mismatch=null, eof=full_eof | 64/64, SHA match, EOF observed |
| conn2 | p2 | none | no full_receiver_end (failed) |
| conn3 | p3 | none | no full_receiver_end (failed) |

## Consistency with the recorded claims

- The recorded claims in docs/results/R42/yamux/ISOLATION_DEFECT.md
  ("conn1 64/64 eof, conn2 64/64 eof, conn3 timeout" for iso7; "conn2
  64/64 eof, conn3 64/64 eof, conn1 timeout" for iso9; "conn1 64/64
  eof, conn2/3 failed" for iso10) are consistent with the terminal
  data: exactly the non-victim connections that completed have
  full 64MiB transfers with match=true and full_eof.
- Connections without a terminal record did not reach a complete
  64MiB full_receiver_end within the observation window.
- The partial byte counts recorded in the iso run notes (for example
  "27/21" or "30/26") are not present in the terminal NDJSON and
  remain unverified.

## Local normal-run regression (terminal data only)

Other iso evidence files (iso3/iso4/iso6/iso_*) also contain
full_receiver_end records with bytes=67108864, match=true,
first_mismatch=null and eof=full_eof for the connections that
completed. Their kill/no-kill role is not recorded in the terminal
data; see the iso run notes for the experimental setup.

No product code was changed for this check.
