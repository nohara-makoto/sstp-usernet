# R42 unit 19 — share the active TCP stack (review 8143196842)

review 8143196842 (report=8143161216) asked for the client's active TCP stack and
bounded buffer to be shareable with the root crate without a circular dependency,
preserving behavior/limits/timeouts/epoch/close and doing a minimal normal check
(one client normal TCP test plus a root-side fixture/memory-channel check with a
known payload/response and clean release). This unit does exactly that; it does
not wire the WSTP internal resolver or add sockets/permissions/ACL/defaults.

## 1. Scope and files

- Moved the implementation from `client/src/tcp_buffer.rs` and
  `client/src/tcp_stack.rs` to the root crate as `src/tcp_buffer.rs` and
  `src/tcp_stack.rs` (same code, smoltcp reached through the root's existing
  `netstack_smoltcp::smoltcp` reexport; no new dependency, same smoltcp 0.14.0
  pin/lock).
- The client now keeps `client/src/tcp_buffer.rs` and
  `client/src/tcp_stack.rs` as re-export modules
  (`pub use sstp_usernet::tcp_buffer::*;` / `pub use sstp_usernet::tcp_stack::*;`),
  so the existing public paths `sstp_client::tcp_buffer::*`,
  `sstp_client::tcp_stack::*`, `sstp_client::Flow`, and the datapath imports
  (`crate::tcp_buffer::Flow`, `crate::tcp_stack::{StackError, TcpStack}`) remain
  unchanged. The old in-client implementations are gone (no duplicate runtime).
- Root `src/lib.rs` exposes `pub mod tcp_buffer; pub mod tcp_stack;`.
- The client's direct `smoltcp` dependency remains for datapath wire types; the
  moved engine uses the root reexport. No dependency versions/features changed.
- Public API, limits (8 items/8192 bytes per direction, max flows, idle/connect
  timeouts, epoch, close semantics), buffers, wakeups and shutdown behavior are
  the moved code unchanged. The moved `tcp_buffer` unit tests (7) run in the root.

## 2. Root-side minimal normal fixture

`tests/tcp_active_shared.rs` starts the shared active `TcpStack` as a single
virtual client (10.100.0.10/24, gateway 10.100.0.1) and bridges its raw IPv4
packets through an in-process mpsc channel to a passive `netstack-smoltcp`
server, which accepts the connection and bridges to a real OS TCP echo listener.
The test sends `HELLO-SHARED-STACK`, receives the same 18 bytes, shuts down the
flow, calls `TcpStack::shutdown` (clean true), and aborts the fixture helpers.
This is a root-side memory-internal packet channel with a real OS echo peer, not
a production WSTP/NAT path and not a substitute for the client/server SSTP test.

## 3. Measurements (actual commands, host debug, toolchain 1.100.1)

| Test | Result |
| --- | --- |
| `cargo test --locked -p sstp-usernet --test tcp_active_shared` | 1/1 PASS (0.20s; connect/write/read 18 bytes/echo match/clean shutdown) |
| `cargo test --locked -p sstp-usernet --lib tcp_buffer` | 7/7 PASS (moved buffer unit tests) |
| `cd client && cargo test --locked --test tcp_relay tcp_echo_basic_and_bidirectional` | 1/1 PASS (1.58s; real client SSTP/NAT path using the re-exported root stack) |
| `cargo clippy --locked -p sstp-usernet --lib --test tcp_active_shared --no-deps -- -D warnings` | exit 0 |
| `cd client && cargo clippy --locked --lib --test tcp_relay --no-deps -- -D warnings` | exit 0 |
| `cargo fmt --all -- --check` (root and client) | clean after `cargo fmt --all` |
| `cargo build --locked -p sstp-usernet --lib` and `cd client && cargo build --locked` | exit 0 |
- Execution counts: the new root fixture once, the client normal TCP test once, the moved buffer filter once. No full workspace/full client suite/triple rerun, no musl rebuild, no load/abnormal/fuzz.

## 4. Non-claims / remaining

- This is code sharing, not the WSTP internal-resolver wiring. `serve.rs`
  `build_wstp_config` still passes `internal_resolver: None`; the next step is
  connecting the existing `InternalResolver`/`ResolverContext`
  (`wstp/src/relay.rs`) to the shared stack/existing session API (previous U3
  note, not completed by design/plan alone).
- No new listener/socket/permission/ACL/default/policy/egress change, no
  privileged/TUN/raw dependency, no host setting change. The client still has
  its own wire/IPCP/TLS-specific code; only the active TCP engine/buffer moved.
- No real WSTP/TUN, real NAT/VTEP/load/abnormal/fuzz, no musl static rebuild,
  no full-suite triple run. The root fixture's passive server is a controlled
  test peer, not a managed production peer; the client real test is the real
  end-to-end path.
- Standing NOT PASS/UNVERIFIED items (Yamux isolation, client-initiated clean
  EOF, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, Soak INTERRUPTED, U4
  lifecycle/role-map memo) are unchanged.

## 5. Evidence

- `src/tcp_buffer.rs`, `src/tcp_stack.rs` (root moved code),
  `src/lib.rs` (public modules),
  `client/src/tcp_buffer.rs`, `client/src/tcp_stack.rs` (re-export shims),
  `tests/tcp_active_shared.rs` (root fixture).
- No secrets/PEM/keys/raw logs. Existing branch commit/push only; PR #1/merge/
  tag/release/publicization untouched.