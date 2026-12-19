# C2 TUN Integration Design (2026-12-19)

Status: **design/plan only**. No product TUN code, dependency, CLI, or
server behavior was changed in this document; therefore no R24 manifest
was issued. Implementation requires the approvals/Phases below; a product
code change will require a rebuild and R24+ manifest before measurement.

## 1. Goals and non-goals

- Goal: let ordinary applications use TUN on Linux (first target) while
  reusing the existing WSTP/SSTP transport and L4 relay; keep SOCKS5 and
  HTTP CONNECT as independent frontends; no new server-side TUN protocol.
- Non-goals (unless a later approved revision says otherwise): server-side
  TUN/TAP, client TAP/L2 bridge, generic L3 VPN, IPv6/IPv6CP, arbitrary IP
  protocols, broadcast/multicast, Windows TUN as a mandatory condition,
  new server privileges, host route/DNS/firewall changes by the app.
- TUN is an **optional client-side** frontend. Default socket mode and
  server behavior must be unaffected; disabling TUN must not change
  non-privileged socket mode or server OCI regression.

References: `docs/EXPERIMENTAL_WSTP_SPEC.md` §12.4/§12.5, T57–T59,
`docs/UNIFIED_USERNET_U0_FEASIBILITY.md`, U3 candidate-4/passive-accept
research summarized in `docs/UNIFIED_USERNET_REVIEW_PHASE2.md`,
`docs/UNIFIED_USERNET_PLAN.md`.

## 2. Existing code/research findings (investigated)

- WSTP is an L4 proxy: client-side SOCKS5/HTTP CONNECT over Engine.IO +
  inner TLS 1.3 RPK; server-side TCP/UDP relay with per-flow limits,
  half-close, UDP E5 flows, and bounded queues (`wstp/src/adapter.rs`,
  `relay.rs`, `engine_client.rs`, `engine_server.rs`). The current client
  core is **outbound-active**; it has no public passive-accept API.
- A research outbound tun2socks-style PoC and U3 isolated PoC exist
  (`u3_tun_smoke.py`, `u3_isolated_poc.py`, candidate-4 prototype);
  passive accept was validated only with mocks/isolated tests
  (`u3_passive_accept_mock.py`), not with a real WSTP underlay. Real ABC
  6/12-direction tests are BLOCKED/NOT RUN because the passive accept API
  is missing. Candidate 4 (netstack-smoltcp direct IP + client TUN) was
  selected; candidates 3/2 are fallbacks. No server TUN/TAP/raw/extra
  capability is approved.
- SSTP server-side has Router/IpAllocator/SessionRegistry/PPP/IPCP/ACL and
  the existing client crate has active TCP (C1.3) and loopback SOCKS5/HTTP
  CONNECT fronts (C1.4). Reusing those is preferred over a new stack.
- Engine.IO has bounded outbound drain with no retry on ambiguous emit
  (`OUTBOUND_DRAIN_GRACE`, R17), and the WSTP relay has half-close
  propagation; the C1 10 MiB POST truncation is a separate known defect
  (front closing TLS on app write EOF), not a TUN design assumption.

## 3. Architecture / common engine and OS separation

```text
application
   |
Linux TUN (L3, optional explicit opt-in)  or  SOCKS5 / HTTP CONNECT front
   |
OS-specific TUN backend (Linux: /dev/net/tun + ioctl/rtnetlink;
Windows: Wintun/WFP spike, separate approval)
   |
common packet/flow adapter (IP packet ↔ flow, direction, generation,
ACL, limits, teardown; no OS-specific calls in the common crate)
   |
existing client core:
   WSTP: tun2socks-style outbound conversion + Engine.IO/inner TLS + TCP/UDP relay
   SSTP: existing PPP/IP engine / SSTP framing (reuse; document exact client-side dependency)
   |
WSTP/SSTP server (unchanged privilege profile; no server TUN)
   |
existing ACL/relay/egress and (for SSTP) virtual IP router
```

Design rules:

- One common engine abstraction; OS-specific TUN/route/DNS handling behind
  a trait/platform module. The common crate must not link `/dev/net/tun`,
  Wintun, or change host routes.
- TUN is a frontend, not a new tunnel protocol: it converts IP packets to
  the existing TCP/UDP flow model (and explicitly scoped ICMP echo), never
  a new server protocol or generic L3/L2 transport.
- Frontends are independent: SOCKS5, HTTP CONNECT, and TUN each have their
  own listener/process/config and readiness; a frontend failure must not
  silently fall back to another path or direct egress.
- Multiple VPN sessions remain independent: per-session identity, IP/flow
  ownership, generation, queues, ACL snapshot, and teardown; TUN flows must
  not share a SOCKS5/HTTP session unless a proven shared-session design
  with flow namespaces and limits is explicitly adopted.
- SSTP reuses the existing PPP/IP engine (server-side IPCP/router and the
  client-side SSTP/PPP framing already used/tested); if a Linux client-side
  TUN↔PPP adapter is missing, that is a named dependency/phase, not a
  reason to invent a new server protocol.
- WSTP reuses the tun2socks-style outbound PoC and the TCP/UDP relay; the
  passive-accept path (server→client new flows) is the U3 dependency and
  remains BLOCKED until the public API/underlay is proven.

## 4. Function design

- IP addresses/routes: client-side dedicated TUN subnet/interface with an
  explicit route (no default-route replacement without approval); SSTP
  reuses the existing virtual IP/IPAM/router; WSTP TUN endpoint allocation
  needs the common IPAM/ownership/generation work (U3), not a new ad-hoc
  allocator. Reserve/gateway/broker addresses must not collide; old
  generations must not deliver into new sessions.
