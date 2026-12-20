# R32 — Rust experimental credit-enabled relay over Engine.IO + inner TLS/RPK

Date: 2026-12-20. Branch: `feature/unified-client`. Status: **core relay-credit
integration implemented, default-off, and validated over four transports**
(four-transport matrix 16/16, debug and release; full `cargo test` green).
Coexistence + fuzz/property + large-transfer E2E are RUN (see below);
security-negatives-beyond/recovery/SSTP-846/rc97 are NOT RUN (see "Remaining").

## What this is

An experimental, default-off, feature-gated (`relay-credits`) credit-enabled
**relay** (CONNECT TCP relay; UDP preserved on the existing raw path) that runs
on top of the real Engine.IO + inner TLS/RPK stack. It does NOT alter the
production CONNECT/STATUS bytes or the production `relay`/`udp` paths. Legacy
`--mode relay` and non-`--credits` fronts are unchanged and regression-tested.

This builds on the R29 P5 echo-only credit (`credits` feature) by generalizing
it into a directional credit **relay**: a versioned prelude, then framed DATA
with independent directional byte/frame credits, FIN/half-close, RESET, and an
idle deadline.

## Design (wire)

Inner-TLS stream after a client-first prelude (big-endian):

```
PRELUDE  E9 ver u16 caps u32 rx_capacity u64 tx_max_frame u32
           tx_max_frames u32 tx_max_total u64            (31 bytes)
DATA     01 dir u8 len u32 payload
CREDIT   ED dir u8 cumulative u64
FIN      F1 dir u8
RESET    EE reason u32
```

- `dir0` = client→server (upload), `dir1` = server→client (download).
- Sender-enforced credits: the receiver grants a cumulative per direction only
  after the data has been released to the raw stream (bounded buffer), so the
  downstream TCP provides backpressure. engineioxide 0.18.1 `on_binary` is
  synchronous/no pause, so credits are sender-enforced with a bounded,
  fail-closed receiver (no Engine.IO fork/replace).
- Both directions have independent windows; the implicit initial window equals
  the peer's `rx_capacity` (matches the R29 echo model).
- FIN is sent **only after the outbound buffer is fully drained** (`buf_out`
  empty), and inbound FIN half-closes the raw write side. An early FIN would
  truncate the stream (this bug was found and fixed in testing — see below).
- Idle deadline refreshed on any progress; outbound reads stop at a
  high-water mark (window + one max frame) to apply backpressure instead of
  growing an unbounded buffer.
- Fail closed: version mismatch, missing credit capability, non-PRELUDE,
  wrong-direction data, data-after-FIN, credit violations, frame/total budget
  overflow, idle timeout, peer RESET — all reject. Session state is per-bridge;
  concurrent sessions do not cross-talk (tested).
- UDP: the server's `relay-credit` session dispatches CONTROL_UDP to the
  existing raw UDP handler after the prelude (UDP is not credit-framed but is
  preserved); the client front's UDP ASSOCIATE runs after the prelude with the
  existing raw frame handler. Legacy (no prelude) UDP is unchanged.

## Wiring (default-off)

- `serve --mode relay-credit` (requires `--features relay-credits`): prelude →
  CONNECT (credit relay) or UDP (raw). Reuses the production egress policy
  (`--allow-cidr`, gateway) and `connect_egress_with_gateway`, including
  STATUS_DENIED/STATUS_FAILED reporting.
- `socks5 --credits` / `http-connect --credits` (requires the feature): prelude
  → CONNECT → `credit_bridge` (client direction), or UDP ASSOCIATE after the
  prelude on the raw path. Without `--credits`, the original paths run.
- `--relay-credit-window N` (default 65536), `--relay-credit-idle-sec S`
  (default 300). Without the `relay-credits` feature, `--mode relay-credit` and
  `--credits` exit 2 (verified).

## Validation (this change)

