# Linux client TUN PoC: musl static + UDP-over-TUN verification

Status: **PASS for the research PoC** (2026-12-16). This is not a product
feature in the integrated server binary; it is a client-side research
evaluation of the existing `tun2socks`/HevSocks5Tunnel -> WSTP SOCKS5
path. The server remains unprivileged and does not use TUN/TAP.

## Artifacts and environment

| Item | Value |
|---|---|
| Host | Linux x86_64 development host, Rust 1.100.1 (locked) |
| TUN PoC binary | `target/x86_64-unknown-linux-musl/release/examples/tun_poc` |
| TUN PoC SHA-256 | `0a8de67c797c3bcbd192cf686da2f2d33d74579169a82b61b79db924412c49c3` |
| WSTP standalone server/client | `sstp-integration/target/x86_64-unknown-linux-musl/release/wstp-e0` |
| WSTP standalone SHA-256 | `7616030d072fdb9550ba80c28c2366d22a0c4ad781267dd5b514de391f1837d9` |
| Test script | `tests/tun-udp-poc.sh` (this branch), TCP-only baseline `tests/tun-poc.sh` |
| Isolation | Podman private network; server/target scratch/python containers |
| Client capability | `--cap-add NET_ADMIN --device /dev/net/tun` (client-side only) |
| Server/target | `--cap-drop=ALL --security-opt=no-new-privileges --read-only` |

The integrated SSTP binary (`af7083ba…`) is not used by this PoC; the PoC
uses the standalone WSTP musl `wstp-e0` and the research TUN example. This
keeps the server-side unprivileged/no-TUN property intact.

## Build

```bash
cd research
cargo build --release --target x86_64-unknown-linux-musl --example tun_poc
```

The musl static build succeeds. The build emits a pre-existing deprecation
warning for `tun::Configuration::name` (research example only; not a product
warning). The resulting ELF is static-pie with no `PT_INTERP`/`DT_NEEDED`
(verified with `file`/`readelf` for the musl binaries used in the tests).

## Results

The script builds a client image (Debian + `tun_poc` + `wstp-e0` + keys),
a scratch WSTP server image, and a Python target container running an HTTP
server (18090) and a UDP echo server (18091). The client creates a TUN
device, routes `TARGET_IP/32` to it, and runs:

1. a TCP fetch of `http://TARGET_IP:18090/hello.txt` (expects `tun-poc-ok`);
2. a UDP datagram to `TARGET_IP:18091` and checks the exact echo
   (expects `UDP_REPLY tun-udp-ok`).

Observed final lines:

```
tun-poc-ok
UDP_REPLY tun-udp-ok
TUN_UDP_POC_OK
```

Both TCP and UDP content match. The UDP path uses tun2socks' UDP support
(`udp: 'udp'`) and the WSTP SOCKS5 UDP ASSOCIATE -> relay path. This is a
simple echo test, not a NAT/performance/concurrency benchmark.

Run:

```bash
cd research
TUN_POC_BIN="$PWD/target/x86_64-unknown-linux-musl/release/examples/tun_poc" \
WSTP_BIN=/path/to/integration/target/x86_64-unknown-linux-musl/release/wstp-e0 \
  bash tests/tun-udp-poc.sh
```

The script cleans up its containers/network/work directory via `trap`; after
the runs, `podman ps -a`/`podman network ls` showed no `tun-poc` leftovers.

## Permission separation and safety

- The WSTP server and target run with all capabilities dropped, no-new-
  privileges, and a read-only root filesystem. The server never opens TUN/
  TAP and does not change host routes/firewall/sysctl.
- Only the client container gets `NET_ADMIN` and `/dev/net/tun`, explicitly
  for the client-side TUN device. The PoC itself does not install routes;
  the entry script adds the test route `TARGET_IP/32` inside the isolated
  client container. The operator remains responsible for route setup in any
  real deployment.
- The test network is private and isolated; no production interface or
  existing service is touched.
- This is research/test tooling, not a product feature. Do not use it as a
  general-purpose VPN or for arbitrary IP protocols.

## Licenses

Direct TUN dependencies:

- `tun2socks` 0.1.12 — MIT (crate `License`; bundled `impl` also MIT).
- `tun` 0.8.17 — WTFPL.

Bundled components under `tun2socks/impl/third-part`: lwip (BSD-style,
Swedish ICT), hev-task-system (MIT), yaml, wintun (Windows-only, not used
on Linux). The full dependency tree and licenses are in `Cargo.lock`; the
research repo's `deny.toml`/SBOM workflow should cover any future build.
The PoC binary links the static tun2socks/tun code; if the PoC is
distributed, include the upstream license/NOTICE files.

## Client-only distribution consideration

- The PoC is inherently client-side and privileged for device creation
  (`CAP_NET_ADMIN`/`/dev/net/tun`). It must never be a server requirement.
- The integrated `sstp-usernet` binary does **not** include TUN and remains
  usable unprivileged on the server. The separate `wstp-client` client-only
  binary (SOCKS5/HTTP CONNECT/key management) is also TUN-free.
- If a client-only TUN artifact is distributed, ship it as a separate,
  explicitly labeled research/tooling binary with the license/NOTICE and
  the client-side privilege requirements; do not merge it into the server
  binary or imply server-side TUN support.
- This evaluation does not add TUN to the product, TAP/L2 bridging, IPv6,
  or generic IP protocol forwarding.

## Limitations

- IPv4 test scope in the PoC config; the underlying tun2socks crate advertises
  dual-stack, but this test does not assert IPv6.
- The binary does not change routes; the test harness adds an isolated
  `/32` route. Real deployment needs operator-managed routing.
- UDP is a simple echo/boundary test; throughput, NAT behavior, multipath,
  and long-lived flow/resource limits are not claimed.
- No TAP/Ethernet/L2 bridge, no generic IP protocol pass-through, no
  server-side TUN. These remain out of scope per AGENTS.md/AGENDA.md.