- MTU/MRU: interface MTU, MRU negotiation where applicable, path-MTU/ICMP
  handling, and explicit drop for unsupported fragments (no own
  reassembly); verify normal MTU behavior and document fragmentation
  limits.
- DNS: do not change system DNS silently; use the OS resolver or an
  explicit split-DNS configuration; TUN mode must not alter `/etc/resolv.conf`
  or routes without approval. Document name resolution and split-horizon
  behavior.
- UDP: reuse the E5 UDP relay/flow table: datagram boundaries, per-flow
  idle/limits, bounded queues, drop-on-full (UDP semantics), no custom
  retransmission; TUN UDP mapping must preserve the 5-tuple/flow key and
  cleanup.
- ICMP: start with Echo Request/Reply only where the existing non-privileged
  ping/router path is available; no raw socket by default; other ICMP is
  not relayed. Internal VPN ping must not use the external ping path.
  Fail closed; no pseudo-success.
- Teardown/recovery: on SIGINT/SIGTERM, session loss, error, or crash,
  close flows/sessions, remove only resources this process created
  (TUN device/routes/neighbors/leases if explicitly configured), and leave
  pre-existing devices/configs untouched. Idempotent, bounded shutdown,
  FD/queue/task reclamation, and no stale deliveries after IP re-use.
- Simultaneous TUN + SOCKS5/HTTP: allow by configuration with independent
  frontend/session instances (default) or a proven shared-session mode;
  enforce per-user/session/frontend limits, distinct flow namespaces, and
  no cross-frontend leakage. TUN is opt-in and must not change the default
  socket mode. If a frontend/transport dies, fail closed for that frontend;
  no automatic direct egress.

## 5. WSTP passive accept / bidirectional (U3 alignment)

- Current WSTP: active outbound (client→server new TCP/UDP). Passive
  (server→client new flow) and bidirectional TUN need a client-side accept
  bridge plus flow key/generation/ACL/cleanup. The public Client Core API
  lacks passive accept; U3 candidate 4 (netstack-smoltcp direct IP + TUN)
  is the leading research option, with candidates 3/2 as fallbacks.
- Mock/isolated evidence exists (passive accept mock 5/5, isolated TUN 3/3,
  lifecycle/reconnect tests), but real WSTP underlay/ABC 12-direction tests
  are NOT RUN/BLOCKED. The design must not claim real passive/bidirectional
  TUN until those run in an isolated, approved environment.
- No server-side TUN/TAP/raw/extra capability; no IP-packet transport
  protocol change without a separate approved revision. The existing L4
  relay/ACL/auth/Crypto Binding/SessionGate remain the base.

## 6. Windows TUN / Wintun investigation

- Windows TUN/Wintun, GUI, service installation, and native TUN integration
  are later candidates (spec §12.5), not part of the initial Linux target.
- Investigation items: Wintun driver/distribution/signing, admin/service
  vs standard-user requirements, WFP/firewall interaction, interface
  naming/routes/MTU, DNS, session/device cleanup, CI/build packaging, and
  whether an existing upstream TUN library can be used unmodified. No
  Windows TUN implementation or claim is made here; any spike must be
  isolated and separately approved.

## 7. Dependencies / OS separation / constraints

- Prefer unmodified upstream libraries (e.g., a TUN backend, netstack-smoltcp
  smoltcp, existing WSTP/SSTP primitives); verify license, musl static
  linkage for Linux, Windows native build, and no new unsafe/fork. Do not
  implement a custom TCP/IP stack or crypto.
- Common crate: no OS TUN/route/DNS APIs; platform modules isolated; root
  crate must not gain TUN dependencies for default builds; WSTP-only must
  remain buildable without the Linux TUN backend.
- Server: no TUN/TAP, raw/packet socket, extra capability, routing/firewall/
  sysctl changes; existing non-privileged OCI/scratch behavior preserved.
- Client TUN preparation may require root/CAP_NET_ADMIN (explicit
  opt-in/operator-managed); the data path should run unprivileged where
  possible, and the app must not elevate or change host settings itself.

## 8. Implementation phases / tests / approval gates

Phases (each with isolated tests and a rollback/default-off path):

1. Design/API spike and dependency/static/license review; no default change.
2. Linux TUN outbound TCP/UDP with WSTP core (and SSTP engine reuse where
   applicable), isolated network, ACL/limits/teardown; T57/T59.
3. UDP and explicitly scoped ICMP echo; MTU/MRU/fragment/DNS tests.
4. Simultaneous frontends, passive/bidirectional (only after U3 API/underlay
   proof), recovery/reuse; T57–T59 plus 100-cell/resilience/polling
   regressions.
5. Windows Wintun spike only if separately approved; otherwise document as
   not run/out of scope.

Test items: approved targets only; TCP/UDP integrity, denied/ACL targets,
resource/FD/queue limits, half-close, abort/cleanup, IP re-use/generation,
simultaneous fronts, proxy stop/no direct, abnormal exit/no direct,
DNS/route/MTU/Icmp behavior, TUN-off non-privileged regression, musl static
/scratch OCI, Windows native build/real comms if applicable. Mock results
must be labeled and never substituted for real underlay evidence.

Approval gates: product code change → rebuild affected binaries + R24+
manifest before measuring; master integration/tags/Release/production,
new 24 h soak, host route/DNS/FW changes, and formal TUN adoption/PoC
review remain separate approvals. No production deployment or real
customers/third-party devices in this design phase.