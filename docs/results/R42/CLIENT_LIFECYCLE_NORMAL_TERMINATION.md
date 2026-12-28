# R42 default client lifecycle at normal application termination (review 8120654597)

Scope of this record (per dot review 8120654597, report 8120639565, baseline HEAD 6cd284e):

- organize, within existing design notes / implementation / normal regressions, the
  default client-side lifecycle design at normal application termination: the
  contract the default build should maintain (write completion, received-data
  consumption, final release) and its consistency with the existing termination
  paths;
- run exactly ONE new unit fixture that observes normal release within a finite
  time, against the resource-retention-extension concern raised for the
  candidate pump selection; record data consumption and final release as
  separate observations; respect existing mechanisms;
- present the product fix only as a minimal candidate (not applied; no default
  termination-condition change on hypothesis alone).

No product code was changed this round. The only source diff is one test-only
unit fixture in `wstp/src/engine_client.rs`.

## 1. The contract the default build should maintain at normal termination

Three concerns, the existing mechanism for each, and where each is already
unit-measured:

| Concern | Existing mechanism (product, unchanged) | Existing evidence |
| --- | --- | --- |
| Write completion | `PipeStream::poll_shutdown`: complete pending write → drop `tx` → fire `shutdown_notify` → wait on the bounded `drained` oneshot filled by the outbound pump (drain backstop aborts after `OUTBOUND_DRAIN_GRACE` = 5 s; R17: no retry of ambiguous frames) | `adapter::tests::poll_shutdown_waits_for_pump_drain`, `pipe_shutdown_flushes_pending_write_before_eof` (R42, PASS) |
| Received-data consumption | Inbound pump forwards peer frames (size-checked; oversized input is fail-closed) into the inbound channel until its selected close signal; the adapter data plane delivers all queued inbound data before EOF and keeps the read path alive across the local write shutdown | `adapter::tests` set + `half_closed_writer_still_receives_reverse_data_then_clean_eof` (reviews 8119989752 / 8120358284, PASS) |
| Final release | `PipeStream::Drop` fires `shutdown_notify` (legacy waiters) AND closes the drop watch (`subscribe_drop`); watch close is latched, so a Drop landing between pump iterations cannot be lost; outbound drain backstop bounds the outbound pump | `full_drop_signal_survives_write_shutdown`, `pipe_drop_notifies_shutdown` (standing, PASS); new fixture below adds the pump-task release observation |

Existing termination paths for the client (`wstp/src/engine_client.rs`, product):

1. application write shutdown (`poll_shutdown`) — outbound pump drains (bounded),
   and the inbound pump exits **today** because it selects the conflated
   `shutdown_notify`;
2. `PipeStream` Drop — `shutdown_notify` + drop-watch close;
3. transport end (`pump_client.next()` → `None`/`Err`) — pump returns;
4. oversized inbound frame — fail-closed pump exit;
5. outbound drain backstop — pump abort after the 5 s grace;
6. session cancellation token (abnormal/parent cancel) — out of scope here.

The single gap between the current default wiring and the contract above: the
inbound pump selects the same `shutdown_notify` that `poll_shutdown` and `Drop`
both fire (unit-observed in review 8119989752), so path 1 ends received-data
consumption early. The only adapter signal separating path 1 from path 2 — the
drop watch, per the R40.6/R40.8 design note "Never infer a full close from
write EOF alone" — is armed today only under `engineio-fork` +
`WSTP_EXPLICIT_WS_DISCONNECT`.

## 2. The one unit fixture (new, test-only)

`engine_client::tests::client_pump_lifecycle_normal_release_after_write_shutdown`
(behind the `engineio-client` feature, like the whole `engine_client` module).
It models the pump shapes of `connect_with_outer_ca` with the inbound pump
selecting the **drop watch** — the candidate default selection
(ADAPTER_TERMINATION_CONTRACT.md §4), the same existing mechanism the R40.6/R40.8
fork experiment arms. Transport endpoints are modeled with bounded mpsc channels
at exactly the points the real pumps attach; the `drained` handshake and
`PipeStream` are the real product mechanisms. Whole-body finite deadline 10 s;
release deadline 2 s.

Three separately recorded observations:

