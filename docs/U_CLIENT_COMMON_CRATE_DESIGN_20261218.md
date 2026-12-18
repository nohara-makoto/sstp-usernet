# U-CLIENT Shared `common` Crate Extraction — Design (2026-12-18)

Status: **design only**. No files moved/renamed, no refactor, no commit of
code. The current temporary dependency remains:
`client/Cargo.toml` → `sstp-usernet = { path = "..", default-features = false }`.
This document records what is commonable, what is server/client-only, dependency
/cycle constraints, size/license/platform implications, and a low-risk
incremental plan. A large refactor is explicitly out of scope now.

Base: `/home/makoto/sstp-client` branch `feature/unified-client`, session
ownership commit `e6ab409`, client binary measured at 1,157,552 bytes (static-pie,
musl release, not stripped). The server code is the same baseline as
`/tmp/opencode/unified` (git diff of `src`, root `Cargo.toml`, `Cargo.lock`,
`wstp` is empty); the unified checkout additionally has U3 docs/tests and no
`client/`. Keep branches separate until an explicit integration decision.

## 1. Current build graph and measured size

```text
client (standalone workspace, own Cargo.lock)
  ├─ sstp-usernet (path = "..", default-features = false)  ← temporary reverse dependency
  │     └─ root lib: all server modules (tls, config, users, ipam, acl, session,
  │        router, usernet, serve, init, main, saslauthd, vxlan, phase0,
  │        poc_phase1, ppp, sstp, mschapv2, crypto_binding, mppe, auth, ...)
  ├─ serde, toml
  └─ dev-dependencies: tokio (test-only; rt/macros/time/sync)
```

- The client build graph includes root-only crates (`rustls`, `tokio-rustls`,
  `rcgen`, `x509-parser`, `argon2`, `netstack-smoltcp`, `smoltcp`,
  `rpassword`, ...) because the root package declares them. The final release
  binary does **not** link the server-only runtime/stack/cert-generation code
  (observed: 0 symbols for `tokio`, `netstack`, `smoltcp`, `argon2`, `rcgen`,
  `x509_parser`; the `rustls` nm hit is a `subtle::black_box` symbol, not a
  linked TLS stack). Extraction mainly reduces compile/build-graph/lock cost,
  not necessarily linked size.
- Current musl release client: 1,157,552 bytes, ELF static-pie, no `PT_INTERP`,
  not stripped. The client has no `[profile.release]`; it does not inherit the
  root `lto/codegen-units=1/strip/overflow-checks` profile. Do not claim a
  post-extraction size until measured with the chosen profile/workspace layout.
- Lock: client ~175 packages vs root ~316; the overlap is the reason the client
  graph carries server-only crates.

## 2. Classification

### 2.1 Commonable now (move wholesale or split)

| Current | Contents | Recommendation |
|---|---|---|
| `src/ppp.rs` | PPP framing/parse/build (LCP/IPCP/CHAP/PAP), options/codes, bounds/duplicate checks | Move wholesale to `common/src/ppp.rs`. PAP framing is common; PAP authentication is server-only/forbidden for the client. |
| `src/sstp.rs` | HTTP head parse/build, SSTP control/data framing, message types/attributes/status, validation | Move wholesale to `common/src/sstp.rs`. Uses `httparse`. |
| `src/mschapv2.rs` | RFC 2759 ChallengeHash/NT-Response/Authenticator Response/DES/verify | Move to `common/src/crypto/mschapv2.rs`. |
| `src/crypto_binding.rs` | HLAK→CMK, SHA-1/SHA-2 Compound MAC compute/verify | Move to `common/src/crypto/crypto_binding.rs`. The 112-byte Call Connected construction/zero-MAC lives in `src/serve.rs`; add a common builder/parser later (increment 2). |
| `src/mppe.rs` | RFC 3079 master key/asymmetric start keys/client-server HLAK | Move to `common/src/crypto/mppe.rs`. Key derivation only; no MPPE data encryption. |
| `src/auth.rs` — **split** | Common: NT hash/UTF-16LE, `nt_password_hash_hash`, username/password validation, hash parse/format, random bytes/nonce, constant-time compare. Server-only: Argon2id PHC/validation, PAP validation/`DUMMY_ARGON2ID_PHC`. | Move the common subset to `common/src/crypto/nt.rs`; keep Argon2/PAP in a server `auth` module and re-export common NT items for compatibility. Do not move the whole file (would pull `argon2` into the client). |
| `src/config.rs` — pure helpers only | `parse_cidr`, `parse_subnet`, `parse_ipv4`, `parse_mac` | Do not move the file; optionally move only pure helpers later if the client needs them. The client has its own profile validation. |
| Session gate — predicate only | Logical AND (`authenticated && crypto_binding_verified && lcp_opened && ipcp_opened && unique_ip_reserved && !closing`) | Optionally extract only a pure predicate/generic gate. Keep the server `SessionGate`/`IpAllocator`/`Reservation`/`SessionRegistry` server-only (coupled to config/IPAM/users). The client keeps its ownership model (`e6ab409`). |

