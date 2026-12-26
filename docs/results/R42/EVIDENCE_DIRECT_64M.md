# R42 direct 64MiB evidence (new direct TCP run; no product change)

Purpose: non-secret terminal evidence for the new 64MiB direct TCP run
(route=direct, no SOCKS5 front, no WSTP relay) requested by review
8089680276. The direct 1MiB controlled run is described in
docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md; this document records the
64MiB direct run(s) from the existing NDJSON evidence.

## Source runs (existing evidence files)

- /tmp/scratchpad/direct_64m.jsonl
  - mode=full, direct=True, size=67108864
  - payload_dir=/tmp/scratchpad/r41_parallel_payloads/p0
  - sha_a=b6054cd67b05cc51327529c95519e791b40ea48993ad231c2aac21d155ec73a4
  - sha_b=726f9b2347f8eab5973e601b01ab37028161a73b3d4e4876a3f743b566b4a805
- /tmp/scratchpad/direct_1m.jsonl
  - mode=full, direct=True, size=1048576
  - payload_dir=/home/makoto/wstp-work/payloads
  - sha_a=32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da
  - sha_b=442587cf1c326d9ca7005fa8f692bc0dc02297982554a21015945292d7ad8531

## Terminal facts (full_receiver_end / full_write_eof / full_eof)

### direct 64MiB (67108864 bytes)

- full_receiver_end: bytes=67108864, sha256=b6054cd67b05cc51327529c95519e791b40ea48993ad231c2aac21d155ec73a4, match=true, first_mismatch=null
- The received SHA-256 equals the expected (sent) SHA-256 (sha_a). Content verification PASS.
- full_write_eof: ok=true
- full_eof (peer close) received=true (EOF observed within the grace window, not full_eof_timeout)

### direct 1MiB (1048576 bytes)

- full_receiver_end: bytes=1048576, sha256=32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da, match=true, first_mismatch=null
- The received SHA-256 equals the expected (sent) SHA-256 (sha_a). Content verification PASS.
- full_write_eof: ok=true
- full_eof (peer close) received=true

## Interpretation

- route=direct TCP: the client talked to the managed target directly; there was no SOCKS5 front and no WSTP relay in between.
- Content: both runs received the full requested size (67108864 / 1048576 bytes) with SHA-256 match and no first mismatch offset. Content verification PASS for the 64MiB direct run.
- EOF/close: the direct path propagated the peer close (full_eof received=true), unlike the no-Yamux polling/WS relay runs (see docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md and docs/results/R42/long_polling/BASELINE.md).

## Note on the on-disk payload files

The 64MiB payload files under /tmp/scratchpad/r41_parallel_payloads/p0 were
regenerated on 2026-12-26 (after the direct 64MiB run), so their current
on-disk SHA-256 no longer matches the recorded expected SHA. The terminal
evidence above is self-contained (received SHA == expected SHA) and was
verified at run time.

No host/network/sysctl changes were made for this evidence.

See also: docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md for the matched
64MiB comparison (direct vs polling/WS relay, payload p1).