1. **Write completion**: `write_all` + `shutdown().await` → Ok after the bounded
   drain handshake; the frame is fully delivered to the modeled peer
   (asserted).
2. **Received-data consumption** (separate record): after OUR write shutdown,
   the peer's reverse data (2 frames, 34 bytes total, byte-exact) still flows
   through the pump and is fully consumed by the application; the pump is
   verified alive at that point (`!is_finished` asserted — the conflated
   `shutdown_notify` selection would have cut this path).
3. **Final release** (separate record): `drop(stream)` — the normal application
   end — releases the inbound pump within the finite bound; the outbound pump
   (already finished at write-shutdown drain) is joined too.

Commands and measured results:

```
timeout 300 cargo test -p wstp-experimental --features engineio-client --lib \
  engine_client::tests::client_pump_lifecycle_normal_release_after_write_shutdown -- --exact --nocapture
```

Run 3× consecutively → **3/3 PASS** (`1 passed; 0 failed; 35 filtered out;
finished in 0.00s` each run), with the measured record

```
R42_LIFECYCLE reverse_bytes=34 pump_release_after_drop_ms=0
```

in every run (pump exit within the 2 s deadline; measured 0 ms). This is the
observation requested against the resource-retention-extension concern: under
the candidate selection the retention extension spans only the
write-shutdown→Drop interval (bounded by the application's own session
lifetime), and normal release at Drop is finite and prompt — not a leak.

## 3. Local regressions and quality gates

- `cargo test -p wstp-experimental --lib` (default) → **32 passed / 0 failed**.
- `cargo test -p wstp-experimental --features engineio-client --lib` →
  **36 passed / 0 failed** (32 + 3 existing `drain_emit_bounded_*` + 1 new).
- `cargo test -p wstp-experimental --test gateway_relay` → **7 passed / 0
  failed** (33.27 s).
- `cargo clippy --locked -p wstp-experimental --lib` → exit 0, the same 4
  pre-existing warnings as baseline (2 × "very complex type",
  `subscribe_drop`/`drop_signal` unused in the default build);
  `--features engineio-client --lib` → exit 0, 2 pre-existing warnings.
  No new warnings from this round's code.
- rustfmt: `wstp/src/engine_client.rs` has **6 pre-existing drift blocks at
  baseline HEAD 6cd284e** (verified by diffing `rustfmt --check` block counts
  on the baseline file: 6 → 6 after this round). The added fixture block
  introduces zero new drift; unrelated pre-existing blocks are NOT reformatted
  (standing policy from review 8120358284).

## 4. Minimal product-fix candidate (presented, NOT applied)

Candidate (single function, ~3 effective lines, `connect_with_outer_ca` in
`wstp/src/engine_client.rs`): arm the inbound pump's full-close selection
unconditionally with the existing drop watch — replace the
`engineio-fork` + `WSTP_EXPLICIT_WS_DISCONNECT`-gated `full_close`
construction with `stream.subscribe_drop()` for the inbound pump path only.
The fork-only disconnect watchdog in the outbound pump and all other wiring
stay untouched.

