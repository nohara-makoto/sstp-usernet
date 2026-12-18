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
the CB corruption hook is test-only (default `None`). C1.3 (active TCP relay)
and C1.4 (loopback SOCKS5/HTTP CONNECT fronts on one shared session) are
implemented; see §3.4 and the dedicated C1.3/C1.4 reports/matrix. Remaining
work is the independent large/parallel E2E defect fix, C1.5 teardown/load,
Windows build/CI, production credential retrieval, and third-party interop.

## 3.4 C1.3/C1.4 addendum (2026-12-18)

C1.3 (`client/src/tcp_stack.rs`, `tcp_buffer.rs`, `datapath.rs`, `wire.rs`
`connect_flow`/`is_usable`/`&self` close) implements an active smoltcp 0.14 TCP
client per session with flow IDs/epochs, 64 KiB per-flow buffers, bounded app
queues/backpressure, half-close FIN, connect/idle timeouts, max_flows, stale
recovery, and teardown on close. The server keeps unmodified netstack-smoltcp
0.2.5; the client uses smoltcp directly because netstack exposes only a
passive listener. No fork/unsafe/custom stack.

C1.4 adds `policy.rs` (explicit IPv4 CIDR allow; empty deny; DOMAINNAME via OS
resolver to allowed IPv4 only), a rewritten `proxy.rs` with concurrent SOCKS5
CONNECT and HTTP CONNECT on one shared `Arc<WireSession>` (authz before any
flow, error replies, UDP ASSOCIATE/BIND and IPv6 refused, `copy_bidirectional`,
shutdown abort/reap), `cli.rs` `run --profile` (CA PEM/DER, `tty`/`file`
credentials, both listeners, READY, SIGINT/SIGTERM, session-loss watchdog), CLI
wiring, and `tests/proxy_fronts.rs` (2 integration tests). `qa_suite.sh` runs
independent echo/server/client processes with basic checks, a size×parallelism
matrix (per-cell records, nonzero exit), RSS/FD sampling, and disconnect
teardown.

DNS constraint: C1.4 `resolve_allowed` uses the OS resolver
(`tokio::net::lookup_host`) and enforces the IPv4 allow list on returned A
records. There is no per-profile DNS server or DNS-through-tunnel path;
internal-name OS queries are a pre-production resolution/leakage requirement.
See `U_CLIENT_C1_3_REPORT.md` §6.

R1–R9 addendum (2026-12-18): the flow fixes (`f271070`), relay logging
(`bc60f02`), QA matrix (`ccd066e`, `15f2c19`), and DNS docs (`ac252a2`) are
committed. Client 41/41, root lib 204/2 ignored, targeted root integration
38/38, musl static-pie for both, fmt/clippy clean. The 50-cell standard-cap
matrix is not fully clean: runs 2 (835/846) and 3 (808/846) failures are all
par=16 heavy-load; a 15 s/120 s diagnostic (281/288) shows the 5 s rc97 are
connect-timeout artifacts, most 60 s stalls complete within 120 s, and 7 real
10 MiB par16 0-byte SOCKS5 stalls remain; in-process 8×10 MiB/16×10 MiB
stall (ignored default 16×1 MiB passes). No integrity
mismatches/partial bodies/corruption. The heavy 10 MiB par16 stall is a
separate remaining constraint (client runner vs root netstack attribution,
root-server soak/memory), not claimed fixed; see
`U_CLIENT_R1_R9_REPORT.md` for full data/classification/reproduction and
before/after.

Verification: 36/36 in-process tests pass (23 lib, 2 proxy_fronts, 5
tcp_relay, 6 wire_handshake); fmt/clippy `-D warnings` clean; the in-process
C1.3 large test (1 MiB + 8×256 KiB) passes 10/10 repeats; the independent
basic E2E passes (64 KiB both proxies, denied 0x02, UDP 0x07, disconnect
teardown). The independent large/parallel matrix has open defects: one sample
showed 1 KiB/64 KiB all cells PASS but 256 KiB par≥4, 1 MiB, and 10 MiB cells
FAIL/BLOCKED (curl 28/56/52, partial/mismatched bodies); isolated 1 MiB par=1
was 1/3 pass and 10 MiB par=1 0/2, with a reproduced echo `BrokenPipeError`
after ~3.25 MiB and server SSTP counters matching only flows that reached the
client. These are FAIL/BLOCKED, not hidden/retried into PASS. Windows native
build/interop is NOT RUN (no MSVC toolchain; the MSVC check failed in
aws-lc-sys C compilation with the host cc). Full matrix/next steps and the
C1-T01〜T24 rows are in `U_CLIENT_C1_TEST_MATRIX.md`; implementation/verification
details are in `U_CLIENT_C1_3_REPORT.md` and `U_CLIENT_C1_4_REPORT.md`, and the
Linux quickstart is `U_CLIENT_LINUX_QUICKSTART.md`.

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
  the server authenticator response. C1.3 (active TCP relay) and C1.4
  (SOCKS5/HTTP CONNECT fronts on one shared session) are implemented with 36/36
  in-process tests passing and the independent basic E2E passing. Remaining
  gaps: the independent large/parallel E2E defects (RST/early close, stalls,
  large-body truncation; matrix FAIL/BLOCKED), C1.5 teardown/load, Windows
  build/CI (NOT RUN; no MSVC toolchain), production credential retrieval, and
  third-party interop.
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
   with negative cases and cleanup; 27 tests passed at that point (now 36 with
   C1.3/C1.4). No data path before Ready.
2. C1.3 is implemented (`a696d46` + datapath/wire wiring): active smoltcp TCP
   relay with epochs/flow IDs, bounds, backpressure/half-close, stale
   isolation; 5 integration tests and 10/10 in-process large/parallel repeats.
3. C1.4 is implemented: loopback SOCKS5/HTTP CONNECT fronts on one shared
   session, authz/errors/UDP-BIND-IPv6 refusal, `run --profile`, watchdog;
   2 integration tests and independent basic E2E pass.
4. **Priority:** minimize/fix the independent large/parallel E2E defects
   (RST/early close, stalls, large-body truncation) by determining
   server-process netstack egress vs client Flow/front backpressure; then run
   a clean full matrix and add dedicated timeout/leak soak tests. Do not claim
   C1 acceptance until that matrix is clean (or a justified reduced scope is
   approved).
5. C1.5: teardown/load/retry; incorporate U3 evidence without fixed sleeps.
6. C1.6: CI/build matrix (musl static re-capture for the C1.4 CLI, Windows
   native with an MSVC toolchain), dependency/SBOM/deny guards, docs/runbook.
7. Extract the shared `common` crate and remove the temporary reverse dependency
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