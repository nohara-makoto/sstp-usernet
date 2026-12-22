# R39/Y1 Yamux status (A/B/C + classifier 1-3 + Yamux idle 4)

Status: A/B/C established for the X3+Yamux experimental path; classifier
abnormal scoping / heartbeat / aggregate INVALID implemented and regression
tested; Yamux quiet idle NOT given a new tick (cause not confirmed); Y2
(byte-bounded receive buffer) design/next, implementation in progress.

## A. Correct X3 build and effective feature proof

Harness: /home/makoto/wstp-work/harness/r38-harness (patches engineioxide to
/home/makoto/wstp-work/forks/socketioxide-r38 and socketio-next to
socketio-next-r39).  Build: `--features x3m,yamux-poc -p wstp-experimental`
(yamux-poc for the Y1 Yamux path; x3m = ws-control-priority + ws-metrics).

cargo tree -e features -i engineioxide --features x3m,yamux-poc:
  engineioxide v0.18.1 (socketioxide-r38 fork)
  ├── ws-control-priority   <- x3
  └── ws-metrics            <- x3m
Binary: /home/makoto/wstp-work/builds/target/release/wstp-x3yamux
SHA-256 51007f61d97939a0d43d7d25c7a6a08f94228a85be6e2c63e84a3342a508b9ff

Note: the harness wstp source is the r38 copy (older than the repo's P2
classifier/yamux-idle fixes); the X3/Yamux binary here is the experimental
r38 source with the X3 features.  The repo main build remains the official
default (engineioxide 0.18 crates.io, no X3 features).

## B. Harness that actually uses relay-yamux and --yamux

wstp/tests/p1_regressions_payload.sh now supports YAMUX=1: server
`serve --mode relay-yamux`, SOCKS5 front `--yamux`, same fd_async3/classifier/
aggregate.  Quick test (harness X3+Yamux, 1MiB):
  full  -> DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  bidir -> DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
The X3+Yamux data/EOF/session path is established (heartbeat INFERRED only).

## C. Y1 (correct X3 + Yamux + count queue) 20/24/32/64MiB matrix

Y1 = harness x3m+yamux-poc (X3+Yamux+256-entry count queue).  Full matrix
(p1 YAMUX=1, harness X3+Yamux, fd_async3 full/bidir, repo classifier):

  full 20MiB  DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  full 24MiB  DATA/COMPLETE PASS, EOF/SESSION FAIL, HEARTBEAT PASS, FAIL
  full 32MiB  DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  full 64MiB  DATA/COMPLETE PASS, EOF/SESSION FAIL, HEARTBEAT PASS, FAIL
  bidir 20MiB DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  bidir 24MiB DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  bidir 32MiB DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  bidir 64MiB DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL

Y1 conclusion: the true concurrent bidir path is robust at all four sizes
(data/EOF/session PASS; heartbeat INFERRED -> CONDITIONAL).  The full mode
(size-dependent) has EOF/session FAIL at 24/64MiB and CONDITIONAL at 20/32MiB;
this is separate from the bidir path.  Heartbeat INFERRED (no metrics on the
bidir/full smaller runs) is CONDITIONAL, not PASS.

Correction (reviewer, full 64MiB): the saved log re-scope shows
DATA_INTEGRITY=PASS DATA_COMPLETE=PASS EOF_RECEIVED=FAIL SESSION_CLOSE=FAIL
HEARTBEAT=PASS.  The earlier status line "DATA/COMPLETE/EOF/SESSION FAIL" was
wrong; DATA/COMPLETE are PASS (only EOF/session FAIL).  The matrix above is
corrected.  Heartbeat pong_cycles in the engineioxide fork increments on the
first Pong too, so pong_cycles>0 is not proof of a periodic Pong; the
classifier requires pong_cycles>=2 (first+periodic) or an explicit periodic
counter, and pong_cycles==1 is UNKNOWN (not PASS).

New classifier re-scope on the Y1 full 64/32MiB logs (metrics present):
  full 64MiB DATA/COMPLETE PASS, EOF/SESSION FAIL, HEARTBEAT PASS
     (final counters ok, all-period hb_err=0, periodic pong_cycles>0)
  full 32MiB DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED (no metrics)
The full 64/32 results are consistent with the matrix (the 64 EOF/session FAIL
is the size-dependent full-mode issue, not the heartbeat).

## Classifier 1-3 fixes and tests

