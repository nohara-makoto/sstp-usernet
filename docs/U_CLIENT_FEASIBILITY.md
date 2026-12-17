# U-CLIENT Feasibility (C0)

Status: C0 feasibility/design only. Base commit `821a95d131dcc06866e12afa90ff35aa196f3130`
(`feature/unified-client`), worktree `/home/makoto/sstp-client`.
Date: 2026-12-18. This document contains no implementation, no external customer
connection, no credential use, no device/network configuration change, no merge,
tag, release, or deployment. C1 starts only after owner review.

## 1. Executive judgment

**CONDITIONAL GO for C0 and a narrow C1 single-profile standard-SSTP PoC.**
Not BLOCKED for feasibility. The existing WSTP client and its loopback SOCKS5 /
HTTP CONNECT fronts are reusable for the WSTP side. A standard SSTP client
(TLS + SSTP HTTP + SSTP frames + PPP client + MS-CHAPv2 + IPCP + user-mode
stack/fronts), multi-profile isolation, duplicate-network handling, and normal
VPN/TUN integration are **not implemented** in the current branch.

The decisive risks are:

1. SSTP/PPP client and the required **one shared session per profile** with
   internal flow multiplexing, because the product server allows one session
   per user.
2. Third-party SSTP interoperability (MS-CHAPv2, Crypto Binding, IPCP/DNS,
   certificates/revocation, vendor policies).
3. Duplicate IP networks and SSH host-key/known_hosts collisions when two
   profiles reach the same `IP:port` through different proxy ports.
4. Local proxy/credential isolation on a shared terminal (loopback is not a
   security boundary between same-UID processes).
5. Upstream netstack-smoltcp 0.2.5 lifecycle limits observed in U3 research
   (same-4-tuple TIME-WAIT/failed-SYN cooldown, `poll_shutdown` completion
   coupled to 10s TIME-WAIT, accepted-stream Drop/FIN behavior, internal
   socket/Tokio task counts not exposed). These are characterization findings,
   not proven client product blockers; the client must test its own active
   connect/teardown path.

C1 should prove one profile, one self-hosted server with a trusted (or
laboratory-trusted) certificate, TCP SOCKS5 CONNECT and HTTP CONNECT, one
shared SSTP/PPP session, no OS route/DNS/NIC changes, and clean
teardown/reconnect. UDP/DNS, a second server, multi-profile, WSTP mixing, and
normal VPN mode follow in C2-C5. Product adoption/release remains separately
approved.

## 2. Scope, evidence, and method

Read for this C0:

- `docs/U_CLIENT_PLAN.md` §8 (working instruction) and the whole plan.
- `AGENTS.md`, `AGENDA.md` (server specification; they do not define the
  client), `docs/client-commonization-policy.md`,
  `docs/UNIFIED_USERNET_PLAN.md` and related unified docs where they touch
  client/commonization.
- `docs/EXPERIMENTAL_WSTP_SPEC.md` (Draft 0.6), `docs/wstp-e0/E0_REPORT.md`,
  E1-E3 reports, `LICENSES.md`, `SBOM.json`, `docs/DEPENDENCY_AUDIT_20261217.md`,
  `docs/sbom.cdx.json`.
- Current code: `wstp/Cargo.toml`, root `Cargo.toml`,
  `wstp/src/{cli,client_cli,engine_client,socks5,http_connect,relay,adapter,keys,users}.rs`,
  `wstp/src/bin/wstp-client.rs`, `.github/workflows/windows-client.yml`,
  `docs/LINUX_CLIENT.md`, `docs/WINDOWS_CLIENT.md`,
  `tests/windows_transport_matrix.sh` (referenced by CI).
- RFC 1928 (SOCKS5), RFC 2759 (MS-CHAPv2), RFC 3079 (MPPE key derivation),
  fetched 2026-12-18 from the RFC Editor.
- U3 candidate4 research results (`aa55130`, `e1b2b4d`, `60a9fa7`) and the
  second harness review, including the same-4-tuple/shutdown/resource findings
  recorded in `docs/U3_CANDIDATE4_PROTOTYPE_20261217.md` §7 and the 2026-12-18
  assessment work.