### 2.2 Server-only (do not move)

`src/tls.rs` (TlsStore/generation/hot reload/verify/rcgen/x509 checks),
`src/config.rs` (full schema/defaults/paths/pool/WSTP/VXLAN/SASL/Argon2 modes),
`src/users.rs` (loading/validation/auth modes/fixed IPs),
`src/ipam.rs`, `src/acl.rs`, full `src/session.rs` (gate/allocator/registry),
`src/router.rs`, `src/usernet.rs` (netstack/NAT/flow tables),
`src/serve.rs` (accept/state machine/Call Connected 112-byte orchestration/CB
verification), `src/main.rs`/`src/init.rs` (CLI/init/hash-password/check-config),
`src/saslauthd.rs`, `src/vxlan.rs`, `src/phase0.rs`/`poc_phase1.rs` (dev
scaffolding). Server-only features `wstp`, `fault-injection`,
`insecure-debug-pap` stay on the server package; `insecure-debug-pap` must
never be reachable from common/client. `wstp/` is a separate optional crate.

### 2.3 Client-only (keep in `client/`, may consume common)

`client/src/config.rs` (profile schema/validation, loopback-only proxy
listeners, no plaintext/NT-hash field), `client/src/session.rs` (shared-handle
ownership/generation/`CloseOnDrop`), `client/src/proxy.rs` (readiness gate;
real SOCKS5/HTTP CONNECT/UDP later), `client/src/self_test.rs`/CLI
(orchestrator; vector assertions can move to common tests but keep thin
client-specific checks). Future client-only: TLS client/root verification,
SSTP client HTTP/state, PPP client state machines, CB orchestration using the
actual TLS leaf, user-mode stack/fronts/proxy clients, credential retrieval
(TTY/keychain/DPAPI/libsecret), multi-profile supervisor/ports, DNS/cache,
duplicate-network routing, normal VPN/TUN (C4), WSTP (C4).

Rule of thumb: move data-free protocol/crypto primitives and pure predicates;
keep server policy/resource management/TLS server lifecycle/CLI and client
adapters/OS integration local.

## 3. Dependencies, cycles, features, workspace

- Target: both server and client depend on `sstp-common`; **neither depends on
  the other**. The temporary client→server edge is removed in the extraction
  increment. `common` must not path-depend on either, and must not reference
  their types.
- Common increment 1 should be **runtime-agnostic**: no `tokio`, no async.
  Pure protocol/crypto/hex/parse. If TLS is added later, use `rustls`/
  `rustls-pki-types` only if needed and pin one provider (aws-lc-rs to match
  the server); do not add `tokio-rustls`, `netstack-smoltcp`, `rcgen`,
  `x509-parser`, `argon2`, or `wstp` to common.
- Proposed increment-1 manifest (versions aligned to the current lock):

```toml
[package]
name = "sstp-common"
version = "0.1.0"
edition = "2021"
rust-version = "1.100"
license = "MIT OR Apache-2.0"

[lib]
name = "sstp_common"
path = "src/lib.rs"

[dependencies]
md4 = "0.10"
sha1 = "0.10"
sha2 = "0.10"
hmac = "0.12"
des = "0.8"
zeroize = "1"
subtle = "2"
getrandom = "0.3"
hex = "0.4"
httparse = "1"
# Deliberately absent: tokio, rustls, tokio-rustls, netstack-smoltcp, rcgen,
# x509-parser, argon2, serde/toml (unless pure config helpers are added), wstp.
```

