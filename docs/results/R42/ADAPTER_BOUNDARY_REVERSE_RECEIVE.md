# R42 unit-layer normal contract completion + gateway_relay fixture repair (review 8120358284)

Scope of this record (dot review 8120358284, parent report 8120358284's review of HEAD f7b565e):

- complete the adapter unit-layer normal termination contract with ONE new
  boundary test: the side that ended its WRITE side still fully receives normal
  data in the opposite direction, and the whole-pair normal release is observed
  separately — the boundary the previous round did NOT measure (it observed the
  b-side receiving from a after a's write shutdown, not a's own receive path);
- read-confirm whether the ordinary `gateway_relay` integration test's E0061
  compile failure can be fixed with a test-fixture-only change (no product API
  or execution-condition change), and record/apply the safe fix;
- no product code change; no real-network/fuzz runs; existing standing
  transport measurements are not repeated and not modified.

## 1. New boundary unit test (the one new measurement, prioritized per review)

`adapter::tests::half_closed_writer_still_receives_reverse_data_then_clean_eof`
(test-only; `wstp/src/adapter.rs`), in-memory bounded `PipeStream::pair(4, 1024)`:

1. Deterministic readiness (no sleep): a normal forward exchange completes and
   is confirmed in full (b `read_exact`s "forward") BEFORE any shutdown, so the
   later reverse data cannot be confused with the forward data.
2. `a.shutdown()` ends ONLY a's write side.
3. b writes "reverse" AFTER a's write EOF.
4. THE boundary: a's own receive path is unaffected by its local write shutdown —
   a `read_exact`s "reverse" completely (finite 2 s deadline).
5. Whole-pair normal release, distinguished from the mid state of step 4: only
   after b also shuts down its write side does a observe a clean EOF (`Ok(0)`,
   not an error, not before all data).

Every open-ended await has a finite 2 s deadline; no sleep-based
synchronization; no reuse of the previous round's measurements.

Commands and results:

```
cargo test -p wstp-experimental --lib half_closed_writer   # run 3×, stability
# → 1 passed; 0 failed; 31 filtered out  (× 3)  — PASS 3/3
cargo test -p wstp-experimental --lib
# → 32 passed; 0 failed; 0 ignored  (31 existing + 1 new)  — PASS
```

Interpretation (adapter data plane, in-memory pair): the write half-close does
not terminate the closer's own receive path — reverse-direction normal data is
fully received after the local write EOF — and the clean EOF (whole normal
release) appears only after BOTH write sides end, after all data. Together with
the previous round's tests this completes the ordinary bidirectional unit-layer
contract: (i) peer still receives after our write EOF (previous round), (ii) we
still receive after our own write EOF (this round), (iii) whole-pair clean EOF
after both sides end (this round), (iv) shutdown_notify/Drop conflation is in
the pump selection, not the adapter data plane (previous round, unchanged).

## 2. gateway_relay E0061 — read-confirm + fixture-only repair

Baseline reproduction at f7b565e (before any change this round):

```
cargo test -p wstp-experimental --test gateway_relay --no-run
# error[E0061]: this function takes 6 arguments but 5 arguments were supplied
#   --> wstp/tests/gateway_relay.rs:62
#   note: argument #6 of type `tokio_util::sync::CancellationToken` is missing
#   (function defined at wstp/src/relay.rs:1518)
# error: could not compile `wstp-experimental` (test "gateway_relay") due to 1 previous error
```

Assessment: the mismatch is a stale call in the test fixture only — the product
signature gained a session `CancellationToken` as its 6th argument. Exactly ONE
call site; no product change is needed. The fixture-only fix passes a fresh
(never-cancelled) `tokio_util::sync::CancellationToken::new()`, which is exactly
what the product's own backward-compatible `handle_stream` wrapper passes
internally, so the test's execution conditions are unchanged.

Applied fix (test-only, 1 call site + comment): `wstp/tests/gateway_relay.rs`
gained the 6th argument. Product API, product code, and test conditions
otherwise untouched.

Result after the fix:

```
cargo test -p wstp-experimental --test gateway_relay
# running 7 tests
# test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; finished in 33.27s
# → PASS 7/7 (all ordinary gateway relay regressions green again)
```

`tests/fuzz_smoke.rs` (E0433, the other pre-existing broken target) is NOT
touched this round — the review explicitly scoped fuzz/abnormal-input work out;
its repair remains a separate next-item candidate.

## 3. Local regression / quality gates

- `cargo test -p wstp-experimental --lib` → **32 passed / 0 failed**.
- `cargo test -p wstp-experimental --test gateway_relay` → **7 passed / 0 failed**.
- New boundary test individually: **PASS 3/3** (3 consecutive runs).
- `rustfmt --edition 2021 --check wstp/src/adapter.rs wstp/tests/gateway_relay.rs`
  → clean (pinned toolchain 1.100.1, rustfmt 1.11.0).
- `cargo clippy --locked -p wstp-experimental --lib` → exit 0 (4 pre-existing
  warnings in code untouched this round: `drop_signal`/`subscribe_drop` unused
  in the default feature set, 2 complex-type warnings).
- `cargo clippy --locked -p wstp-experimental --test gateway_relay` → exit 0.
- Pre-existing note (not introduced, not fixed here): at baseline f7b565e,
  workspace-wide `cargo fmt --all -- --check` already reports 87 diff blocks in
  files NOT touched this round (engine_client.rs, y2_buffer.rs, relay_credit.rs,
  …). Unrelated files were NOT reformatted (out of scope). Only the two files
  changed this round are verified rustfmt-clean.
- `fuzz_smoke` still fails to compile (pre-existing E0433) — unchanged.

## 4. Still NOT measured / NOT PASS (unchanged by this round)

- The adapter-level boundary is proven on the in-memory pair only. It does NOT
  measure the real client pump's termination timeline, nor the actual
  polling/WebSocket transports: client-side clean EOF remains **NOT PASS**
  (standing transport measurements; not re-run, per review).
- No product change: termination conditions, pump selection, and the
  shutdown_notify conflation are exactly as recorded in
  ADAPTER_TERMINATION_CONTRACT.md §4 (owner decision pending).
- no-Yamux 64MiB SHA mismatch, Yamux isolation defect: untouched.

## 5. Files

- `wstp/src/adapter.rs`: one new test-only unit test (+58 lines with doc
  comment); no product-code diff.
- `wstp/tests/gateway_relay.rs`: fixture-only 6th-argument fix (+8 lines with
  comment); product API unchanged.
- `docs/results/R42/R42_TRANSPORT_STATUS_TABLE.md`: status table + this round's
  section.
- this document.