- `tests/relay_credit.rs` (9 integration tests, all pass): bidirectional exact
  512 KiB under credit exhaustion (1 KiB window / 256 B frames), half-close
  upload propagation + download FIN, concurrent-session isolation,
  wrong-direction DATA reject, data-after-FIN reject, prelude version/missing
  capability/non-opcode fail-closed, idle timeout with a live silent peer.
- Full `cargo test --features client-bin,engineio-client,relay-credits`: all
  targets green (unit 29, incl. existing credit/echo; relay_credit 9; and all
  legacy suites: socks5_relay, udp_relay, gateway_relay, negative, fuzz_smoke,
  users, etc.). No regressions.
- Binary E2E over the real Engine.IO + RPK stack (`tests/p32_relay_credit_matrix.sh`,
  16/16 PASS debug and release): four transports (ws, polling, wss,
  https-polling) × SOCKS5/HTTP-CONNECT `--credits` fronts × full-duplex and
  half-close upload × small (1 KiB, 2 MiB transfer = credit exhaustion) and
  large windows, exact hashes (identical across ws/wss). Legacy `--mode relay`
  + non-`--credits` front still passes 300 KiB (regression).
- Default-off verified: a build without `relay-credits` exits 2 for
  `--mode relay-credit` and `--credits` (clean, no misleading "listening").
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` clean.

## Bug found and fixed during testing

The first bridge version sent FIN immediately on raw EOF without draining the
outbound buffer, truncating the tail (~2.8 KiB of 512 KiB). Fixed by sending
FIN only after `buf_out` is fully drained (and after an EOF), with the finish
condition requiring both directions' EOF/FIN and full credit accounting. The
512 KiB and 2 MiB cases now pass with exact hashes.

## Low-latency coexistence harness (RUN)

`tests/relay_coexistence.rs` (2 tests, passing; clippy/fmt clean) drives a real
client-facing credit bridge → target over the harness TCP path, mixing 120 Hz
PING/PONG (interactive) with 256 KiB bulk upload (target discards bulk, echoes
only pings, so the download direction is clean pongs). App-level framing sits
above the transparent credit bridge. `TCP_NODELAY` is set on all harness
sockets (without it NAGLE/delayed-ACK dominated the numbers). Metrics come from
`credit_bridge_measured` (credit_wait / credit_frames / data_bytes atomics).

| window | pings/pongs | bulk | p50 | p95 | p99 | max | jitter | credit_wait (client) | credit_frames |
|---|---|---|---|---|---|---|---|---|---|
| 64 KiB (large) | 240/240 | 256 KiB exact | 336 µs | 665 µs | 755 µs | 786 µs | 2.0 µs | 0 µs | 240 / 240 |
| 1 KiB (small) | 240/240 | 256 KiB exact | 328 µs | 1104 µs | 1208 µs | 1219 µs | 3.8 µs | 73 ms total, max 2.4 ms | 1264 / 240 |

Both within the 1–100 ms interactive target (max < 1.22 ms); the small window
still shows the expected credit-wait/control-frame overhead (1264 client credit
frames vs 240, 73 ms cumulative wait, max 2.4 ms) while interactive p99 stays
~1.2 ms. Bulk upload completes with exact hashes and both directions drain
cleanly (FIN-after-drain). This is the coexistence data point; it is a harness
over the credit bridge, not a claim about the production SEPARATE front path.

## Deterministic fuzz/property + large-transfer E2E (RUN)

- `tests/relay_credit_fuzz.rs` (3 tests, passing, stable across repeated runs,
  clippy/fmt clean; deterministic xorshift64* seeds):
  - `prelude_fuzz_accepts_valid_rejects_invalid`: 2000 preludes (random +
    structured mutations of opcode/version/CAP_CREDIT/zero limits/byte flips);
    accepts iff structurally valid, rejects otherwise, no panic (accepted=812,
    rejected=1188 in the seed printed by the test).
  - `frame_fuzz_terminates_no_panic_no_hang`: 200 random frame streams (DATA/
    CREDIT/FIN/RESET/garbage, oversize/stale/overflowing) fed after a valid
    prelude then peer EOF; every stream terminates within the idle deadline
    with Ok or a clean `CreditError` — no hang, no panic (JoinError would
    fail).
  - `roundtrip_property_pure_echo`: 40 cases, random payloads (0..300 KiB) ×
    random (window, max_frame) incl. 1 KiB and 64 KiB frames, exact echo in
    both directions (upload + server→app echo), clean EOF.
- `tests/p32_relay_credit_large.sh` (13/13 PASS, stable across 5 runs) against
  the real binary: 2 MiB/5 MiB full+upload at w=65536/w=2MiB/w=1024, early
  (pre-upload) large downloads 2 MiB/5 MiB via `recv`, and a 1 MiB early
  banner + 81499 concurrent upload combo — all at w65536/w2MiB/w1024, exact
  bytes. These combos are NOT in the base 16-case matrix.
- `tests/relay_credit_negatives.rs` (5 tests, passing, clippy/fmt clean):
  exact budget boundaries — at max_frames / max_total all frames/bytes are
  forwarded in full (no truncation at the limit), while max_frames+1 and
  max_total+100 are rejected (fail-closed) without forwarding past the limit;
  oversize DATA (> peer max_frame) and u32::MAX length rejected before
  allocation; RESET terminates cleanly (no hang/panic). Complements the random
  fuzz with exact boundaries.
- `tests/relay_credit_recovery.rs` (3 tests, passing, clippy/fmt clean):
  - `isolation_under_load_no_cross_contamination`: 24 concurrent sessions × 256 KiB distinct payloads — all correct, zero cross-contamination.
  - `mass_disconnect_recovery_no_stale_state`: 16 sessions × 1 MiB, 8 abruptly aborted mid-transfer; the 8 survivors complete correctly and 8 fresh sessions after recover correctly (no stale-state leakage, resource recycling).
  - `repeated_connect_disconnect_cycles_recycle`: 40 connect/disconnect cycles + a post-churn session, all correct.
- **R33 P1 correction (reverses the R32 "harness artifact" classification):** the
  in-process large early-banner + upload truncation at max_frame=64 KiB / window
  1 MiB+ is a REAL relay-credit defect, not a harness artifact — the real binary
  exhibits it too (intermittent, full-duplex, window 1 MiB, mf 65536, early
  upload FIN). Root cause: `credit_inner` drove a multi-step `read_frame` future
  inside a `tokio::select!` that was dropped mid-frame when another branch
  (read_raw/EOF or sleep) completed first, consuming partial frame bytes and
  losing the frame state (the next parse read a payload byte as an opcode, and
  the stream desynced at 65536). Every in-process truncation showed the
  `read_frame` future abandoned with +32768 bytes consumed and no completed
  frame; successes never did. Fixed in commit 44bb89e by replacing the stream
  `read_frame` with a persistent `BytesMut` reassembly buffer plus
  cancellation-safe `read_buf`, and parsing/processing frames outside any
  cancellable read future, so partial frame state survives. Covered by
  `tests/relay_credit_fix_regression.rs` (in-process, content-verified; fails
  ~40%/iter on the old code, passes 40/40 download + 20/20 full-duplex on the
  fix) and by the real-binary full-duplex matrix (window 1 MiB: pre-fix
  7/8 intermittent, fixed 8/8). Large-transfer E2E is no longer capped.

## Remaining (NOT RUN — per the plan, do not claim)

- Security negatives beyond the bridge unit tests + the deterministic
  prelude/framer fuzz above; SSTP 846-case runner discovery/execution;
  rc97/preflight isolation re-run.
- SSTP 846-case runner discovery/execution.
- rc97/preflight isolation re-run.

Note: additive framed control is not wire-neutral across endpoints that do not
speak this prelude; the relay-credit path requires both peers to implement it
(version-negotiated). Production relay/CONNECT/UDP bytes are untouched.