# UNIT49 — R42 L2 VXLAN immediate-stop/accounting and rootless OCI evidence (review 8289251789)

## Scope

- Follow-up to the review 8289251789 B/C work: final verification of the L2 VXLAN bind-overlap/accounting changes, the immediate-stop lifecycle fixture, and rootless OCI verification (test fixtures and the release CLI). Commit `14f0faf` on `fix/r41-abnormal-close-reconnect`.
- The review C fixture is the immediate-stop/runtime-close/re-bind test; the review D evidence is split explicitly between test binaries and the release binary. The two are not used as evidence for each other.
- No new dependencies, privileges, sockets, ACLs, defaults, kernel/host settings, TUN/TAP/raw/PPP/L3/NAT changes, or production behavior changes beyond the review's validation/accounting fixes.

## Artifacts / commit

- Commit: `14f0faf51bbdfa72d78d8808fea52d26f12c7509` (`R42: fix L2 VXLAN bind overlap/accounting and immediate-stop lifecycle (review 8289251789)`), pushed to `origin/fix/r41-abnormal-close-reconnect`; HEAD == origin after push, worktree clean at commit time.
- Release musl binary: `target/x86_64-unknown-linux-musl/release/sstp-usernet`, sha256 `d54236f2f16ebff7af5e63b31774548b3a184cfd85b30d4921a5a72e6e6c58b0`, size 13,536,880, `ELF 64-bit LSB pie executable ... static-pie linked, stripped`; `readelf -lW` has no `PT_INTERP`, `readelf -dW` has no `DT_NEEDED`, `ldd` reports statically linked.
- Product OCI image `localhost/sstp-usernet:test`: id `0144b88d6ab3bd1a8f7a032dc5af2bacab428c77afbc8fcf0557c9b102becb97`, digest `sha256:fb3e6fdd1e47ec572a23444b0e0b14ea8ba7826edc9c04e6e159c39e3eaa58ed`, built by `tests/oci/build-image.sh` from commit `14f0faf`/binary `d54236...`; build-image summary 7/7, image binary sha equals host binary sha, user `65532:65532`, no `PT_INTERP`.
- Test OCI images (test harnesses, not the release binary):
  - `localhost/sstp-l2vx-socket:test` id `989d1197dcad46dab90a071e98aa80557efccd0f547142901d08d9bf63008d75`, digest `sha256:b3d528394df3722f802c6c7ad694980fcad6e7c1ec74039e0157893b0e54ddbe`.
  - `localhost/sstp-l2vx-serve:test` id `d40ac6b9b0d7ed49a547eacfb9ab9a7b68fbfb934ea68c31920daff383696026`, digest `sha256:d2e66f3585f10d77cd079bc6e2a46a4612c45c782d79f05aa1d2bb80b88070bb`.
  - `localhost/sstp-l2vx-lib:test` id `fb05cbf6733738a864d546fe9382e5435945df8b6edf3555d53742f447a4353e`, digest `sha256:9445946a67cfc21826701e4b9962e3b96f4c8379ff11e494b347b5997315bb1d`.

## What changed

- `src/config.rs`: added `udp_bind_overlaps` and validation that rejects an L2 wildcard/specific bind overlapping the `[network.vxlan]` UDP bind when the port and addresses overlap, even if the VNI differs; added bind IPv4/multicast/broadcast/port-zero, peer port zero, MTU `576..=16420`, IPv6 peer, and wildcard-overlap rejection tests; fixed the stale `127.0.0.1:0` fixture replacement to `127.0.0.1:4789`; added a specific non-overlapping L3 bind test. The L2 connector still uses a single local UDP socket and the explicit peer/VNI/port.
- `src/l2_vxlan.rs`: added `rx_received`, `core_enqueued`, `core_full`, and `core_dropped` counters and removed the stale `ingress_closed` counter; Core `Full`/`Closed`/`Oversized` now increment `core_full`/`core_dropped` distinctly while UDP ingress `Full` is `ingress_full`; VNI mismatch is counted separately from malformed; the pending UDP send is canceled on stop and the reader is aborted if the connector future is dropped (`RxGuard`); a stop already set before the reader is spawned drains egress and releases the port immediately. The module docs record the shared `vxlan::encapsulate_eth_vxlan`/`parse_eth_vxlan` correspondence and the OpenBSD `if_vxlan.c` fixed-peer/source-port semantics, without relaxing the reserved-bit check (this receiver remains stricter than RFC 7348 receive-ignore; the sender codec writes zero).
- `tests/l2_vxlan_socket.rs`: added `l2_vxlan_immediate_stop_releases_runtime_and_rebinds` (stop set before spawn, assert zero rx/tx, normal release, runtime close, re-bind the same UDP address) and the `tokio::net::UdpSocket` import; the existing real bidirectional three-port test remains.

