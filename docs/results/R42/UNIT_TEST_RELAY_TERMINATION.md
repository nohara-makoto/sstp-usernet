# R42 relay termination unit test (no-Yamux polling relay path)

Purpose: record the small deterministic local unit test for the normal termination processing of the no-Yamux polling relay path (serve `--mode relay`, `RelayKind::Raw` → `relay_bidirectional`), distinguishing normal data send/receive from the EOF/resource-release state.

## Test (`wstp/src/relay.rs`, `relay::tests`)

- New: `relay_bidirectional_one_way_half_close_keeps_task_pending`
- Existing: `relay_bidirectional_one_way_half_close_keeps_reverse_open`, `relay_bidirectional_one_way_abnormal_cancels_reverse`

## Observed behavior (`cargo test -p wstp-experimental --lib relay_bidirectional`: 3 passed; full `--lib`: 29 passed)

- Normal data A -> B (ping) and B -> A (pong) delivered in both directions.
- Half-closing only the a -> b direction (A EOF) stops only that direction; the reverse b -> a direction still delivers ("after").
- While only the a -> b direction is half-closed, the relay task stays pending (`JoinHandle::is_finished() == false`): the reverse direction is still open, so the direction tasks and the relay task have not been released.
- After half-closing the b -> a direction too, both direction tasks end and the relay task finishes with Ok (clean resource release).

## Interpretation

- The relay-level half-close semantics are: one direction's clean EOF does not terminate the transport stream (the reverse direction stays open), and the relay task finishes only after both sides half-close.
- This unit test characterizes the relay path used by the no-Yamux polling relay (mode "relay", RelayKind::Raw). It does not by itself establish the client-facing peer-close propagation observed in the EVIDENCE docs (full_eof_timeout for the no-Yamux polling path); that observation is unchanged.

## Changes in this iteration

- `docs/results/R42/EVIDENCE_64M_NOYAMUX_COMPARISON.md`: payload ID correction (t64 -> p0, t_recon -> p1).
- `wstp/src/relay.rs`: new unit test `relay_bidirectional_one_way_half_close_keeps_task_pending` (test-only; no product code change).
