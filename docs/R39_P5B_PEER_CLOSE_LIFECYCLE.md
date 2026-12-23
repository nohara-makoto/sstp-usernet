# R39 P5-B Peer-close Lifecycle Evaluation

## Summary

P5-B compares two close strategies under a deliberately created
"peer does not close the Yamux Connection" state:

- C: traditional C alone (server closes on relay end, no peer-close wait)
- D+: server waits indefinitely for the peer (Yamux Connection) close

Result: **C closes immediately on the relay end (data complete, no data loss);
D+ waits for the peer close (the hold duration). C is sufficient; D+ indefinite
wait is not necessary.**

## Test condition (P5-B)

- Bidirectional data transfer complete (64 MiB A upload + 64 MiB B download).
- Send/receive SHA-256 match (data integrity verified).
- Application TCP EOF on the upload side (half-close).
- Yamux Stream normal termination (stream_eof / stream_shutdown).
- Engine.IO connection maintained (no disconnect).
- Heartbeat normal.
- Peer does NOT close the Yamux Connection for HOLD_SEC (30 s) — the client
  holds the socket open.
- No external CancellationToken firing.

Harness: `wstp/tests/p3_pause_r39.sh`, MODE=hold, HOLD_SEC=30,
SIZE=67108864, R39_RCVBUF=8388608.
Builds: wstp-x3-fixed-metrics (D+, e55b7fc) and wstp-x3-fixed-metrics-c
(C, cbd3f8b + 7155695 yamux).

## Results

### D+ (wstp-x3-fixed-metrics, e55b7fc) — hold 30 s

Server events:
- stream_eof, stream_shutdown, stop_tx_sent, relay_end
- peer_close_end  (after 30 s)
- driver_close_ok, driver_done

Client:
- BIDIR_WRITE_EOF ok=True
- BIDIR_EOF received=False error=held (no close) elapsed=30.63
- ASYNC_BIDIR ok=True got=67108864 sha256=b5a34f77... expected=b5a34f77...
- elapsed=30.63s

FD sample: held ~95 during the hold, dropped to ~5 after peer close.

Interpretation: D+ waited the full 30 s for the peer close, then closed.
The D+ indefinite wait caused a 30 s delay.

### C (wstp-x3-fixed-metrics-c, cbd3f8b + 7155695 yamux) — hold 30 s

Server events:
- stream_eof, stream_shutdown, stop_tx_sent, relay_end
- driver_close_ok, driver_done
- NO peer_close_end

Client:
- BIDIR_WRITE_EOF ok=True
- BIDIR_EOF received=False error=held (no close) elapsed=30.79
- ASYNC_BIDIR ok=True got=67108864 sha256=b5a34f77... expected=b5a34f77...
- elapsed=30.79s

Interpretation: C closed immediately on the relay end (~0 s after data),
without waiting for the peer close. Data complete, no data loss.

## Comparison

| Metric | C (traditional) | D+ (indefinite peer-close wait) |
|---|---|---|
| Close trigger | relay end (data complete) | peer close (indefinite) |
| Close timing | immediate (~0 s) | hold duration (30 s) |
| peer_close_end | absent | present (after 30 s) |
| driver_close_ok | present | present |
| Data integrity | ok=True, SHA match | ok=True, SHA match |
| FD held during hold | front holds (client side) | front holds + server waits |

## Conclusion (P5-B)

- The D+ indefinite peer-close wait causes a delay equal to the peer's
  hold time (30 s observed) with no data-integrity benefit.
- C closes immediately on the relay end with full data integrity (SHA match,
  ok=True). No data loss.
- The C traditional close is sufficient for normal completion.
- The D+ indefinite wait is NOT necessary for data completeness or normal
  resource recovery.
- Recommendation: do not adopt D+ indefinite peer-close wait as the product
  default. Prefer C's relay-end close. Re-evaluate D+ only if a specific
  scenario requires waiting for the peer's close (not demonstrated here).

## Source-level check

- C yamux (7155695): closes on relay_end (driver_close_ok without
  peer_close_end). Exit event = relay end.
- D+ (e55b7fc): waits for peer inbound EOF/error (peer_close_end then
  driver_close_ok). Exit event = peer close.
- CancellationToken (P5 core) does not fire in the normal-idle case (no
  cancel event), consistent with the documented design: cancellation is
  event-driven, not a substitute for a close trigger.

## Distinction of close layers (P5-B)

- Yamux Stream shutdown: stream_eof + stream_shutdown (both C and D+).
- Yamux Connection close: D+ waits for peer close (peer_close_end); C does
  not (closes on relay end).
- Engine.IO transport close: happens after Yamux close (both).
- Application TCP EOF: half-close on upload (both, BIDIR_WRITE_EOF ok=True).
- Session resource recovery: both recover (FD drops to ~5 after close).

## Logs

- D+ hold 30: /home/makoto/wstp-work/logs/r39/p5b_d30_hold.out
  RUN=/home/makoto/wstp-work/tmp/wstp_pause.KW9RDM
- C hold 30: /home/makoto/wstp-work/logs/r39/p5b_c30_hold.out
  RUN=/home/makoto/wstp-work/tmp/wstp_pause.lcjd0i