## Native verification (real runs)

- `cargo test --locked --lib`: 445 passed / 0 failed / 2 ignored (21.55 s), including the 15 L2 VXLAN/config tests and the new shared-codec roundtrip.
- `cargo test --locked --test l2_vxlan_socket`: 2 passed / 0 failed — immediate stop/runtime close/re-bind, and real bidirectional three-port UDP with stats/stop/join/release.
- `cargo test --locked --test l2_vxlan_serve`: 2 passed / 0 failed — explicit bind failure fails closed, and real `serve::run_on_managed` + in-process UDP peer for Ethernet↔VXLAN and shutdown.
- `cargo test --locked --test r4_core_ingress_regressions`: 9 passed / 0 failed (the review B core_bridge/accounting fixtures).
- `cargo fmt --all -- --check`: clean. `cargo clippy --locked --all-targets -- -D warnings`: exit 0.
- Full `cargo test --locked`: all completed suites pass; the 550 s cron window ended during the long-running `stability` (404.44 s), `idle_long` (30 min), and/or `vxlan_integration` targets. No failures were observed in the completed suites; the long full-suite targets were not completed in this cron window. This is a duration/skip limitation, not a regression; the review C target suites and all non-long completed suites pass.

## OCI evidence (rootless Podman 5.4.2, rootless)

Common hardening for the test runs: `--user 65532:65532 --cap-drop=ALL --security-opt=no-new-privileges --read-only --tmpfs /tmp:mode=1777,... --network none` (loopback only; no host network, devices, TUN, caps, or external network). The product image is scratch/65532/read-only; the test images are scratch/65532 with only the test binary. A tmpfs `/tmp` is used by the test fixture because the tests create temporary directories; this is a test-fixture requirement, not product behavior.

- Test-binary OCI, `l2_vxlan_socket` (2/2): `l2_vxlan_immediate_stop_releases_runtime_and_rebinds` and `l2_vxlan_udp_real_bidirectional_three_port` — both pass (`test result: ok. 2 passed; 0 failed`), exit 0.
- Test-binary OCI, `l2_vxlan_serve` (2/2): `serve_l2_vxlan_bind_failure_fails_closed` and `serve_l2_vxlan_real_peer_and_shutdown` — both pass (`2 passed; 0 failed`), exit 0.
- Lib-test OCI, filter `l2_vxlan` (15/15): config enabled/conflicts/wildcard-overlap/specific-no-overlap/requires lifecycle/disabled/invalid+MTU, `l2::` adapter roundtrip/VNI isolation, codec roundtrip, mixed-port boundary, multi-port continuous FIFO/detach, product boundary/disconnect, shared-codec roundtrip, and `valid_outer` acceptance/rejection — all pass (`15 passed; 0 failed`), exit 0.
- Lib-test OCI, filter `l2::` (38/38): queue counts/sums, two explicit BC segments/ARP/isolation, port delivery/ARP/expiry, broadcast/learning, FIFO/accounting, live FDB/expiry/unlearn, one-frame-per-port, release/default contract, drop policies, three-port only-to-destination, queued resource counts, pending-frame release, register/leave, resource snapshot, segment isolation, two-port byte-exact, and the six `l2_vxlan` tests — all pass (`38 passed; 0 failed`), exit 0.
- These lib/test OCI runs cover the review D frame/accounting scope at the harness level: frame bytes, known unicast, flood/multi-MAC, VNI isolation, queue/full/drop accounting, detach/release, and normal stop/join/release. They are test binaries, not the release binary.

## Release CLI OCI smoke (separate stream)

