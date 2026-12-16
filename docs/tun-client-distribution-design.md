# Linux TUN client — formal distribution design (design-only branch)

Status: **design/planning only** on 2026-12-16. This branch does not add
TUN to the integrated server, does not change the 24 h soak target, and
is not merged to `integration/sstp-wstp` or master. The research PoC
(`research/tun-udp` a2d899b, musl static TCP/UDP PASS) is the baseline
evidence, not a formal distribution artifact.

## 1. Goal and non-goals

Goal: a separately distributed, client-only Linux TUN front-end that
converts approved IPv4 TCP/UDP flows to WSTP transport (SOCKS5 /
HTTP CONNECT) and is clearly separated from the unprivileged server.

Non-goals (stay out of scope): TAP/Ethernet/L2 bridging, server-side
TUN, generic IP protocol pass-through, IPv6/IPv6CP in v0.1, changing
routes/sysctl/firewall from the server, and any merge into the
integrated product without separate approval.

The client may use explicit client-side privileges for TUN device
creation. The server remains unprivileged and never uses TUN/TAP.

## 2. Architecture

```
app / operator
  |  IPv4 TCP/UDP (operator-managed routes)
  v
tun-client (client-only binary)
  |  TUN read/write (CAP_NET_ADMIN / /dev/net/tun, client-side only)
  v
tun2socks / HevSocks5Tunnel (upstream, optional dependency)
  |  SOCKS5 TCP / UDP ASSOCIATE (or HTTP CONNECT front)
  v
WSTP client core (existing wstp-experimental client: RPK, Engine.IO,
transport selection, outer TLS/CA)
  |  inner TLS 1.3
  v
wstp server (unprivileged, no TUN) -> relay -> target
```

The TUN front is a flow adapter, not a TCP/IP stack and not a generic
L2/L3 VPN. It should reuse the existing WSTP client core rather than
forking transport/auth code. The research PoC uses the `tun2socks`
crate (HevSocks5Tunnel) and a direct SOCKS5 front; the formal client
should make the transport front configurable/configurable to the same
WSTP client core used by `wstp-client`.

## 3. Dependency separation (proposed)

Recommended: a separate workspace member/crate `tun-client` (or a
separate repository if release engineering requires it) with **optional**
dependencies on `tun2socks` and `tun`. The server/integrated crate must
not depend on TUN crates.

Proposed layout:

```
sstp-usernet (server; no tun2socks/tun dependencies)
wstp-experimental (WSTP core; no TUN dependencies)
tun-client (client-only; optional deps tun2socks/tun; reuses WSTP client)
```

Rules/acceptance:

- `cargo tree -p sstp-usernet -i tun2socks` and `-i tun` are empty.
- The integrated `sstp-usernet` binary hash does not change when the
  `tun-client` crate/feature is added (separate target/package; verify
  with a clean rebuild).
- The client-only bin excludes server code (the existing `wstp-client`
  gating pattern can be reused).
- The client crate has a clear feature split (e.g., `tun-tun2socks`,
  `tun-tun-rs`) so the default client build does not pull TUN unless
  explicitly enabled; the formal artifact enables the chosen backend.
- CI builds both the server (no TUN deps) and the client (TUN deps)
  for musl static and verifies `PT_INTERP`/`DT_NEEDED`/symbols/strings
  for server-only markers.
- Optional TUN backend selection is explicit; no automatic raw-socket
  fallback and no server-side TUN.

The research PoC currently uses `tun2socks` 0.1.12 (MIT; bundled impl
MIT, lwip BSD, hev-task-system MIT, yaml/wintun licenses) and
`tun` 0.8.17 (WTFPL). The formal crate must pin/verify these and record
the full tree/license notices.

## 4. Permission separation / least privilege

- Client-side only: creating/using the TUN device requires the
  operator-approved explicit privilege (`CAP_NET_ADMIN` and
  `/dev/net/tun` access, or an equivalent least-privilege helper).
  The server never receives these.
- The TUN client binary must not change routes, sysctl, firewall, or
  host network configuration. Routing is operator-managed (the research
  PoC adds an isolated `/32` in the test container). If a route helper
  is provided, it must be a separate, clearly scoped component with its
  own privilege boundary and documentation.
- No `CAP_NET_RAW`/raw sockets, no kernel modules, no eBPF, no server
  privileges. Do not fall back to raw sockets when the ping/TUN
  privilege is unavailable; fail closed and document the requirement.
