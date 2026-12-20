# WSTP regression fixtures & harnesses (R38)

This directory holds Git-managed test programs used by the WSTP-e0 large-transfer
regressions. No secrets: keys/certs are generated at runtime by the harness.

## Fixtures (`fixtures/`)
- `sink.py` — pure upload target; reads until client EOF; writes `<got> <sha256>` to a file.
- `sender.py` — pure download target; sends the known repeating pattern, half-closes write.
- `echo_target.py` — echo target (returns what it receives); used for full-duplex tests.
- `fd_async2.py` — independent asyncio SOCKS5 client (no fixed reader cap). Modes:
  `full` (send+receive, verifies content), `download` (verifies content),
  `upload` (sends; content verified by the harness via the sink sha256).
  Exit 0 only on correct completion; non-zero on error/mismatch/reset.

## Harness (`p1_regressions.sh`)
Robust regression runner. Checks every exit code (TIMEOUT/ERROR/MISMATCH/STARTUP
distinguished), verifies byte count AND content (upload via sink sha256; download/full
via client content comparison), adds the non-credit upload-large (P1) and credit
asymmetric-window full-duplex (P2) regressions, and runs an intentional-failure
self-test (`--selftest`) that must FAIL (guards against false PASS).

Usage:
  wstp/tests/p1_regressions.sh <wstp-binary> [size_bytes]
  wstp/tests/p1_regressions.sh --selftest <wstp-binary>

Exit 0 iff all expect-PASS tests pass AND the selftest correctly detects a failure.
Pre-fix, the buggy tests report FAIL with reasons (this is the regression signal).

Prerequisites: `python3`, `openssl`, and the built `wstp-e0`/`wstp-client` binary
(pass its path; relative or absolute). Keys/certs are generated per-run in a temp
dir and cleaned on success (kept on failure for diagnostics).

## Docs
- `docs/R37_p1_fullduplex_repro.sh` — wrapper to this harness (R38 P0-B fixes).