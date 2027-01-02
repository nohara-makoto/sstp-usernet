# sstp-usernet

Minimal, unprivileged, fully userspace SSTP VPN server.

- Single static musl binary (Rust).
- Windows standard SSTP client support (MS-CHAPv2 + Crypto Binding).
- Virtual IPv4 L3 router between VPN clients.
- External TCP/UDP relay (userspace NAT), optional unprivileged ICMP Echo relay.
- No TUN/TAP, no kernel PPP, no raw sockets, no added capabilities.

See `AGENDA.md` and `AGENTS.md` for the design principles and v0.1 baseline. The v0.2.0 development requirements add an independent general-purpose L2 switch, VXLAN integration and local SOCKS5 (see [current design](docs/V0_2_0_USERNET_INTEGRATION.md), [L2 porting policy](docs/V0_2_0_L2SW_REDESIGN.md), and [roadmap](docs/V0_2_0_ROADMAP.md)). This is an in-development scope, not a claim of released or accepted functionality.

## Quick start

```bash
./sstp-usernet init
./sstp-usernet check-config --config ./config/config.toml
./sstp-usernet serve --config ./config/config.toml
```

`init` creates `config/`, `users.toml`, a test CA + server cert, and a private key.
Test certificates are NOT publicly trusted; register `test-ca.crt` on the test
Windows machine only. For production use a real trusted certificate
(`init --cert-mode existing` or replace the PEM files and let the hot-reload
pick them up).

Add users with `./sstp-usernet hash-password --user NAME` and merge the TOML
fragment into `users.toml`.

## Windows standard SSTP client

1. Settings → Network & Internet → VPN → Add VPN.
2. VPN provider: Windows (built-in); Connection name: any; Server name/address:
   the FQDN matching the certificate; VPN type: SSTP; Sign-in: user name/password.
3. Use the VPN username and the original password (the server stores only the NT hash).
4. Authentication: MS-CHAPv2 only. If MPPE is required by the profile, test
   `Set-VpnConnection -EncryptionLevel Optional` (the outer TLS is still enforced).

PowerShell example (initial profile):

```powershell
Add-VpnConnection -Name "My SSTP VPN" -ServerAddress "vpn.example.com" `
  -TunnelType Sstp -AuthenticationMethod MSChapv2 -EncryptionLevel Required -PassThru
```

Split tunnel (internal subnet only):

```powershell
Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $true
Add-VpnConnectionRoute -ConnectionName "My SSTP VPN" -DestinationPrefix "10.100.0.0/24"
```

### Full tunnel (IPv4 Internet egress)

Split tunneling sends only the VPN subnet's traffic through the tunnel;
everything else uses the normal connection. A full tunnel instead routes
the client's IPv4 Internet traffic through the VPN, so external IPv4
TCP/UDP egresses from the server host. To use it, disconnect the VPN
first, run the following in PowerShell, then reconnect:

```powershell
Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $false
```

Use your actual VPN profile name in `-Name`. Requirements and notes:

- Server side: `network.external_access = true`, `egress.allow_public = true`,
  and the destination must be permitted by the egress ACL
  (`egress.allow_cidrs` / `deny_cidrs`). Denied destinations are not relayed.
- Egress traffic is relayed by sstp-usernet's userspace NAT: the server
  process creates ordinary OS TCP/UDP sockets. You do **not** need host IP
  forwarding, iptables NAT rules, or additional Linux capabilities for
  sstp-usernet.
- Check the egress address while connected (it should be the server
  host's address, not your normal connection's):

  ```powershell
  curl.exe -4 https://api.ipify.org
  ```

- IPv6 is not carried by the tunnel; client IPv6 traffic may leave via
  the normal non-VPN path (direct connection).
- External ping (`ping` to non-VPN addresses) remains environment-dependent
  (unprivileged Ping Socket permission); see below. TCP/UDP egress does
  not depend on it.
- To return to split tunneling, disconnect, run
  `Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $true`
  (with your profile name), and reconnect.

## External ping (optional)

External ICMP Echo uses the Linux unprivileged Ping Socket
(`AF_INET / SOCK_DGRAM / IPPROTO_ICMP`). It is optional:

- `icmp_echo = "auto"` (default): probe at startup; if unavailable, only external ping is disabled.
- `enabled`: fail startup if the socket cannot be created.
- `disabled`: never create the socket.

Requirements: the runtime user's group must be within
`/proc/sys/net/ipv4/ping_group_range` and the container runtime must allow it.
The server never changes sysctl, never adds capabilities, never falls back to raw
sockets. If unavailable, TCP/UDP and internal ping keep working. Check with:

```bash
cat /proc/sys/net/ipv4/ping_group_range
```

## Certificates

The server loads the cert/key at startup and re-reads them periodically
(`tls.reload_interval_sec`, default 30s). A valid new pair is applied to new
connections only; existing connections and their Crypto Binding stay on the old
generation. Invalid updates keep the old generation. Mount the PEM directory
(not individual files via subPath) so updates are visible.

## Container (non-privileged)

```bash
docker run --rm --cap-drop=ALL \
  --security-opt=no-new-privileges --read-only \
  -p 127.0.0.1:8443:8443/tcp \
  -v "$PWD/config:/config:ro" \
  sstp-usernet
