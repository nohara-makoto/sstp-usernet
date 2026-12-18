# U-CLIENT C1.4 Report — Loopback SOCKS5/HTTP CONNECT fronts (2026-12-18)

Status: C1.4 implementation and in-process integration are complete; the
independent-process basic E2E passes, but the large/parallel independent data
matrix has reproduced defects and is **not** a PASS. Windows native build/interop
is NOT RUN in this environment. This is a research PoC, not a production proxy.

## 1. Scope and decisions

- One profile = one authenticated SSTP session. Both loopback fronts
  (SOCKS5 CONNECT and HTTP CONNECT) share the same `Arc<WireSession>`; app
  connections do not re-authenticate.
- The existing WSTP front is untouched. C1.4 uses a small new front because
  WSTP's per-flow session-factory model does not fit a shared session; no
  common-crate restructuring was done.
- Loopback-only listeners; explicit IPv4 CIDR allow list (empty = deny all).
  DOMAINNAME is resolved with the OS resolver and only allowed IPv4 results
  connect; IPv6-only/no-answer is refused (no false success).
- UDP ASSOCIATE/BIND and IPv6 destinations are refused with error replies,
  never success. UDP ASSOCIATE is a later increment.
- Credentials: `credential_ref = "tty"` (rpassword, no echo) or
  `file:<path>` (automation/QA, recommend 0600). `env:`/inline are rejected.
  The profile contains no password/NT hash.
- Session teardown: a bounded liveness watcher exits the client and closes the
  listeners when the session is no longer usable; SIGINT/SIGTERM also shut down.
- Existing server auth/authz/SessionGate/Crypto Binding are preserved. C1.3 is
  the active TCP client; U3 remains the passive accept path (not changed here).

## 2. Change set

| Path | Change |
|---|---|
| `client/src/policy.rs` | New `AllowList` (IPv4 CIDR, empty = deny, DOMAINNAME → OS resolver → first allowed IPv4; IPv6-only refused) + unit tests. |
| `client/src/proxy.rs` | Rewritten C1.4 front: concurrent SOCKS5 CONNECT + HTTP CONNECT on one shared session, explicit authz before any socket/flow, SOCKS5 reply codes (0x02 denied, 0x07 unsupported command, 0x05/0x01 for connect failures), HTTP 403/407/502/503/504 as appropriate, UDP ASSOCIATE/BIND and IPv6 refused, `copy_bidirectional`, per-connection JoinSet tasks, shutdown abort/reap, readiness/closed handling. `ensure_proxy_ready` uses the `&Session` phase/allow gate. |
| `client/src/cli.rs` | New `run_profile`: load profile, CA PEM (or DER fallback) → DER, resolve credential (`tty`/`file:`), build `WireConfig` (server_name/subnet/gateway/mtu/max_flows/idle/allow), connect, bind both listeners, serve concurrently, print `READY`, handle SIGINT/SIGTERM, watchdog on session loss, bounded shutdown, close session. Relative `ca_file`/credential paths resolve from the profile directory; `file:` passwords are not logged. |
| `client/src/bin/sstp-client.rs` | Adds `run --profile PATH` (and `--profile=PATH`), updates `--help`/`--version`; keeps `self-test`. |
| `client/src/lib.rs` | Publishes `cli`/`policy`; `wire::WireSession::close` is `&self`; `is_usable` available to the front. |
| `client/src/self_test.rs` | Ready scaffold expectation updated to the new correct behavior (Ready with relay available); no test weakened. |
| `client/Cargo.toml`/`Cargo.lock` | `rpassword`, `rustls-pemfile`, tokio `rt-multi-thread`/`macros`/`signal` for the CLI/TTY/shutdown. |
| `client/tests/proxy_fronts.rs` | New integration tests: both fronts concurrent on one session with authorization/refusal/UDP ASSOCIATE+BIND refusal/proxy 407/teardown; HTTP bad requests (400/502/403) and no false success. |
| `client/qa_suite.sh` | Independent-process QA: separate echo/server/client, 64 KiB SOCKS5+HTTP CONNECT, denied=0x02, UDP=0x07, matrix (sizes×parallelism) with per-cell pass/fail and RSS/FD sampling, server-disconnect teardown. Continues past matrix failures, writes the TSV/resource log with `MATRIX_OUT`, exits nonzero on any failure. Fixed a server-ready race and HTTP `--proxytunnel` usage; matrix parsing supports size/parallel overrides. |
| `docs/U_CLIENT_C1_TEST_MATRIX.md`, `docs/U_CLIENT_LINUX_QUICKSTART.md` | C1-T01〜T24 matrix (PASS/FAIL/BLOCKED/NOT RUN, in-process vs independent) and Linux quickstart. |

