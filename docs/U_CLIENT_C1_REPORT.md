# U-CLIENT C1 Report — Increment 1 (2026-12-18)

Status: increment 1 implemented and verified, plus the session ownership
review; branch `feature/unified-client`, commits `10202fa` (increment 1),
`e6ab409` (ownership refactor), and `6326168` (C1.2 wire client). Worktree
`/home/makoto/sstp-client`.

This report covers C1 increment 1 (self-test scaffold), the session ownership
review, and the C1.2 wire client/integration. It is **not** C1 acceptance and
makes no relay/proxy/Windows/third-party interop/production claim.

## 1. Scope

Prove that a client-only scaffold can encode the C1 safety gates and exercise
public RFC/MS-SSTP vectors without a network connection:

- profile validation with no plaintext/NT-hash field and loopback-only,
  distinct-port listeners;
- a fail-closed session state machine whose IP gate opens only after LCP,
  authentication success, Crypto Binding verification, and IPCP/IP reservation;
- a proxy readiness gate that never fakes a relay;
- self-tests for MS-CHAPv2, Crypto Binding, SSTP/PPP framing, config, and gates.

## 2. Change set

| Path | Change |
|---|---|
| `client/Cargo.toml`, `client/Cargo.lock` | Standalone crate; own `[workspace]`; temporary path dependency on the server library with `default-features = false` (WSTP sidecar disabled); locked deps. |
| `client/src/lib.rs` | Module exports; `#![forbid(unsafe_code)]`; documentation of scope and temporary coupling. |
| `client/src/config.rs` | Profile schema/validation + unit tests (valid, plaintext rejection, non-loopback listeners, same ports, bad username/ref, bounds, non-IPv4/hostname). |
| `client/src/session.rs` | Ordered phase state machine + IP gate + close/terminal semantics + unit tests (gate closed until Ready, duplicates/out-of-order, close from each phase/Ready, terminal). Ownership refactor: shared handle (`Arc<Core>`, unique generation, `alive`), `Clone` shares state instead of copying Ready, `CloseOnDrop` for drop/async cancellation. |
| `client/src/proxy.rs` | Readiness gate + front types; `NotReady` before Ready, `UnsupportedIncrement` after Ready; unit tests. |
| `client/src/proxy.rs`, `client/src/self_test.rs` | Removed now-unneeded `mut` bindings after the `&self` transition API. |
| `client/Cargo.toml`, `client/Cargo.lock` (test-only) | Added `tokio` dev-dependency (`rt`/`macros`/`time`/`sync`/`net`/`io-util`) for the async cancellation and in-process server tests; no runtime dependency added. |
| `client/src/wire.rs` | C1.2 wire client: TLS (rustls/aws-lc-rs, root CA DER, SNI), SSTP HTTP POST/200, Call Connect/Ack nonce, LCP, MS-CHAPv2 + server authenticator verification, Crypto Binding SHA-256 over the actual TLS leaf, IPCP to Ack; timeouts/cleanup; test-only CB corruption hook; no data path before Ready. |
| `client/tests/wire_handshake.rs` | In-process server integration (6 tests): Ready/assigned IP/close/reconnect, wrong password, wrong ServerName, bad CA, tampered CB (Mac/Nonce/CertHash) rejection/recovery, abrupt drop reclaim/reconnect. |
| `client/src/self_test.rs` | Vector/framing/config/gate self-tests + two test entries. |
| `client/src/bin/sstp-client.rs` | CLI (`self-test`, `--version`, `--help`), explicit self-test-only wording. |
| `docs/U_CLIENT_C1_STATUS.md` | Status/non-claims/next increments. |
| `docs/U_CLIENT_C1_REPORT.md` | This report. |
| `docs/U_CLIENT_DEV_PLAN.md` | Corrected phase effort total (27-52 → 27-54) with the per-phase sum rationale. |
| `.gitignore` | `/client/target/`. |