```

Set `listen = "0.0.0.0:8443"` in the container config. No TUN, no extra caps.

## CI

See `docs/CI.md`. Short regression (`ci.yml`), audit/SBOM (`audit.yml`),
independent-client integration (`phase5-probe.yml`), and long soak (`soak.yml`,
self-hosted `sstp-soak`). The soak splits 24h into 4×360-minute steps without
restarting the server.

## Known limitations (v0.1)

- IPv4 only; no IPv6, no multicast/broadcast relay. Client IPv6
  traffic is not carried by the tunnel and may leave via the client's
  normal non-VPN path (direct connection). The integration branch adds an
  explicit L2 VXLAN underlay for `[l2_lifecycle]` ports (see below), but
  still has no PPP/SOCKS5/WSTP-to-L2 adapter and no IPv6/multicast.
- External ICMP is Echo only; no traceroute, no general ICMP NAT. External
  ping depends on the environment (unprivileged Ping Socket permission);
  where it is unavailable, only external ping is disabled and TCP/UDP and
  internal ping keep working.
- OCI container execution is not yet verified (`docs/OCI_TEST_PROCEDURE.md`).
- Status details: `docs/PHASE6.md` and `docs/TEST_MATRIX.md`.

## L2 VXLAN underlay (integration branch, explicit opt-in)

An explicit `[l2_lifecycle]` (ports with roles `vxlans`/`ethernet`) plus
`[l2_vxlan]` connects real UDP underlay ports to the single L2 Core
(`l2_core`) and its port drivers. The single `bind/peer/vni/port` form is
still accepted; `[[l2_vxlan.ports]]` allows up to 16 ports, one UDP socket
and one connector task per port.

- One socket per port: multiple peers/VNIs sharing one local
  `IP:4789` (shared-socket demux) is **not** implemented and is rejected at
  config time. A future design item is a pre-registered, finite shared
  demultiplexer (fixed peer IP + 24-bit VNI, entropy source port, no
  ambiguity for one tuple); it is design-only here, not a runtime feature.
- Overlapping wildcard/specific binds, repeated `(vni, port)` entries and
  conflicts with `[network.vxlan]` are config errors before any socket is
  created. The older `[network.vxlan]` L3 uplink is a separate path
  (Router + `VxlanUplink`, no L2 Core/Ethernet) and does not share sockets
  with `[l2_vxlan]`.
- VPN sessions, the local SOCKS5 entry (LOC) and the optional WSTP sidecar
  are not attached to L2 ports yet; there is no PPP/SOCKS5/WSTP-to-L2
  adapter in this build. The Core carries Ethernet frames between L2 ports
  (static ethernet terminals and VXLAN connectors) only.
- Real VTEP/NIC/non-loopback, throughput/latency/RSS/FD/perf, fuzzing,
  Kubernetes/physical VTEP and Windows SSTP interop are not claimed by the
  unit fixtures; see `docs/results/R42/` and the release tracker.

## WSTP sidecar (integration branch, experimental)

An optional WSTP Maintenance Sidecar can run in the same binary
(`[wstp] enabled = true` in `config.toml`; disabled by default, and
old configs without the section behave exactly as before). It shares
`users.toml` (SSTP credentials and WSTP Ed25519 keys/grants coexist
per user) and provides SOCKS5/HTTP-CONNECT maintenance access over
inner TLS 1.3 RPK. A WSTP-only server is also possible
(`[server] enabled = false`; SSTP TLS/PPP sections may then be
omitted). See `docs/INTEGRATION_HANDOFF.md` and
`docs/maintenance-sidecar/README.md`. Client key tools:
`genkey`, `pubkey`, `admin-add-user`, `admin-revoke`, plus
`socks5`/`http-connect`/`connect` subcommands in this same binary.

### Super Crazy mode (manual PAP testing only)

`auth.mode = "pap_debug_plaintext"` stores *dummy* test passwords in
plaintext — debug builds only, loopback listener only — and
additionally requires the explicit startup flag
`--i-am-a-crazy-fool-holding-my-own-beer-without-security`, which
prints the project's traditional beer warning banner. It exists for
isolated manual PAP testing only (AGENDA §10.2.6); never use it
with real credentials or outside a throwaway test environment.
All other modes are unaffected.

## Security notes

- The server stores only NT Password Hashes (`MD4(UTF-16LE(password))`), never
  plaintext passwords (except the isolated Super Crazy test mode above).
  Treat the hash as password-equivalent: protect
  `users.toml` with `0600` and never commit it.
- MS-CHAPv2 has known weaknesses; correct TLS termination and Crypto Binding
  are mandatory and cannot be disabled. MPPE data encryption is not implemented
  in v0.1.
- Authentication (MS-CHAPv2 + Crypto Binding + IPCP) must complete before any
  IP data is forwarded. Fail-closed: invalid packets/users/MACs are rejected.
- Source IP spoofing is rejected; only the session's assigned IPv4 is accepted.
- The gateway relay (`[network.gateway]`) exposes only explicitly allowed local
  TCP/UDP ports via `127.0.0.1`; direct `127.0.0.0/8` relay is denied.
- Logs never contain passwords, hashes, keys, or packet payloads.
- Certificate/key hot-reload polls PEM files every `tls.reload_interval_sec`
  (default 30s). Mount the directory (not subPath files) so updates are
  visible.

## Real-machine verification status

- PASS (Windows built-in SSTP client, real machine): SSTP connection,
  MS-CHAPv2, Crypto Binding, IPCP, virtual-gateway ICMP Echo, SSH (22),
  XRDP/RDP (3389), IPv4 internet egress (external TCP/UDP through the
  userspace NAT), and a 1 GB bidirectional file transfer (round-trip
  `diff` empty; SHA-256 identical before/after; displayed download speed
  5.22 MB/s). Latest verified baseline: commit `4553ca4`, binary SHA-256
  `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`
  (musl static-pie). Server journal for that session: ~22 min, ~1.6M
  received frames, normal client-initiated disconnect (`reason=closed`);
  zero `writer queue full` / `nat fatal` endings. See `docs/PHASE6.md` §7
  and `docs/INVESTIGATION_BULK_TRANSFER_DISCONNECT.md`.
- NOT YET verified on a real machine: two-client inter-client traffic,
  pure long idle on Windows (local 30-minute idle test passed), reconnect,
  direct port-443 vs SNI passthrough comparison, Ping Socket real
  environment (permission-dependent), OCI container execution.
- Dependency audit: `cargo audit` via GitHub Actions passed with no
  advisories. See `docs/AUDIT_v0.1.0-alpha.1.md` for the full report
  (yanked-`serde` lockfile warning and known CI issues included).
- NOT YET optimized: performance tuning (smoltcp buffer sizes, CHUNK size,
  TCP_NODELAY, TLS batching) is planned for v0.2.0+;
  see docs/PERFORMANCE_CANDIDATES.md.

## Experimental release

This is an **experimental pre-release (v0.1.0-alpha.1)**. It implements the minimum SSTP VPN
functionality described in `AGENTS.md`. Do not use it in production without
independent security review. New features are frozen; only stability, security,
and portability improvements are accepted.