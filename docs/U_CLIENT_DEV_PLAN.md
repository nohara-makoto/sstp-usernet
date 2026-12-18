# U-CLIENT Development Plan (C0→C1→C5)

Status: planning document for the `feature/unified-client` branch. Base commit
`821a95d131dcc06866e12afa90ff35aa196f3130`. Date: 2026-12-18. C0 (this plan and
`docs/U_CLIENT_FEASIBILITY.md`) is research/design only. No implementation,
merge, tag, release, deployment, external customer connection, credential use,
or device/network configuration change is authorized by this document. C1 starts
only after owner review of C0 and this plan.

## 1. Purpose and non-negotiables

Develop a common Rust/Windows/Linux client that can:

- maintain normal VPN mode and existing SSTP/WSTP/OS-client workflows (UC01);
- provide standard SSTP and WSTP with SOCKS5 and HTTP CONNECT, with both local
  listeners available concurrently per profile (UC02);
- connect simultaneously to 2+ independent SSTP servers, including duplicate
  IP/port/name/assigned-IP environments and SSTP+WSTP mixes (UC03);
- operate in Proxy mode without virtual NIC, OS route/DNS/firewall/system-proxy
  changes, or admin rights, and without automatic normal-VPN fallback (UC04);
- isolate credentials, name resolution, packets, and connection state per
  profile, with no cross-delivery on disconnect and other profiles maintained
  (UC05);
- share a Rust core/CLI/config across Linux/Windows, keep Linux musl static and
  Windows native, and keep the server unprivileged/TUN-free (UC06).

Mandatory for C1 onward: duplicate-network two-server simultaneous connectivity
and normal-VPN preservation. If a customer/exclusive/full-tunnel/device-management
requirement cannot be met by Proxy mode, Proxy use must be prohibited and the
specified method guided; the client must not weaken security, disable
certificate/Crypto Binding verification, or silently switch modes.

Out of scope for C0/C1: implementation in C0; external customer connections;
production credentials; device/network configuration changes; merge/tag/release/
deployment; changes to the old 24h soak, Maildir, server code, CI, or other
projects. Formal product adoption/release is separately approved.

## 2. Phase overview and gates

| Phase | Goal | Main deliverables | Exit gate | Rough effort (1 experienced Rust engineer, wide range) |
|---|---|---|---|---|
| C0 | Feasibility/design | This plan, feasibility doc, evidence/reuse/constraints, risk list | Owner review; no code | done (C0) |
| C1 | Standard SSTP single-profile TCP PoC | Client-only session/auth/Crypto Binding + shared-session TCP relay + SOCKS5 CONNECT/HTTP CONNECT; build/CI; tests | C1 acceptance (§6) | 4-8 weeks (planning range 3-10) |
| C2 | Third-party interop + UDP/DNS | RRAS/SoftEther/MikroTik lab tests, UDP ASSOCIATE, DNS per profile, teardown/retry, docs | CT02/CT04 subset green; no security regressions | 3-6 weeks (2-8) |
| C3 | Multi-profile/duplicate networks/isolation | Per-profile process/supervisor or strict single-process design, duplicate namespaces, failure separation, load/resource tests | CT03/CT05/CT07/CT08 green; isolation evidence | 6-12 weeks (4-16) |
| C4 | WSTP commonization/normal VPN coexistence | Common transport/profile layer, WSTP reuse, normal VPN/TUN design (Linux optional; Windows TUN not now), mixed mode, restore/exclusive | CT01/CT08 green; no regression to existing modes | 8-16 weeks (6-24) |
| C5 | Real apps/permissions/durability/distribution | Tera Term+TTProxy, WinSCP, standard-user/permission tests, durability, packaging/SBOM/release-readiness (not formal release) | CT06/CT07/CT08 green; support/runbook; owner release decision | 6-12 weeks (4-16) |

Effort is a planning range with wide uncertainty, not a commitment. Assumptions:
one experienced Rust engineer per phase, part-time security/protocol review,
lab servers/clients, and reuse of existing WSTP/server primitives where
upstream-first. Sequential phases total roughly 27-54 engineer-weeks plus
review; (the per-phase ranges sum to 27-54; the earlier 27-52 figure was a
typo). Parallelization/reuse may reduce wall-clock, not the review/security gates. C1
is the critical path and a gate for C2+.

Dependency/critical path: SSTP/PPP client + Crypto Binding → shared-session
multiplexing → TCP proxy fronts → UDP/DNS → second-server interop → multi-profile/
duplicate isolation → WSTP/normal VPN → real apps/distribution. C1 must prove
the shared-session model before C2/C3 scale it.

## 3. Phase details

### C1 — Standard SSTP single-profile TCP PoC

