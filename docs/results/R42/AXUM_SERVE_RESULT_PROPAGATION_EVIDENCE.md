# R42 axum serve result propagation in the termination fixtures (review 8121834982)

Test-only change. No product code, product termination condition, or
product safety/auth/crypto/verification condition was modified.

## 1. Organization finding: which test axum tasks discarded the serve result?

Review question: the existing test axum server tasks were checked for
whether a task join Ok could overlook the `axum::serve` future's own
result.

- `wstp/tests/polling_termination.rs` and `wstp/tests/websocket_termination.rs`
  (the two normal-path termination fixtures, the only test files that
  keep the axum task `JoinHandle` and assert its join): the spawned
  task discarded the awaited serve result with
  `let _ = axum::serve(...).with_graceful_shutdown(...).await;`, and
  the tests asserted only `JoinHandle` join Ok. A join Ok proved the
  task did not panic, but an `io::Err` from the serve future (e.g. an
  accept error) would have been silently dropped. This limitation was
  already recorded in docs/results/R42/POLLING_NORMAL_TERMINATION_EVIDENCE.md
  ("the task join Ok does not prove that the axum serve future itself
  succeeded"); this round closes it.
- All other test files that start an axum server
  (`rust_engineio_repro.rs`, `engineio_rpk.rs`, `udp_engineio.rs`,
  `heartbeat_starvation.rs`, `engineio_msgtest.rs`, `custom_path.rs`)
  spawn `let _ = axum::serve(listener, app).await;` fire-and-forget
  without keeping the handle and without any join assertion. There the
  serve result is equally unobserved, but no join-based claim is made,
  so there is no join-success-vs-serve-result conflation. Changing them
  is not needed for the two normal-path post-processing evidence
  completions and is out of this review's scope.
- Product side: already propagates and asserts the serve result —
  `wstp/src/server.rs` returns `axum::serve(listener, app).await`
  (`io::Result`) to the caller, and `wstp/src/cli.rs` awaits it with
  `.expect("serve")`. The oversight was test-harness-only.

## 2. Complement (test-support only)

Both termination fixtures now:

1. spawn the axum task so the awaited serve future's `io::Result<()>`
   is the task output (`JoinHandle<std::io::Result<()>>`), instead of
   discarding it inside the task;
2. assert at every join site (the no-connection
   `*_transport_server_task_collection` tests and step (5) of the
   server-initiated tests): join Ok **and** serve `Ok(())` — an
   `Ok(Err(e))` (serve error) or `Err(e)` (join failure / panic) both
   fail the test.

axum 0.8.9's `WithGracefulShutdown` `IntoFuture::Output` is
`io::Result<()>` (verified in the vendored source,
axum-0.8.9/src/serve/mod.rs line 342).

## 3. Measurements (this round's runs; nothing claimed PASS without a run)

Environment: `source /home/makoto/wstp-work/env.sh` (TMPDIR /
CARGO_TARGET_DIR per AGENTS.md §17.2), toolchain 1.100.1.

Review-scoped regression item (this round's PASS normal item):

```
cargo test -p wstp-experimental --features engineio-client \
  --test websocket_termination \
  websocket_transport_normal_data_then_server_initiated_termination -- --exact
```

- run1: ok. 1 passed; 0 failed (0.06s)
- run2: ok. 1 passed; 0 failed (0.06s)
- run3: ok. 1 passed; 0 failed (0.06s)

→ 3/3 PASS with the serve-result assertion active (join Ok + serve
Ok(()) within the 5 s finite deadline after the graceful shutdown
trigger; outer 15 s test deadline). The five contract items
(echo integrity / client clean EOF / client standard close /
per-connection echo task join+CleanEof / axum join+serve result) all
hold, same outcome as the review 8121574591 round plus the now-asserted
serve result.

The same complement was applied to the polling fixture, so that
fixture's PASS item was re-verified at the new HEAD (this is
verification of the modified fixture, not a repetition of a finished
measurement; the polling fixture changed in this commit):

```
cargo test -p wstp-experimental --features engineio-client \
  --test polling_termination \
  polling_transport_normal_data_then_server_initiated_termination -- --exact
```

- run1: ok. 1 passed; 0 failed (0.06s)
- run2: ok. 1 passed; 0 failed (0.07s)
- run3: ok. 1 passed; 0 failed (0.07s)

The other join site (no-connection graceful shutdown path) was
verified once per fixture:

```
cargo test -p wstp-experimental --features engineio-client \
  --test websocket_termination websocket_transport_server_task_collection -- --exact
  → ok. 1 passed; 0 failed (0.00s)
cargo test -p wstp-experimental --features engineio-client \
  --test polling_termination polling_transport_server_task_collection -- --exact
  → ok. 1 passed; 0 failed (0.00s)
```

Standard green regressions at the new HEAD (one run each; the diff
touches only the two test targets, so these are unchanged-source
confirmations):

- `cargo test -p wstp-experimental --lib`: 32 passed / 0 failed (0.05s)
- `cargo test -p wstp-experimental --features engineio-client --lib`: 36 passed / 0 failed (0.20s)
- `cargo test -p wstp-experimental --test gateway_relay`: 7 passed / 0 failed (33.27s)
- `cargo clippy --locked -p wstp-experimental --features engineio-client --test websocket_termination --test polling_termination`: exit 0 (only the 2 pre-existing `type_complexity` lib warnings in wstp/src/adapter.rs, present at baseline)
- `rustfmt --edition 2021 --check wstp/tests/websocket_termination.rs wstp/tests/polling_termination.rs`: clean (both changed files)

Not run (unchanged standing items; whole-target repetition of the
known-failure client-initiated tests is unnecessary per review
8121834982): `websocket_transport_normal_data_then_termination` /
`polling_transport_normal_data_then_termination` (standing NOT PASS:
client-side clean EOF on client-initiated close — product pump-selection
decision, owner's), no-Yamux 64MiB terminal SHA mismatch, Yamux
isolation defect, fuzz_smoke E0433 compile error.

## 4. Remaining independent normal-usage items

Within this review's approved scope (loopback, small payloads, no
external connection / abnormal input / fuzz / large-scale repetition),
no independent normal-usage item remains unmeasured:

- normal data completion: polling and WebSocket echo integrity PASS
  (4 B this round; 5000 B byte-pattern in the earlier rounds; direct
  TCP 64 MiB SHA-256 match on the relay path);
- final release: per-connection echo task join + CleanEof PASS, axum
  server task join + serve result PASS (both transports, with and
  without a connection phase);
- normal EOF: server-initiated direction PASS on both transports;
  client-initiated direction remains NOT PASS (product design decision,
  not a measurement gap — docs/results/R42/ADAPTER_TERMINATION_CONTRACT.md §4).

Items with value but explicitly out of the approved scope (not run,
not PASS): large-payload bulk transfer over the actual polling/WebSocket
transports (value: realistic bulk usage over the real transports; the
64 MiB evidence covers the relay/direct path only; unmeasured because
large-scale repetition is scoped out and deferred with R43), real-WAN /
external-connection behavior (excluded by the review), full resource
release under sustained load (excluded; R43 soak deferred), and the
fire-and-forget axum spawns in the other six test files (value: only
diagnostic strictness for unrelated fixtures; no post-processing claim
is made on them).
