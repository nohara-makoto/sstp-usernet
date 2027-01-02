# R42 UNIT50 — multi-port L2 VXLAN underlay and fixed-peer validation (review 8298218292)

Review: `dot-review:v1` comment **8298218292** (report 8298198879), STATUS: CONTINUE.
Base: `6f6a969a292bc8f33d4fb4d25d3a5946904aaabe` (UNIT49). Work branch:
`fix/r41-abnormal-close-reconnect`.

## B — fixed-peer regression restored

`src/config.rs` `resolve_l2_vxlan` again requires every `[l2_vxlan]` peer to be a
**unicast IPv4 address**. The old `peer.ip()` match (rejecting unspecified,
multicast, broadcast and IPv6) was replaced in 14f0faf by a port-only check;
it is restored while the new bind/MTU/port/overlap validation is kept.

Fixtures (all config-level, no sockets):

- valid bracketed IPv6 peer `[::1]:4789` → rejected (proves IPv6 rejection,
  not a `SocketAddr` parse accident; the old `fe80::1:4789` fixture was invalid
  syntax and has been replaced);
- IPv4 unspecified `0.0.0.0:4789`, multicast `224.0.0.1:4789`, broadcast
  `255.255.255.255:4789` peers → rejected;
- valid fixed IPv4 peer (`127.0.0.1:4789`) → accepted (legacy single form);
- multi-port list with an IPv6 peer → rejected.

The explicit fixed-peer/non-privileged/access-boundary behavior is unchanged.

## C — bounded multi-port underlay and serve wiring

`src/config.rs`:

- new `[l2_vxlan.ports]` array-of-tables form (`L2VxlanPortCfg`), bounded to
  `L2_VXLAN_MAX_PORTS = 16`; optional per-entry `underlay_mtu` overrides the
  table default;
- the legacy single `bind/peer/vni/port` form remains as a one-entry list and
  is mutually exclusive with the list (mixing is a config error);
- every entry must name an existing `[l2_lifecycle]` VNI/port with role
  `vxlans`; duplicate bind addresses, wildcard/specific overlap on one UDP port
  (including against `[network.vxlan]`), zero ports, out-of-range MTU and the
  17-port bound are rejected before any socket is created;
- one resolved entry = one UDP socket/task/lease. Shared-socket multi-peer/VNI
  demux is explicitly not implemented and rejected as a duplicate bind.

`src/serve.rs`:

- all port leases/UDS sockets are prepared before any connector task starts; a
  missing lease/bind failure shuts the store down and returns Err (fail closed,
  no partially connected supervisor);
- shutdown stops and joins every connector (bounded, abort-on-timeout with
  reported reaping) before the L2 runtime close, so all port leases/sockets
  are released before the owner close;
- `ServerHandle` holds per-port tasks/stops; Drop stops/aborts all of them.

`tests/l2_vxlan_multi_port.rs` (new): one lifecycle with two VXLAN-role ports,
two real UDP peers on loopback, `serve::run_on_managed` (product wiring), byte
exact learned unicast A→B and B→A (MAC learned from the prior direction), a
broadcast flood to B, and shutdown rebind of both underlay ports.

## Measured results (this run)

- `cargo test --locked --lib`: **447 passed / 0 failed / 2 ignored** (21.22 s;
  includes the two new multi-port config tests and the corrected IPv6 fixture).
- `cargo test --locked --test l2_vxlan_socket`: 2/0; `--test l2_vxlan_serve`:
  2/0; `--test l2_vxlan_multi_port`: 1/0.
- `cargo clippy --locked -p sstp-usernet --lib --tests --no-deps -- -D warnings`:
  exit 0. (`--all-targets` is not used because the pre-existing `fuzz_smoke`
  target is broken; baseline behavior unchanged.)
- `rustfmt --edition 2021 --check` on `src/config.rs src/serve.rs
  tests/l2_vxlan_multi_port.rs tools/l2vxlan_harness.rs`: clean.
- `cargo check --locked --no-default-features --lib`: exit 0.
- Full long targets (`stability`, `idle_long`, `vxlan_integration`) not re-run
  (550 s cron window); completed suites pass, no failures.

### Real release CLI, host loopback harness

`tools/l2vxlan_harness.rs` (static musl test tool, not a product binary) starts
the release binary built from `e5166b8`
(sha256 `bda7502f7c69e088554f71f15ecb0f213c747fe0ac70a9831fbd8cb9105e092a`),
derives a temp config with the harness peers and absolute cert paths, runs two
UDP peers, and terminates the server before checking rebind.

Host loopback result (exit 0):

```text
RESULT ready=ok
RESULT a2b_unicast=byte_exact
RESULT b2a_unicast=byte_exact
RESULT a_flood=byte_exact
RESULT rebind_port1=ok
RESULT rebind_port2=ok
RESULT overall=PASS
```

### Isolated rootless OCI run (real release CLI)

Rootless Podman 5.4.2, `--user 65532:65532`, `--cap-drop=ALL`,
`--security-opt=no-new-privileges`, `--read-only`, `--network none`,
`--tmpfs /tmp` (harness writes its derived config there), scratch image
`localhost/sstp-l2vxlan-harness:test` (digest
`sha256:c738985179f6ab4964f3522cda2badae260ef7e89cd45b0ba1ab491dfd52dd52`)
containing the release binary, the harness, and a test config (secrets 0600,
public certs 0644). The server log shows only the expected
`external ICMP Echo disabled (Ping Socket unavailable)` warning; external ping
is not part of this fixture.

```text
RESULT ready=ok
RESULT a2b_unicast=byte_exact
RESULT b2a_unicast=byte_exact
RESULT a_flood=byte_exact
RESULT rebind_port1=ok
RESULT rebind_port2=ok
RESULT overall=PASS
```

The harness terminates the server with SIGKILL for the rebind check (OS socket
closure); graceful stop/join/release is covered by the `l2_vxlan_serve`
integration and the unit49 immediate-stop/re-bind fixtures. The OCI image is a
test fixture, not the product image; its ENTRYPOINT is the harness, not the
product `serve` CMD.

## Not claimed / limits

- Real VTEP/NIC/non-loopback, throughput/latency/RSS/FD/perf, abnormal kill
  beyond harness termination, fuzz, Kubernetes/physical VTEP, Windows SSTP
  interop: NOT RUN.
- The OCI/host harness uses loopback peers and a derived config; it is not a
  production deployment and does not exercise the standard release image CMD.
- Long full-suite targets not re-run; completed suites pass. No PASS is claimed
  for them.
- No new dependencies, privileges, sockets beyond the explicit L2 underlay,
  ACL/default/L3/NAT/TUN/TAP/raw changes, kernel/host settings, merge/tag/
  release/publicization/PR #1. Free model only.