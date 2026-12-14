# Rootless OCI test rig (`tests/oci/`)

Reproducible regression基盤 for running sstp-usernet in a fully
unprivileged rootless Podman environment (the same `FROM scratch` image
shape as production: non-root `65532:65532`, `--cap-drop=ALL`,
`no-new-privileges`, read-only rootfs, musl static binary, no shell).

This rig adds **no product feature and no container-specific data path**.
The SSTP client side reuses the native suite's scripted harness
(`tests/common/mod.rs`, via `tests/oci_client.rs`) pointed at the
published container port.

## Quick start

```bash
# One-time: pull the two test-only base images (alpine, python:3-alpine).
# Digests used are recorded in docs/oci-test-results.md.
bash tests/oci/run-all.sh            # all phases, sequential (1 GiB host)
# or phase by phase:
bash tests/oci/preflight.sh          # Phase A: host + backend evidence
bash tests/oci/build-image.sh        # Phase B: static binary -> scratch image
bash tests/oci/smoke-test.sh         # Phase C: --version/init/check/hash/serve
bash tests/oci/network-test.sh       # Phase D: independent echo rig
bash tests/oci/integration-test.sh   # Phase E: SSTP through the container
bash tests/oci/icmp-test.sh          # Phase F: pasta/slirp x allow/deny x modes
bash tests/oci/tls-reload-test.sh    # Phase G: external PEM replace -> reload (T31 equiv.)
bash tests/oci/throughput-test.sh    # Phase H: release piggyback TCP throughput via container
bash tests/oci/pap-test.sh           # Phase I: PAP/Argon2id E2E in scratch container
bash tests/oci/sasl-test.sh          # Phase J: real saslauthd sidecar E2E (shared mux socket)
bash tests/oci/vxlan-test.sh         # Phase K: VXLAN to kernel VTEP peer container
```

Environment knobs: `SSTP_BIN` (binary path), `SSTP_BUILD=1` (rebuild the
release musl binary first; default reuses the existing artifact),
`OCI_PUBLISH_PORT` (default 18443), `OCI_ICMP_TARGET` (default `1.1.1.1`),
`OCI_RESULTS_DIR` (run-all logs), `PRODUCT_IMAGE`/`ALPINE_IMAGE`/
`PYTHON_IMAGE`.

Results are counted per check as `PASS` / `FAIL` / `BLOCKED` (could not
run in this environment — never a silent pass). Exit codes: `0` all pass,
`2` no failures but something BLOCKED, `1` a failure.

## Safety rules (enforced by construction)

- No `sudo`, `--privileged`, `--cap-add`, `--device`, `--network=host`,
  seccomp disabling, or host sysctl/routing/firewall changes — ever.
- The only sysctl set is the *per-container network-namespace*
  `net.ipv4.ping_group_range`, as AGENTS.md permits for ICMP tests.
- Test configs are generated with dummy credentials only
  (`alice`/`clientPass`, `bob`/`bobPass`, the public test values already
  used across the native suite). Secrets are never printed by the rig.
- Config trees stay `0700` with secrets at `0600`. Rootless readability
  for container uid 65532 is achieved with `podman unshare chown` to the
  mapped subuid — permissions are never widened (no `644` secrets).
- All containers/networks/dirs created by a run are uniquely named
  (`sstp-oci-…-$$`) and removed on exit, including abnormal exit.
  No `podman system prune`.
- Phases run sequentially: the reference host has ~1 GiB RAM.

## Topologies

| Rig | Product container network | Peer | Notes |
|---|---|---|---|
| smoke | pasta (default) | host TLS client | basic CLI/serve evidence |
| network (1) | — (no product) | echo + client containers on a *named* bridge | deterministic, no internet |
| network (2) | — | alpine via `--network pasta` / `slirp4netns` | external confirmation only |
| integration | named bridge | controlled echo/DNS container on same bridge | SSTP + external TCP/UDP/DNS via VPN |
| icmp | pasta / slirp4netns (explicit) | VPN client on host, target `1.1.1.1` | socket generation vs real reply distinguished |

`tests/oci/echo_server.py` (TCP/UDP echo, DNS responder, HTTP) and
`tests/oci/net_client.py` are test-only and never enter the product image.

## Files

| File | Role |
|---|---|
| `lib.sh` | shared helpers (counters, cleanup, config generation, TLS wait, client runner) |
| `preflight.sh` | Phase A evidence (podman, userns mapping, pasta/slirp probes) |
| `build-image.sh` | Phase B (static checks, image build, binary hash equality) |
| `smoke-test.sh` | Phase C |
| `network-test.sh` + `net_client.py` + `echo_server.py` | Phase D |
| `integration-test.sh` | Phase E (uses `tests/oci_client.rs`) |
| `icmp-test.sh` | Phase F matrix (OCI-ICMP-01..04 x auto/enabled/disabled) |
| `tls-reload-test.sh` | Phase G: T31 container-equivalent external PEM replacement + hot reload |
| `throughput-test.sh` | Phase H: TCP throughput via container (echo co-located in named network) |
| `pap-test.sh` | Phase I: PAP/Argon2id auth + IPCP + internal ping + external UDP in scratch container |
| `sasl-test.sh` | Phase J: real saslauthd sidecar E2E (local_allowlist fixed-IP + backend_authorized dynamic) |
| `vxlan-test.sh` | Phase K: VXLAN to kernel VTEP peer container (UDP/TCP/ICMP) |
| `run-all.sh` | sequential driver, per-phase logs + overall exit code |

See `docs/oci-test-environment.md` (environment/topology) and
`docs/oci-test-results.md` (recorded results, BLOCKED/NOT RUN items).
