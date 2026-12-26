# R42 polling transport normal termination evidence

Purpose: record the outcome of the single item requested by the latest PR #2 dot review: the normal termination contract of the actual polling transport (Engine.IO polling transport over loopback TCP), the relay-path unit record (kept from the previous iteration), and the recorded results of the small-payload (1MiB) local regression (existing evidence).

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
- Contract:
  - Normal data exchange: the client sends b"ping" over the polling transport; the echo handler returns b"ping" (data completeness).
  - After the exchange, the client half-closes its write side (`tls.shutdown()`).
  - The client stream must not return further data after the echoed data was consumed; the observed close is either a clean EOF (Ok(0)) or a connection error (the server side dropped the connection).
  - The server-side per-connection task joins Ok within a bounded deadline (5s).
- Result: 1 passed; 0 failed (1 run).
- Verified boundary: via the actual polling transport, normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side task joins Ok (clean resource release) within 5s.
- Observed detail: after the client write half-close, the client stream read returned a connection error (peer closed connection without TLS close_notify) rather than a clean EOF (Ok(0)), because the server-side echo handler task ended by dropping the connection. The test accepts either a clean EOF (Ok(0)) or a connection error as "no further data".

## Small-payload local regression (1MiB) via the no-Yamux polling transport

- Source: `docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md`, section "no-Yamux polling relay (managed echo target, /tmp small payload)" (manual server/front on 127.0.0.1:18781/18782, payload dir /tmp/scratchpad/r42_lp/small).
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.18s).
- Interpretation: data completeness for a small payload via the polling transport (content SHA match); peer close (full_eof) is not propagated within the observed window (known open item for the no-Yamux polling path; the direct TCP path propagates full_eof).

## Interpretation

- Confirmed boundaries (actual polling transport, Engine.IO Polling over loopback TCP): normal data exchange (ping echo) is complete; after the client write half-close, no further data follows the consumed echo; the server-side per-connection task joins Ok (clean resource release) within a 5s deadline.
- Unconfirmed boundaries: the client stream did not observe a clean TLS EOF (Ok(0)) in this run; it observed an abrupt connection close (UnexpectedEof). Graceful client-facing EOF propagation at the TLS layer remains unconfirmed.
- The 64MiB no-Yamux mismatch remains unresolved (not treated as proven product corruption).
