# U-CLIENT C1 Status — C1.3/C1.4 implementation (2026-12-18)

Status: C1.3 (active TCP relay) and C1.4 (loopback SOCKS5/HTTP CONNECT fronts)
are implemented and pass all in-process unit/integration tests (36 total) and
the independent-process basic E2E (64 KiB both proxies, authorization, UDP
refusal, disconnect teardown). The independent large/parallel data matrix has
reproduced open defects (RST/early close, intermittent stalls, large-body
truncation) and is recorded as FAIL/BLOCKED, not PASS. Windows native
build/interop is NOT RUN (no MSVC toolchain/Windows hardware). C1 acceptance
is therefore **not** met until the large/parallel E2E defects are fixed and a
clean full matrix is obtained. Base: increment 1 `10202fa`, ownership
`e6ab409`, C1.2 `6326168`, C1.3 `a696d46`; worktree
`/home/makoto/sstp-client`, branch `feature/unified-client`. Date: 2026-12-18.

## 1. What is implemented

Standalone crate `client/` (own `[workspace]`, so the server workspace is
unaffected), library `sstp_client` + binary `sstp-client`:

| File | Purpose |
|---|---|
| `client/src/config.rs` | Profile TOML validation. `deny_unknown_fields`; no `password`/NT-hash field. Loopback-only SOCKS5/HTTP listeners on distinct ports; username/credential_ref/bounds validated. C1.4 profile adds server_name/ca_file/vpn_subnet/gateway_ip/mtu/idle_timeout_ms/allow_cidrs (mtu defaults to 1400 when omitted). |
| `client/src/session.rs` | Ordered phase state machine (Init → Lcp → Authenticating → CryptoBinding → Ipcp → Ready → Closing → Closed). `allow_ip()` is true only in Ready; duplicates/out-of-order/post-close events error; no public Ready constructor shortcut. |
| `client/src/proxy.rs` | C1.4 front: concurrent SOCKS5 CONNECT + HTTP CONNECT on one shared `Arc<WireSession>`, explicit CIDR authorization before any flow, error replies, UDP ASSOCIATE/BIND and IPv6 refusal (never success), `copy_bidirectional`, shutdown abort/reap. (Increment 1's readiness-only `UnsupportedIncrement` scaffold was replaced by this front; the C1.2 self-test Ready expectation was updated accordingly.) |
| `client/src/tcp_stack.rs`, `tcp_buffer.rs` | C1.3 active smoltcp TCP runtime/flows/epochs/limits/backpressure/half-close/timeouts/cleanup, and the bounded device/queues. |
| `client/src/datapath.rs`, `wire.rs` | TLS/SSH pumps and reaper; DataPath connection, `connect_flow`, `is_usable`, `&self` close/teardown; generation/stale-flow isolation. |
| `client/src/policy.rs` | C1.4 `AllowList` (IPv4 CIDR, empty deny, DOMAINNAME → OS resolver → allowed IPv4 only). |
| `client/src/cli.rs`, `client/src/bin/sstp-client.rs` | C1.4 `run --profile`: CA PEM/DER load, credential tty/file, WireConfig setup, both listeners concurrent, READY, SIGINT/SIGTERM, session-loss watchdog, bounded shutdown. |
| `client/tests/proxy_fronts.rs` | C1.4 integration: shared session, concurrent fronts, allow/deny, UDP/BIND refusal, proxy 407, HTTP bad requests, teardown. |
| `client/qa_suite.sh` | Independent-process basic E2E + size×parallelism matrix + disconnect teardown, RSS/FD sampling, per-cell records, nonzero exit on failure. |
| `client/src/self_test.rs` | RFC 2759 / MS-SSTP vector checks, SSTP/PPP framing round-trips, malformed/oversized/duplicate rejection, config/gate checks. Prints PASS/FAIL only; no credentials/hashes. |
| `client/src/bin/sstp-client.rs` | CLI: `self-test`, `run --profile`, `--version`, `--help`. States the PoC scope. |

The crate uses the server library's already-tested protocol/crypto primitives
via a temporary path dependency (`sstp-usernet`, `default-features = false`).
The server/integrated package does **not** depend on the client. The next
increment will extract a shared `common` crate and remove the reverse
dependency, per `docs/client-commonization-policy.md`.

## 2. Fail-closed design notes

- Profile input cannot smuggle a plaintext password or NT hash: unknown fields
  are rejected and no secret field exists in the schema.
- The data-path gate is the logical AND required by AGENTS.md §5.4; `allow_ip`
  is false at every phase before Ready and after Closing/Closed.
- A Ready session does not claim a working proxy: `ensure_proxy_ready` returns
  `UnsupportedIncrement` in this increment.
- All transitions are ordered and private to the module; the state cannot be
  constructed in a shortcut Ready state from outside.
- Self-test vectors are public test values (`clientPass`), not production
  secrets. Output contains only PASS/FAIL and check names.

### 2.1 Session ownership review (implemented, commit `e6ab409`)

- `Session` is a shared handle (`Arc<Core>`) with a process-unique generation
  and `Mutex<SessionState { phase, alive }>`. `Clone` shares the same
  generation/state; it is not an independent Ready copy.
- `close()` sets `alive=false` and `Closing` on the core, so every clone loses
  `allow_ip` immediately; transitions on a closed session error.
- `finish_close()`/`close_complete()` reach `Closed` idempotently.
- `CloseOnDrop` closes on early return/drop/async abort, covering cancellation
  cleanup. Transitions hold a short `std Mutex` and never cross `.await`.
- Real I/O must keep one logical owner and use handles only for gate checks;
  do not create independent Ready states or duplicate authorization.
- Tests: clone invalidation, generation uniqueness, drop idempotence, and
  async abort closing the shared session. 21 tests pass; fmt/clippy clean;
  musl release build/self-test pass.

### 2.2 C1.2 wire client (implemented, commit `6326168`)

- `client/src/wire.rs`: TLS (rustls/aws-lc-rs, root CA DER, SNI), SSTP
  `SSTP_DUPLEX_POST` HTTP/1.1 with a 200 check, Call Connect Request/Ack and
  CB-request nonce extraction, PPP LCP (Request/Ack/Configure-Ack), MS-CHAPv2
  with the server's Success authenticator response verified, Crypto Binding
  SHA-256 built over the **actual TLS leaf** (not a file), and IPCP to Ack
  (assigned IP). The shared `Session` gate reaches `Ready` only after IPCP
  Ack; any error/timeout closes the gate and drops the socket. `WireSession`
  exposes no data path before Ready and has orderly `close()`/best-effort
  `Drop` cleanup.
- `client/tests/wire_handshake.rs`: in-process server (server library
  `init::generate` + `run_on_managed`, dedicated test CA, alice/clientPass)
  integration tests: Ready/assigned IP/orderly close/reconnect; wrong password
  rejection/recovery; wrong ServerName; bad CA; tampered CB (Mac/Nonce/
  CertHash) rejection/recovery; abrupt drop reclaim/reconnect. 6 tests pass.
- The password is held in memory (`Zeroizing`) for the PoC; production must
  use a credential store/TTY. The CB corruption hook is test-only (default
  `None`) and exists only to prove negative rejection. No TCP relay/proxy
  front (C1.3/C1.4) and no Windows build yet.

## 3. What is not implemented / next increments

| Increment | Work | Exit evidence |
|---|---|---|
| C1.2 | **Done (`6326168`):** wire TLS/SSTP/PPP client + MS-CHAPv2/server authenticator verification + Crypto Binding on the actual TLS leaf + IPCP, with negative cases and cleanup | 6 integration tests pass (Ready/IP, close/reconnect, wrong password, bad CA/name, tampered CB Mac/Nonce/CertHash, abrupt drop); no data path before Ready |
| C1.3 | **Implemented (`a696d46` + datapath/wire wiring):** shared-session active TCP relay, flow IDs/epochs, bounded table/backpressure/half-close/timeouts, stale-flow isolation | 5 `tcp_relay` integration tests pass; 1 MiB + 8×256 KiB in-process 10/10 repeats; close/reclaim/reconnect and flow-limit pass. Independent large/parallel E2E has open defects (RST/stalls/truncation) — not a full PASS |
| C1.4 | **Implemented:** loopback SOCKS5 CONNECT + HTTP CONNECT fronts on one shared session, authz, errors, UDP/BIND/IPv6 refusal, CLI/run, watchdog | 2 `proxy_fronts` tests pass; independent basic E2E PASS (64 KiB both, denied 0x02, UDP 0x07, disconnect). Independent large/parallel matrix FAIL/BLOCKED (see §4) |
| C1.5 | Teardown/reload/load: resource/FD/log checks, retry/cooldown per U3 evidence, no fixed sleeps as product fix | Teardown/reconnect e2e, resource bounds, clean full matrix after E2E fixes |
| C1.5 | Teardown/reload/load: resource/FD/log checks, retry/cooldown per U3 evidence, no fixed sleeps as product fix | Teardown/reconnect e2e, resource bounds |
| C1.6 | Build/CI: Linux musl static (done for increment 1), Windows native, dependency/SBOM/deny guards | CI matrix, SBOM, static-link checks |

UDP/DNS, second-server interop, multi-profile/isolation, WSTP, and normal VPN
remain C2–C5 and are out of scope here.

## 4. Verification evidence

Commands run from `/home/makoto/sstp-client/client` (unless noted):

| Check | Command | Result |
|---|---|---|
| Unit tests | `cargo test --lib` | 21 passed, 0 failed (lib 21, bin/doc 0); includes 5 ownership tests |
| Wire integration | `cargo test --test wire_handshake` | 6 passed, 0 failed (~0.8s): Ready/IP/close/reconnect, wrong password, wrong ServerName, bad CA, tampered CB Mac/Nonce/CertHash (each with recovery), abrupt drop/reconnect |
| Total (increment 1/C1.2) | `cargo test` | 27 passed / 0 failed (21 unit + 6 integration) at that point |
| C1.3/C1.4 tests | `cargo test --locked` (client) | 36 passed / 0 failed — 23 lib, 2 `proxy_fronts`, 5 `tcp_relay`, 6 `wire_handshake` |
| C1.3 large/parallel (in-process) | `cargo test --test tcp_relay tcp_large_single_and_parallel` ×10 | 10/10 pass |
| C1.4 fronts (in-process) | `cargo test --test proxy_fronts` | 2 passed / 0 failed |
| Independent basic E2E | `MODE=basic BUILD=1 ./qa_suite.sh basic` | PASS: 64 KiB SOCKS5/HTTP, denied 0x02, UDP 0x07, server-disconnect teardown |
| Independent matrix | `MODE=all MATRIX_OUT=... ./qa_suite.sh all` | 1 KiB/64 KiB all parallelisms PASS; 256 KiB par≥4, 1 MiB/10 MiB cells FAIL/BLOCKED (RST/stalls/truncation); one sample recorded in `U_CLIENT_C1_TEST_MATRIX.md` §2 |
| In-process large C1.3 ×10 | `tcp_large_single_and_parallel` loop | 10/10 PASS (contrast: independent large/parallel open defects) |
| C1.3 large/parallel (in-process) | `cargo test --test tcp_relay tcp_large_single_and_parallel` ×10 | 10/10 pass |
| Lint/Format (C1.4 changes included) | `cargo clippy --locked --all-targets -- -D warnings`; `cargo fmt --all -- --check` | clean |
| Release/musl build (client + server) | `cargo build --release --locked --target x86_64-unknown-linux-musl --bin sstp-client --bin qa_setup` (client workspace) and `--bin sstp-usernet` (root) | client success (static-pie, not stripped); server success (static-pie, stripped) |
| Static link/self-test (client + server) | `file`, `readelf -lW \| grep INTERP`, `ldd`, musl `self-test`, `--version` | client static-pie/no PT_INTERP/statically linked/self-test PASS; server static-pie/no PT_INTERP/statically linked/`--version` OK |
| Root workspace test | root `cargo test --locked -p sstp-usernet --lib` | 204 passed / 0 failed / 2 ignored (11.92s). The full root integration run was not completed in this pass (an earlier background run produced no results and was stopped); the client 36/36, fmt, and clippy are clean. |
| Windows native build/interop | `cargo check --target x86_64-pc-windows-msvc` / Windows client | NOT RUN/BLOCKED: no MSVC toolchain; aws-lc-sys C build used host `cc` and failed (pthread types). No Windows hardware. |
| Root workspace test/release/build | root `cargo test`/`cargo build --release --target x86_64-unknown-linux-musl` | Re-capture in the final QA step (a root test run was in progress when this status was written); client 36/36 and fmt/clippy are clean. |

The debug test binary and the release musl binary both pass the self-test.
`client/target/` is git-ignored.

## 5. Constraints / compliance

- Crate has `#![forbid(unsafe_code)]`; no `unsafe`, FFI, TUN, raw sockets, or
  external commands in C1.3/C1.4. The client's active TCP uses smoltcp 0.14
  safe APIs; the server keeps upstream netstack-smoltcp 0.2.5 unmodified.
  C1.4 adds `rpassword`, `rustls-pemfile`, and tokio signal/macros/rt
  dependencies; `file:` credentials are QA/autonomy only (production needs a
  credential store/TTY), and no password/NT hash is stored in profiles.
- No external/customer/production use. C1.2 tests start a local in-process
  server on loopback and connect the wire client to it; there are no OS
  route/DNS/NIC/firewall/system-proxy changes or service registrations.
- Upstream libraries unmodified; no forks; no custom crypto/stack. MS-CHAPv2/
  Crypto Binding logic is reused from the server's tested primitives, not
  reimplemented here.
- The profile/config never stores a plaintext password/NT hash. The C1.2 PoC
  takes a test password in memory (`Zeroizing`) for the in-process test;
  production must retrieve it from a credential store/TTY. The CB corruption
  hook is test-only (default `None`). No secrets are logged.
- The temporary client→server path dependency is explicit and documented; the
  dependency direction is one-way for now (server does not depend on client).

## 6. Risks / open questions

- Temporary reverse dependency must be replaced by a shared `common` crate
  before scaling; server policy must not be copied into the client.
- Self-test alone does not exercise TLS/SSTP/PPP over a socket. C1.2 adds an
  in-process wire handshake plus negative cases (wrong password/CA/name,
  tampered CB, abrupt drop), but the TCP relay/proxy fronts, Windows build,
  and production credential retrieval remain.
- The C1.2 test uses a test-only password in memory and a test-only CB
  corruption hook; neither is a production credential/relay path. The in-process
  server is the server library, not an independent third-party interop test.
- U3 netstack 0.2.5 lifecycle findings (same-4-tuple TIME-WAIT/failed-SYN
  cooldown, shutdown coupling, internal socket/task visibility) are not yet
  exercised by the client; C1.3/C1.5 must test the client's active path.
- Windows native build/CI not attempted for this increment; the MSVC
  `cargo check` attempt failed in aws-lc-sys C compilation with the host `cc`
  (no MSVC toolchain), which is an environment limitation.
- Independent large/parallel E2E defects (RST/early close, intermittent stalls,
  large-body truncation) are open. In-process C1.3 large/parallel is stable
  10/10, so the separate server-process/netstack egress and/or client front/flow
  path needs minimization; the matrix is flaky and one sample is not a stable
  PASS claim.
- Root workspace test/release capture and a final musl static re-check for the
  C1.4 CLI additions were pending when this status was written; the client
  36/36, fmt, and clippy are clean.
- Single-profile/single-process/single-session assumption holds for C1; C3
  changes the isolation model.

## 7. Next action

C1.3 (`a696d46`) and C1.4 (front/CLI/QA) are implemented, with 36/36 in-process
tests passing and the independent basic E2E passing. The blocking item for C1
acceptance is the independent large/parallel E2E: minimize and diagnose the
RST/early-close, intermittent stalls, and large-body truncation (server-process
netstack egress vs client Flow/front backpressure), fix or compare an unmodified
smoltcp backend per the design rules, then re-run the full matrix and add
dedicated timeout/leak soak tests. Windows native build/interop needs an MSVC
toolchain/CI (currently NOT RUN). After those, re-capture the root workspace
test/release/musl static evidence and update this status; C1 acceptance remains
open until a clean full matrix and the remaining exit evidence are reviewed.
Product adoption/release still requires separate owner approval.