## 3. Verification matrix

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | clean |
| Lint | `cargo clippy --locked --all-targets -- -D warnings` | clean |
| Tests (unit) | `cargo test --lib` | 21 passed / 0 failed (lib), 0 bin, 0 doc |
| Wire integration | `cargo test --test wire_handshake` | 6 passed / 0 failed (~0.8s) |
| Total | `cargo test` | 27 passed / 0 failed (21 unit + 6 integration) |
| Release musl build | `cargo build --release --locked --target x86_64-unknown-linux-musl` | success |
| Static linkage | `file`, `ldd`, `readelf -lW \| grep INTERP` | static-pie ELF, `statically linked`, no PT_INTERP |
| Runtime self-test (musl release) | `sstp-client self-test` | PASS |
| Root workspace | `cargo metadata --no-deps` at server root | OK; client excluded via own `[workspace]` |
| Server build impact | root metadata/build not required for increment 1 | no server source changes |

Environment: Linux x86_64, Rust stable with `x86_64-unknown-linux-musl`
installed. No external services, credentials, or customer/production systems
were contacted.

### 3.1 Issues found and fixed before commit

These were development-time compile/lint/format defects in the new code, not
product logic and not skipped tests:

1. unused `self` import in `self_test.rs` (removed);
2. moved-value use in the `arr` helper (captured length before `try_into`);
3. clippy `manual_is_multiple_of` (use `is_multiple_of`, allowed by rust-version 1.100);
4. CLI string-slice pattern matching (match on the first argument string);
5. `cargo fmt` reformatting.

No assertions were weakened, no tests skipped, and no `#![allow]`/warnings
suppression was added.

### 3.2 Session ownership review and verification (commit `e6ab409`)

Reviewed before real I/O, as requested. The old `#[derive(Clone)]` copied the
`phase` value, which could duplicate a Ready authorization state. The new model:

- `Session` is a shared handle to `Arc<Core>` with a process-unique generation
  and a `Mutex<SessionState { phase, alive }>`. `Clone` shares the core and
  generation; it is not an independent state copy.
- `close()` sets `alive=false` and `Closing` on the core, so every clone loses
  `allow_ip` immediately; transitions on a closed session error.
- `finish_close()`/`close_complete()` reach `Closed`; teardown is idempotent.
- `CloseOnDrop` calls `close_complete` on early return, panic-unwind/drop, or
  async task abort, covering cancellation cleanup.
- Transitions hold a short `std Mutex` and never cross `.await`; no IP/
  credential/secret is stored. The real client must keep one logical owner and
  use handles only for gate checks, not create independent Ready states.

Verified by 5 new tests (21 total): clone observes invalidation, generations
are unique per session, close-on-drop closes the shared handle, terminal close
is idempotent, and aborting a parked task drops the guard and closes the
shared session (observer sees `Closed`, `allow_ip == false`). fmt/clippy
(`-D warnings`) clean; musl release build and self-test still pass.

### 3.3 C1.2 wire client and integration (commit `6326168`)

Implemented a real wire client and exercised it against the server library
started in-process (dedicated test CA, `alice/clientPass`, loopback):

- TLS with rustls/aws-lc-rs, root CA verification, and SNI `localhost`;
- SSTP `SSTP_DUPLEX_POST` HTTP/1.1 with a 200 check, Call Connect Request/Ack,
  and CB-request nonce extraction;
- PPP LCP Configure/ACK/Configure-Ack;
- MS-CHAPv2 with the server's Success authenticator response verified
  (not just the code), then Crypto Binding SHA-256 over the **actual TLS leaf**
  (via rustls `peer_certificates`), the handshake nonce, and the derived HLAK;
- IPCP Ack/NAK/Request to Ack, yielding the assigned IPv4;
- the shared `Session` reaches `Ready` only after IPCP Ack; any error/timeout
  closes the gate and drops the socket; `WireSession` exposes no data path
  before Ready, with orderly `close()` and best-effort `Drop`.

Integration results (6 passed, ~0.8s): Ready/assigned IP (10.100.x.x, not the
server IP)/orderly close/reconnect; wrong password rejected then correct
connect recovers; wrong ServerName fails TLS; bad CA fails; tampered CB
(Mac/Nonce/CertHash) each rejected then correct CB recovers; abrupt drop
reclaims and reconnects. The password is `Zeroizing` in-memory for the PoC;
the CB corruption hook is test-only (default `None`). Remaining: TCP relay,
flow table, SOCKS5/HTTP CONNECT fronts, Windows build/CI, production credential
retrieval, and third-party interop (C1.3–C1.6/C2).