- Config: generated with the release binary (`init`, test CA, alice/clientPass), then `[l2_lifecycle]` (VNI 100, port 1 VXLAN/port 2 Ethernet) and `[l2_vxlan]` (`bind 0.0.0.0:4789`, peer `10.255.255.1:4789`, VNI 100, port 1, MTU 1500) appended; `check-config` exit 0.
- Run: product image, `--network none`, `--user 65532:65532`, `--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--read-only`, config mounted read-only; no `--device`, no `--cap-add`, no host network, no external network. `RUST_LOG=info`.
- Pre-stop: `check_rc=0`; logs show TLS generation 0, the expected ICMP Ping-Socket-unavailable warning (permission denied in `--network none`; external ping only), and `sstp-usernet listening listen=127.0.0.1:8443 max_clients=16`.
- Inspect: running true before stop; after stop exit 0, OOM false; user 65532:65532, network `none`, `capadd=[]`, `capdrop` contains the 11 default caps (no added caps), `devices=[]`, `readonly=true`.
- Stop: `podman stop -t 10` exit 0. Post-stop logs: `shutdown signal received`, then `L2 VXLAN underlay stopped rx_frames=0 tx_frames=0 source_mismatch=0 malformed=0 ingress_full=0`, then `L2 VXLAN underlay released on shutdown ... drained_egress=0`. This proves the release CLI starts with the L2 VXLAN lifecycle/underlay config, runs it, and gracefully stops/releases it.
- The release smoke intentionally used an unreachable peer (`10.255.255.1`) and no peer harness, so the release CLI frame exchange (known unicast/flood/etc.) is not claimed from this stream; the test-binary OCI `l2_vxlan_serve` real-peer test and the lib OCI tests cover the frame/accounting fixtures. The two streams are reported separately and not conflated.

## Review C coverage

- Immediate stop before spawn: passes native and OCI; `rx_frames=0`, `tx_frames=0`, normal release (`release_closed=false`), runtime close joined/released, and the same UDP address re-binds.
- Normal stop/join/release: the existing `l2_vxlan_udp_real_bidirectional_three_port` passes native/OCI; the serve test passes with a real in-process peer and shutdown.
- The immediate-stop path drains egress and releases the port; the `RxGuard` prevents a dropped/timed-out connector future from leaking the reader; the pending send is canceled on stop. No hang/panic in the target tests.

## Review B coverage

- Accounting/classification: the 15 L2 VXLAN/config lib tests and 38 `l2::` lib tests pass in OCI; the 9 `r4_core_ingress_regressions` pass natively. Counters are distinct (`core_full`/`core_dropped` vs `ingress_full`; `rx_received`/`core_enqueued` vs `rx_frames`), the stale `ingress_closed` is removed, and clippy reports no unused counters.
- Bind overlap: wildcard/specific same-port overlap with a different VNI is rejected; a specific non-overlapping bind resolves; bind IPv4/multicast/broadcast/port-zero/peer-port-zero/IPv6/MTU boundaries reject. The `l2_vxlan_l3_wildcard_overlap_rejects_even_with_different_vni` and `l2_vxlan_specific_l3_bind_no_overlap_is_ok` tests pass natively and in the OCI lib filter.
- Shared codec/OpenBSD: the module docs record the correspondence; the new `shared_vxlan_codec_output_is_valid_outer` test passes (native and OCI lib filter). The reserved-bit strictness is documented as deliberate and not relaxed.

## Not claimed / not measured

- Release CLI peer frame exchange in OCI: not run (no peer harness in the release stream); the test-binary OCI `l2_vxlan_serve` real-peer test and the lib OCI tests cover the frame/accounting fixtures. The release smoke's L2 underlay ran with an unreachable peer (rx/tx 0) and gracefully stopped/released.
- Full suite long-running targets (`stability`, `idle_long` 30 min, `vxlan_integration`) were not completed within the 550 s cron window; the completed suites and the review C target suites pass. No failures were observed in completed tests.
- Real VTEP/NIC/non-loopback network, throughput/latency/RSS/FD, abnormal kill/fuzz, Kubernetes/physical VTEP, and Windows SSTP interop were not measured here. Loopback/ephemeral fixtures and the production fixed port are used as configured; the production listener is exercised by the release CLI smoke on 127.0.0.1:8443 inside the isolated netns.
- No merge/tag/formal release/publicization/PR #1; no permission changes; no custom pre-check script. Free model only.

## Evidence files

- This document; prior `docs/results/R42/UNIT48_L2_VXLAN_CONNECTOR_EVIDENCE.md`.
- Raw command outputs: `/tmp/fulltest3.log` (completed suites before the long-target timeout), `/tmp/fulltest2.log`, `/tmp/fulltest.log`; the OCI/test outputs were captured in this run's tool results. The release container `l2vx-release-1138739` remains stopped (exit 0) with its logs for inspection; the test OCI containers remain exited for the same reason (container removal was not needed for the results).
- Tracker section added in `docs/V0_2_0_RELEASE_TRACKER.md` for review 8289251789 / UNIT49.