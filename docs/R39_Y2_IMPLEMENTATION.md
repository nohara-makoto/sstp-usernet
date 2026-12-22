# R39 Y2: byte-bounded receive buffer (X3 engineioxide + Yamux 0.14.1)

Status: implemented, integrated, unit/integration tested, and exercised over a
release build with the latest WSTP source. The feature is **default off**.

## What Y2 is

The WSTP adapter's read side previously had one bound only: a fixed entry-count
channel (`DEFAULT_QUEUE_CAPACITY = 256`). A flow of small messages could fill
256 entries while using little of the intended byte budget, so the legacy cap
could fire before a byte-based limit. Y2 replaces that path with a queue that
is bounded by **bytes** (and, secondarily, by entries), and it releases the
budget only when the last byte of a message has been copied out.

- `wstp/src/y2_buffer.rs` (new): `Budget` (bytes + entries, `max_used_*`
  accounting), `Tx`/`Rx` over a tokio mpsc of `QueuedBytes`, and `pair()`.
  - Each queued message holds owned permits for its bytes and entry, so the
    budget is charged at enqueue and released when the reader drops the
    `QueuedBytes` (the reader keeps the partially-consumed message in a
    pending slot until the final byte is copied).
  - `try_send` reports `TooLarge` when one message exceeds the byte budget;
    the server handler closes the session (fail closed) rather than growing.
  - The byte budget is derived from the same `queue_capacity`/`max_message`
    inputs as the legacy path (`budget_for`), never smaller than the legacy
    worst case; the entry guard is raised to `MIN_RECEIVE_ENTRIES` (8192), so
    the 256-entry cap does not fire first.
- `wstp/src/adapter.rs`: `Receive::Bounded` carries the `QueuedBytes` and must
  stay alive until fully consumed; `Inbound::Y2` polls the byte-bounded
  receiver. The plain path is unchanged when the feature is off.
- `wstp/src/engine_client.rs`: client pump -> adapter inbound uses `InTx::Y2`.
- `wstp/src/engine_server.rs`: Engine.IO handler -> adapter inbound uses
  `InTx::Y2`; a frame larger than the budget closes the session.
- `wstp/Cargo.toml`: `y2-bounded-receive` feature (default off). The official
  default build and the plain/credit/Yamux paths are untouched.

## Build and verification

X3 build (latest WSTP source, engineioxide fork with priority + metrics,
Yamux 0.14.1), in `/home/makoto/wstp-work/x3-latest`:

```
cargo build --release --offline \
  --features x3m,yamux-poc,client-bin,y2-bounded-receive -p wstp-experimental
```

- Y2 binary: `builds/target/release/wstp-x3yamux-y2-latest`
  sha256 `d005c72f54b5f4cfff19802ec06a4c1741b99071d9ee79b255111f2b6b70dd2b`
  (16,582,728 bytes).
- Baseline (same source, no Y2): sha256 `93dcb6fe95afbb0e30934ae3b3844a0029ab1217592d8717cb39faa01ce53b8d`.

Feature check (`cargo tree -e features -i engineioxide`): `ws-control-priority`
and `ws-metrics` enabled, `ws-flush-batch` not enabled, `y2-bounded-receive`
enabled.

Unit/integration (standalone workspace copy of the repo sources, default and
Y2 feature sets):

| suite | default | Y2 |
| --- | --- | --- |
| `wstp` lib tests | 26 passed | 34 passed (26 existing + 8 Y2) |
| `y2_bounded` integration | — | 7 passed |
| `cargo clippy --lib -- -D warnings` | clean | clean |

The Y2 lib tests cover: exact accounting while queued and on drop, last-byte
release, entry-vs-byte budget trigger (256-entry cap never fires first),
blocked-send-without-drop, try_send full/closed/too-large, empty-message
skip, and allocation ordering. `y2_bounded` covers the adapter end to end:
byte budget, per-message tail release, 256-entry independence, large-message
fail-closed, and the reader/writer lifetime.

## End-to-end bidirectional matrix (latest source, X3 + Yamux)

Harness: `wstp/tests/p1_regressions_payload.sh <bin> <bytes> bidir --reps N`,
metrics enabled (`SOCKETIO_MEASURE=1 WSTP_MEASURE=1`), YAMUX=1. Logs:
`/home/makoto/wstp-work/results/r39/{y2,base}_{size}.log`.

Per-rep result (PASS = full data + EOF + session close + heartbeat;
CONDITIONAL = full data but heartbeat inferred/session close not confirmed;
FAIL = truncated/short receive or session error):

| size | Y2 (5/5 reps unless noted) | no-Y2 baseline |
| --- | --- | --- |
| 20 MiB | 4 full / 1 truncated | 3 full / 1 truncated / 1 conditional-full |
| 64 MiB | 4 full / 1 truncated | 2 full / 1 conditional-full / 3 truncated |
| 256 MiB | 0 full / 3 truncated-or-reset | 1 full / 2 truncated-or-reset |
| 1 GiB | 1 full / 1 socks5-connect flake | 0 full / 1 flake / 1 reset |

The 1 GiB Y2 run that completed transferred the full 1 GiB in both directions
with matching SHA-256 (8.03 s); its sibling run failed at the harness SOCKS5
connect step, before any data.

### Attribution

The truncated/reset results are **not a Y2 regression**: the identical failure
pattern (correct prefix, tail truncated, `eof=True`, occasional connection
reset; and the pre-existing SOCKS5-connect flake) occurs in the no-Y2 build at
the same sizes. This is a pre-existing issue in the latest-source X3+Yamux
path, present with and without Y2, and is recorded here as a separate finding
rather than being masked or worked around. Y2 itself passes the unit/integration
suite and the 1 GiB full transfer; it does not introduce the large-size
truncation, and it is off by default so the plain path is unaffected.

## Default build

The `y2-bounded-receive` feature is off by default and is not in the root
default features. `wstp-experimental` with default features builds and passes
its 26 lib tests in the standalone probe. Note for the record: the repo root
`cargo build` is blocked by a pre-existing resolution issue unrelated to Y2 —
the root enables `engineioxide/ws-control-priority` while the committed lock
resolves the crates.io 0.18.1, which does not expose that feature; the root
workspace has no `[patch.crates-io]` to the `engineioxide-r38` fork. The X3
build above uses that fork via `x3-latest`'s patch. This predates the Y2
change and was reproduced at HEAD.