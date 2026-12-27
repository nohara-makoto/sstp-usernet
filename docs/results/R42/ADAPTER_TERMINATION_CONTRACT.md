# R42 shared adapter termination contract — organization + unit measurements (review 8119989752)

Scope of this record (per dot review 8119989752, report 8119975645, HEAD 43654e8):

- no new real-network tests; no product code change (test-only diff in `wstp/src/adapter.rs`);
- confirm the shared adapter's existing unit tests and design notes for the normal
  application termination contract, and organize whether write completion,
  read completion, and normal full task release can be handled separately;
- run one previously-unmeasured existing unit regression over a safe in-memory
  ordinary bidirectional data exchange, with a finite deadline;
- minimally supplement the existing unit fixture with one test-only observation.

## 1. Standard normal-use termination contract, by layer (read from unmodified upstream docs + code)

| Layer | Documented/implemented normal termination |
| --- | --- |
| rustls 0.23 (unmodified) | `send_close_notify` queues a close_notify warning alert; a stream that ends without close_notify is reported as the documented error `peer closed connection without sending TLS close_notify` (UNEXPECTED_EOF_MESSAGE), not a clean EOF. |
| tokio-rustls 0.26 (unmodified) | `AsyncWrite::poll_shutdown` sends close_notify, then forwards `poll_shutdown` to the underlying IO. |
| `PipeStream` adapter (`wstp/src/adapter.rs`, product) | `poll_shutdown` = complete any pending write → set `write_closed` → drop `tx` (the peer observes EOF only after all queued messages) → fire `shutdown_notify` (the SAME `Notify` that `Drop` fires) → with `drained`, wait for the outbound pump to finish emitting every frame before reporting Ok. |
| default client receive pump (`wstp/src/engine_client.rs`, product) | biased `select!` on `shutdown_notify` → returns on write shutdown AND on Drop (conflated). The drop-watch alternative (`subscribe_drop`) is armed only under `engineio-fork` + `WSTP_EXPLICIT_WS_DISCONNECT` (R40.6/R40.8 note: "Never infer a full close from write EOF alone"). |

## 2. Can write completion / read completion / full task release be handled separately?

At the adapter data plane: **yes** — the three concerns have distinct mechanisms,
and the adapter already owns a signal that separates write shutdown from full release:

| Concern | Adapter mechanism | Existing unit test (`adapter::tests`) | Measured in R42 before this round? |
| --- | --- | --- | --- |
| Write completion | `poll_flush`; `poll_shutdown` completes the pending write, drops `tx`, and (with `drained`) waits for outbound emission | `poll_shutdown_waits_for_pump_drain` | only inside aggregate `--lib: 30 passed` |
| Read completion | inbound channel close → EOF strictly after all queued messages; no dependency on the LOCAL write side's shutdown | `pipe_shutdown_drains_then_eof_and_write_fails`, `pipe_shutdown_flushes_pending_write_before_eof` | aggregate only; individually measured this round (§3.1) |
| Full task release | `Drop` fires `shutdown_notify` AND closes the drop watch; write shutdown fires `shutdown_notify` but leaves the drop watch alive | `full_drop_signal_survives_write_shutdown` (watch separation), `pipe_drop_notifies_shutdown` | aggregate only |

The conflation is therefore NOT in the adapter data plane: it is in the default
receive-pump selection. The pump selects the single `shutdown_notify`, which
`poll_shutdown` and `Drop` fire identically, so a local write half-close
terminates the receive path even though queued peer data and the peer's
close_notify must still be readable. This matches the localization in report
8119975645 and is now directly unit-observed (§3.2).

Which layer observes the standard contract reliably:

- Adapter data plane (queued-data-before-EOF; read path independent of local
  write shutdown): unit-measured, PASS (§3.1, §3.2).
- Default receive pump: conflation unit-measured (§3.2); this layer cannot
  observe "peer close_notify arriving after our write EOF" in the default build.
- rustls: clean EOF requires the close_notify record; its documented absence
  produces UnexpectedEof — consistent with the standing transport-fixture
  FAIL records (not re-run this round, per review).

## 3. Measured this round (finite deadlines; commands and results)

### 3.1 Chosen unmeasured existing unit regression

`adapter::tests::pipe_shutdown_flushes_pending_write_before_eof` — in-memory
bounded bidirectional `PipeStream::pair`, ordinary data, asserting the full
write-completion → delivery → clean-EOF ordering (shutdown stays Pending while
a write is pending; the pending write is flushed and delivered; the peer then
observes a clean EOF). Never individually recorded in R42 before this round
(prior records only covered the `relay_bidirectional_*` set plus the aggregate
`--lib: 30 passed`).

Command:

