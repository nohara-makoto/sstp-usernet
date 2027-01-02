# UNIT48 — R5B classification/accounting and R5C real L2 VXLAN UDP connector (review 8284799896 / 8289251789)

## Scope

- B (`9e3852c`, `a4214d7`): classify `VniLinkBridge`/runtime outcomes by `dst_class`; keep runtime, bridge and Core drop counters distinct; remove the duplicated `IngressReport` type; correct the detach fixture (detach releases the FDB entry, so a detached-only destination is an unknown unicast flood, not a `DeliveredLearned` to the remaining port).
- C (`5aaf13c`): real UDP/VXLAN underlay connector (`src/l2_vxlan.rs`) with `[l2_vxlan]` config resolution, serve wiring, bounded queues/accounting, and fail-closed bind. No new dependencies, privileges, sockets types, ACLs or defaults; no kernel/TUN/raw/PPP/L3/NAT changes.

## Code

- `9e3852c` — `VniLinkBridge` outcome/drop accounting, `L2Runtime` counters, duplicate `IngressReport` removal, detach fixture expectations.
- `5aaf13c` — new `src/l2_vxlan.rs` connector (single local UDP socket, per-copy split/join, fixed peer/VNI, explicit bound/fail-closed errors), `src/l2_runtime.rs` connector wiring, `src/serve.rs` `[l2_vxlan]` startup/shutdown, `src/config.rs` resolution/validation, `src/lib.rs` export; new `tests/l2_vxlan_socket.rs` and `tests/l2_vxlan_serve.rs`.

## Tests / measurement

- `cargo test --locked --lib`: 441 passed / 0 failed / 2 ignored (21.40 s), including the `core_bridge` and `r5` boundary tests.
- `cargo test --locked --test l2_vxlan_socket`: 1/0 (real bidirectional UDP, three-port flood, stats, stop/join/release).
- `cargo test --locked --test l2_vxlan_serve`: 2/0 (real `serve::run_on_managed` + in-process UDP peer for Ethernet↔VXLAN and shutdown; explicit bind failure returns an error before the supervisor).
- `cargo test --locked --test l2_port_handle`: 1/0.
- `cargo clippy --locked --all-targets -- -D warnings`: exit 0.
- `cargo fmt --all -- --check`: clean.

## Not claimed / not measured

- Real VTEP, NIC, non-loopback network, OCI/musl release rebuild, production listener, OS UDP egress, throughput/latency/RSS/FD, abnormal/kill/fuzz. Loopback ephemeral fixtures only; the production connector binds the configured address/port.
- The fixed production underlay port is not exercised as a shared port in these tests (ephemeral loopback sockets).
- No merge/tag/release/publicization/PR #1; free model only.