Goal: prove one profile, one self-hosted server, one shared SSTP/PPP session,
TCP SOCKS5 CONNECT + HTTP CONNECT, no OS changes, with mandatory Crypto Binding
and clean teardown/reconnect.

Tasks/sequence:

1. Client-only scaffold/feature: profile config/CLI, credential input (TTY or
   store; no plaintext args/env/logs), build targets (Linux musl static,
   Windows native), server build unaffected, no server changes.
2. SSTP/PPP client session: TLS client + SSTP HTTP/frames + PPP LCP/CHAP-
   MSCHAPv2/IPCP; reject unsupported negotiations; no PAP/CHAP-MD5/MS-CHAPv1/
   EAP/anonymous fallback; Crypto Binding verify before data path; fail closed.
3. Shared session + internal TCP multiplexing: one SSTP/PPP session per profile,
   flow IDs/epochs, bounded flow table, per-flow TCP relay/backpressure/half-
   close/timeouts. Do not open multiple sessions per profile to bypass the
   server's one-session-per-user rule.
4. Local fronts: loopback-only SOCKS5 CONNECT and HTTP CONNECT (TCP), distinct
   fixed ports per profile, max flows, deadlines, explicit errors, no plaintext
   fallback, no OS changes.
5. Teardown/reconnect: generation/epoch, stale flow/cache discard, cooldown
   after failed/aborted same-tuple attempts (U3 evidence: clean CLOSED ~3s,
   after a failed same-tuple SYN ~12s; do not encode fixed sleeps as a product
   fix), resource cleanup, no `is_active()` as success.
6. Tests/build/CI: C1 acceptance matrix, musl static/Windows native, dependency
  /SBOM guardrails, docs/runbook.

First implementation unit: a client-only `sstp-client` crate/workspace member
(or feature) with session/auth/Crypto Binding + a TCP echo/relay harness before
the public proxy fronts; then SOCKS5/HTTP CONNECT; then limits/recovery. Use
existing server crypto/netstack primitives via shared/path dependencies or a
shared crate, preserving upstream purity; do not fork/copy server policy into
the client. The unit must not add TUN/client deps to the server/integrated
build.

C1 acceptance (evidence required, not mocks): standard SSTP + MS-CHAPv2 +
Crypto Binding with the actual TLS leaf; IPCP; bidirectional TCP data and
half-close; wrong password/cert/nonce/MAC/binding rejection; no OS route/DNS/
NIC/FW/system-proxy changes (before/during/after comparison); teardown/reconnect
with no stale data and resource/FD/log checks; Windows/Linux builds per policy;
abort on unsupported auth/negotiation, binding failure, policy denial, or leak
signs. External customer/device changes excluded.

### C2 — Third-party interop + UDP/DNS

Goal: verify standard SSTP against candidate servers (Windows Server RRAS,
SoftEther VPN Server, MikroTik RouterOS, plus self), and add UDP/DNS.

Tasks: vendor lab setup/version recording; MS-CHAPv2/Crypto Binding/IPCP/DNS
interop; certificate/revocation/MFA/device-policy behavior; SOCKS5 UDP
ASSOCIATE and DNS (UDP/TCP 53) through the profile namespace; proxy-resolved
vs client-resolved names; no OS DNS leak/retry; MTU/fragmentation behavior
(server v0.1 drops fragments; respect MRU); retry/cooldown/teardown; docs/support.

CT02 (standard SSTP: self + each vendor, auth/IPCP/active TCP/teardown, invalid
cert/auth/binding rejection) and CT04 (DNS: same internal name different
responses, profile isolation, no OS DNS leak, one-sided DNS failure) are the
main gates. UDP/QUIC/UDP-associate limitations must be recorded; do not claim
full UDP/QUIC compatibility without tests. Abort if a vendor's required policy
(MFA/device/revocation) cannot be met without weakening security.

### C3 — Multi-profile, duplicate networks, isolation

Goal: 2+ independent SSTP servers simultaneous, duplicate IP/port/name/assigned
IP, SSTP+WSTP mix, profile isolation, failure separation, load/resources.

Tasks: per-profile process/supervisor (recommended) or strict single-process
design; fixed loopback ports/port manager; per-profile credentials/keys, DNS/
cache, session/flow/epoch, state; duplicate-network namespace/proxy-port
mapping; failure separation (A down, B long transfer intact; A-targeted fails,
ordinary LAN same-destination unreachable); reconnect/IP reuse/4-tuple cooldown;
load/resource (FD/RSS/OS threads/Tokio tasks where observable, internal
sockets NOT_EXPOSED, success/teardown/reconnect rates, log growth, post-exit
state); shared-terminal/local-proxy threat model and any local auth/OS limits.