Not verified in C0: vendor-specific SSTP behavior/versions for Windows RRAS,
SoftEther, and MikroTik; real Windows/Linux unified-client runtime; load and
resource numbers for the unified client; `cargo-deny`/`cargo-cyclonedx`
(formal license policy/hashed SBOM) — NOT RUN; any production or customer
traffic. Official vendor documentation must be consulted and retested in C1/C2;
this document does not assert vendor features it has not verified.

Evidence convention: file/function/line for repository code, RFC section for
specs, URL/access date for external documents. "Unverified" means not tested or
not read in C0; it is not a product compatibility claim.

## 3. Requirements UC01-UC06: current state and gaps

| ID | Requirement | Current evidence | Gap / C treatment |
|---|---|---|---|
| UC01 | Preserve existing standard SSTP, WSTP, existing OS clients/CLI; unified client includes normal VPN mode | Server is standard SSTP; WSTP server/client exist; Linux/Windows guides use OS clients (`sstpc`+`pppd`, Windows built-in SSTP); WSTP client is proxy-only; Linux TUN PoC is separate research | Unified client not implemented. Normal VPN mode must remain available as OS clients / a separate client path; do not break existing procedures. C4. |
| UC02 | Standard SSTP and WSTP both with SOCKS5, HTTP CONNECT, both local ports concurrent | WSTP client: `wstp/src/socks5.rs` (CONNECT, UDP ASSOCIATE, loopback-only, flow cap), `wstp/src/http_connect.rs` (CONNECT TCP, header limits), `wstp/src/engine_client.rs` (per-flow Engine.IO + inner TLS), Windows CI loopback SOCKS5 test | SSTP-side fronts and a unified profile/port manager missing. Concurrent listeners per profile need design/allocation. C1 (TCP SSTP fronts), C2 (UDP/DNS), C3 (concurrency). |
| UC03 | Simultaneous connections to 2+ independent SSTP servers; duplicate IP/port/name/assigned IP allowed; SSTP+WSTP mix | No unified multi-profile implementation. WSTP client is one server/transport per process/listener. | Per-profile namespace (proxy port, DNS/cache, session, credentials) and process/session isolation; duplicate subnet handling; host-key/known_hosts collision analysis. C3. |
| UC04 | Proxy mode: no virtual NIC, OS route/DNS/FW/system proxy change, no admin; no automatic normal-VPN fallback | WSTP client is loopback-only proxy front with no OS changes; `--proxy-required` guard exists. Normal VPN would use OS/TUN paths. | SSTP proxy mode needs a client-side user-mode stack/tunnel or per-flow relay; normal VPN mode is separate. Auto-switch and exclusivity rules must be explicit. C1-C4. |
| UC05 | Profiles isolate credentials, name resolution, packets, connection state; disconnect prevents misdelivery and preserves others | No multi-profile implementation. WSTP per-flow sessions are isolated by construction. | Profile-scoped session/flow/epoch IDs, DNS/cache, credential storage, crash isolation, teardown; server one-session-per-user forces a shared per-profile session with internal flow IDs. C1 design, C3 test. |
| UC06 | Linux/Windows Rust core/CLI/config; Linux musl static; Windows native; server unprivileged/TUN-free | WSTP crate is common Rust with Windows MSVC CI (`windows-client.yml`); server is unprivileged/TUN-free; Linux musl static is required by policy. | Unified client build/CI not present. Verify client musl static and Windows native, and keep server/client dependency separation (no TUN/client deps in server). C1 build gates. |

## 4. Reuse assessment: server, WSTP client, and missing client work

### 4.1 Reusable from the existing WSTP client (WSTP side)

- `wstp/src/socks5.rs`: loopback-only SOCKS5, CONNECT/UDP ASSOCIATE, no-auth,
  per-flow `SessionFactory`, max flows, handshake/read deadlines, UDP relay
  framing/mapping, fail-closed replies. Reuse for the WSTP front; the SSTP
  front will need a different session factory/transport adapter.
- `wstp/src/http_connect.rs`: loopback HTTP CONNECT, CONNECT only, bounded
  headers, explicit `Proxy-Authorization` rejection, 200 then relay. Reuse the
  front shape for SSTP HTTP CONNECT; do not infer UDP support.
- `wstp/src/engine_client.rs`, `adapter.rs`, `relay.rs`: Engine.IO WebSocket/
  polling transport, ordered byte-stream adapter, bidirectional/UDP relay,
  proxy-required guard. Reuse for WSTP; not an SSTP transport.