- Example systemd unit (illustrative, to be reviewed):
  `NoNewPrivileges=yes`, `ProtectSystem=strict`,
  `ProtectHome=read-only`, `CapabilityBoundingSet=CAP_NET_ADMIN`,
  `AmbientCapabilities=CAP_NET_ADMIN` only if required,
  `DeviceAllow=/dev/net/tun rw`, `DynamicUser`/dedicated user where
  compatible, and explicit logging without secrets. Container examples
  must state the required `--cap-add NET_ADMIN`/`--device /dev/net/tun`
  and must not be used for the server.
- Document the trade-off: `CAP_NET_ADMIN` is broad; prefer a dedicated
  user/namespace/helper and minimal device access. The formal security
  review must assess the client privilege scope.

## 5. License/NOTICE/SBOM

- Include upstream LICENSE/NOTICE files for `tun2socks` (MIT; bundled
  components: lwip BSD-style, hev-task-system MIT, yaml, wintun
  Windows-only), `tun` (WTFPL), and any other client-only deps.
- Produce a **separate client-only SBOM/license report**; the server
  SBOM must remain free of TUN dependencies. Check for GPL/AGPL and
  copyleft obligations; the current direct deps are MIT/WTFPL/BSD-style.
- The distribution artifact must include the third-party notices and a
  dependency inventory; do not strip licenses. The research PoC's
  license notes (`docs/tun-udp-verification.md`) are the baseline.
- If a bundled C++ component (HevSocks5Tunnel) is redistributed, verify
  its license/notice obligations and build provenance; document any
  static-link/source-available requirements.

## 6. Build/packaging/artifacts

- musl fully static client: `x86_64-unknown-linux-musl` (and aarch64
  later), `strip`, LTO per policy, `PT_INTERP`/`DT_NEEDED` absent,
  version/SHA-256 recorded. Verify the server/integrated binary is
  unaffected.
- Primary distribution: host binary (recommended) with explicit
  installation/permissions. Optional container image only with the
  documented client TUN privileges; the server image remains
  scratch/unprivileged. Do not conflate the two.
- Artifact contents: binary, LICENSE/NOTICE, SBOM, sample config,
  quickstart, systemd/container examples, limitations, and a manifest
  with SHA-256. Keep test/dummy credentials out of the artifact.
- Build/CI: clean musl build, static checks, dependency-tree check
  (server no TUN), client-only bin rejects server-only commands where
  applicable, and a reproducibility note (paths/toolchain/linker, per
  the existing artifact-identity rules). CI-generated vs local-soak
  binaries remain distinct evidence.

## 7. Deployment/quickstart (sketch)

1. Operator provisions/approves the client TUN privilege and routing
   scope; server remains unprivileged.
2. Generate WSTP client keys; register the public key/grant on the
   server (existing admin CLI); keep private keys local/0600.
3. Configure `tun-client`: TUN name/address/MTU, WSTP server URL,
   transport (ws/polling), inner key/peer SPKI or users file, outer CA
   if TLS, allowed CIDRs, flow/resource limits.
4. Operator adds the approved routes (e.g., a dedicated /30 or
   destination prefixes) via the agreed method; the client does not
   silently change them.
5. Start the client; verify TCP/UDP content match through the WSTP
   transport, cleanup on exit, and negative ACL/permission failures.
6. Stop/cleanup: TUN device, sockets, tasks, routes (operator-managed),
   logs no secrets.

Sample systemd/container notes are illustrative and require review.

## 8. Testing/acceptance (formal)

- musl static client; server/integrated binary unaffected (dependency
  tree/hash checks).
- TCP and UDP content match through TUN in an isolated environment
  (baseline: research/tun-udp a2d899b, `TUN_UDP_POC_OK`).
- Cleanup: TUN device/sockets/tasks/routes (operator) on exit/signals;
  no leaks.
- Negative: unauthorized destination/ACL, missing privilege/device,
  wrong TLS/inner credentials, resource limits; fail closed.
- Server remains unprivileged/no TUN; no host network changes by the
  client beyond the explicitly approved routing step.
- License/NOTICE/SBOM complete; no GPL/AGPL surprises.
- The 24 h integrated soak (PAP/WSTP) and its frozen worktree/binary/
  Cargo.lock are untouched by this branch.

## 9. Milestones / risks

1. Design review (this doc) and dependency/workspace decision.
2. `tun-client` crate/feature split + CI dependency/hash checks.
3. musl static build/artifact + license/SBOM/NOTICE.
4. Packaging/deployment docs (systemd/container/least privilege).
5. Integration tests (TCP/UDP, cleanup, negatives) and security review.
6. Separate approval/merge decision for any formal distribution; do
   not merge into the server/integration release by default.

Risks: CAP_NET_ADMIN breadth; upstream tun2socks/HevSocks5Tunnel
maintenance/licensing; TUN backend differences (tun2socks vs tun-rs);
routing/operator responsibilities; keeping the server unprivileged and
the soak target untouched.