# R39 Overnight Progress

## Current phase
P3-G4 complete; P5-A/P4 partially done (unit test verified, integration runs in progress).

## Completed
- P5-B: C closes on relay end; D+ indefinite wait unnecessary. (docs/R39_P5B_PEER_CLOSE_LIFECYCLE.md)
- P3: engineioxide queue lifecycle documented. (docs/R39_P3_ENGINEIO_QUEUE_LIFECYCLE.md)
- P3-G: graceful close design. (docs/R39_P3G_GRACEFUL_CLOSE_DESIGN.md)
- P3-G2: Notify drain barrier. (superseded by P3-G4)
- P3-G3: FIFO drain barrier (drain_tx/drain_rx). (superseded by P3-G4)
- P3-G4: Packet::Close terminal marker. Fork builds. Patch: patches/R39-engineioxide-graceful-close.patch (185 lines).
- WSTP integration: close_gracefully wired on normal path behind engineio-fork feature. x3 build passes.
- 64 MiB PAUSE=20 x12 with graceful binary: PASS (12/12, SHA match).
- 64 MiB PAUSE=20 x3 with graceful binary: PASS.
- HOLD_SEC=30 with graceful binary: PASS (data complete, 30.59s).
- P5 unit test run_session_cancelled_token_returns_quickly: VERIFIED (1 passed).
- Default build regression: PASS (cargo build --release -p wstp-experimental RC=0).

## In progress / not run
- P5-A abnormal matrix (01-09, 11-12, 13-20): NOT RUN (harness needed).
- P4 extended matrix (660s, 1-10 GiB, small sizes, Long Polling, TLS): NOT RUN.
- Long Polling graceful close: NOT IMPLEMENTED.

## Binaries
- /home/makoto/wstp-work/builds/target/release/wstp-x3-graceful (P3-G4, engineio-fork)
- /home/makoto/wstp-work/builds/target/release/wstp-x3-fixed-metrics (D+, e55b7fc)
- /home/makoto/wstp-work/builds/target/release/wstp-x3-fixed-metrics-c (C, cbd3f8b+7155695)

## Commits
- 90c16d1: docs(r39): P5 unit test verified
- 67f222e: patches(r39): P3-G4 simplified terminal marker
- 9510e6c: feat(r39): wire close_gracefully (engineio-fork feature gated)

## Next steps
- P5-A abnormal matrix (HeartbeatTimeout, transport error, cancel, etc.)
- P4 extended matrix (660s, 1-10 GiB, small sizes)
- Long Polling graceful close (separate)
- Wiring close_gracefully into default build (requires fork as default dep — not recommended)
