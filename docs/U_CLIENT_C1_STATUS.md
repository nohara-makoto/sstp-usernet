# U-CLIENT C1 Status — Increment 1 (self-test scaffold)

Status: C1 increment 1 implemented and verified on `feature/unified-client`,
commit `10202fa` (increment 1), `e6ab409` (session ownership
refactor), and `6326168` (C1.2 wire client). Worktree
`/home/makoto/sstp-client`. Date: 2026-12-18.

This is a scaffold/self-test increment, **not** a connected client. C1 acceptance
(`U_CLIENT_DEV_PLAN.md` §6) is **not** met yet: there is no wire SSTP/PPP session,
no Crypto Binding on the wire, no user-mode TCP relay, no SOCKS5/HTTP CONNECT,
no Windows build evidence, and no flow/teardown/resource e2e. See §3.

## 1. What is implemented

Standalone crate `client/` (own `[workspace]`, so the server workspace is
unaffected), library `sstp_client` + binary `sstp-client`:

| File | Purpose |
|---|---|
| `client/src/config.rs` | Profile TOML validation. `deny_unknown_fields`; no `password`/NT-hash field. Loopback-only SOCKS5/HTTP listeners on distinct ports; username/credential_ref/bounds validated. |
| `client/src/session.rs` | Ordered phase state machine (Init → Lcp → Authenticating → CryptoBinding → Ipcp → Ready → Closing → Closed). `allow_ip()` is true only in Ready; duplicates/out-of-order/post-close events error; no public Ready constructor shortcut. |
| `client/src/proxy.rs` | Shared readiness gate: `NotReady` before Ready, and `UnsupportedIncrement` after Ready because the relay is not implemented. No fake success. |
| `client/src/self_test.rs` | RFC 2759 / MS-SSTP vector checks, SSTP/PPP framing round-trips, malformed/oversized/duplicate rejection, config/gate checks. Prints PASS/FAIL only; no credentials/hashes. |
| `client/src/bin/sstp-client.rs` | Minimal CLI: `self-test`, `--version`, `--help`. Explicitly states this increment does not connect or relay. |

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
| C1.3 | Shared-session user-mode TCP relay with flow IDs/epochs, bounded table, backpressure/half-close/timeouts; stale-flow isolation | Bidirectional TCP, reconnect, no stale data, FD/IP checks |
| C1.4 | Loopback SOCKS5 CONNECT and HTTP CONNECT fronts (distinct fixed ports), max flows/deadlines/errors | Protocol conformance, denial/limits, no OS changes |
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
| Total | `cargo test` | 27 passed / 0 failed (21 unit + 6 integration) |
| Lint | `cargo clippy --locked --all-targets -- -D warnings` | clean |
| Format | `cargo fmt --all -- --check` | clean |
| Release/musl build | `cargo build --release --locked --target x86_64-unknown-linux-musl` | success (~1m19s) |
| Static link | `file`, `ldd`, `readelf -lW \| grep INTERP` | ELF static-pie, `statically linked`, 0 INTERP |
| Binary self-test | `target/.../musl/release/sstp-client self-test` | `PASS: C1 increment 1 self-test` |
| Server workspace | root `cargo metadata --no-deps` | OK (client does not enter server workspace) |

The debug test binary and the release musl binary both pass the self-test.
`client/target/` is git-ignored.

## 5. Constraints / compliance

- Crate has `#![forbid(unsafe_code)]`; no `unsafe`, FFI, TUN, raw sockets, or
  external commands in this increment.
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
- Windows native build/CI not attempted for this increment.
- Single-profile/single-process/single-session assumption holds for C1; C3
  changes the isolation model.

## 7. Next action

C1.2 is implemented (`6326168`): the wire client and 6 in-process
integration/negative/cleanup tests pass (27 total). Proceed to C1.3
(shared-session user-mode TCP relay/flow isolation), then C1.4 fronts and
C1.5 teardown/load. C1 acceptance remains open until the §3 exit evidence is
produced and reviewed; product adoption/release still requires separate owner
approval.