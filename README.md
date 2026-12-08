# sstp-usernet

Minimal, unprivileged, fully userspace SSTP VPN server.

- Single static musl binary (Rust).
- Windows standard SSTP client support (MS-CHAPv2 + Crypto Binding).
- Virtual IPv4 L3 router between VPN clients.
- External TCP/UDP relay (userspace NAT), optional unprivileged ICMP Echo relay.
- No TUN/TAP, no kernel PPP, no raw sockets, no added capabilities.

See `AGENDA.md` (principles) and `AGENTS.md` (v0.1 spec) for the full design.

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

- IPv4 only; no IPv6, no L2, no multicast/broadcast relay.
- External ICMP is Echo only; no traceroute, no general ICMP NAT.
- Windows real-machine and real Ping Socket tests are environment-blocked; see
  `docs/PHASE5.md` and `docs/TEST_MATRIX.md` for status.
- Full regression after the latest changes is NOT-RUN until CI resumes.

## Security notes

- The server stores only NT Password Hashes (`MD4(UTF-16LE(password))`), never
  plaintext passwords. Treat the hash as password-equivalent: protect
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

- PASS: Windows standard SSTP client, MS-CHAPv2, Crypto Binding, IPCP,
  virtual gateway 10.100.0.1, ICMP Echo, SSH (22), XRDP/RDP (3389) on the
  real test environment (baseline commit `e7824f1`, SHA-256
  `de2fadce2fb85aa2bbc6e28780cee9e01bf8dccacae91edf2426ec718ecb5d5c`).
- NOT YET verified: multi-client inter-client traffic, long-duration/idle
  keepalive (>10 min), reconnect, large TCP transfer, direct 443 vs SNI
  passthrough, Ping Socket real environment, OCI container, CI.
- NOT YET audited: dependency vulnerability scan (cargo-audit blocked in
  this environment; see docs/AUDIT_PROCEDURE.md).
- NOT YET optimized: performance tuning (smoltcp buffer sizes, CHUNK size,
  TCP_NODELAY, TLS batching) is planned for v0.2.0+;
  see docs/PERFORMANCE_CANDIDATES.md.

## Experimental release

This is an **experimental v0.1** release. It implements the minimum SSTP VPN
functionality described in `AGENTS.md`. Do not use it in production without
independent security review. New features are frozen; only stability, security,
and portability improvements are accepted.