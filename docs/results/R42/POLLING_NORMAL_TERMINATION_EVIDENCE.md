# R42 polling transport normal termination evidence

Purpose: record the outcome of the latest PR #2 dot review items: the normal termination contract of the actual polling transport (Engine.IO polling transport over loopback TCP), the independent server task collection test (axum server task join via the standard graceful shutdown mechanism), the relay-path unit record (kept from the previous iteration), the independent normal data exchange regression (existing test `engineio_polling_transport_rpk_echo`), and the recorded results of the small-payload (1MiB) local regression (existing evidence).

## Correction of the previous record

- The previously chosen test (`relay_bidirectional_normal_data_receive_eof_task_join`, `wstp/src/relay.rs`, `relay::tests`) is a PipeStream relay unit test for the relay path (mode "relay", RelayKind::Raw). It does not exercise the actual polling transport; the dot review rejected treating it as the polling transport test and did not accept quoting the past 1MiB measurement as a new result.
- No existing test covers the actual polling transport's normal send/receive and normal termination together (searched: `custom_path_polling`, `engineio_polling_transport_rpk_echo`, `udp_over_engineio_polling`, and the interop shell scripts; none assert termination/EOF behavior; data-exchange-only regressions are recorded separately below).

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
  - Scope note: the axum server task (started via `start_polling_test_server()` with the standard graceful shutdown mechanism) is not joined in this test; no shutdown trigger is sent.
- Result (refined fixture; latest run): the test still fails the normal termination contract. Verified boundary holds: normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joined Ok with exit CleanEof. The client clean EOF (Ok(0)) is not observed, so the contract assertion fails (panic message reports both observed values).
- Verified boundary: via the actual polling transport, normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joins Ok (clean resource release) within 5s; the server-side echo handler task exit was CleanEof.
- Observed detail: the observed close reasons were client=ConnectionLost (the client stream read returned an error, not Ok(0)) and server=CleanEof (the server side observed a clean TLS EOF, Ok(0)). The client stream read error was: "peer closed connection without sending TLS close_notify: https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof".

## Normal termination procedure comparison and fixture correction (review 8119555882)

Comparison of the documented normal connection termination procedure against the test echo handler's normal-termination processing (upstream libraries, unmodified):

- rustls: `send_close_notify` "Queues a close_notify warning alert to be sent ... This informs the peer that the connection is being closed" (rustls-0.23.x `src/common_state.rs`); a stream that ends without close_notify is reported with the documented error "peer closed connection without sending TLS close_notify" (rustls `src/conn.rs` `UNEXPECTED_EOF_MESSAGE`).
- tokio-rustls 0.26.x: `AsyncWrite::poll_shutdown` sends close_notify and then forwards poll_shutdown to the underlying IO (`src/client.rs` / `src/server.rs`).
- Previous fixture processing (clear fixture-side difference): the echo handler exited on read Ok(0) and dropped the inner TLS stream without any server-side shutdown, i.e. it never sent its own close_notify. Under the documented procedure the peer (client) then necessarily observes the UnexpectedEof error, not a clean EOF.
- Fixture correction (test-side only, minimal): on the clean-EOF path the echo handler now performs the standard server-side TLS shutdown (`tls.shutdown().await`, result checked) before returning, so the server close_notify is sent through the adapter. `rustfmt --edition 2021 --check` on the two fixture files: clean.

Result (latest run, after the fixture correction; one bounded run each transport):

- Command: `cargo test -p wstp-experimental --features engineio-client --test polling_termination polling_transport_normal_data_then_termination`
- Result: FAILED (0 passed; 1 failed; finished in 0.06s). Observed close reasons: client=ConnectionLost, server=CleanEof. The client stream read error is still "peer closed connection without sending TLS close_notify: ...unexpected-eof".

New localization (code-path reading, consistent with all observations):

- The server-side close_notify IS emitted: the echo handler's `tls.shutdown()` returned Ok, and `PipeStream::poll_shutdown` returns Ok only after the server outbound pump reported drain completion, which happens only after `emit_binary` accepted the frame (wstp/src/adapter.rs poll_shutdown; wstp/src/engine_server.rs outbound pump). The handler task joined Ok with exit CleanEof.
- The client's close_notify was delivered (the server observed CleanEof, i.e. it processed the client's close_notify record).
- The remaining difference is on the client side of the adapter: tokio-rustls forwards poll_shutdown to the client `PipeStream`, whose `poll_shutdown` fires the same `shutdown_notify` as `Drop` (wstp/src/adapter.rs), and the default-build client inbound pump exits on that notification (wstp/src/engine_client.rs inbound task). The client's own write-side shutdown therefore terminates its receive path before the server's close_notify can arrive; the subsequent read observes the closed inbound channel and rustls reports the documented UnexpectedEof.
- This matches the product's own recorded design note ("Never infer a full close from write EOF alone"; the receive-survives-write-close alternative exists only behind the experimental `engineio-fork` + `WSTP_EXPLICIT_WS_DISCONNECT` path, R40.8).
- Conclusion: with the corrected fixture the clean client EOF (Ok(0)) after a client write half-close remains NOT PASS / 実測, now localized to the client adapter's write-shutdown semantics (product code; not changed in this test-side iteration). The earlier state where the fixture echo handler never sent close_notify was a real deviation from the documented procedure but was not sufficient to explain the observation. A server-initiated-close control (no client write shutdown) was not run this iteration (not attempted; separate decision needed because it exercises a different contract).

