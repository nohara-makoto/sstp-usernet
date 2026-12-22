# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```# R39 P0/P1: official default build recovery and Y2 test correction

Scope: restore the normal (crates.io) build, separate the X3 experiment
features from it, and correct the Y2 full/retry test.  Neither change touches
master, stashes, tags, releases, or the plain/credit/Yamux default-off paths.

## P0: why the normal build failed, and the fix

### Cause

Commit `fbab266` added the X3 feature definitions to `wstp/Cargo.toml`:

```
x2 = [..., "engineioxide/ws-control-priority", "engineioxide/ws-flush-batch"]
x3 = ["engineio-client", "engineioxide/ws-control-priority"]
xm = ["engineioxide/ws-metrics"]
x1m/x2m/x3m = [..., "engineioxide/ws-metrics"]
```

`ws-control-priority`, `ws-flush-batch`, and `ws-metrics` exist only in the
experimental engineioxide fork, not in official 0.18.1 (whose features are
`__test_harness` and `v3`).  The normal build failed at dependency resolution
even though the features were default-off, and even with `--no-default-features`,
because the definitions made the fork-only feature names part of the package
feature graph.  Reproduced before the fix:

```
$ cargo build --locked
error: failed to select a version for `engineioxide`.
  package `wstp-experimental` depends on `engineioxide` with feature
  `ws-control-priority` but `engineioxide` does not have that feature
```

### Fix

* Removed the x1/x2/x3/xm/x1m/x2m/x3m definitions from the official
  `wstp/Cargo.toml`; they are now generated only by the experimental build
  script.  `y2-bounded-receive` remains a normal, default-off feature using
  official dependencies.
* `wstp/tests/x3_build.sh` now:
  - copies the **current** repo `wstp/Cargo.toml` and `wstp/src` into a
    throwaway workspace on every run (no stale source copy),
  - injects the fork-only X3 feature definitions into that copy,
  - writes a fresh `[patch.crates-io]` for the engineioxide fork (and the
    optional socketio-next fork) and a fresh lock,
  - builds X3 / X3+Yamux / X3+Yamux+Y2 as requested via `FEATURES`,
  - writes an evidence report (HEAD, dirty status, injected manifest diff,
    Cargo.lock, `cargo tree` for engineioxide/socketio-next, fork paths and
    commits, ws-control-priority / ws-metrics / ws-flush-batch state, Yamux
    0.14.1 and Y2 presence, per-PacketBuf flush grep, binary SHA-256, size,
    and run commands).
* The official root manifest still references only crates.io dependencies and
  contains no fork path or local absolute path.

### Verification (normal build, from the repository root)

```
cargo build --locked                                   # OK
cargo build --locked -p wstp-experimental              # OK (default)
cargo build --locked -p wstp-experimental --features yamux-poc
cargo build --locked -p wstp-experimental --features yamux-poc,y2-bounded-receive
cargo tree -i engineioxide --locked                    # engineioxide v0.18.1 (crates.io, no fork path)
```

`cargo test --locked --all-targets` and
`cargo clippy --locked --all-targets -- -D warnings` were run separately; see
the task result/CI records and the P1 section for the Y2 test counts.

### X3 builds and evidence (current source, fork patch)

Built with the updated generator; each run writes a report under
`/home/makoto/wstp-work/results/r39/x3-*.txt`:

| variant | features | binary SHA-256 |
| --- | --- | --- |
| X3 | x3m | see report |
| X3 + Yamux | x3m,yamux-poc | see report |
| X3 + Yamux + Y2 | x3m,yamux-poc,y2-bounded-receive | see report |

The Y2 build evidence records: repo HEAD 6391b90, engineioxide fork
`/home/makoto/wstp-work/forks/socketioxide-r38/crates/engineioxide` at
`cf4a60daf6aa16b57030d53f9fff112ebc39ec02`, `ws-control-priority ON`,
`ws-metrics ON`, `ws-flush-batch OFF-or-absent`, Yamux 0.14.1 and Y2 enabled,
the per-PacketBuf flush grep, binary size/SHA-256, and the serve/socks5 run
commands.  socketio-next is the official 0.2.1 unless `SOCKETIO_FORK` is set.

The experimental workspace is regenerated from current source; the committed
repository Cargo.lock remains the official default lock (no unrelated updates).

## P1: Y2 Full/retry test and the 600 s timeout

### Investigation of the 600 s stop

The old test (at 6391b90) used `Budget::new(2048, 64)` with ten 200-byte
messages (2000 bytes total).  2000 <= 2048, so the byte budget never filled
and the `TrySendError::Full` retry branch was unreachable in that test; the
loop could not have blocked on Full with that configuration.  The old test
also dropped the sender before draining, so it could not hang on EOF.  No
pre-existing 600 s log was found in the work results; the 600 s stop observed
in this session was in the newly added `async_send_blocks_instead_of_dropping_when_full`
test (its final send waited on permits without a bounded wait), not in the old
Full/retry test.  This is recorded as the identified cause of the observed
stop, with the caveat that no old log exists for proof.

### Corrections

* `try_send_full_is_not_a_loss_and_retry_preserves_order` now deterministically
  fills 10 x 200 B (2000/2048), observes the 11th message return Full
  (2200 > 2048), asserts Full count >= 1 and that Full charged/enqueued
  nothing, consumes one message, retries the SAME message, and asserts FIFO
  order, no loss/duplication, and exact accounting (2000/10 after retry,
  0/0 after drain).  The consumed item is checked to be the first sent
  message.  Waits use deadlines; a timeout prints the test stage, used bytes/
  entries, max used, budget/entry caps, and over-budget counters.
* Added coverage for: byte-only limit, entry-only limit, both limits together,
  held-message budget retention and drop release, receiver drop unblocking the
  sender and sender drop yielding EOF, cancellation during permit wait without
  permit leaks (reusing the same budget/channel), synchronous TooLarge without
  budget consumption, repeated fill/drain/reinject with exact accounting, and
  many small messages hitting the entry cap (not the byte cap).
* `async_send_blocks_instead_of_dropping_when_full` re-asserts 4096 - 512 + 7
  = 3591 bytes and used_entries == 8, documenting the bytes-then-entries
  release order and that the cancelled parked send held no permits.
* All waits in the new/changed tests are bounded; the drain helper reports
  accounting on timeout.

### Results

```
y2 lib tests:          43 passed (26 existing + 17 Y2 buffer tests)
y2 integration:         7 passed (y2_bounded)
default lib tests:     26 passed (Y2 code compiled out)
clippy --lib -D warnings (Y2): clean
```