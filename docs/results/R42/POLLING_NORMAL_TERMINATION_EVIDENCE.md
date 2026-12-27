# R42 polling transport normal termination evidence

Purpose: record the outcome of the latest PR #2 dot review items: the normal termination contract of the actual polling transport (Engine.IO polling transport over loopback TCP), the independent server task collection test (axum server task join via the standard graceful shutdown mechanism), the relay-path unit record (kept from the previous iteration), and the recorded results of the small-payload (1MiB) local regression (existing evidence).

## Correction of the previous record

- The previously chosen test (`relay_bidirectional_normal_data_receive_eof_task_join`, `wstp/src/relay.rs`, `relay::tests`) is a PipeStream relay unit test for the relay path (mode "relay", RelayKind::Raw). It does not exercise the actual polling transport; the dot review rejected treating it as the polling transport test and did not accept quoting the past 1MiB measurement as a new result.
- No existing test covers the actual polling transport's normal send/receive and normal termination (searched: `custom_path_polling`, `engineio_polling_transport_rpk_echo`, `udp_over_engineio_polling`, and the interop shell scripts; none assert termination/EOF behavior).

## Relay-path unit record (PipeStream, mode "relay", RelayKind::Raw)

- Test: `relay_bidirectional_normal_data_receive_eof_task_join` (`wstp/src/relay.rs`, `relay::tests`). Contract (also recorded in `docs/results/R42/UNIT_TEST_RELAY_TERMINATION.md`; the unit tests are not re-run per the review instruction):
  - Normal data A -> B (ping) and B -> A (pong) delivered in both directions (data completeness).
  - After the normal data exchange, the relay task stays pending (no EOF yet).
  - After half-closing both write sides, the receive side of B (dc_read) observes EOF (0 bytes) only after the A -> B data was consumed; ba_read likewise after B -> A data.
  - The relay task joins Ok within a finite deadline (clean resource release).

## New test (actual polling transport)

- Test: `polling_transport_normal_data_then_termination` (`wstp/tests/polling_termination.rs`)
- Command: `cargo test -p wstp-experimental --features engineio-client --test polling_termination`
- Contract (test-only fixture; no product runtime change):
  - Normal data exchange: the client sends b"ping" over the polling transport; the echo handler returns b"ping" (data completeness).
  - After the exchange, the client half-closes its write side (`tls.shutdown()`).
  - Observation: the client stream must not return further data after the echoed data was consumed.
  - Observation: the server-side echo handler task distinguishes a clean TLS EOF (read Ok(0)) from a connection error (read Err), and checks each echo write_all/flush result (a failure fails the task).
  - Observation: the server-side per-connection task joins Ok within a bounded deadline (5s).
  - Normal termination contract (pass condition): both the client stream and the server-side echo handler task must observe a clean EOF (Ok(0)) after the half-close; the test fails unless both clean EOFs are observed (the observed values are reported together in the final assertion message).
  - The whole test has a finite overall deadline (15s).
- Result (refined fixture; latest run): the test still fails the normal termination contract. Verified boundary holds: normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joined Ok with exit CleanEof. The client clean EOF (Ok(0)) is not observed, so the contract assertion fails (panic message reports both observed values).
- Verified boundary: via the actual polling transport, normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joins Ok (clean resource release) within 5s; the server-side echo handler task exit was CleanEof.
- Observed detail: the observed close reasons were client=ConnectionLost (the client stream read returned an error, not Ok(0)) and server=CleanEof (the server side observed a clean TLS EOF, Ok(0)). The client stream read error was: "peer closed connection without sending TLS close_notify: https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof".

## Server task collection test (independent local test)

- Test: `polling_transport_server_task_collection` (`wstp/tests/polling_termination.rs`)
- Command: `cargo test -p wstp-experimental --features engineio-client --test polling_termination polling_transport_server_task_collection`
- Fixture change (test-side only): the Engine.IO polling test server is now started by a shared helper `start_polling_test_server()` (`wstp/tests/polling_termination.rs`). The axum server task is spawned with axum's standard graceful shutdown mechanism: `axum::serve(listener, app).with_graceful_shutdown(...)`, with the trigger provided by a `tokio::sync::oneshot` sender stored in the returned server handle.
- Contract (independent local test; no client connection, no data exchange):
  - Without any client connection, trigger the axum server graceful shutdown via the stored sender.
  - The axum server task must join Ok within a bounded deadline (5s).
- Result (latest run): PASS (1 passed; 0 failed; 0 ignored). Stable across repeated runs (3 consecutive runs; each finished in ~0.00s). The server task joined Ok immediately after the shutdown trigger, without any client connection or data exchange.

## Small-payload local regression (1MiB) via the no-Yamux polling transport

- Source: `docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md`, section "no-Yamux polling relay (managed echo target, /tmp small payload)" (manual server/front on 127.0.0.1:18781/18782, payload dir /tmp/scratchpad/r42_lp/small).
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.18s).
- Interpretation: data completeness for a small payload via the polling transport (content SHA match); peer close (full_eof) is not propagated within the observed window (known open item for the no-Yamux polling path; the direct TCP path propagates full_eof).

## Interpretation

- Confirmed boundaries (actual polling transport, Engine.IO Polling over loopback TCP): normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joins Ok (clean resource release) within the 5s deadline; the server-side echo handler task exit was CleanEof; the client stream observed a connection error (ConnectionLost).
- Unachieved (not achieved): the normal termination contract requires a clean EOF (Ok(0)) on both the client stream and the server-side echo handler task. The client did not observe a clean EOF (Ok(0)) in this run (connection error instead), so the contract assertion does not hold; the clean client-facing EOF remains unachieved. The server-wide (axum serve task) cleanup is observed by the separate server task collection test (axum task joined Ok within the deadline), not by the normal termination contract test.
- The 64MiB no-Yamux mismatch remains unresolved (not treated as proven product corruption).
