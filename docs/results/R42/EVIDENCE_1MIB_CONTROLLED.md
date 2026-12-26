# R42 controlled 1MiB evidence (no product change)

Purpose: minimal non-secret terminal evidence for the 1MiB comparison requested by review 8088958638. Re-trial was not needed for the direct/Yamux-adjacent evidence already present; the no-Yamux controlled runs below were executed on 2026-12-26 with managed local fixtures only.

## Controlled runs (1MiB = 1048576 bytes)

### Direct TCP (closing echo target)
- Source: managed echo target on 127.0.0.1:18765; fd_async3.py mode=full --direct.
- Terminal (full_receiver_end): bytes=1048576, sha256=32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da, expected=32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=true, elapsed_ms=2.986.
- Interpretation: direct TCP preserves content and propagates peer close.

### no-Yamux WS relay (managed echo target, standard payload)
- Source: p1_regressions_payload.sh, size=1048576, mode=full, YAMUX=0 (default WS transport), run dir /home/makoto/.hermes/cache/scratch/wstp_payload.cMFozn/run.
- Terminal (full_receiver_end): bytes=1048576, sha256=32305c8448f0fbd8cf436704a83427ee26eff85fa356bc38ccbea7fa22f403da, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.16s).
- Interpretation: content SHA matches; peer close is not propagated within the observed window.

### no-Yamux WS relay (managed echo target, /tmp small payload)
- Source: manual server/front on 127.0.0.1:18771/18772, payload dir /tmp/scratchpad/r42_lp/small.
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.16s).
- Interpretation: same as above for the small payload used by the earlier mismatched logs.

### no-Yamux polling relay (managed echo target, /tmp small payload)
- Source: manual server/front on 127.0.0.1:18781/18782, payload dir /tmp/scratchpad/r42_lp/small.
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.18s).
- Interpretation: same as above.

## Comparison with original no-Yamux 64MiB mismatched runs

Original evidence (docs/results/R42/long_polling):
- t64.json: 67108864 bytes, sent SHA b6054cd67b..., received SHA 984c664d16..., match=false, first_mismatch=0.
- t_recon.json: 67108864 bytes, sent SHA 1400e20ba3..., received SHA b983573cd9..., match=false, first_mismatch=0.
- ws64.json: 67108864 bytes, sent SHA e2fdcc1029..., received SHA cd8d651731..., match=false, first_mismatch=0.

These original 64MiB runs reported full_write_eof ok=True and no transport error, but the receiver SHA mismatched at byte 0. The controlled 1MiB runs above (direct and no-Yamux polling/WS) did not reproduce a content mismatch. Therefore the 64MiB first-byte mismatch is not explained by the managed 1MiB fixture contract alone; it may depend on size, run environment, or an uninstrumented path. It remains unresolved and is not treated as proven product corruption.

## Controlled conclusion
- 1MiB direct: content match + peer close propagation.
- 1MiB no-Yamux polling/WS: content match + no peer close propagation within 2s.
- 64MiB original no-Yamux: content mismatch at first byte, unresolved.
- No host/network/sysctl changes were made for this evidence.