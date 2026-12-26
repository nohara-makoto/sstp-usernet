# R42 64MiB no-Yamux comparison (direct vs polling relay vs WS relay)

Purpose: controlled 64MiB (67108864 bytes) comparison of the direct TCP
path and the no-Yamux relay paths (polling and WS) with the same payload
and the same target contract. Requested by review 8089680276 (item 2).
No product code was changed.

## Fixture note

The originally used p0 payload (sha b6054cd6...) had its on-disk files
regenerated on 2026-12-26 (after the earlier direct run), so its current
on-disk copies no longer match the recorded expected SHA. This comparison
uses p1 (64MiB, sha 1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf)
for all three paths so that the paths are compared on equal terms.

## Setup

- Target: echo target (echo_target.py), which echoes and closes the
  connection once the client half-closes (same closing contract as the 1MiB controlled evidence).
- Payload: /tmp/scratchpad/r41_parallel_payloads/p1 (payload-a.bin,
  67108864 bytes, sha 1400e20b...).
- Direct path: fd_async3.py with --direct (no SOCKS5 front, no WSTP relay).
- Polling relay path: wstp-e0 serve --mode relay --transport polling
  (port 19861) + wstp-e0 socks5 --transport polling (port 19871), URL
  http://127.0.0.1:19861/.
- WS relay path: wstp-e0 serve --mode relay --transport ws (port 19841)
  + wstp-e0 socks5 --transport ws (port 19851), URL ws://127.0.0.1:19841/.
- Serve/front keys: genkey (srv/cli); serve uses --key srv --
  peer-spki cli.spki.der; front uses --key cli --peer-spki srv.spki.der;
  --allow-cidr 127.0.0.1/32; --queue-capacity 256.
- Client timeout: 150s (transfer of 64MiB over loopback completes in ~0.3s).

## Source runs

All three paths used the same target (echo target, bound on
127.0.0.1:19801) and payload p1.

- Direct (p1):
  - /home/makoto/wstp-work/tmp/r42_direct64/timing.jsonl
    - run_start: mode=full, direct=true, size=67108864,
      payload_dir=/tmp/scratchpad/r41_parallel_payloads/p1,
      sha_a=1400e20ba3...
    - terminal: full_receiver_end (bytes=67108864,
      sha256=1400e20b..., match=true, first_mismatch=null),
      full_write_eof (ok=true), full_eof (mono~0.30s)
  - client output: /home/makoto/wstp-work/tmp/r42_direct64/client.out
    (FULL_EOF received=True, elapsed=0.30)
  - target log: /home/makoto/wstp-work/tmp/r42_direct64/echo.log
    (echo target listening on 19801)
- Polling relay (p1):
  - /home/makoto/wstp-work/tmp/r42_ws64/timing64poll.jsonl
    - run_start: mode=full, direct=false, size=67108864,
      payload_dir=p1
    - terminal: full_receiver_end (bytes=67108864, sha match),
      full_write_eof (ok=true), full_eof_timeout (mono~4.53s)
  - client output: /home/makoto/wstp-work/tmp/r42_ws64/client64poll.out
    (FULL_EOF received=False, error=timeout, elapsed=4.53)
  - logs: /home/makoto/wstp-work/tmp/r42_ws64/srv_poll.log
    (serve on 127.0.0.1:19861 transport=polling),
    /home/makoto/wstp-work/tmp/r42_ws64/front_poll.log
    (socks5 on 127.0.0.1:19871 (loopback only))