## Server task collection test (independent local test)

- Test: `polling_transport_server_task_collection` (`wstp/tests/polling_termination.rs`)
- Command: `cargo test -p wstp-experimental --features engineio-client --test polling_termination polling_transport_server_task_collection`
- Fixture change (test-side only): the Engine.IO polling test server is now started by a shared helper `start_polling_test_server()` (`wstp/tests/polling_termination.rs`). The axum server task is spawned with axum's standard graceful shutdown mechanism: `axum::serve(listener, app).with_graceful_shutdown(...)`, with the trigger provided by a `tokio::sync::oneshot` sender stored in the returned server handle.
- Contract (independent local test; no client connection, no data exchange):
  - Without any client connection, trigger the axum server graceful shutdown via the stored sender.
  - The axum server task must join Ok within a bounded deadline (5s).
- Result (latest run): PASS (1 passed; 0 failed; 0 ignored). Stable across repeated runs (3 consecutive runs; each finished in ~0.00s). The server task joined Ok immediately after the shutdown trigger, without any client connection or data exchange.
- Limitation of the standard server processing record: the fixture spawns the axum server task with the serve future's return value discarded (`let _ = axum::serve(listener, app).with_graceful_shutdown(...).await;`), so the task join Ok does not prove that the axum serve future itself succeeded.

## Server task processing scope (axum server task)

- The connection test (`polling_transport_normal_data_then_termination`) does not send the shutdown trigger, so the axum server task is not joined in that test.
- Scope of the server task processing record:
  - Connection test: only the per-connection echo handler task join is verified (join Ok within the 5s deadline, exit CleanEof).
  - No-connection test (`polling_transport_server_task_collection`): the axum server task join Ok within a bounded deadline (5s) after the shutdown trigger is verified, with no client connection and no data exchange.
- Limitation of the standard server processing record: the fixture spawns the axum server task with the serve future's return value discarded (`let _ = axum::serve(listener, app).with_graceful_shutdown(...).await;`), so the join Ok of the task does not prove that the axum serve future itself succeeded.

## Independent normal data exchange regression (existing test `engineio_polling_transport_rpk_echo`)

- Test: `engineio_polling_transport_rpk_echo` (`wstp/tests/engineio_rpk.rs`, `run_transport(ClientTransport::Polling, "polling")`)
- Command: `cargo test -p wstp-experimental --features engineio-client --test engineio_rpk engineio_polling_transport_rpk_echo`
- Payload (ordinary, deterministic): 5000 bytes; byte i = (i % 251).
- Expected: the echo payload equals the sent payload byte-for-byte; the inner TLS version is TLSv1_3.
- Actual: the echo payload received equals the sent payload (echo payload mismatch assertion passed); data completeness confirmed.
- End result: PASS (1 passed; 0 failed; 1 filtered out). Finished in ~0.06s.
- Data completeness: PASS (this run). Normal EOF: not observed (the test performs no half-close and asserts no termination/EOF), so normal EOF is not verified by this test.

## Small-payload local regression (1MiB) via the no-Yamux polling transport

- Source: `docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md`, section "no-Yamux polling relay (managed echo target, /tmp small payload)" (manual server/front on 127.0.0.1:18781/18782, payload dir /tmp/scratchpad/r42_lp/small).
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.18s).
- Interpretation: data completeness for a small payload via the polling transport (content SHA match); peer close (full_eof) is not propagated within the observed window (known open item for the no-Yamux polling path; the direct TCP path propagates full_eof).

## Interpretation

- Confirmed boundaries (actual polling transport, Engine.IO Polling over loopback TCP): normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joins Ok (clean resource release) within the 5s deadline; the server-side echo handler task exit was CleanEof; the client stream observed a connection error (ConnectionLost).
- Unachieved (not achieved): the normal termination contract requires a clean EOF (Ok(0)) on both the client stream and the server-side echo handler task. The client did not observe a clean EOF (Ok(0)) in this run (connection error instead), so the contract assertion does not hold; the clean client-facing EOF remains unachieved. The server-wide (axum serve task) cleanup is observed by the separate server task collection test (axum task joined Ok within the deadline), not by the normal termination contract test (the connection test does not join the axum server task; see "Server task processing scope").
- The 64MiB no-Yamux mismatch remains unresolved (not treated as proven product corruption).