1. abnormal() now scopes to the target conn ids/SIDs derived from the client
   log (ABNORMAL_SCOPE_IDS) and prints every marker with a reason
   (target / unscoped / pre-connect) via ABNORMAL_MATCH.  Known harness
   readiness/pre-connect probe markers are excluded from the session_close
   FAIL but still printed (scoping, not silent exclusion).  Target/unscoped
   markers are kept and fail.  Re-scoped L04/L03:
     L04 download: ABNORMAL_MATCH=target "wstp-relay: relay ended: peer closed
       connection without sending TLS close_notify ... unexpected-eof";
     DATA/COMPLETE/EOF PASS, SESSION_CLOSE FAIL (the relay close line), HEARTBEAT INFERRED.
     L03 upload: ABNORMAL_MATCH=none; DATA/COMPLETE PASS, EOF/SESSION FAIL
       (reverse UPLOAD_EOF not observed), HEARTBEAT INFERRED, CLIENT_WRITE_EOF PASS.
   The L04 line is the relay/target close (not a pre-connect marker); the
   point-4 individual measurements (target TCP shutdown, WSTP upstream read
   EOF, relay shutdown, TLS close_notify, SOCKS5 shutdown, fixture EOF) are
   needed to separate normal half-close from a bug.  It is not excluded.
2. heartbeat() now uses the final metrics counters, all-period hb_err, and
   periodic pong_cycles; a single hb_ok>0/hb_err=0 record is UNKNOWN (not
   PASS); no metrics is INFERRED (or FAIL on a heartbeat-timeout log);
   hb_err>0 is FAIL.  Selftest: heartbeat_single_first_only_unknown ->
   CONDITIONAL, heartbeat_periodic_ok -> PASS, heartbeat_hb_err -> FAIL,
   heartbeat_no_metrics_inferred -> CONDITIONAL.  UNKNOWN/INFERRED ->
   CONDITIONAL (never PASS) when data/EOF/session PASS.
3. p1 aggregate: the classifier rc is checked (0/1/2) and an empty/unknown
   classification is INVALID (ANY_INVALID -> exit 2), never an implicit PASS.
   Quick: a classifier that exits 3 with no line -> p1 rc 2 / AGGREGATE=INVALID.
   Selftest: 28/28 PASS (including the new heartbeat/abnormal scoping cases).

## Yamux quiet idle (point 4: no new tick)

relay.rs wait_both() already calls idle_arm()/idle_wait() with the
IdleTracker and limits.idle (relay_bidirectional at lines ~1281/1327;
wait_both at ~1125/1195).  The yamux_poc run_session passes the limits to
relay_bidirectional, so the existing idle monitoring is wired.  The yamux
idle3 close still TIMEOUTs in the harness; before adding any Yamux tick/idle
task, the remaining check is the actual effective limits on the yamux server
and front sides, driver/Stream end, and the observed sockets.  No double
timer was added.  (The plain idle3 close passes with the same relay_bidirectional.)

## D. Y2 byte-bounded receive buffer

Design/next: per-session bounded receive budget (entries + bytes) with the
P5-2 defaults (entry limit, byte cap, no silent drops, backpressure to the
WSTP/Yamux window), default off until the budget/backpressure semantics are
validated.  Implementation in progress; the A/B/C path above does not wait
for it.

## Latest-source re-verify (R39 continue)

Latest /home/makoto/sstp-client (feature/unified-client, 2e7afe7) is the
experiment target.  wstp/tests/x3_build.sh builds it in a separate workspace
(/home/makoto/wstp-work/x3-latest) with the engineioxide fork
(socketioxide-r38) and the OFFICIAL socketio-next 0.2.1 (no r39 fork by
default; SOCKETIO_FORK only after the diff review).  The committed Cargo.lock
(official default) is untouched; the experiment workspace has its own lock.

Latest-source X3+Yamux build (features x3m,yamux-poc,client-bin):
  binary /home/makoto/wstp-work/builds/target/release/wstp-x3yamux-latest
  SHA-256 93dcb6fe95afbb0e30934ae3b3844a0029ab1217592d8717cb39faa01ce53b8d
  cargo tree: ws-control-priority (x3) + ws-metrics (x3m) active,
  ws-flush-batch OFF, socketio-next official 0.2.1.

Y1 true-bidir re-verify on the latest source (1/20/64 MiB):
  1MiB  DATA/COMPLETE/EOF/SESSION PASS, HEARTBEAT INFERRED, CONDITIONAL
  20MiB DATA_INTEGRITY/COMPLETE/EOF/SESSION FAIL, HEARTBEAT FAIL
        ("data incomplete"), RC=1 -> FAIL (latest-source regression to
        separate from the old r38 harness, which passed 20MiB)
  64MiB DATA/COMPLETE PASS, EOF/SESSION FAIL, HEARTBEAT UNKNOWN
        (pong_cycles==1 first-Pong-only in fork -> UNKNOWN, not PASS)
The 64MiB heartbeat UNKNOWN is the corrected pong_cycles==1 behavior (the
fork counts the first Pong).  The 20MiB data-incomplete and 64MiB EOF/session
are latest-source issues for the Y2/next investigation.

## Next

- Y2 implementation + comparison (do not block on X0/plain EOF).
- full 24/64MiB EOF/session cause (the harness echo/full vs the X3+Yamux
  path) with individual measurements; the bidir Y1 path is robust.
- Yamux idle: effective limits/driver/stream/socket check before any tick.
- CancellationToken session wiring and 660s idle/backpressure.