- Workspace topology: the root currently has members `[".", "wstp"]` and the
  client has its own `[workspace]`/lock. Recommended: root members `[".",
  "wstp", "sstp-common", "sstp-client"]`, `default-members = [".", "wstp"]`
  to preserve default server builds; build the client explicitly with
  `cargo build -p sstp-client`. Keep one root workspace/lock to avoid version
  drift; if the client must stay standalone, use a separate common package but
  document the two-lock tradeoff. Feature unification is per build graph; add
  CI guardrails (`cargo tree -p sstp-common` without server-only crates,
  `cargo tree -p sstp-client` without `sstp-usernet`/`wstp` after extraction,
  `--no-default-features` SSTP-only server build).
- Do not let common depend on `ResolvedConfig`/`UsersFile`/`Ipam`; pass plain
  data/closures. The session gate is the main coupling pressure; keep it pure
  or generic over a liveness closure, and keep the server gate server-only.

## 4. Binary size / build graph (direction only, post-extraction unmeasured)

- Extraction should remove server-only crates from the client build graph/lock
  (rustls, tokio-rustls, rcgen, x509-parser, argon2, netstack-smoltcp,
  smoltcp, rpassword, ...) even if the final binary did not link them. Compile
  time and lock size should drop; linked size should be similar or slightly
  smaller because the same crypto/framing code remains. Measure with the chosen
  profile before/after; do not assume.
- If the client joins the root workspace and inherits the root release profile
  (`strip`, LTO, codegen-units=1, overflow-checks), the binary may shrink
  (strip) and builds may slow. Decide profile ownership explicitly (standalone
  client profile vs root profile) and measure both.
- Keep common's dependency list minimal to avoid duplicating large server-only
  stacks. `phase0`/`poc_phase1` are server dev scaffolding; moving them out of
  the shipped lib is a separate build-time optimization, not part of common.

## 5. License / NOTICE / SBOM

- Root/client/wstp declare `MIT OR Apache-2.0` (with `LICENSE-MIT`/
  `LICENSE-APACHE`). Common should use the same expression; if published, use
  a specific package name (recommend `sstp-common`, lib `sstp_common`) rather
  than a generic `common`.
- `deny.toml` allows MIT/Apache-2.0 (with LLVM exception)/0BSD/BSD-2/3/ISC/
  CC0-1.0/Unicode-3.0/CDLA-Permissive-2.0, denies unknown sources/git and
  wildcards, allows multiple versions. No GPL/AGPL is apparent in the current
  manifests; a full `cargo-deny`/audit per artifact should be rerun after
  extraction (the unified repo has a hashed server SBOM; this client/server
  worktree needs its own per-artifact SBOM/deny run before any release).
- r-efi is not a dependency in the current manifests and is not linked; keep
  it out of v0.1 common unless a UEFI target is separately approved. Common
  increment 1 is std/alloc portable Rust, no no_std/r-efi-specific code.
- Client-only future dependencies (keyring/secret-service/DPAPI/Windows/TUN)
  need license/NOTICE review and must stay out of common/server.

## 6. Windows/Linux compatibility and target checks

- Common increment 1 must be **cfg-free portable Rust**: no OS-specific APIs,
  TUN, Unix sockets, signals, process/command execution, or permission modes.
  Keep `cfg(unix)`/`cfg(windows)` seams in client adapters (credentials, TTY/
  console, platform listeners/secret handling), not in common.
- Linux musl static: common's pure Rust/getrandom deps should build with the
  existing musl config; if TLS is added later, keep aws-lc-rs and the same
  linker/CC env. Verify no new dynamic/C dependencies.
- Windows native: common must compile for `x86_64-pc-windows-msvc`; the
  server is Linux-oriented but common sharing it is desirable. Pin one rustls
  provider (aws-lc-rs) to avoid mixing providers; the client should use the
  same provider as the server. Existing WSTP Windows CI builds rustls, but do
  not assume provider/MSVC/CMake behavior without a check.
- Suggested checks (after extraction):
  `cargo check -p sstp-common --no-default-features --target
  x86_64-unknown-linux-musl`, same for `x86_64-pc-windows-msvc`;
  `cargo check -p sstp-client` on both targets; `cargo check -p
  sstp-usernet --no-default-features`; `cargo tree` assertions; musl
  build/static-link checks (`file`/`readelf` no INTERP/NEEDED/`ldd`); full
  tests. If common avoids TLS, Windows/musl risk is lower.