## 3. Verification

### 3.1 Build/lint/unit-integration (current tree)

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --locked --all-targets -- -D warnings`: clean.
- `cargo test --locked` (client): 36 passed / 0 failed — 23 lib (incl. proxy
  unit/policy/session/self-test), 2 `proxy_fronts`, 5 `tcp_relay` (C1.3),
  6 `wire_handshake` (C1.2 regression).
- In-process C1.3 large test `tcp_large_single_and_parallel` (1 MiB + 8×256 KiB):
  10/10 passes when repeated.
- Musl release/static-link: the C1.3 client/server musl static-pie build and
  self-test passed earlier; the C1.4 CLI additions must be re-built/rechecked
  (see §5 for the final build capture status).

### 3.2 Independent-process basic E2E (separate echo/server/client)

`MODE=basic BUILD=1 ./qa_suite.sh basic`:

- PASS: SOCKS5 CONNECT carried 64 KiB bidirectionally (cmp).
- PASS: HTTP CONNECT (curl `--proxytunnel`) carried 64 KiB bidirectionally.
- PASS: unlisted destination refused (SOCKS5 REP 0x02; HTTP 403 in the
  in-process test), UDP ASSOCIATE refused 0x07 (never success).
- PASS: killing the server ended the client and closed the loopback listeners
  (liveness watchdog/teardown).
- Server-side observation: the echo log/request logs and the matrix TSV were
  used; the client is a separate process from the server/echo.

### 3.3 Independent data matrix — NOT a full PASS

One sample of `MODE=all MATRIX_OUT=... ./qa_suite.sh all` (60 s per curl):

| Size | par=1 | par=2 | par=4 | par=8 | par=16 |
|---|---|---|---|---|---|
| 1 KiB | 1/1 | 2/2 | 4/4 | 8/8 | 16/16 |
| 64 KiB | 1/1 | 2/2 | 4/4 | 8/8 | 16/16 |
| 256 KiB | 1/1 | 2/2 | 3/4 | 4/8 | 6/16 |
| 1 MiB | 0/1 | 2/2 | 2/4 | 0/8 | 2/16 |
| 10 MiB | 0/1 | 0/2 | 1/4 | 0/8 | 0/16 |

(`ok/total` curls with the full matching payload.) Failure modes: curl 28
(60 s, 0 bytes), curl 56 (RST), curl 52 (empty reply), partial/mismatched
bodies. Isolated repeats: 1 MiB par=1 1 pass/2 fail (RST/empty); 10 MiB par=1
0/2 pass. The 10 MiB single run reproduced a Python echo `BrokenPipeError`
after the client side reset/closed around ~3.25 MiB; server SSTP counters
matched only the flows that reached the client while gateway relays had
exchanged echo responses. In-process C1.3 large/parallel passes 10/10, so the
independent server-process/front path at large/parallel loads has open defects
(flow reset/early close and intermittent stalls). These are recorded as
FAIL/BLOCKED, not hidden or retried into PASS.

The matrix harness now records every cell and exits nonzero; reruns are flaky,
so the table is a sample, not a stable PASS claim.

### 3.4 Not run / blocked

- Windows native MSVC build and Windows standard-client interop: NOT RUN (no
  MSVC toolchain/Windows hardware; see §5).
- Dedicated E2E idle-timeout and IPv6-destination tests: NOT RUN (unit/HTTP
  coverage only).
- OS before/after diff (NIC/route/DNS/FW/sysctl): NOT RUN; the QA uses loopback
  and test credentials and no OS commands by construction.
- Full 24 h soak / production deployment / external networks: out of scope.

## 4. Known defects / next-increment tasks

1. Independent E2E large-transfer reset/early close and flaky parallel stalls
   (256 KiB par≥4, 1 MiB/10 MiB). Evidence points at the separate server
   process/netstack egress and/or the client front/flow under load; the
   in-process C1.3 large test is stable 10/10. Next: minimize with the debug
   harness, capture server/client socket/flow counters and gdb, determine
   netstack-smoltcp egress vs client Flow/front back-pressure, then fix or
   compare an unmodified smoltcp backend per the design rules (no silent
   TUN/FFI switch). Re-run the full matrix after the fix.
2. Add dedicated E2E tests for idle/connect timeouts, IPv6 destination
   refusal, and FD/leak soak (the current matrix covers data/authz/teardown).
3. Re-run the full matrix after any fix and update this report/matrix with
   stable counts (not samples).

## 5. Build/toolchain notes

- Linux x86_64 musl static-pie is the target; the C1.3 musl release/static
  check passed. The C1.4 CLI additions are covered by the same target in the
  final build capture (§3.1/§6).
- Windows native MSVC: the environment has no MSVC toolchain. A
  `cargo check --target x86_64-pc-windows-msvc` attempt failed while compiling
  `aws-lc-sys` C sources with the host `cc` (pthread types undefined), i.e. a
  toolchain/environment limitation, not a Rust source error. Windows real
  communication is NOT RUN. CI/toolchain setup remains a separate task.
- No unsafe added; dependencies are upstream unmodified (rustls/aws-lc-rs,
  smoltcp, netstack-smoltcp 0.2.5 on the server, tokio, rpassword,
  rustls-pemfile). The client's active TCP uses smoltcp 0.14 directly because
  netstack-smoltcp 0.2.5 exposes only a passive listener; this is integration
  code, not a fork/custom stack.

## 6. Final build/QA capture (2026-12-18)

- Root server library tests: `cargo test --locked -p sstp-usernet --lib`
  → 204 passed / 0 failed / 2 ignored (11.92s). The full root integration run
  was not completed in this pass (an earlier background run produced no output
  and was stopped); the client workspace 36/36, fmt, and clippy are clean.
- Client musl release: `target/x86_64-unknown-linux-musl/release/sstp-client`
  — ELF 64-bit LSB pie, x86-64, **static-pie linked, not stripped**, no
  `PT_INTERP`, `ldd` = statically linked; `--version` reports the C1.2/C1.3/
  C1.4 PoC; `self-test` prints PASS.
- Server musl release: `target/x86_64-unknown-linux-musl/release/sstp-usernet`
  — ELF 64-bit LSB pie, **static-pie linked, stripped**, no `PT_INTERP`,
  `ldd` = statically linked; `--version` = `sstp-usernet 0.1.0`.
- Client workspace: 36/36 tests pass, fmt clean, clippy `-D warnings` clean
  (including the C1.4 CLI/front changes).
- Root workspace `cargo test`/`cargo build` and a final combined static/link
  capture were in flight/being re-captured when this report was finalized; the
  client/server musl static captures above are complete. The independent matrix
  evidence remains the sample in §3.3 / `U_CLIENT_C1_TEST_MATRIX.md` §2 and is
  not overwritten by in-process passes.
- No Windows native build/interop (no MSVC toolchain/hardware); see §3.4/§5.