## 4. Self-test coverage and observed results

- NT hash: RFC/vector `clientPass` → `44ebba8d5312b8d611474411f56989ae`;
  whitespace not trimmed; astral/surrogate stable and distinct; 256 UTF-16
  units accepted, 257 rejected; empty/NUL rejected.
- MS-CHAPv2 (RFC 2759): ChallengeHash `D02E4386BCE91226`; NT-Response
  `82309ECD8D708B5EA08FAA3981CD83544233114A3D85D6DF`; Authenticator
  `S=407A5589115FD0D6209F510FE9C04566932CDA56`; wrong password/tampered NT
  response/tampered authenticator rejected.
- Crypto Binding: MS-SSTP SHA-256 vector `52A68EFD8CFFBF52770B8F0FE8EC73716583AF6D611EB6D179B3B20840985449`
  and SHA-1 vector `69915DD583D8062FEF16F61DB2F03290EC27CB6C`; tampered MACs
  rejected.
- SSTP/PPP framing: control/data round-trips, LCP/IPCP option round-trips,
  truncated/oversized/invalid frames rejected, duplicate IPCP option rejected.
- Config/gates: valid profile accepted; plaintext password field, non-loopback
  listener, shared proxy port, invalid username/ref, resource bounds, non-IPv4
  server/hostname rejected; IP gate closed until Ready and after close;
  out-of-order/duplicate transitions rejected; proxy refuses before Ready and
  returns `UnsupportedIncrement` after Ready (no fake relay).

All checks ran in both debug tests and the release musl binary (self-test).

## 5. Evidence gaps / non-claims

- C1.2 now exercises TLS/SSTP/PPP/MS-CHAPv2/Crypto Binding/IPCP over a real
  (loopback, in-process server) socket, including certificate validation and
  the server authenticator response. Remaining gaps: TCP/UDP relay, flow
  table, SOCKS5/HTTP CONNECT fronts, Windows build/CI, production credential
  retrieval, and third-party interop.
- No Windows build/CI, no third-party SSTP interop, no Windows client test.
- The self-test uses public test vectors; it does not validate any real
  credential and must not be treated as one.
- The temporary client→server path dependency is a research shortcut, not the
  final architecture; a shared `common` crate is still required.

## 6. Risks

- Temporary dependency may entangle server policy/build with the client; extract
  `common` before C1.3/C2.
- Green unit/self-tests can hide wiring/ordering bugs in the real protocol;
  C1.2 must use a controlled server and negative cases.
- U3 netstack 0.2.5 reductions may affect client teardown/retry; C1.3/C1.5 must
  measure the client's active path, not assume server findings.
- Single-profile assumption; C3 isolation/dup-network work is separate.
- Windows credential store/CA/trusted-boot conditions and native build remain
  unverified.

## 7. Next actions

1. C1.2 is implemented (`6326168`): wire TLS/SSTP/PPP client + MS-CHAPv2 +
   server authenticator verification + Crypto Binding (actual leaf) + IPCP,
   with negative cases (wrong password/CA/name, tampered CB Mac/Nonce/CertHash)
   and cleanup; 27 tests pass. No data path before Ready.
2. C1.3: shared-session user-mode TCP relay with epochs/flow IDs, bounds,
   backpressure/half-close, stale isolation; FD/IP/reconnect checks.
3. C1.4: SOCKS5 CONNECT + HTTP CONNECT loopback fronts with limits/errors.
4. C1.5: teardown/load/retry; incorporate U3 evidence without fixed sleeps.
5. C1.6: CI/build matrix (musl static, Windows native), dependency/SBOM/deny
   guards, docs/runbook.
6. Extract the shared `common` crate and remove the temporary reverse dependency
   before scaling (C1.3 or early C2).

C1 acceptance stays OPEN until the §3 exit evidence in
`U_CLIENT_DEV_PLAN.md` is produced and reviewed. Product adoption/release and
any production/customer use remain separate owner approvals.

## 8. Attestation

Work performed only in the owned worktree/repo and local builds/tests. No
credentials were created, used, or transmitted; no external/production system
was contacted; no device/network configuration was changed; no force push,
history deletion, or unapproved merge/release/deployment was performed. Public
test vectors only.