CT03 (duplicate networks, simultaneous 2+ servers, SOCKS5/CONNECT, no
misdelivery, inter-product separately recorded), CT05 (failure isolation), and
CT07/CT08 subsets are the gates. Host-key/known_hosts collisions for the same
`IP:port` via different profiles must be tested with Tera Term/WinSCP; do not
disable host-key verification. If isolation/duplicate requirements cannot be
met without weakening security or changing OS state, abort/escalate.

### C4 — WSTP commonization + normal VPN coexistence

Goal: reuse/extend the WSTP client/front ends, common transport/profile layer,
and a separate normal VPN mode (Linux optional TUN; Windows TUN not now) with
restore/exclusive/mixed-mode behavior.

Tasks: common transport adapter (SSTP/WSTP) and profile manager; WSTP per-flow
vs SSTP shared-session decisions; normal VPN mode design/implementation (TUN
front, routes/DNS install/restore, split tunnel, exclusive/kill-switch policy,
standard-user limits); mixed SSTP+WSTP and proxy/normal coexistence; no
auto-switch; conflict diagnosis/stop; existing OS-client/WSTP CLI regressions;
Linux musl/Windows build gates.

CT01 (normal VPN regression/connect/disconnect/reconnect, route/DNS comparison)
and CT08 (SSTP+WSTP, both listeners, normal VPN coexistence, exclusivity,
port conflicts, repeated connections, resources) are the gates. Windows TUN
remains a future candidate; do not fake it or require privileges in proxy mode.

### C5 — Real apps, permissions, durability, distribution

Goal: Tera Term+TTProxy, WinSCP, standard-user/permission tests, durability,
packaging/SBOM/release-readiness (not formal release).

Tasks: CT06 real apps (versions/settings, simultaneous SSH per profile, host-key
behavior, file content, no key verification disable); CT07 standard user/Linux
unprivileged, before/during/after NIC/route/DNS/FW/system-proxy differences;
durability/recovery/resource/leak tests; packaging/signatures/notices/SBOM
(client-only and server TUN-free), runbooks, support/rollback; owner release
readiness review. External customer/production deployment remains separate.

## 4. CT01-08 mapping and pass/abort

| Test | C1 | C2 | C3 | C4 | C5 | Pass criterion / abort |
|---|---|---|---|---|---|---|
| CT01 normal VPN | — | — | — | design/impl | regression | Existing connect/disconnect/reconnect, routes/DNS compared; abort if regression/exclusive violation |
| CT02 standard SSTP | self TCP | vendors + UDP/DNS | — | — | — | Auth/IPCP/active TCP/teardown; invalid cert/auth/binding rejected; abort on unverifiable security |
| CT03 duplicate networks | — | — | 2+ servers/SOCKS5/CONNECT | mix | — | Simultaneous, duplicate IP/port/name/assigned IP, no misdelivery; abort if isolation requires weakening |
| CT04 DNS | — | resolver/UDP/TCP 53 | isolation/cache | — | — | Same internal name different responses; no OS DNS leak; one-sided failure handled; abort on leak |
| CT05 failure isolation | — | — | A down/B intact | — | — | A-targeted fails, ordinary LAN same destination unreachable, no stale data; abort on cross-delivery |
| CT06 real apps | — | — | — | — | Tera Term/WinSCP | Versions/settings, simultaneous SSH, host-key behavior, file content; no verification disable; abort on unsafe workaround |
| CT07 permissions/OS | build/standard user start | — | — | normal VPN privileges | standard-user/full matrix | Proxy unprivileged/no OS changes; normal VPN privileges explicit; before/during/after diffs; abort if undocumented privilege/change |
| CT08 regression/load | single profile/limits | interop | multi-profile/load | mixed modes | durability | Regression, both listeners, exclusivity, port conflicts, repeated connections, FD/RSS/tasks/log/post-exit; abort on leak/cross-delivery |

SYN-only or mock-only results do not count as real success. Record real
communication, peer acceptance, unique payload round-trip, commit/OS/versions/
config/repro/evidence. Separate mock, isolated real, and unverified.

## 5. Test environment and equipment

- Windows 10/11 x64 VMs (standard and, where explicitly required, elevated;
  proxy C1/C3 standard user), Linux x86_64 musl container/VM (unprivileged),
  lab network with duplicate subnets/network namespaces/VLANs as needed.
- Servers: self sstp-usernet (trusted/test CA as appropriate), Windows Server
  RRAS, SoftEther VPN Server, MikroTik RouterOS (exact versions recorded);
  independent instances for simultaneous/duplicate tests.
