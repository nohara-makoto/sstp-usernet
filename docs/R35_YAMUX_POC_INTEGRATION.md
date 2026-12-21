# R35 — Yamux 0.14.1 direct-integration PoC (WSTP)

Status: PoC implemented and partially validated. **CONDITIONAL GO** for the
1:1 path up to ~20MiB; the ~20MiB+ full-duplex failure is **shared** with the
plain relay and is an Engine.IO/front boundary limitation, not Yamux or credit.

## Baseline and commits

- Baseline HEAD: `ce118fe` (R41 P2 cumulative-limit redesign).
- `10d25a6` test(R41,P0): cumulative limit boundary unit tests (sentinel /
  saturation / finite just-below-equal-exceed / parser non-consumption).
- `0b7cff7` feat(R35,P3): Yamux direct-integration PoC (default-off feature
  `yamux-poc`, `--mode relay-yamux`, `socks5 --yamux`).
- Stashes untouched (3 entries, `wstp/src/relay_credit.rs` only; Adaptive
  Controller preserved).

## Dependencies (versions verified)

- socketio-next 0.2.1, engineioxide 0.18.1 (current, unchanged).
- yamux 0.14.1 (paritytech/yamux, Apache-2.0 OR MIT) — new, optional.
- tokio-util 0.7 (compat) — new, optional (tokio<->futures-io).

## Implementation (1:1)

One Engine.IO session == 1 TLS == 1 Yamux connection == 1 Yamux stream ==
1 application TCP. The Yamux connection runs over the existing post-CONNECT
byte stream (no credit prelude). The stream bridge reuses
`relay_bidirectional` / `relay_bidirectional_half_close`; tokio<->futures-io
uses `tokio_util::compat` (`Compat` via the compat extension traits). A
dedicated driver task owns the `yamux::Connection` and keeps polling it while
the stream bridge runs, so stream waits do not stop window updates/control.
No custom multiplexer, window update, credit protocol, or poll/cursor logic.

Entry points: `wstp/src/yamux_poc.rs`, `relay.rs::handle_stream_yamux`,
`socks5.rs` Yamux CONNECT path, `cli.rs` modes/flags. Default-off; WSTP
default-disabled policy preserved.

## Tests

- Unit/integration `wstp/tests/yamux_poc_smoke.rs` (feature `yamux-poc`):
  - 20MiB full duplex over TCP with real echo, strict content: PASS.
  - 1B/64B/1KiB/64KiB with half-close: PASS.
- End-to-end C (WSTP + Engine.IO WS + inner TLS + socks5 front), strict
  streaming hash, 20MiB:
  - Upload PASS, Download PASS, Full Duplex PASS (~24s each).
- Cumulative boundary unit tests: 9/9 PASS (see `10d25a6`).

## Full-duplex >~20MiB — shared limitation, not Yamux

Same harness/fixtures/timeout, 1MiB progress, strict content:

| Path | 20MiB FD | 24MiB FD | 28MiB FD | 32MiB FD |
|---|---|---|---|---|
| plain relay (no credit/yamux) | PASS | — | — | rc=1 |
| credit relay | PASS (flaky; once rc=1, earlier hang) | — | — | hang |
| Yamux PoC | PASS (2/2) | rc=1 | timeout/stall ~19MiB | timeout/stall ~19MiB |

The >~20MiB failure reproduces with the **plain relay** (no credit, no Yamux),
so it is not introduced by either flow-control layer. It matches the documented
engineioxide `on_binary` bounded `mpsc` / synchronous-callback boundary
(`docs/P1_ENGINEIO_BACKPRESSURE_LIMITATION_20261219.md`,
`docs/P1_WSTP_LARGE_TRANSFER_DIAGNOSIS_20261219.md`: effective capacity on the
order of the bounded queue, full → close or stall). Yamux alone does not fix
this; the shared boundary needs the R42 bounded-byte-buffer / upstream async
receiver work (not implemented here).

## Not run / not validated

- >20MiB end-to-end correctness (fails as above), high RTT (50/200ms),
  30min+ durability, 16-way parallel, WSS/HTTP-Polling/HTTPS-Polling
  (WS-only tested here), Windows/Wine, musl release with the PoC.
- No benchmark of rw-stream-sink vs tokio-util (not needed; tokio-util compat
  suffices for the 1:1 adapter).

## Reproduce

```
cargo build --package wstp-experimental --features yamux-poc --bin wstp-e0
cargo test --package wstp-experimental --features yamux-poc --test yamux_poc_smoke
# end-to-end (see /tmp harness pattern): server --mode relay-yamux,
# client socks5 --yamux, FD/upload/download 20MiB via the existing fixture.
```

## Adoption note

Yamux is a clean 1:1 integration with existing adapter/TLS/auth/ACL reuse and
no double flow control. Formal adoption (server+client default path, removal
of credit) should wait for the shared ~20MiB boundary fix and the regression
suite; the PoC is default-off and the credit/plain paths remain intact.