R29 P5 — isolated credit echo over Engine.IO + inner TLS/RPK (status 2026-12-20)
================================================================================

Status: implemented, default-off, feature-gated (`credits`). Validated on the
real Engine.IO stack (WebSocket and HTTP long-polling, plain and outer-TLS) with
fail-closed negative tests. This is NOT the production relay wire and does not
change SSTP/WSTP production data paths.

What was built
--------------
`wstp/src/credit.rs` — an isolated credit echo protocol carried on the inner
TLS stream after the RPK handshake, plus CLI wiring:

* `serve --mode credit` (requires `--features credits`): inner TLS, then the
  server credit echo.
* `connect --credit [--credit-bytes N] [--credit-window W]`: inner TLS, then the
  client credit echo with a deterministic payload; success prints
  `WSTP_E0_CREDIT_OK` and exits 0 only after a matching DONE.

Default-off: `echo`, `relay`, `raw`, `connect` (non-credit) behavior is
untouched. The production relay/CONNECT paths and the raw echo are not modified.

Protocol (big-endian, additive framing on the inner TLS stream; the production
CONNECT/STATUS opcodes are not used):
  EC ver u8 rx_capacity u64 tx_max_frame u32 tx_max_frames u32 tx_max_total u64
  01 len u32 payload                             DATA
  ED dir u8 cumulative u64                       CREDIT
  EE reason u32                                  RESET
  EF total u64 hash32                            FINAL (sender finished sending)
  F0 total u64 hash32                            DONE (receiver finished echoing)

Credit semantics (sender-enforced, receiver bounded/fail-closed):
* Each side advertises rx_capacity (per direction) and TX limits. A TX window
  is the peer's rx_capacity; TX limits are the local config, RX limits are the
  peer's advertised TX limits.
* The client sends first. The server sends an initial C2S window credit and
  grants more C2S credit exactly as data is echoed (buffer freed), so the
  server receive buffer stays bounded by rx_capacity. Over-sent grants are
  clamped (never widen past the advertised window).
* DATA frames are capped by both windows and the peer echo limit, so a frame
  is always echoable in one frame; no reassembly/splitting is needed.
* FINAL carries the sender total/SHA-256; the server verifies it, drains the
  buffer, and replies DONE with the echo total/hash. The client verifies DONE
  and exits 0 only on a match. Any violation, unknown opcode, oversized frame,
  hash/total mismatch, truncation, or idle timeout fails closed (stream close,
  non-zero exit). Frames are length-prefixed and length/frame/total budgets are
  checked before allocation.

Validation performed (2026-12-20)
--------------------------------
Unit tests (`wstp/tests/credit_smoke.rs`, `--features engineio-client,credits`):
7/7 pass — round trips at 64 B, 4 KiB, and 64 KiB windows (5 KB/100 KB/200 KB),
plus four fail-closed negatives: oversized single frame, FINAL hash mismatch,
unknown opcode, and client rejection of a bad DONE.

Matrix (`wstp/tests/p5_credit_matrix.sh`, release build, throwaway CA/leaf for
outer TLS, loopback only): 8/8 pass —
  ws, polling, wss, https-polling
  x window 1024/300000 bytes and window 65536/2097152 bytes
Each case requires `WSTP_E0_CREDIT_OK` with the exact byte count. Evidence logs
are in `r26_poc/evidence/r29/p5/` (server logs, `credit_smoke.txt`).

Bugs found and fixed during validation (not hidden):
1. FINAL/DONE read 48 bytes after the opcode instead of 40 (1+8+32), desyncing
   the stream; fixed and covered by round-trip tests.
2. C2S credits were granted on buffer rather than echo, allowing the receive
   buffer to exceed rx_capacity; fixed with an initial window plus echo-based
   grants and clamped over-sent grants.
3. Client frame size did not bound by the remaining length (panic on the last
   frame) and did not cap by both windows/peer echo limit; fixed.
4. Harness case-pattern/URL bugs (https outer args not applied; wss used ws://)
   fixed; the matrix now passes 8/8.

Limitations / not done
----------------------
* engineioxide 0.18.1 `on_binary` is synchronous and cannot pause; the design
  is sender-enforced credits with a bounded fail-closed receiver. It is not a
  generic transport-pause solution and does not change the production relay.
* This is echo-only. Wiring credits into the production relay CONNECT/UDP data
  paths (P6) and the full relay four-transport matrix (P7) remain. Additive
  framing is not wire-neutral across endpoints: a peer without credit support
  cannot speak this protocol, so enabling it in the production relay requires
  version negotiation/peer credit exchange and must not alter existing
  CONNECT/STATUS bytes or grant egress.
* The credit path is feature-gated and default-off; production builds must not
  enable it. It is not a substitute for the SSTP authentication/ACL/Crypto
  Binding paths, which are untouched.
* No fuzzing yet for the credit frame parser beyond the unit negatives; resource
  limits are the configured windows/caps and idle timeout. Throughput is
  window-bounded (echo-based grants, not a generic flow-control solution).
* The matrix uses loopback and a throwaway CA; it does not validate production
  certificate chains, SNI proxies, or the SSTP product.

Next
----
P6: isolated relay credit integration (additive framing, version negotiation,
default-off) with the four-transport relay matrix; P7: fuzzing, resource/recovery
tests, and SSTP regression. Commit/push and CI verification after each change.

Reproduce
---------
  cd wstp
  cargo build --release --features client-bin,engineio-client,credits --bins
  cargo test --features engineio-client,credits --test credit_smoke
  ./tests/p5_credit_matrix.sh ./target/release/wstp-e0 /tmp/p5-matrix

Manual E2E example:
  ./target/release/wstp-e0 serve --listen 127.0.0.1:18443 --transport ws \
    --mode credit --credit-window 4096 --key srv --peer-spki cli.spki.der
  ./target/release/wstp-e0 connect --url ws://127.0.0.1:18443/ --transport ws \
    --key cli --peer-spki srv.spki.der --credit --credit-bytes 100000 \
    --credit-window 4096