## 7. Incremental plan (no big bang now)

1. **Increment 1 — pure protocol/crypto core (behavior-preserving):**
   create `sstp-common` with `ppp`, `sstp`, `crypto/{nt,mschapv2,crypto_binding,mppe}`;
   split `auth` (common NT subset vs server Argon2/PAP); re-export from the
   root so `sstp_usernet::ppp`/`sstp`/`mschapv2`/`crypto_binding`/`mppe` and
   `auth::nt_*` paths keep working; point the client at common and remove the
   root path dependency; move vector unit tests to common (single source of
   truth) while keeping client-specific config/gate/proxy/ownership tests.
   Keep all server-only modules untouched. Add `cargo tree`/target/CI
   guardrails and before/after build-graph/lock/size measurements.
2. **Increment 2 — shared helpers (optional but recommended before C1.2):**
   add a common 112-byte Call Connected builder/parser + zero-MAC helper and
   the pure data-path predicate; optionally bounded-read/fingerprint helpers.
   Keep TLS server hot reload/config/IPAM/ACL/router/usernet/full session/serve/
   init/hash-password server-only. Update the server to use the shared builder
   in the same increment if adopted, with tests.
3. **Increment 3 — client consumption/C1.2 (separate PR/gate):** the client
   implements TLS client, SSTP client HTTP/state, PPP client state machines,
   and CB orchestration using common; proxy fronts remain client-only. Server
   behavior unchanged except optional shared-builder adoption. Real-socket,
   negative, teardown, and no-secret-log evidence required.
4. **Increment 4 (optional, only with concrete need):** pure CIDR/IP helpers,
   a neutral netstack adapter, or shared config parsing; stop otherwise.
   Re-evaluate WSTP/normal VPN/TUN commonization separately under C4/policy.

Explicit **do not move**: server TLS generation/hot reload/verify; full server
config/schema; users/auth loading; IPAM; ACL; full server session gate/
allocator/registry; router; usernet/NAT; serve/main/init/hash-password;
saslauthd; vxlan; phase0/poc_phase1 (server dev scaffolding); wstp and its
features; server policy/one-session assumptions; client profile/proxy/
ownership/credential/TLS-client/user-mode-stack/normal-VPN code with no server
counterpart.

## 8. Risks / flags

- API compatibility: moving modules/re-exporting must preserve root paths and
  internal `crate::` references; run full server/client tests; private test
  helpers/visibility may need adjustment.
- Auth split: `serve.rs`/`users.rs`/`init.rs` use both common NT and server
  Argon2/PAP; keep server-only functions in the root `auth` module and
  re-export common NT; ensure `insecure-debug-pap` stays server-only.
- 112-byte Call Connected duplication: construction/cert-hash extraction is in
  `serve.rs`; add a common builder/parser before client C1.2 to avoid
  divergence.
- Session gate coupling: keep the server gate server-only; use a pure
  predicate/generic liveness if extracted. The client ownership model is
  newer/client-specific; do not force it into common.
- Workspace/profile/features: making the client a root workspace member changes
  profiles/locks/default builds; use `default-members` and explicit `-p`
  builds; decide before editing manifests. Avoid server-only features on
  common; build the client explicitly.
- Size/build time post-extraction is unmeasured; measure, don't assume.
- Windows/musl provider/MSVC/CMake behavior is not re-verified; if common adds
  TLS, run both targets and pin one provider.
- SBOM/deny/license audit must be rerun per artifact after extraction; the
  existing hashed SBOM is for the unified server tree, not automatically this
  client/server worktree.
- `/tmp/opencode/unified` divergence: same remote/baseline server code, but
  different branches/checkouts (unified has U3 docs/tests, no client; client
  branch has the client crate/ownership docs). Do not cherry-pick U3 docs/tests
  or assume the unified branch contains client work; keep branches separate
  until an explicit integration decision.

## 9. Recommendation

Proceed only with Increment 1 as a separate, reviewable change after this
design is approved: pure `sstp-common` extraction, `auth` split, root re-exports,
client re-pointed at common, removal of the temporary reverse dependency,
guardrails, and measurements. Increment 2 (shared CB builder/gate) and
Increment 3 (client C1.2 consumption) should be separate gates. No large
restructure now; no formal release/merge/tag/production without separate
approval.