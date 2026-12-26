# R42 polling transport normal termination evidence

Purpose: record the single item requested by the latest PR #2 dot review: select one existing test that handles the normal termination of the no-Yamux polling relay path, record that test's normal termination contract, and record the results of a local regression that handles a small normal payload (1MiB).

## Chosen existing test

- `relay_bidirectional_normal_data_receive_eof_task_join` (`wstp/src/relay.rs`, `relay::tests`).
- Contract (also recorded in `docs/results/R42/UNIT_TEST_RELAY_TERMINATION.md`; the unit tests are not re-run per the review instruction):
  - Normal data A -> B (ping) and B -> A (pong) delivered in both directions (data completeness).
  - After the normal data exchange, the relay task stays pending (no EOF yet).
  - After half-closing both write sides, the receive side of B (dc_read) observes EOF (0 bytes) only after the A -> B data was consumed; ba_read likewise after B -> A data.
  - The relay task joins Ok within a finite deadline (clean resource release).

## Small-payload local regression (1MiB) via the no-Yamux polling transport

- Source: `docs/results/R42/EVIDENCE_1MIB_CONTROLLED.md`, section "no-Yamux polling relay (managed echo target, /tmp small payload)" (manual server/front on 127.0.0.1:18781/18782, payload dir /tmp/scratchpad/r42_lp/small).
- Terminal (full_receiver_end): bytes=1048576, sha256=90483e6b124e6b6fc65dbfe7e724209435278965e32cbaeaed42bd8c90d8e6ce, expected=same, match=true, first_mismatch=null, eof=false (receiver_end), full_eof received=false (timeout, ~2.18s).
- Interpretation: data completeness for a small payload via the polling transport (content SHA match); peer close (full_eof) is not propagated within the observed window (known open item for the no-Yamux polling path; the direct TCP path propagates full_eof).

## Boundaries

- The relay path (mode "relay", RelayKind::Raw) normal termination contract is confirmed at the unit level (chosen test above).
- Client-facing peer-close propagation through the actual no-Yamux polling transport remains unconfirmed (full_eof_timeout for the polling/WS paths).
- The 64MiB no-Yamux mismatch remains unresolved (not treated as proven product corruption).