- Clients/apps: Tera Term + TTProxy, WinSCP, OpenSSH/curl/nc/socat, SOCKS5/HTTP
  CONNECT clients, packet capture, resource monitoring (FD/RSS/threads/tasks),
  credential test accounts, lab certificates/CA, isolated production-like network.
- No production/customer traffic, no external device changes, no credential use
  outside test accounts. Access/security review required for vendor servers and
  shared terminals.

## 6. First implementation unit and interface sketch (no code yet)

Unit: `sstp-client` (client-only crate/feature) — one profile, one shared
SSTP/PPP session, TCP relay harness, then SOCKS5 CONNECT/HTTP CONNECT.

Conceptual interfaces (not APIs frozen):

- Profile/config: server address/name, CA/roots, username/credential reference,
  local proxy ports, flow/timeout/buffer limits, DNS mode, generation/epoch.
- Transport adapter: `connect(profile) -> session` with SSTP/WSTP backends;
  session exposes ordered streams/datagrams and lifecycle/generation events.
- Session/PPP: TLS/SSTP/PPP client, MS-CHAPv2, IPCP, Crypto Binding verify;
  one session per profile; no multiple sessions to bypass server policy.
- Internal relay: flow table (profile/flow/epoch, local/remote 5-tuple, state,
  buffers, deadlines); TCP bidirectional relay/half-close; UDP associate mapping;
  DNS per-profile resolution/cache.
- Fronts: loopback-only SOCKS5 (CONNECT/UDP ASSOCIATE) and HTTP CONNECT
  (TCP), bounded headers, flow caps, explicit errors, no plaintext fallback.
- Lifecycle: supervisor/health/restart (per-profile process for C3), cooldown
  after failed same-tuple attempts, stale flow/cache discard, no `is_active()`
  success, resource cleanup/logging without secrets.
- Safety: no OS changes in proxy mode; no auto normal-VPN switch; fail closed;
  no secret logs/args; server/client dependency separation; TUN only client-side
  optional/normal mode, never server.

Ordering: session/auth/Crypto Binding + echo → TCP relay → SOCKS5/HTTP CONNECT
→ limits/teardown/recovery → UDP/DNS → second server/interop → multi-profile/
duplicate → WSTP/normal VPN → real apps/distribution. Each increment has its own
tests/gate; do not bundle security-critical changes without review.

## 7. Owner decisions / review gates

1. Pursue per-profile processes (recommended for C3) or a single-process design?
2. Is U-CLIENT proxy-only for C1-C3, with normal VPN/TUN as a separate C4, or
   is normal VPN mandatory earlier?
3. Which vendor servers/versions are in the support matrix, and what policy for
   MFA/device/revocation failures?
4. Shared-terminal/local-proxy auth: accept loopback-only same-UID risk with a
   documented threat model, or require local auth/OS restrictions?
5. UDP/QUIC/UDP-associate scope and MTU/fragmentation commitments in C2/C3.
6. Windows TUN later? Linux TUN client-only scope/privilege model?
7. Resource/buffer defaults and load targets; acceptable latency/throughput.
8. Distribution/licensing/SBOM/code-signing/release process; formal adoption
   and release remain separate approvals.

Gate reviews: C0→C1 (this plan/feasibility), C1 acceptance, C2 vendor/UDP/DNS,
C3 isolation/load, C4 coexistence, C5 real apps/distribution. Security/protocol
review required for Crypto Binding, auth fallback, credential handling, proxy
isolation, and any mode/auto-switch change. No weakening of verification or
exclusivity to meet a test.

## 8. Risks and abort/escalation

Top risks: SSTP/PPP/Crypto Binding interop; one-session/multiplexing; duplicate
networks/host-key collision; shared-terminal/local isolation; credential leaks;
vendor MFA/revocation; upstream 0.2.5 lifecycle limits; normal/proxy coexistence;
resources/build/static/license. Mitigations are in the feasibility risk register.
Abort/escalate when: required interop cannot be met without weakening security;
isolation/duplicate requirements cannot be met; cross-delivery/credential leak/
resource leak/OS unauthorized change is observed; a vendor policy cannot be
satisfied; or a build/static/SBOM gate fails. Record BLOCKED with repro/evidence
and the release condition; do not erase a genuine red or convert it into a pass.

## 9. C0 exit / next action

C0 deliverables are this plan and `docs/U_CLIENT_FEASIBILITY.md`, committed
docs-only on `feature/unified-client`. C1 begins only after owner review and a
confirmed lab/server/certificate/test-account setup. The first implementation
unit is the client-only SSTP/PPP session + Crypto Binding + TCP relay harness,
not the server, not TUN, and not a product release. Maintain the existing
server/soak/Maildir/other projects; do not modify them for C0/C1 without separate
approval.