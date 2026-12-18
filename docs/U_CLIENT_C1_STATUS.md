# U-CLIENT C1 Status — Increment 1 (self-test scaffold)

Status: C1 increment 1 implemented and verified on `feature/unified-client`,
commit `10202fa` (increment 1) and `e6ab409` (session ownership
refactor). Worktree `/home/makoto/sstp-client`. Date: 2026-12-18.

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

## 3. What is not implemented / next increments

| Increment | Work | Exit evidence |
|---|---|---|
| C1.2 | Wire TLS client + SSTP HTTP/frames + PPP LCP/CHAP-MSCHAPv2/IPCP against a controlled test server; Crypto Binding verification on the actual TLS leaf; reject wrong password/cert/nonce/MAC | Real handshake logs, rejection tests, no data before Ready |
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
| Unit tests | `cargo test` | 21 passed, 0 failed (lib 21, bin/doc 0); includes 5 ownership tests |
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
- No network connection, OS route/DNS/NIC/firewall/system-proxy change, service
  registration, or customer/production use. Only local self-tests and builds.
- Upstream libraries unmodified; no forks; no custom crypto/stack. MS-CHAPv2/
  Crypto Binding logic is reused from the server's tested primitives, not
  reimplemented here.
- Credentials are never stored in the profile/config/logs; the profile only
  references a credential store/TTY prompt for a later increment.
- The temporary client→server path dependency is explicit and documented; the
  dependency direction is one-way for now (server does not depend on client).

## 6. Risks / open questions

- Temporary reverse dependency must be replaced by a shared `common` crate
  before scaling; server policy must not be copied into the client.
- Self-test does not exercise TLS/SSTP/PPP over a socket, certificate validation,
  Crypto Binding on the wire, or the netstack relay. A green self-test is not
  interop evidence.
- U3 netstack 0.2.5 lifecycle findings (same-4-tuple TIME-WAIT/failed-SYN
  cooldown, shutdown coupling, internal socket/task visibility) are not yet
  exercised by the client; C1.3/C1.5 must test the client's active path.
- Windows native build/CI not attempted for this increment.
- Single-profile/single-process/single-session assumption holds for C1; C3
  changes the isolation model.

## 7. Next action

Proceed to C1.2 (wire client session against a controlled test server) with the
same fail-closed gates, then add the relay/fronts. C1 acceptance remains open
until the §3 exit evidence is produced and reviewed. Product adoption/release
still requires separate owner approval.