Why it fits the normal contract (with this round's and prior unit evidence):

- Write completion unchanged: the outbound pump keys on `shutdown_notify` and
  channel close; the drain, R17 no-retry semantics, and the 5 s backstop are
  untouched.
- Received-data consumption then spans write completion → Drop/transport end:
  the adapter data plane guarantees queued-data-before-EOF and read-path
  survival across the local write shutdown (unit PASS), so the peer's
  close_notify stays readable and rustls can report a clean EOF per its
  documented procedure. Prior real-transport evidence for this selection
  exists: the R40.6/R40.8 fork experiment (reverse bytes released only after
  shutdown; measured disconnect status OK).
- Final release: the drop watch close is latched (no W9 lost-wakeup class),
  and this round's fixture measures pump exit at Drop within a finite bound
  (0 ms under a 2 s deadline). FD/task reclamation timing moves from
  write-shutdown to Drop for sessions that half-close and keep reading;
  sessions that write-shutdown and immediately drop are unaffected. The
  Engine.IO client handle ownership is unchanged (returned to the app).

Compatibility: all unit regressions above pass against the modeled selection;
the adapter public API needs no change. The two transport fixtures
(polling/WebSocket client-side clean EOF, currently NOT PASS / 実測) would each
need exactly one re-measurement after adoption to confirm the expected move to
PASS. Per the standing decision rule this is the owner's call
(ADAPTER_TERMINATION_CONTRACT.md §4); the review's instruction not to change the
default termination condition on hypothesis alone is respected — the candidate
is presented, not applied.

## 5. Unresolved / not done

- Client-side clean EOF (Ok(0)) on the actual polling/WebSocket transports:
  **NOT PASS / 実測** (standing records; not re-run, no product change).
- No product-code change; no termination condition changed.
- `fuzz_smoke` E0433 repair: untouched (out of scope per review); still a
  next-item candidate.
- Old 64MiB mismatch, Yamux isolation, repeated same-failure regressions:
  intentionally not re-investigated, per review.
- The fixture models the pump selection at unit level only; it does not by
  itself prove the real-transport client clean EOF (that requires the one
  re-measurement above, on owner approval).

## 6. Client-origin normal termination: classification of existing evidence (review 8135514056)

No new test and no new measurement were added this round. The review asks
to distinguish the proof of "data received + normal EOF + task termination"
for the already-implemented normal local termination paths, and to add a
minimal normal test only for a gap that an existing small in-memory or
owner-managed local loopback fixture can show. The only remaining gap is
the client-initiated transport clean EOF, which is caused by the default
receive pump's selection of `shutdown_notify` (the same notification `Drop`
fires). Fixing it is the product pump-selection change that is an owner
decision (ADAPTER_TERMINATION_CONTRACT.md §4); this review forbids changing
the default termination design. A test of the current behavior would only
assert the limitation, and a model test of the candidate already exists but
does not prove the default wiring. Therefore the item stays as it was
(NOT PASS / 実測 from the past transport measurements), not "unmeasured".

Existing fixtures were re-run at the current HEAD as a selection check
(1/1 each, 0.00s; not a repeat of the full suite):

| Path / layer | Data received | Normal EOF | Task termination | Status | Evidence |
| --- | --- | --- | --- | --- | --- |
| adapter data plane (`PipeStream` pair) | pending write flushed and delivered; after a local write shutdown, queued reverse data is still delivered | `Ok(0)` only after both write sides end | pair/release covered by the adapter tests; no task object beyond the pumps | PASS / unit | `pipe_shutdown_flushes_pending_write_before_eof`, `half_closed_writer_still_receives_reverse_data_then_clean_eof` |
| relay unit path (no-Yamux `RelayKind::Raw`) | ping/pong delivered in both directions | `dc_read`/`ba_read` EOF only after the respective data was consumed | relay task joins `Ok` within a finite deadline | PASS / unit | `relay_bidirectional_normal_data_receive_eof_task_join` |
| transport server-initiated close (Polling and WebSocket) | echo exchange exact | client clean EOF (`Ok(0)`) after the server close_notify | echo task exits `CleanEof` and joins `Ok`; axum server task joins `Ok` | PASS / 実測 | `POLLING_SERVER_INITIATED_CLOSE_EVIDENCE.md`, `WEBSOCKET_SERVER_INITIATED_CLOSE_EVIDENCE.md` |
| transport client-initiated close (client write shutdown first) | echo data may arrive before the client shutdown | not observed: client `ConnectionLost`, server `CleanEof` | server echo task `CleanEof`; client pump exits on the write shutdown | NOT PASS / 実測 | `POLLING_NORMAL_TERMINATION_EVIDENCE.md`, `WEBSOCKET_NORMAL_TERMINATION_EVIDENCE.md`, review 8119555882 |

The `engine_client::tests::client_pump_lifecycle_normal_release_after_write_shutdown`
fixture (passed, model-based) models the **candidate** pump selection
(drop watch), not the default `shutdown_notify` selection, so it does not
upgrade the client-initiated row above.

Conclusion: the already-implemented normal local termination paths (adapter
data plane, relay unit path, server-initiated transport close) are proven
separately for data receipt, normal EOF, and task termination. The
client-initiated transport clean EOF remains the single unachieved item and
is a product design/owner decision, not a missing local fixture.