- `wstp/src/keys.rs`, `users.rs`, RPK auth: existing WSTP public-key model.
  SSTP uses username/password + MS-CHAPv2 + Crypto Binding; do not conflate
  the authentication models.

The WSTP per-flow inner-session model is a design reference, not a requirement
for SSTP. The product server's one-session-per-user rule means an SSTP client
profile should normally use **one shared SSTP/PPP session** and multiplex TCP/
UDP flows inside it, or the design would need multiple accounts/sessions and
would violate the server policy.

### 4.2 Reusable concepts/primitives from the server

- TLS server/client configuration, PEM loading/validation, hot reload
  (`src/tls.rs`), config/init/`hash-password`/check-config (`src/config.rs`,
  `src/main.rs`, `src/cli.rs` area), auth file/NT hash (`src/auth.rs`).
- PPP/SSTP server framing and state machines (`src/sstp`, `src/ppp`): the
  client needs mirror-image client state machines. The crypto primitives
  (MD4, DES, SHA-1/SHA-2, HMAC, NT hash, MS-CHAPv2 response/authenticator,
  RFC 3079 key-derivation concepts) are reusable; Crypto Binding must be
  verified/computed for the actual TLS leaf and HPAK/Compound MAC per
  MS-SSTP, not copied blindly from the server path.
- `netstack-smoltcp` 0.2.5 / smoltcp 0.14 userspace TCP/UDP/ICMP and the
  server's user-mode NAT/router/IPAM/ACL concepts. For the client, a
  profile-local user-mode stack (or an equivalent upstream-based stack) can
  carry flows through the SSTP/PPP tunnel; the server's router/NAT is not a
  client component and must not be copied with server policy.
- External ICMP Echo relay is server-side (`src/usernet/icmp_echo.rs` style);
  it is not required for client proxy TCP/UDP and should not be assumed.

### 4.3 Client-specific / not implemented

- SSTP client: TLS client, SSTP HTTP request/response, SSTP v1 control/data
  frames, Call Connect/Ack/Connected/Abort/Disconnect/Echo, splitting/merging,
  state/timeouts.
- PPP client: LCP, CHAP/MS-CHAPv2 client response and authenticator,
  IPCP IPv4/DNS, CCP/IPv6CP rejection, renegotiation/retry.
- Crypto Binding client side: nonce/HLAK/Compound MAC verification using the
  actual TLS leaf; fail closed.
- Profile-local user-mode IP stack or equivalent, flow IDs/epochs, TCP/UDP
  relay, SOCKS5/HTTP CONNECT/UDP ASSOCIATE fronts over SSTP, DNS policy.
- Multi-profile process/session manager, port allocation, health/restart,
  credential separation, duplicate-network routing/namespaces.
- Normal VPN mode/TUN/OS integration (Linux optional TUN; Windows TUN disabled
  for now per the WSTP policy/client plan), route/DNS install/restore,
  exclusive/exclusive connection handling, kill-switch/exclusive policy.
- Windows/Linux unified build/CI, credential store integration, audit, resource
  limits, recovery/retry/cooldown, tests.

## 5. Architecture options and constraints

| Option | Isolation | Credentials | Memory/FD | Startup/ports | Crash impact | Suitability |
|---|---|---|---|---|---|---|
| Per-profile process (recommended default for C3) | Strong; separate runtime/state/credentials | Per-profile store/keys | Higher (one runtime per profile) | Port manager/supervisor; fixed loopback ports | One profile affected | C1 single profile is simple; C3 recommended |
| Single process, multiple profiles | Weaker unless strict per-profile handles/no shared secrets | Must partition all stores/caches | Lower | One process, multiple listeners | Whole process affected | C1 acceptable; not recommended for C3 without a strict design |
| Per-flow SSTP/PPP sessions | Flow isolation | Per-session credentials/state | High (TLS/PPP per flow) | Many handshakes/sessions | Flow-local | Rejected for the product server: one session per user; would need multiple accounts |
| Shared per-profile session + internal flow multiplexing | Profile/flow internal isolation | One profile credential | Bounded by flow limits | One session/handshake | Profile affected | Recommended for SSTP; requires a client user-mode stack/relay and flow epochs |

Recommended path: C1 one profile, one process, one shared SSTP/PPP session,
TCP SOCKS5 CONNECT + HTTP CONNECT, no OS changes. C2 add UDP/DNS and a second
independent server/profile. C3 per-profile processes (or a strict supervisor)
with duplicate-network namespaces and failure separation. C4 WSTP
commonization/normal VPN coexistence. C5 real apps/permissions/durability.

