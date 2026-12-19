# P6 Linux TUN integration: concrete API/dependency/harness plan (2026-12-19)

Builds on `docs/C2_TUN_INTEGRATION_DESIGN_20261219.md` (design only; no
product TUN code/dependency/CLI/behavior was changed). This addendum makes
the API, dependencies, OS separation, test harness, and Windows Wintun/U3
investigation concrete. No product code change in this document; any
implementation is a product change requiring rebuild + R24+ manifest before
measurement. Master/tag/Release/production/new 24 h soak/wire change/host
route-DNS-FW changes remain separate approvals.

## 1. Goals / non-goals (recap)

- Linux TUN (L3, explicit opt-in) as a client-side frontend; SOCKS5/HTTP
  CONNECT remain independent frontends; TUN-off default behavior unchanged.
- SSTP reuses the existing PPP/IP data path (server IPCP/router; client
  SSTP/PPP framing); WSTP reuses the existing L4 relay/tun2socks-style PoC.
- No server-side TUN/TAP/raw socket/extra capability; no new tunnel protocol;
  no host route/DNS/firewall changes by the app; no custom TCP/IP stack or
  crypto; upstream unmodified; no new `unsafe` in own code.

## 2. Common engine API and OS separation

```text
application
  |
  |-- Linux TUN backend (/dev/net/tun + ioctl/rtnetlink; explicit opt-in)
  |-- Windows Wintun/WFP spike (separate approval; not initial target)
  |-- SOCKS5 / HTTP CONNECT front (unchanged)
        |
        v
common packet/flow adapter (IP packet <-> flow; direction, generation,
ACL snapshot, limits, teardown; NO OS-specific calls in the common crate)
        |
        v
existing client core:
  WSTP: tun2socks-style outbound conversion + Engine.IO/inner TLS + TCP/UDP relay
  SSTP: existing PPP/IP engine / SSTP framing (reuse; document exact client dep)
        |
        v
WSTP/SSTP server (no TUN; existing privilege profile/ACL/relay)
```

Concrete common trait (sketch; no OS APIs in the common crate):

```rust
// common crate: no /dev/net/tun, Wintun, route, or DNS writes.
pub trait PacketSource: Send {
    fn poll_packet(self: Pin<&mut Self>, cx: &mut Context<'_>)
        -> Poll<io::Result<Option<Ipv4Packet<&'static [u8]>>>>;
    fn send_packet(&mut self, pkt: &mut Ipv4Packet<&mut [u8]>) -> io::Result<()>;
}
pub trait FlowEngine: Send {
    fn submit(&self, flow: FlowKey, packet: Ipv4Packet<&[u8]>) -> io::Result<()>;
    fn drain(&self, cx: &mut Context<'_>) -> Poll<io::Result<Vec<FlowPacket>>>;
}
// Platform modules implement PacketSource for TUN vs socket frontends; the
// common engine converts IP packets to the existing TCP/UDP flow model
// (explicitly scoped ICMP echo only) and reuses the WSTP relay / SSTP PPP-IP.
```

Rules: one common engine; OS-specific TUN/route/DNS behind a trait/platform
module; the root crate must not gain TUN dependencies for default builds;
WSTP-only builds remain possible without the Linux TUN backend; TUN is
opt-in and must not change socket mode or server OCI behavior.

## 3. Dependencies / candidates (unmodified upstream; verify license/static/unsafe)

- Linux TUN backend: an existing upstream TUN crate or a thin platform module
  using std POSIX ioctl (the crate may contain upstream `unsafe`; own code
  stays `#![forbid(unsafe_code)]`). Route/interface setup: existing
  rtnetlink/netlink crate or explicit operator-managed commands (the app
  must not silently change host routes; document operator-managed vs
  opt-in explicit setup).
- WSTP: reuse the existing tun2socks-style PoC and the L4 relay; the
  passive-accept path (server->client new flows) is the U3 gap (§6).
- SSTP: reuse the existing PPP/IP engine; if a client-side TUN<->PPP adapter
  is missing, that is a named dependency/phase, not a new server protocol.
- netstack-smoltcp/smoltcp direct IP (C2 candidate 4) as the research lead
  for passive/bidirectional; candidates 3/2 fallbacks. No parallel backends.
- Crypto/TLS: existing rustls/aws-lc-rs standard config; no changes.
- Verify musl static linkage, license, transitive deps, and any `unsafe`/
  FFI before adoption; no upstream forks/mods; no new unsafe in own code.

## 4. Function / OS separation / teardown (concrete)

- Dedicated TUN subnet/interface, explicit route (no default-route
  replacement without approval); SSTP reuses the virtual IP/IPAM/router;
  WSTP TUN endpoint allocation needs the common IPAM/ownership/generation
  work (U3), not an ad-hoc allocator. Reserve/gateway/broker addresses must
  not collide; old generations must not deliver into new sessions.
- MTU/MRU, path-MTU/ICMP, explicit drop for unsupported fragments (no own
  reassembly); document fragmentation limits.
- DNS: no silent `/etc/resolv.conf`/route changes; OS resolver or explicit
  split-DNS; document split-horizon.
- UDP: reuse the E5 UDP relay/flow table (boundaries, idle/limits, bounded
  queues, drop-on-full, no custom retransmission); preserve the 5-tuple and
  clean up.
- ICMP: Echo Request/Reply only where the existing non-privileged ping path
  is available; no raw socket by default; other ICMP not relayed; internal
  VPN ping must not use the external ping path; fail closed.
