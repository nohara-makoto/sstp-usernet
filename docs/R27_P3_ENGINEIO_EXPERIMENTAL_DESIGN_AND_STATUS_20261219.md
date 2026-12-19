# R27 P3 — Real Engine.IO experimental integration: design and status (2026-12-19)

Status: **design only; NOT IMPLEMENTED / NOT RUN in this pass.** No production
wire-format change, no production enablement, no Engine.IO fork/replace, no
new unsafe, no auth/ACL/Crypto Binding/privilege change. R26 HEAD `cbcfa5e`,
R25 candidate `fc1cce9`, R24 evidence preserved. The isolated custom-TCP PoC
is not a substitute for the real engineioxide/inner-TLS integration required
here.

## 1. Target architecture (preferred: WSTP-owned credits over unmodified Engine.IO)

Use the existing pinned `engineioxide 0.18.1` / `engineioxide-core 0.3.0`,
the existing unmodified `WstpHandler::on_binary` receive callback, and the
existing inner TLS 1.3/RPK stream. Add an **isolated experimental** credit
path (not production, not the production wire) with:

- Sender-side enforcement in the WSTP front (SOCKS5/HTTP CONNECT clients)
  before submitting DATA/control to the Engine.IO transport: byte credits,
  frame/count credits, and control credits; normal exhaustion = await/wait,
  never disconnect.
- Receiver-side release in the WSTP server (engineioxide `on_binary` ->
  bounded inbound channel/PipeStream -> inner TLS/relay application): grant
  credits only when bounded capacity is actually released (application read
  and configured transport write/flush policy), accounting for TLS records,
  Engine.IO fragmentation/frame counts, queue elements, and intermediate
  buffers.
- Explicit byte **and** frame/message-count budgets; a byte window alone must
  not allow fragmentation to exhaust a bounded message queue. Max frame,
  queue element counts, and a reserve/transport-byte-denominated window with
  explicit conversion.
- Bounded control capacity with scheduling/accounting; control messages must
  not bypass bytes already queued in the ordered stream. Define the ordered
  stream/control interaction and test it; normal data exhaustion waits,
  violations fail closed.
- Per-session and global memory budgets; absolute deadlines; fair scheduling;
  bounded abnormal termination; resource recovery.
- Isolated experimental path: a new flag/mode/binary or separate control
  framing, not enabled by default and not changing the production WSTP
  wire/compatibility. Existing inner TLS/RPK auth, ACL, Crypto Binding, and
  privilege boundaries preserved.

## 2. Integration points in the current tree (for the implementation)

- `wstp/src/engine_server.rs`: `WstpHandler::on_binary` currently
  `try_send` into a bounded `inbound` mpsc and closes on Full (fail-closed);
  outbound pump emits to engineioxide with bounded drain/deadline. Credit
  hooks: inbound release -> grant credits to the front; sender enforcement in
  the front before DATA/control; frame/count/control budgets; violation
  detection (DATA beyond window, oversized/invalid controls/settings).
- `wstp/src/adapter.rs` / `engine_client.rs`: `PipeStream` bounded channels,
  pumps, drain/absolute deadlines, task/shutdown ownership. Credit accounting
  and sender gating integrate at the PipeStream/application boundary; the
  existing outbound queue/backpressure is not a substitute for credits.
- `wstp/src/relay.rs` and the fronts (`socks5.rs`, `http_connect.rs`):
  application read/write points for release/enforcement; inner TLS stream is
  the WSTP payload; an isolated control framing/mode must not alter the
  production CONNECT/relay protocol.
- Transports: `ws`, `polling` (and outer TLS for WSS/HTTPS via the existing
  outer-TLS options) — all four must be exercised in the isolated path,
  including polling request/response boundaries and buffering.
- Inner TLS 1.3/RPK and the existing ACL/Crypto Binding remain unchanged;
  credit control rides the authenticated session and cannot create egress.

## 3. Test plan (P3/P4/P5/P6)

Four transports (WS, WSS, HTTP Long Polling, HTTPS Long Polling); sender
credits before DATA; byte+frame+control bounds; small windows 4 KiB–256 KiB,
frames 1–16 KiB, queue elements 8–64, high-BDP 512 KiB–4 MiB; staged
1 MiB/10 MiB/32 MiB/128 MiB/1 GiB, representative small configurations
first; exact integrity, no silent loss, no normal queue-overflow disconnects,
prompt credit recycling, bounded memory independent of total size; persistent
interactive + bulk, simulated RTT 1–100 ms via app-level harness, metrics
(RTT p50/p95/p99/max, jitter, queue residence/occupancy, outstanding credits/
starvation, credit-update latency, throughput/CPU, RSS/PSS/tasks/FDs, UDP age/
loss separately); security negatives (unauthorized expansion, duplicate/invalid
credits, overflow, oversized DATA, excessive fragmentation, DATA beyond credits,
invalid SETTINGS/version, RESET/cancellation, abrupt failure, multi-session
fairness, recovery). Absolute deadlines, no sleep-as-proof, deterministic
regression tests for every fix.

## 4. Explicit status

NOT IMPLEMENTED / NOT RUN for the real engineioxide/inner-TLS four-transport
credit path in this pass. The custom-TCP PoC is partial (see P2): the
non-compliant bounded fail-closed case passes, but the compliant
non-pausing (`credit_bounded`) and >window upload paths remain BLOCKED, and
large final-FIN/result completion is not green. No claim that the real-path
hypothesis is demonstrated; no Engine.IO replacement proposed; request PoC
fixes and a real-path prototype/measurement before production integration
review. Production wire remains unchanged.