The server's one-session-per-user rule (AGENTS.md §6.1) is a product constraint:
the client must not open multiple SSTP sessions for one profile/user to work
around it. Multiplexing must happen client-side or the profile must use
distinct accounts only by explicit design/approval.

Duplicate networks: proxy mode avoids OS route conflicts by keeping each
profile's traffic behind its own local proxy port/namespace, but only for
proxy-aware applications. Normal VPN mode installs OS routes and cannot
reliably separate two identical subnets on one host. SSH/FTP/other clients
identify the destination by host/port, not by proxy profile; see the host-key
risk in §12.

## 6. Third-party SSTP compatibility: candidates and verification status

All vendor rows are **candidates, not verified compatibility claims**. C0 did
not run vendor servers or verify versions/features. Consult the vendors'
official documentation and test the exact versions in C1/C2.

| Candidate | Typical/claimed SSTP basis (to verify) | Auth/IPCP/cert implications | Client test status |
|---|---|---|---|
| sstp-usernet (self) | Standard SSTP server in this repo; IPv4, MS-CHAPv2, IPCP/DNS, optional ICMP echo, TLS hot reload, no IPv6/EAP/PAP/CHAP-MD5/MS-CHAPv1/MPPE data encryption | One session per user; ACL/egress defaults; test CA/revocation caveats; trusted CA recommended | Client-side interop not yet run (server-side tests exist) |
| Windows Server RRAS | Candidate SSTP/RRAS deployment; verify version, SSTP/PPP auth, MPPE policy, certificate/CRL, NPS/MFA if used | MS-CHAPv2/MPPE negotiation, certificate trust, revocation, account/lockout policy | Unverified; official Microsoft docs and lab test required |
| SoftEther VPN Server | Candidate SSTP server; verify version, SSTP/PPP auth, certificate, user policy | MS-CHAPv2/other auth must be checked; do not assume | Unverified; official SoftEther docs and lab test required |
| MikroTik RouterOS | Candidate SSTP server; verify RouterOS version, SSTP/PPP auth, certificate, IP pool/DNS | MS-CHAPv2/IPCP/DNS/policy behavior to verify | Unverified; official MikroTik docs and lab test required |

References to consult (C0 did not verify content): Microsoft Learn SSTP/RRAS
and Windows VPN documentation; SoftEther VPN Server documentation; MikroTik
RouterOS SSTP documentation; RFC 2759/3079 for MS-CHAPv2/MPPE; MS-SSTP for the
SSTP/Crypto Binding behavior. Record version, edition, license/terms, test
date, and exact packets/settings for each. A successful vendor-specific test
is not a product-wide compatibility claim.

The client must not assume MPPE data encryption, IPv6, EAP, PAP/CHAP-MD5/
MS-CHAPv1, or vendor MFA/device-policy features. It must fail closed on
unsupported negotiations and on missing Crypto Binding/verification.

## 7. Authentication, credentials, and crypto constraints

- MS-CHAPv2 only for the local product server; no PAP/CHAP-MD5/MS-CHAPv1/EAP/
  anonymous fallback. The client sends the original password to the PPP
  authentication exchange; the server stores only the NT hash. The NT hash is
  password-equivalent and must not be stored/exposed by the client unless a
  explicit design requires it (the client needs the plaintext password from
  the user/credential store for MS-CHAPv2).
- Crypto Binding is mandatory and non-disableable: bind the session to the
  actual TLS leaf certificate, nonce, HLAK, and Compound MAC per MS-SSTP.
  Verify before any IP/data path; fail closed on mismatch/expiry/state errors.
- TLS: rustls/tokio-rustls safe defaults (TLS 1.2/1.3, standard suites),
  certificate chain/hostname/validity/revocation policy as applicable, no
  verification weakening, no fallback to an insecure transport. Vendor MFA/
  device policies/CRL/OCSP behavior must be tested; a server that demands
  unsupported auth/revocation must be rejected, not worked around.
- Credentials: per-profile secret storage (OS keychain/DPAPI/libsecret or a
  restricted file), never command-line arguments/environment/logs/examples;
  zeroize where possible; rotation/reload; no cross-profile reuse; separate
  WSTP keys/passwords from SSTP credentials. Shared terminals: loopback
  listeners are reachable by same-UID processes; localhost does not isolate
  users on one machine. Evaluate local auth/tokens or OS restrictions later;
  do not claim mutual isolation between same-UID processes without evidence.
