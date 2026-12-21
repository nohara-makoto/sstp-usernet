# R39/R40 Relay timeouts, CLI propagation and cancellation

Status: implemented on `feature/unified-client` (P2 of the R40 continuation).
The fixed 300s Yamux idle is removed.  Application idle and normal
write/flush stalls are unlimited by default; explicit CLI values are
propagated to the plain and Yamux relay paths.  The credit bridge has its
own progress-based idle and rejects the relay options explicitly instead of
silently ignoring them.

## Options

| Option | Range | Default (unset) | Meaning |
| --- | --- | --- | --- |
| `--relay-idle-sec` | 1..=3600 | none = unlimited | Abort only when BOTH directions have no application progress for this duration (progress-based, not an absolute per-connection timer). |
| `--relay-write-stall-sec` | 1..=3600 | none = unlimited | Abort one direction when writes make no positive progress for this duration. Normal TCP backpressure / Yamux window wait is not an error. |
| `--relay-flush-stall-sec` | 1..=3600 | none = unlimited | Bounded flush during data transfer. Shutdown after EOF remains separately bounded (`EOF_FLUSH_SHUTDOWN`). |

`RelayLimits::disabled()` is the default (`None, None, None`): true
infinite, not a large duration.  `RelayLimits::idle_after(300)` is no
longer used by the Yamux PoC.

## Path audit (actual values after the fix)

| Path | Relay option support | Actual value / behavior |
| --- | --- | --- |
| `cli.rs` server `--mode relay` | parses the three options | Passes `relay_limits` to `relay::handle_stream`; default unlimited, explicit values applied. |
| `cli.rs` server `--mode relay-yamux` | parses the three options | Passes `relay_limits` to `relay::handle_stream_yamux` → `yamux_poc::run_session`; the fixed 300s is gone. **Known gap:** the Yamux data bridge has no polled idle timer, so a fully idle Yamux session does not close at an explicit idle (the plain relay does). Short test `yamux_idle3_close` = FAIL/CONDITIONAL; default unlimited survives. Fix follow-up: add a periodic idle tick/task to the Yamux bridge. |
| `relay.rs` raw/yamux session | uses the passed `limits` | `handle_stream_with_gateway_kind` passes `limits` to `relay_bidirectional` / `yamux_poc::run_session`. |
| `socks5` front plain | parses the three options | `run_socks5_limited` receives `relay_limits`; the plain half-close relay uses it. Default unlimited. |
| `socks5` front `--yamux` | parses the three options | `run_socks5_limited` passes `limits` to `yamux_poc::run_session`; default unlimited. |
| `http-connect` front plain | parses the three options | `run_http_connect` receives `relay_limits`; the plain half-close relay uses it. Default unlimited. The HTTP CONNECT front has no Yamux path. |
| `server.rs` direct helper | not the CLI product path | Uses `RelayLimits::disabled()` (unlimited default); the CLI server path is `cli.rs` → `relay.rs`. |
| credit bridge (`--mode credit`, `--mode relay-credit`, `--credits`) | not applicable | The bridge uses its own progress-based credit idle. If any relay option is combined with a credit mode, the CLI exits 2 with an explicit message (no silent ignore). |
| integrated server (`serve` on_stream) | parses the three options | The `on_stream` closure passes `relay_limits` to plain or Yamux according to `--mode`; credit modes are rejected with the relay options as above. |

The options are not silently ignored on the configurable plain/Yamux paths.
The credit path has a separate design and fails fast when mixed with the
relay options.

## Verification performed (R40)

- `cargo check --locked --offline -p wstp-experimental --features engineio-client,yamux-poc` → rc 0.
- `cargo test --lib ... --features engineio-client,yamux-poc relay` → 21 passed, 0 failed (includes idle/write-stall, one-way half-close, abnormal cancel).
- Release build with `engineio-client,yamux-poc` → rc 0; new binary
  `wstp-e0-p2` SHA-256 `1ab0af991664ba9afbf51ec34933ba89291d9cc3977cedf810c286e3983c0612`.
- `cargo fmt` on the changed Rust files; `cargo fmt --all -- --check` still
  reports a pre-existing formatting diff in `engine_server.rs` (not changed
  here).  The changed files are formatted.
- P2 short idle results with `wstp-e0-p2` (sink target, no echo, idle_diag):
  plain idle3 close PASS (final EOF), plain default10 open PASS (TIMEOUT,
  no post-idle send so resume is not proven), yamux idle3 close FAIL/CONDITIONAL
  (TIMEOUT both; the Yamux bridge has no polled idle timer, the limits are
  passed but not enforced on a quiet connection), yamux default10 open PASS
  (no resume send).  The relay lib tests (21) cover the idle/write-stall logic;
  the Yamux quiet-idle enforcement is a remaining defect/fix follow-up.
- The P2 short/long idle and write-stall runs are recorded in
  `docs/R39_LONG_DURATION_RESULTS.md` and the R39 status doc when complete.

## Known gap (R40)

The plain relay enforces an explicit idle/write-stall on a quiet connection
(short plain idle3 close PASS).  The Yamux bridge forwards the limits but
does not poll an idle timer when both directions are quiet, so an explicit
`--relay-idle-sec` does not close it (yamux idle3 close FAIL/CONDITIONAL).
This is a silent non-enforcement on one configurable path and must be fixed
with a periodic tick/idle task in the Yamux bridge before the Yamux idle
requirement can be called met.

## Cancellation/API note

`relay_bidirectional_with_token`, `relay_bidirectional_half_close_with_token`
and `RelayAbortGuard` remain available for the Engine.IO session cancellation
work (P4).  This change is about relay timeouts/defaults and CLI propagation;
it does not convert normal EOF, TLS close_notify, Yamux FIN or credit OP_FIN
into abnormal cancellations.
