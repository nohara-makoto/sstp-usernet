# R42 WebSocket transport — server-initiated standard close (review 8121574591)

Scope: the review 8121574591 CONTINUE work item — the WebSocket side of
the same normal-use contract (service-initiated standard termination)
that the polling side measured in the review 8121269381 round (commit
8eb1efc). One existing-fixture normal-path regression, with the
deadline-bounded result, data integrity, and task termination recorded
separately. Test-only fixture change; no product code, product default
termination condition, auth/crypto/verification, or safety condition
changed.

## Fixture

Existing local fixture `wstp/tests/websocket_termination.rs` (actual
loopback Engine.IO WebSocket transport + inner TLS), extended with the
same `EchoMode::EchoOnceThenServerStandardClose` handler variant as the
polling fixture: the server echoes the first payload, then terminates
with the standard procedure — `tls.shutdown()` (sends the server
close_notify, write-side half-close) immediately after the echoed data,
then drains the read side until the peer ends. The client keeps its
write side open at that point. New test:
`websocket_transport_normal_data_then_server_initiated_termination`.

Separately recorded contract items (each with its own finite deadline
and its own assertion):

1. Data integrity: echo of b"ping" matches exactly (5 s read deadline).
2. Client result within deadline: the client stream read observes a
   clean EOF (Ok(0)) from the server close_notify — the previously
   unmeasured WebSocket direction (5 s deadline). Connection error or
   further data fails the contract.
3. Client standard close: after the EOF, the client closes its
   still-open write side with the standard procedure (`tls.shutdown()`,
   client close_notify) within 5 s.
4. Task termination (per-connection): the server-side echo task joins
   Ok within 5 s with exit `CleanEof` (drain ends cleanly after the
   client standard close).
5. Task termination (axum server): after the connection phase, the
   standard graceful shutdown trigger collects the axum server task
   with join Ok within 5 s.

## Measured results

Command (new test, 3× consecutive after the final code state):

```
cargo test -p wstp-experimental --features engineio-client \
  --test websocket_termination websocket_transport_normal_data_then_server_initiated_termination -- --exact
```

- run 1: ok. 1 passed; 0 failed; finished in 0.06s — `server echo task
  exit: CleanEof` observed on the repeat runs below
- run 2 (--nocapture): ok. 1 passed; 0 failed; finished in 0.06s —
  observed `server echo task exit: CleanEof`
- run 3 (--nocapture): ok. 1 passed; 0 failed; finished in 0.06s —
  observed `server echo task exit: CleanEof`

**PASS 3/3 / 実測.** All five contract items held in all three runs:
the client stream observed a clean EOF (Ok(0)) on the server-initiated
close_notify without any prior client write shutdown; the client-side
pump-conflation defect (standing NOT PASS on the client-initiated
direction) does not affect this direction. Same result as the polling
transport (docs/results/R42/POLLING_SERVER_INITIATED_CLOSE_EVIDENCE.md).

Whole-target state (same command without `--exact`, one run):

- 2 passed (new server-initiated test + `websocket_transport_server_task_collection`),
  1 failed: `websocket_transport_normal_data_then_termination` — the
  standing client-initiated NOT PASS (client=ConnectionLost
  "peer closed connection without sending TLS close_notify",
  server=CleanEof), unchanged and not repeated as new work.

Local regressions (final code state):

- `cargo test -p wstp-experimental --lib`: 32 passed / 0 failed.
- `cargo test -p wstp-experimental --features engineio-client --lib`: 36 passed / 0 failed.
- `cargo test -p wstp-experimental --test gateway_relay`: 7 passed / 0 failed (33.27s).
- `cargo clippy --locked -p wstp-experimental --features engineio-client --test websocket_termination`: exit 0 for the test target (only the 2 pre-existing "very complex type" warnings in the lib, untouched); clippy default/engineio-client `--lib`: exit 0 with pre-existing warnings only.
- `rustfmt --edition 2021 --check wstp/tests/websocket_termination.rs`: clean.

## Interpretation (bounded to what was measured)

- The server-initiated close direction satisfies the normal
  termination contract at the actual WebSocket transport: data
  integrity, client clean EOF, client standard close, per-connection
  task clean exit, and post-connection axum server task collection
  all held within the finite deadlines in 3/3 runs.
- Measured difference vs Polling: none in contract outcome — both
  transports PASS the same five items in this direction (0.06–0.07s
  per run each). The measured per-run elapsed time is at test-harness
  resolution and is not a transport performance comparison.
- This does NOT change the standing client-initiated NOT PASS item on
  either transport (client write shutdown terminates the receive path
  before the server close_notify arrives). The pump-selection fix
  candidate remains unapplied and is an owner decision
  (`ADAPTER_TERMINATION_CONTRACT.md` §4,
  `CLIENT_LIFECYCLE_NORMAL_TERMINATION.md` §4).
- The 15 s outer timeout is the whole-test deadline; the 5 s values
  are per-item deadlines, not measured elapsed times (measured runs
  completed in 0.06s each).
- No claim is made about large payloads, real WAN conditions, or
  resource-release bounds beyond the 5 s task-join deadlines actually
  measured.