- Password change is not implemented by the v0.1 server; the client must
  surface the failure and not implement an unverified change-password flow.
  Retry/lockout behavior follows the server/policy, with limits and
  fail-closed handling.

## 8. Active TCP/UDP/DNS and teardown (including U3 findings)

### 8.1 Existing WSTP front capabilities/limits

- SOCKS5 CONNECT: one inner-TLS session per flow (factory), target host/port,
  relay with half-close/idle/timeouts, flow cap. UDP ASSOCIATE: a control
  connection, a local UDP socket, per-flow mapping, datagram framing, max
  payload/flow, bounded queue, control-close teardown. HTTP CONNECT: CONNECT
  only, TCP, bounded headers, explicit proxy-auth rejection, 300s relay
  timeout, flow cap. These are loopback-only and per-flow; they are not an
  SSTP implementation and do not prove multi-profile/duplicate-network behavior.
- SOCKS5 domain names can push resolution to the proxy (ATYP DOMAINNAME) or
  the client can resolve per profile. The design must choose and document,
  separating internal from external names and avoiding OS DNS leakage/retry.

### 8.2 SSTP-side requirements

- TCP: share one SSTP/PPP session per profile; run a client-side user-mode
  TCP stack/relay (or an equivalent upstream-based design) and multiplex
  flows with profile/flow/epoch IDs. Alternatively, a per-flow relay through
  the shared session (still one session) if the stack work is deferred.
- UDP: SOCKS5 UDP ASSOCIATE/encapsulated UDP through the tunnel; per-flow
  mapping, idle timeouts, bounds, response-source checks, no arbitrary inbound.
  DNS: UDP/TCP 53 through the profile namespace; internal names resolved in
 -profile; caches separated; no OS DNS fallback/retry; consider proxy-resolved
  names to avoid local leaks. QUIC/UDP associate behavior and MTU/fragmentation
  must be tested; the product server v0.1 drops IPv4 fragments and has an MRU,
  so the client must not rely on fragmentation/transparency.
- ICMP: external Echo is a server-side feature when the Ping Socket is
  available; the client proxy is not required to implement it. Internal VPN
  ping is separate. Do not fake ICMP success.

### 8.3 Teardown/reconnect findings from U3 (research, not client proof)

From `docs/U3_CANDIDATE4_PROTOTYPE_20261217.md` §7 and the 2026-12-18 probes:

- `is_active()` is true in SYN-SENT; success must require ESTABLISHED plus a
  new accept, unique data, and a FIN handshake. The client must not use
  `is_active()` as an establishment/success signal.
- Same 4-tuple during TIME-WAIT: NOT ESTABLISHED (expected; immediate reuse
  is not guaranteed). After clean CLOSED with no prior failed same-tuple SYN,
  same 4-tuple verified at ~3s after CLOSED in an isolated harness.
- After a deliberately failed same-4-tuple SYN during TIME-WAIT, the same
  4-tuple did not verify at ~3s after CLOSED but verified after ~12s; a 30s
  run also verified. The matrix red is therefore a contamination/cooldown
  measurement, retained as a red, not a product requirement failure. The
  exact leftover (server-side half-open/TIME-WAIT vs client-side) is not
  fully isolated; the 12s cooldown is the practical margin.
- `poll_shutdown` completion was observed ~10.0-10.1s when FIN was sent,
  coupled to smoltcp's 10s TIME-WAIT/CLOSE_DELAY; FIN itself was prompt in
  read/wait/data scenarios, while accept-only/yield scenarios did not emit FIN
  within the observation window. The shutdown Future and FIN are separate.
  Accepted-stream Drop/shutdown behavior has a Drop-only gap in 0.2.5; the
  harness explicitly shut down/lingered for echo tests.
- Resource staging: FD/OS tasks stable (FD 4, tasks 3) across staged
  normal/drop/timeout/cancel/reconnect and 100/500/1000 batches (the scaling
  run is in progress; 100/500 recorded FD 4, tasks 3, RSS high-water
  5.7→8.6MB, frames cleared, parse 0); internal netstack socket counts and
  Tokio task counts are NOT_EXPOSED; RSS includes test/allocator high-water.

