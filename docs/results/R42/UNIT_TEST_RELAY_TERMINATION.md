# R42 relay termination unit test (no-Yamux polling relay path)

Purpose: record the small deterministic local unit tests for the normal termination processing of the no-Yamux polling relay path (serve `--mode relay`, `RelayKind::Raw` → `relay_bidirectional`), distinguishing normal data send/receive from the EOF/resource-release state.

## Test (`wstp/src/relay.rs`, `relay::tests`)

- New: `relay_bidirectional_one_way_half_close_keeps_task_pending`
- New: `relay_bidirectional_normal_data_receive_eof_task_join`
- Existing: `relay_bidirectional_one_way_half_close_keeps_reverse_open`, `relay_bidirectional_one_way_abnormal_cancels_reverse`

## Observed behavior (`cargo test -p wstp-experimental --lib relay_bidirectional`: 4 passed; full `--lib`: 30 passed; new tests stable over 3 runs)

Existing tests (one-way half-close semantics):

- Normal data A -> B (ping) and B -> A (pong) delivered in both directions.
- Half-closing only the a -> b direction (A EOF) stops only that direction; the reverse b -> a direction still delivers ("after").
- While only the a -> b direction is half-closed, the relay task stays pending (`JoinHandle::is_finished() == false`): the reverse direction is still open, so the direction tasks and the relay task have not been released.
- After half-closing the b -> a direction too, both direction tasks end and the relay task finishes with Ok (clean resource release).

New test (`relay_bidirectional_normal_data_receive_eof_task_join`):

- Normal data A -> B (ping) and B -> A (pong) delivered in both directions (data completeness).
- After the normal data exchange, the relay task stays pending (no EOF yet).
- After half-closing both write sides, the receive side of B (dc_read) observes EOF (0 bytes) only after the A -> B data was consumed; ba_read likewise after B -> A data.
- The relay task joins Ok within a finite deadline (clean resource release).
- Each receive-side EOF observation (dc_read/ba_read) and the relay task join has its own 5s deadline; the preceding data exchange (write/read_exact/shutdown) operations are not bounded by that deadline.

## Interpretation

- The relay-level half-close semantics are: one direction's clean EOF does not terminate the transport stream (the reverse direction stays open), and the relay task finishes only after both sides half-close.
- The new test additionally characterizes the clean normal termination: after both directions' data is fully received, the peer receive sides observe EOF, and the relay task joins Ok.
- Confirmed boundaries (relay path, mode "relay", RelayKind::Raw): normal data send/receive in both directions (ping/pong) is complete; after half-closing both write sides, the receive sides (dc_read/ba_read) observe EOF (0 bytes) only after the data was consumed; the relay task joins Ok (clean resource release) after both sides half-close.
- Unconfirmed boundaries: client-facing peer-close propagation through the actual no-Yamux polling transport is not established by these PipeStream unit tests (the EVIDENCE docs record full_eof_timeout for the polling/WS paths).

## Changes in this iteration

- `docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md`: payload ID correction (t64 -> p0, t_recon -> p1).
- `wstp/src/relay.rs`: new unit tests `relay_bidirectional_one_way_half_close_keeps_task_pending` and `relay_bidirectional_normal_data_receive_eof_task_join` (test-only; no product code change).