- WS relay (p1):
  - /home/makoto/wstp-work/tmp/r42_ws64/timing.jsonl
    - run_start: mode=full, direct=false, size=67108864,
      payload_dir=p1; no terminal record
  - client output: /home/makoto/wstp-work/tmp/r42_ws64/client64.out
    (ASYNC_FULL size=67108864 ERROR [Errno 104] Connection reset
    by peer)
  - logs: /home/makoto/wstp-work/tmp/r42_ws64/srv2.log
    (relay ended: cannot decrypt peer's message),
    /home/makoto/wstp-work/tmp/r42_ws64/front2.log
    (relay ended: message channel closed)

## Results

| path | bytes | sha256 (received) | match | first_mismatch | FULL_EOF (peer close) |
|---|---|---|---|---|---|
| direct | 67108864 | 1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf | true | null | received=true (EOF observed, ~0.30s) |
| polling relay | 67108864 | 1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf | true | null | received=false (full_eof_timeout, ~4.53s) |
| WS relay | no terminal record | — | — | — | — (client failed) |

Details:

- direct: FULL_SENT bytes=67108864, sha256=1400e20b... = expected,
  first_mismatch=null; FULL_WRITE_EOF ok=true; FULL_EOF received=True
  (elapsed ~0.30s).
- polling relay: FULL_SENT bytes=67108864, sha256=1400e20b... = expected,
  first_mismatch=null; FULL_WRITE_EOF ok=true; FULL_EOF received=False
  (full_eof_timeout, ~4.53s). Content preserved; peer close not propagated
  within the grace window.
- WS relay: the client failed with ConnectionResetError
  ([Errno 104] Connection reset by peer); no full_receiver_end record.
  The serve log recorded "wstp-relay: relay ended: cannot decrypt
  peer's message". WS relay at 64MiB fails in this environment.

## Old run re-classification (t64/t_recon)

The old baseline (cb68b2e version of
docs/results/R42/long_polling/BASELINE.md) records were produced with
the serve echo mode plus a SOCKS5 front:

- "Binary: wstp-e0 (--features engineio-client), server
  `--transport polling --mode echo`, socks5 front `--transport polling`."

The serve echo mode is a different transport contract from the
normal relay path used by this comparison (Engine.IO polling
relay with a real TCP target; see Setup above). Therefore the
old t64/t_recon runs are not valid evidence for the normal
relay path.

Payload ID check (not swapped):
- t64: payload_dir=/tmp/scratchpad/r41_parallel_payloads/p0,
  sha_a=b6054cd67b05cc51327529c95519e791b40ea48993ad231c2aac21d155ec73a4.
- t_recon: payload_dir=/tmp/scratchpad/r41_parallel_payloads/p1,
  sha_a=1400e20ba39f0ce6e1506e935c98a4844beafb6dfbcda0177f79945736a87bbf.

Terminal data (t64, t_recon) - both show a first-byte content
mismatch (match=false, first_mismatch=0):

- t64: full_receiver_end bytes=67108864,
  sha256=984c664d16a83154a6a6dce8c2ec419fb0b2333859a22178a5dd4a66baefe323,
  expected_sha256=b6054cd6..., match=false, first_mismatch=0,
  eof=false; then full_eof_timeout.
- t_recon: full_receiver_end bytes=67108864,
  sha256=b983573cd9e9ef21e9a7174e80b0e12aed0646cc87626e9afa75dc41a9bf3954,
  expected_sha256=1400e20b..., match=false, first_mismatch=0,
  eof=false; then full_eof_timeout.

Conclusion: old t64/t_recon are INVALID/比較不能 for the
normal relay path: (a) they used the serve echo + SOCKS front
contract (echo-mode target, no close), and (b) their terminal
data already shows a first-byte content mismatch.

## Interpretation

- Content verification at 64MiB: the direct path and the polling relay
  path both preserve the full 64MiB content (SHA-256 match, no first
  mismatch). The WS relay path does not complete at 64MiB (connection
  reset / relay crypto error).
- Contrast: the Yamux paths (polling+yamux, ws+yamux) do
  propagate the closing_echo peer close (full_eof event,
  ok=true) per docs/results/R42/yamux/ISOLATION_DEFECT.md;
  the no-Yamux polling path does not (full_eof_timeout).
  This makes the no-Yamux polling close non-propagation a
  candidate defect, separate from the no-Yamux content-mismatch
  question.
- EOF/close propagation: the direct path propagates the peer close
  (full_eof received=true); the polling relay does not (full_eof_timeout
  within the observed window). This matches the 1MiB controlled evidence
  (docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md): only the direct path
  propagates peer close.
- Contract note: the original t64/t_recon/ws64 (old no-Yamux 64MiB
  runs) used the echo-mode target (no close); this comparison used
  the closing contract (the target closes when the client
  half-closes). The direct path's EOF observation (full_eof
  received=true) and the polling relay's lack thereof
  (full_eof_timeout) therefore apply only within this
  closing-contract comparison; they do not retroactively change
  the old runs' EOF status.
- WS relay error classification: the WS 64MiB client failed with
  ConnectionResetError ([Errno 104] Connection reset by peer)
  (client-side reset); the serve log recorded
  "wstp-relay: relay ended: cannot decrypt peer's message"
  (relay-side abort). This is a distinct failure from the
  polling path's EOF timeout (the WS path produced no terminal
  record, so its data integrity is not claimed).
- These controlled 64MiB runs (direct, polling) did not reproduce the
  first-byte content mismatch reported by the original no-Yamux 64MiB
  runs (t64 with payload p0; t_recon with payload p1). The mismatch remains not
  reproduced for the direct and polling paths with payload p1; the WS
  path fails outright at 64MiB.

No host/network/sysctl changes were made for this comparison.