These are server/passive-accept/prototype observations. The client's active
TLS/SSTP/PPP connect, per-profile sessions, and proxy fronts must be tested
separately; do not transfer PASS/FAIL directly. Design retry/reconnect with
source-port/new-connection handling, a cooldown after failed/aborted
same-tuple attempts, generation/epoch guards, and explicit shutdown/FIN
handling; do not add fixed sleeps as a product fix.

## 9. Normal VPN mode vs Proxy mode

| Aspect | Proxy mode (C1-C3 focus) | Normal VPN mode (separate C4) |
|---|---|---|
| OS changes | None (no virtual NIC/route/DNS/FW/system proxy) | Interface/routes/DNS (and possibly firewall/kill-switch) changes; privileges/OS components |
| Privileges | Unprivileged local user (loopback listeners) | Linux TUN may need CAP_NET_ADMIN//dev/net/tun (client-side, explicit); Windows TUN disabled for now |
| Duplicate subnets | Profile proxy port/namespace can separate proxy-aware apps | OS routes conflict; cannot reliably separate identical subnets |
| App compatibility | Apps must support SOCKS5/HTTP CONNECT (Tera Term/WinSCP do; many apps do not) | Any IP app using the VPN interface |
| DNS | Profile resolver/proxy resolution; no OS changes | OS resolver/routes; split-tunnel/exclusions; restore on disconnect |
| Coexistence/auto-switch | No automatic normal-VPN fallback; exclusive/exclusive policies; mixed mode tested separately | Can alter the outer path and affect proxy reachability; conflict diagnosis/stop |
| Disconnect/restore | Drop flows/state per profile; other profiles continue | Restore routes/DNS/interface state; exclusive/kill-switch semantics |
| Best use | Maintenance/access to a specific network per profile, duplicate networks, no OS changes | Full-tunnel/arbitrary apps, existing VPN workflows |

Auto-switching to normal VPN, silently bypassing exclusivity, or changing OS
state without explicit user/operator action is forbidden. If customer
requirements (exclusive connection, full tunnel, device management, no proxy
support) cannot be met, Proxy use must be prohibited and the specified method
guided; do weakening not be silent. Normal VPN mode remains a separate design
and test track (CT01), not a C1 prerequisite.

## 10. Process/session isolation recommendation

- C1: one profile, one process, one shared SSTP/PPP session, TCP fronts. Simple
  to audit and test; no multi-profile isolation claim.
- C3: per-profile processes supervised by a launcher/supervisor (fixed
  loopback ports per profile, health/restart, credential/state separation,
  crash isolation). A single process with multiple profiles is a later option
  only with strict per-profile state/credential partitioning and tests; it is
  not the default recommendation.
- One SSTP/PPP session per profile, with internal flow IDs/epochs and a
  bounded flow table. Do not open multiple sessions per profile to bypass the
  server's one-session rule. Reconnect/retry must update generations and
  discard stale flows/caches; a disconnect must not deliver data to another
  profile or a new generation.

## 11. Dependencies, licenses, and build constraints

- Reuse upstream crates/APIs; no new crypto, TCP/IP stack, or fork. The server
  already has rustls/tokio-rustls, md4, des, SHA-1/SHA-2, HMAC, zeroize,
  subtle, netstack-smoltcp 0.2.5, smoltcp 0.14, rpassword, rcgen, and the WSTP
  crates. The WSTP crate adds axum/axum-server/tower/socketio-next/url/bytes.
  An SSTP/PPP client may need integration code around existing primitives and
  protocols; if no suitable upstream client crate exists, document the
  upstream-first decision and keep new code to protocol/state adaptation, not
  crypto/TCP-stack reimplementation. The server must not gain client/TUN
  dependencies; use client-only features/crates and guardrail checks.
- Build: Linux x86_64 musl fully static for the client (policy), Windows x64
  native; the existing WSTP Windows CI builds `wstp-client` and loopback SOCKS5.
  Extend CI to the unified client; verify `file`/`readelf`/`ldd`/execution for
  musl static, Windows build, and that the server/integrated package remains
  TUN-free/unprivileged. Build-time C/toolchain/aws-lc-rs static linking is
  allowed; runtime shared libs/helper processes are not.