```
timeout 120 cargo test -p wstp-experimental --lib \
  adapter::tests::pipe_shutdown_flushes_pending_write_before_eof -- --exact
```

Result: `1 passed; 0 failed; finished in 0.00s` — **PASS**. This is the
adapter-layer miniature of the normal termination contract: a write-side
shutdown does not truncate the peer read path; data is fully delivered and only
then a clean EOF appears.

### 3.2 Minimal test-only observation supplement (new unit test)

`adapter::tests::write_shutdown_wakes_shutdown_notify_while_read_side_alive`
(test-only; no product change) measures the conflation point directly:

1. a registered `shutdown_notify` waiter is woken by a write-side
   `shutdown().await` within 1 s (the same `Notify` that `Drop` fires);
2. at that moment the peer read path is still alive: the queued data is
   delivered first and only then a clean EOF appears.

This provides the independent unit-level observation that was missing for the
causation chain in report 8119975645 (transport fixtures → shared adapter →
default receive pump → documented rustls UnexpectedEof).

Command (run 3×, stability):

```
timeout 90 cargo test -p wstp-experimental --lib \
  adapter::tests::write_shutdown_wakes_shutdown_notify_while_read_side_alive -- --exact
```

Result: `1 passed; 0 failed; finished in 0.05s` × 3 — **PASS 3/3**.

### 3.3 Local regression after the change

- `cargo test -p wstp-experimental --lib` → **31 passed; 0 failed** (30 existing + 1 new).
- `rustfmt --edition 2021 --check wstp/src/adapter.rs` → clean.
- `cargo clippy --locked -p wstp-experimental --all-targets` → pre-existing
  compile errors in two integration test targets, identical at baseline
  43654e8 (verified in a dedicated worktree with a separate target dir):
  - `tests/gateway_relay.rs` E0061: `handle_stream_with_gateway` now takes 6
    arguments but the test passes 5 (stale test target);
  - `tests/fuzz_smoke.rs` E0433: `crate::relay::RelayLimits` does not exist in
    the integration-test crate root.
  These are NOT caused by this round's change and are not fixed here (outside
  the review item). Recorded as a candidate next work item: repair both test
  targets (test-only) and re-run them as ordinary local regressions.

## 4. Hypothetical product change — contract, layer, compatibility impact (NOT performed)

The review requires showing, before any product change: the standard normal-use
contract, which layer can observe it reliably, and the impact on existing
compatibility. Analysis only; no product code was changed this round.

- Candidate change: the default inbound pump selects the drop watch
  (`subscribe_drop`, full close) instead of `shutdown_notify`.
- Contract kept: the adapter data plane already delivers queued data before EOF
  and keeps the read path open across a local write shutdown (§3.1, §3.2), so
  the peer's close_notify would remain readable after our write EOF and rustls
  could report a clean EOF — the same behavior the fork experiment implements.
- Layer touched: only the pump wiring in `wstp/src/engine_client.rs`; adapter
  public API and the outbound pump need no change (the outbound drain is
  triggered by `tx` drop through the channel; `shutdown_notify` only
  accelerates it; the drain backstop is unchanged).
- Compatibility impact: the receive pump and transport would live from
  write-half-close until actual `PipeStream` Drop (or transport end) instead of
  exiting at write shutdown. Sessions that half-close and wait for the peer
  would hold pump/transport resources longer; task/FD reclamation timing moves
  to Drop. R40.6/R40.8 measured this alternative under `engineio-fork`
  (reverse bytes released only after shutdown; disconnect status OK/ERR/TIMEOUT),
  so evidence exists, but adopting it in the default build changes session task
  lifetime and is an owner decision — per review, no immediate product
  termination-condition change.
- Existing compatibility if adopted: all 31 lib unit tests are unaffected
  (they assert adapter data-plane semantics, not pump selection); the two
  transport fixture FAILs would need one re-measurement each, on owner
  approval, to confirm client clean EOF becomes PASS.

## 5. Unresolved / not done

- Client-side clean EOF after a write half-close: **NOT PASS** (standing
  transport measurements from previous rounds; not re-run, per review).
- No product code change; no change to any termination condition.
- Pre-existing broken integration test targets (`gateway_relay`, `fuzz_smoke`)
  recorded in §3.3; repair deferred as next-item candidate.
- Old 64MiB mismatch, Yamux isolation, and the repeated transport-fixture FAILs:
  intentionally not re-investigated this round, per review.

## 6. Files

- `wstp/src/adapter.rs`: one new test-only unit test
  (`write_shutdown_wakes_shutdown_notify_while_read_side_alive`, +56 lines with
  doc comment); rustfmt-clean; no product-code diff.
- this document.
