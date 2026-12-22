# R40 classify_transfer bug fix and saved-log re-classification

Status: implemented and committed (classification fix + regression selftest +
harness exit/grep + fd/sender logging).  Saved L03/L04 logs were re-classified
without re-running the 1024s transfers.  Old results preserved as
`classify-1.old.txt`; corrected results in `classify-1.fixed.txt` in the run
directories under /home/makoto/wstp-work/tmp/wstp_payload.*/run.

## 1. classify_transfer.py dispatch bug

Old structure: after `if mode == "download":` there was an independent
`if mode in (bidir...)` followed by `elif mode == "full-ab"` and a final
`else: # full`.  For mode download, the download block ran, then the final
else searched ASYNC_FULL and overwrote DATA_INTEGRITY/DATA_COMPLETE with
FAIL (hence the L04 DATA_INTEGRITY=FAIL/DATA_COMPLETE=FAIL despite
ASYNC_DOWNLOAD ok=True/got=full).

Fix:
- Exclusive if/elif/elif/elif: download, bidir family, full-ab, full.
- Unknown mode is explicit INVALID (five judgments INVALID, rc 2), never
  implicitly full.
- download write EOF is N/A (None), not assumed PASS; session_close treats
  None as not-failing (`write_eof_ok is not False`).
- The heartbeat "data incomplete" note can no longer be produced by a
  download whose data is complete.

Regression: `wstp/tests/classify_transfer_selftest.py` (21 cases) covers
upload/download/full/full-ab/bidir/bidir-direct/bidir-keepopen/
bidir-direct-keepopen, normal and abnormal, plus unknown mode INVALID and
the download-overwrite regression.  Result: SELFTEST_PASS 21/21.

## 2. Saved L03/L04 re-classification (no 1024s re-run)

Inputs: the run directory client-1.out, sink.log (upload) / /dev/null
(download), srv.log, front.log, srv.jsonl, size 16777216, fixture rc
(upload 1, download 0).  The old classifier outputs are preserved as
classify-1.old.txt; the fixed outputs are classify-1.fixed.txt.

L04 download (wstp_payload.oRQyf1, rc 0):
  OLD:  DATA_INTEGRITY=FAIL DATA_COMPLETE=FAIL EOF_RECEIVED=FAIL
        SESSION_CLOSE=FAIL HEARTBEAT=FAIL (NOTE=data incomplete) FAIL
  FIXED: DATA_INTEGRITY=PASS DATA_COMPLETE=PASS EOF_RECEIVED=PASS
        SESSION_CLOSE=FAIL HEARTBEAT=INFERRED
        (NOTE=complete transfer, no heartbeat-timeout log) FAIL
  The DATA_INTEGRITY/COMPLETE/EOF were the dispatch bug; they now PASS.
  SESSION_CLOSE still FAIL because the saved srv/front logs contain an
  abnormal marker (abnormal() matched).  HEARTBEAT is INFERRED (no direct
  hb_ok/hb_err/pong_cycles evidence in the saved metrics), not PASS.

L03 upload (wstp_payload.tS5sts, rc 1):
  OLD and FIXED: DATA_INTEGRITY=PASS DATA_COMPLETE=PASS
        EOF_RECEIVED=FAIL SESSION_CLOSE=FAIL HEARTBEAT=INFERRED
        CLIENT_WRITE_EOF=PASS RC=1 FAIL
  The client write EOF passed, but the reverse UPLOAD_EOF (server->client)
  is not observed in the saved client log (timeout), so EOF/SESSION_CLOSE
  remain FAIL.  This is not the dispatch bug; it is the reverse EOF/close
  observation (half-close/close propagation or harness target) to separate
  with the point-4 measurements.

Heartbeat rule: INFERRED is never reported as PASS; no heartbeat-timeout log
is not treated as direct evidence.  The L04 heartbeat is INFERRED, and the
overall is FAIL because SESSION_CLOSE is FAIL (a hard judgment).

## 3. fd_async3.py download EOF display

Now prints separately:
  DOWNLOAD_DATA_EOF ... (data-complete EOF, from recv_verify res['eof'])
  DOWNLOAD_EOF ... (post-grace final EOF, from read_eof_grace)
  ASYNC_DOWNLOAD ... eof=... (data-complete eof)
The classifier uses the DOWNLOAD_EOF (post-grace final) line for
EOF_RECEIVED; the data-complete and post-grace values are not conflated.

## 4. p1_regressions_payload.sh

- The log extraction grep now includes (DOWNLOAD|UPLOAD|BIDIR|FULL)_EOF, so
  DOWNLOAD_EOF/UPLOAD_EOF/BIDIR_EOF/FULL_EOF are no longer omitted.
- Aggregate exit code: the script continues all reps, then exits 0 PASS,
  1 FAIL, 2 INVALID, 3 CONDITIONAL.  The runner's own exit no longer masks
  a FAIL classification (the old script always exited 0).
- Per-rep classify rc is parsed from TRANSFER_CLASSIFICATION.

## 5. sender_file.py shutdown/EOF recording

No longer swallows OSError: prints SENDER_SHUTDOWN (ok/errno/elapsed),
SENDER_RECV (eof/errno/elapsed), SENDER_CLOSE (ok/errno/elapsed).  The
normal target-exit vs forced-all-close diagnostic distinction still needs
the separate point-4 measurements (target TCP shutdown, WSTP upstream read
EOF, relay shutdown start, TLS close_notify, client TLS EOF, SOCKS5 TCP
shutdown, fixture final EOF).  Forced full close must not be used to hide
normal half-close bugs.

## Remaining (not blocked by this fix)

- L04 SESSION_CLOSE=FAIL: separate the abnormal marker source with the
  point-4 individual measurements; do not infer a WSTP half-close bug from
  the harness log alone.
- L03 reverse EOF/close not observed: same separation (normal target exit
  vs forced close vs WSTP/SOCKS5/TLS close propagation).
- Parallel work unchanged: effective X3 features, Yamux execution/idle
  effectiveness, CancellationToken session wiring, Y2 bounded receive
  buffer, L05/L06, 660s idle/backpressure.  Existing X3-disabled results
  remain INVALID/UNKNOWN and must not be mixed with a correct X3 run.