- Licenses: repository is MIT OR Apache-2.0. `docs/wstp-e0/LICENSES.md`
  (2026-12-15, 201 packages) records permissive categories (MIT/Apache/ISC/
  BSD/Unicode-3.0/CDLA-Permissive/LLVM exception/etc.) and no GPL/AGPL;
  aws-lc-rs has NOTICE obligations; Unicode-3.0 and CDLA data notices apply.
  The server SBOM/dependency audit exists (`docs/sbom.cdx.json`,
  `docs/DEPENDENCY_AUDIT_20261217.md`); `cargo-deny` and hashed
  `cargo-cyclonedx` are NOT RUN/tooling pending. Produce a client-only SBOM
  and a combined/updated SBOM for the unified client, retain notices, record
  OR-license choices, and keep the server SBOM TUN-free. Distribution must
  include LICENSE/NOTICE and upstream attribution; code signing/OS packaging
  is a separate release decision.

## 12. Risk register (top risks)

| Risk | Impact | Mitigation / test |
|---|---|---|
| SSTP/PPP client + Crypto Binding interop with Windows/third-party servers | Connection/auth failure or security bypass | C1/C2 lab tests with valid/invalid cert, wrong password, nonce/MAC/binding mismatches, vendor versions; fail closed |
| One-session-per-user + flow multiplexing | Throughput/complexity or policy violation | Shared-session design/flow caps; test many flows over one session; no multiple sessions per user |
| Duplicate IP networks / same host:port via different profiles | Misdelivery, SSH host-key/known_hosts conflict, DNS leaks | Per-profile ports/namespaces/cache; CT03/CT04/CT06; host-key policy not weakened; document/avoid same IP:port with different keys where possible |
| Shared terminal / same-UID local proxy access | Cross-profile/cross-customer access via loopback | Loopback-only, profile ports, optional local auth/OS restrictions; threat model; do not claim isolation without evidence |
| Credential handling | Secret leak via args/logs/files/process | Store/zeroize/no logs, file modes, rotation, review; T21/T19-style tests |
| Third-party MFA/device/revocation policy | Interop rejection or policy bypass | Test vendor policies; fail closed; no verification disabling; document unsupported |
| Upstream netstack/smoltcp 0.2.5 lifecycle limits | Teardown/reuse/resource issues; hidden state | Active client tests, cooldown/generation, resource/leak tests; upstream issue/reduction; no fork by default |
| Normal/proxy coexistence and auto-switch | Wrong path, OS changes, customer exclusivity violation | Separate modes, explicit selection, no auto-switch, restore/exclusive tests, mixed-mode tests |
| Resource per profile/flow (buffers/threads/FD) | DoS/instability | Bounds/config, per-profile limits, load tests, 100/500/1000-style scaling (client-specific), RSS/FF/task observations, NOT_EXPOSED where applicable |
| musl static/new deps/Windows build | Distribution failure | CI build gates, static checks, dependency audit/SBOM, no runtime helpers |
| Vendor interop unverified | False compatibility claims | Keep "candidate/unverified" until tested; explicit support matrix; abort conditions |

## 13. Minimal C1 PoC and acceptance (not a product release)

Scope: one profile; self-hosted standard SSTP server with a trusted (or
laboratory-trusted) certificate; one shared SSTP/PPP session; local loopback
SOCKS5 CONNECT + HTTP CONNECT (TCP); no OS route/DNS/NIC/system-proxy changes;
no auto-switch. Start with an HTTP echo/small file target, then a TCP service
(e.g., SSH on a lab host) with host-key verification enabled.

Required evidence: TLS/hostname/cert verification; MS-CHAPv2 auth and
authenticator; Crypto Binding verified with the actual leaf; IPCP address/DNS
as configured; bidirectional data and half-close; wrong password/cert/
nonce/MAC/binding rejection; no OS changes (compare routes/DNS/NIC/FW/system
proxy before/during/after); teardown/reconnect with cooldown/generation and no
stale data; resource/FD/log behavior; Windows/Linux builds per policy; abort
conditions (unsupported auth/negotiation, binding failure, policy denial,
resource/leak signs).

Out of scope for C1: UDP/DNS, second server/multi-profile, WSTP mixing,
normal VPN/TUN, GUI/service, external customer/device changes, formal release.

## 14. GO / CONDITIONAL GO / BLOCKED

- **CONDITIONAL GO** for C0 completion and a C1 PoC, subject to: owner review
  of this document and the dev plan; a laboratory server/trusted certificate;
  a shared-session/multiplexing design and resource limits; security review of
  the local proxy/credential/shared-terminal model; vendor interop plan; and
  the C1 acceptance gate.