- Teardown: on signal/session loss/error/crash, close flows/sessions and
  remove only resources this process created (TUN/routes/neighbors/leases if
  explicitly configured); leave pre-existing devices/configs untouched;
  idempotent bounded shutdown, FD/queue/task reclamation, no stale deliveries
  after IP re-use.
- Simultaneous TUN + SOCKS5/HTTP: independent frontend/session instances by
  default (or a proven shared-session mode with flow namespaces/limits); no
  cross-frontend leakage; TUN opt-in; a frontend/transport failure fails
  closed for that frontend, no automatic direct egress.

## 5. WSTP passive accept / bidirectional (U3 alignment)

- Current WSTP client core is outbound-active; the public Client Core API
  lacks passive accept. U3 candidate 4 (netstack-smoltcp direct IP + TUN) is
  the research lead; candidates 3/2 fallbacks. Mock/isolated passive-accept
  evidence exists, but real WSTP-underlay ABC 12-direction tests are
  NOT RUN/BLOCKED. Do not claim real passive/bidirectional TUN until those
  run in an isolated, approved environment.
- No server-side TUN/TAP/raw/extra capability; no IP-packet transport
  protocol change without a separate approved revision. The existing
  L4 relay/ACL/auth/Crypto Binding/SessionGate remain the base.

## 6. Windows TUN / Wintun investigation (no implementation/claim)

Items: Wintun driver/distribution/signing; admin/service vs standard-user
requirements; WFP/firewall interaction; interface naming/routes/MTU; DNS;
session/device cleanup; CI/build packaging; whether an existing upstream TUN
library can be used unmodified; GUI/service installation and privilege
boundaries. Any spike must be isolated and separately approved. Windows TUN
is a later candidate, not part of the initial Linux target.

## 7. Test harness design (T57-T59 + regressions)

- Isolated environment: network namespace/loopback or a dedicated test
  interface; controlled targets (local test server/container) for allowed/
  denied ACLs; no production ACL weakening; no host route/DNS/FW changes by
  the app.
- Cases: TUN outbound TCP/UDP through WSTP (and SSTP PPP-IP reuse where
  applicable), UDP datagram boundaries/idle/limits, scoped ICMP echo, MTU/
  MRU/fragment/drop, DNS/route behavior, half-close/abort/cleanup, IP
  re-use/generation, simultaneous frontends (independent instances),
  proxy stop/no direct, abnormal exit/no direct, resource/FD/queue limits,
  TUN-off non-privileged regression (socket mode/server OCI unchanged),
  musl static/scratch OCI, Windows native build/real comms only if a spike
  is approved.
- Mock/isolated results must be labeled and never substituted for real
  underlay evidence; real passive/ABC 12-direction is NOT RUN/BLOCKED.
- The P2-style harness (per-flow payload hash, RECV_FULL/SHORT, proxy-stop,
  abnormal exit, FD/RSS/PSS/session cleanup) extends to TUN; the fixed test
  target records the effective queue/limits and the underlay.
- Product code change -> rebuild affected binaries + R24+ manifest before
  measuring; master/tag/Release/production/new 24 h soak/wire change/host
  route-DNS-FW remain separate approvals.

## 8. Approval gates / phases

1. Design/API spike and dependency/static/license review; no default change.
2. Linux TUN outbound TCP/UDP with WSTP core (and SSTP engine reuse where
   applicable), isolated network, ACL/limits/teardown; T57/T59.
3. UDP and scoped ICMP echo; MTU/MRU/fragment/DNS tests.
4. Simultaneous frontends, passive/bidirectional (only after U3 API/underlay
   proof), recovery/reuse; T57-T59 + 100-cell/resilience/polling regressions.
5. Windows Wintun spike only if separately approved; otherwise document as
   not run/out of scope.

No production deployment or real customers/third-party devices in this phase.
## 9. R25 status / independent preparation (2026-12-19)

R25 added no product TUN code, dependency, CLI, or server behavior. The
common packet/flow engine and the unprivileged server architecture are
preserved. The isolated harness preparation below is independent of the
unresolved WSTP backpressure defect (P1) and can proceed without waiting for
it:

- Isolated environment/controls: dedicated network namespace or test
  interface, controlled allowed/denied targets, no host route/DNS/firewall
  changes by the app, no production ACL weakening.
- Harness items: T57-T59 (TCP/UDP integrity, ACL/limits/teardown, IP
  re-use/generation), full-duplex/slow-consumer/cancellation/abrupt cleanup,
  FD/RSS/PSS/queue/task recovery, TUN-off non-privileged regression (socket
  mode/server OCI unchanged), musl static/scratch OCI, Windows native build/
  real comms only if a spike is approved.
- Mock/isolated results are labeled and never substituted for real underlay
  evidence; real passive-accept/ABC 12-direction remains NOT RUN/BLOCKED
  (the current Client Core lacks a public passive-accept API; candidate 4
  netstack-smoltcp direct IP + TUN is the research lead).
- Windows Wintun investigation items unchanged (driver/distribution/signing,
  privileges/service vs standard user, WFP/firewall, naming/routes/MTU, DNS,
  cleanup, CI/build packaging, unmodified upstream TUN library); no
  implementation/claim.
- Any implementation is a product change: rebuild affected binaries and issue
  an R26+ manifest before measurement. Master/tag/Release/production/new
  24 h soak/wire change/host route-DNS-FW changes remain separate approvals.
