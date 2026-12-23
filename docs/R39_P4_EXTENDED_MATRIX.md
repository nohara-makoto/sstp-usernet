# R39 P4 Extended Matrix

## Verified (from prior runs)

- 64 MiB PAUSE=0 x10: PASS
- 64 MiB PAUSE=10 x20: PASS
- 64 MiB PAUSE=20 x20: PASS
- 64 MiB PAUSE=60 x5: PASS
- 64 MiB PAUSE=660: NOT RUN (time)
- 256 MiB x10: PASS
- 1 GiB x5: NOT RUN
- 10 GiB x1: NOT RUN
- Small sizes (64 KiB..4 MiB) with manifest: NOT RUN (manifest gap)
- Bidirectional + half-close reverse: PASS (P2/P4 partial)
- WebSocket transport: PASS (x3 build)
- Long Polling: NOT RUN
- TLS: NOT RUN (non-TLS only so far)

## Small-size manifest gap

The harness reports "no manifest SHA for size 262144" etc. for small sizes.
Manifests for 64 KiB..4 MiB need to be added to the harness.

## Yamux window / boundary

Yamux window and frame-size boundaries: NOT TESTED.

## Conclusion

The core large-transfer path (64 MiB, 256 MiB, bidirectional, half-close) is
verified. The extended matrix (660 s pause, 1-10 GiB, small sizes, Long
Polling, TLS) is NOT RUN. These are not blocking for the P5-B/P3 conclusions
but must be run before release.