- **BLOCKED** only if: standard SSTP + MS-CHAPv2 + mandatory Crypto Binding
  cannot be interoperated with the required servers; the one-session-per-user
  policy cannot be safely multiplexed; duplicate-network/host-key requirements
  cannot be met without weakening security; or build/static/license/SBOM gates
  fail. None of these is established in C0.
- Product adoption, formal release, deployment, and any production/customer
  use remain separate owner approval.

## 15. P6 focus checklist (16 items)

| # | Item | Where / conclusion |
|---|---|---|
| 1 | Reusable SSTP server implementation range | §4.2: crypto/PPP/SSTP server framing/netstack/router concepts reusable; client state machines/auth verification and profile stack are missing; extract/share rather than fork. |
| 2 | Client-specific unimplemented features | §4.3: SSTP/PPP client, Crypto Binding client, user-mode stack/fronts, multi-profile, normal VPN/TUN, build/CI. |
| 3 | Public spec conformance | §6/§7/§8: MS-SSTP, RFC 1661/1332/1877/2759/3079/1928; vendor docs unverified; fail closed. |
| 4 | External library public API/maintenance | §11: upstream crates/versions; no new crypto/stack; cargo-deny/SBOM pending; Windows CI exists for WSTP. |
| 5 | U3 research reuse | §8.3: passive-accept/teardown/resource findings; active connect/multi-profile not proven; cooldown/generation/NOT_EXPOSED caveats. |
| 6 | Passive accept vs active connect | §4.1/§8.3: U3 is passive accept; client is active initiator; existing WSTP client is active but not SSTP. |
| 7 | TCP/UDP/DNS feasibility | §8.1/8.2: WSTP CONNECT/UDP ASSOCIATE/HTTP CONNECT TCP; SSTP shared session + client stack/relay; DNS per profile; fragmentation/MTU limits. |
| 8 | Windows standard-user conditions | §7/§9/§12: proxy mode unprivileged/loopback; credential store/CA trust per user; normal VPN privileges/TUN; shared-terminal limits; test. |
| 9 | Linux musl static maintenance | §11: client musl static + Windows native CI; server TUN-free/unprivileged; build/runtime checks. |
| 10 | Single process vs per-profile processes | §10: C1 single; C3 per-profile supervisor recommended; single-process only with strict partitioning. |
| 11 | Credential/customer separation | §7/§10/§12: per-profile secrets/keys/state, no cross-profile reuse, shared-terminal limits, audit/zeroize. |
| 12 | Normal vs Proxy coexistence | §9: proxy default for C1-C3; normal separate C4; no auto-switch; exclusivity/restore/mixed tests; prohibit proxy when customer requirements cannot be met. |
| 13 | Tera Term/WinSCP interoperability | §12/§13: proxy-aware apps; per-profile ports; same IP:port/host-key collision risk; CT06; do not disable host-key verification; distinct names/IPs or documented workflow. |
| 14 | Resource consumption estimates | §8.3/§12: server prototype FD/tasks stable, RSS high-water; client estimates require measurement; per-flow buffers/session costs; NOT_EXPOSED where applicable. |
| 15 | Test environment/equipment | §13/§16: Windows/Linux VMs, self+vendor SSTP servers, Tera Term/WinSCP/TTProxy, duplicate subnets, capture/resource monitoring, lab accounts/certs; no production. |
| 16 | OSS license/distribution | §11: MIT/Apache-2.0, permissive dependency categories, no GPL/AGPL in the audited WSTP graph, notices/OR choices, client/server SBOM, cargo-deny/cyclonedx pending. |

## 16. Unverified / open questions

Vendor versions/features and real interop; Windows standard-user credential
store/CA trust/loopback behavior; UDP/DNS/QUIC/MTU/fragmentation; normal VPN
TUN/route restore/exclusive semantics; unified-client resource numbers;
host-key collision behavior in Tera Term/WinSCP with duplicate destinations;
shared-terminal isolation options; upstream netstack/smoltcp 0.2.5 reduction
and whether 0.2.5 remains suitable; cargo-deny/hashed SBOM; exact vendor
support matrix. These remain open until tested; they are not assumptions for
C1 acceptance beyond the scoped TCP/self-server PoC.