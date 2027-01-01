# R4 core acceptance — review 8264061416

- Branch: `fix/r41-abnormal-close-reconnect`
- Base: `2dc10d0673bb0fdebfdf900e4929da6726424a60`
- Scope: `src/l2_core.rs`, `src/veb_policy.rs`, `tests/r4_core_ingress_regressions.rs`,
  `docs/V0_2_0_FDB_PORT.md`.
- Model: free only (upstage/solar-mini-4-5:free). No new dependency, socket, listener,
  authentication, ACL, default change, host setting, privilege, real NIC/VTEP/OCI, or load.

## Scope completed

- One Core delivery path: `Veb::ingress` -> per-port policy -> `Core::enqueue_to` ->
  `Core::forward_explicit` -> `Core::send_egress` (one shared `Arc<[u8]>`, per-copy
  queue admission/accounting). `Core::ingress_report` shares `ingress_ctx`,
  `learn_internal`, `forward`, and `send_egress`; `Core::forward` remains the
  segment-wide/legacy path and shares the same delivery implementation.
- Removed the dead `Core::enqueue_frames` (per-copy frame Vec, O(n^2) dedup,
  prebuilt Arcs); it had no production/test callers.
- `Core::ingress_report` no longer forwards on zero/group `NotLearned`; other
  capacity refusals still forward. `Veb::ingress` validates the port handle before
  policy/learning/egress, including with learning disabled. `Veb::remove_port`
  validates the current generation/Core entry before removing the port config.
- `is_8021_reserved` now accepts only `01:80:c2:00:00:00/0b/0c/0d/0f`; `0x10-0xff`
  are not reserved and flood/forward normally.
- `Core::send_egress` accounts invalid/no-egress and queue-full copies once and
  drains per copy, so one full queue does not block other destinations.
- Added `Veb::add_static/remove_static/remove_dynamic/flush_dynamic/expire`
  wrappers and fixtures; static plus multi-MAC dynamic port coexistence.
- VLAN/PVID tag conversion, VID-aware FDB keys, QINQ/802.1ad, 802.1p PCP mapping,
  and incomplete C `parse_veb_frame`/`with_vlan_tag` behavior are deferred, not
  counted as PASS. `veb_policy` is neutral Ethernet II only; tagged 802.1Q is
  refused fail-closed.

## Fixtures

- `r42_veb_static_plus_dynamic_multi_mac_port`
- `r42_veb_locked_prelearning_static_learning_off`
- `r42_veb_source_allow_vs_static_pin`
- `r42_veb_unknown_flood_flag_known_still_delivers`
- `r42_veb_queue_partial_other_port_delivers`
- `r42_veb_static_and_expire_through_veb`
- `r42_veb_reserved_last_octet_range`
- `r42_veb_tagged_frame_refused_fail_closed`
- `r42_veb_pvid_range_and_stale_handle`
- `tests/r4_core_ingress_regressions.rs` (3 tests: invalid source, stale handle,
  reserved last-octet range)

## RED/GREEN (separate CARGO_TARGET_DIRs)

Old blob `2dc10d0`, same regression test file:

- `core_invalid_source_does_not_forward`: FAIL (forwarded 1, expected 0)
- `veb_reserved_last_octet_range`: FAIL (accepted 0, expected 1)
- `veb_stale_handle_ingress_rejected`: PASS on old (Core enqueue generation already
  rejected the stale handle; the new Veb ingress check is explicit defense in depth)

Fixed tree: 3/3 PASS.

## Verification (target `builds/target-r4-new`)

```text
cargo test -p sstp-usernet --lib
  418 passed; 0 failed; 2 ignored
cargo test -p sstp-usernet --test r4_core_ingress_regressions
  3 passed; 0 failed
cargo test -p wstp-experimental --lib
  35 passed; 0 failed
cargo test -p wstp-experimental --test gateway_relay
  7 passed; 0 failed
cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings
  exit 0
cargo clippy --locked -p wstp-experimental --lib
  exit 0 (2 unrelated pre-existing warnings)
cargo check -p sstp-usernet --no-default-features --lib
  exit 0
rustfmt --edition 2021 --check \
  src/l2_core.rs src/veb_policy.rs tests/r4_core_ingress_regressions.rs
  exit 0
```

`cargo test -p sstp-usernet --lib --no-default-features` still hits the pre-existing
`tcp_bridge` feature-gated test helper compile error (E0405); this is unrelated to
the R4 change and was confirmed by `cargo check --lib` exit 0.

## NOT RUN / not claimed

- musl release rebuild, static-link inspection, fuzzing, OCI/rootless, real adapter
  or VXLAN/VNI connection, real NIC/VTEP, performance/soak.
- VLAN/PVID tag conversion and VID-aware FDB key (deferred).
- Any PASS for the incomplete VLAN code from the earlier unit.

## Commit

`b5bc0504386538220a24ccffb447b4650f860373` on `fix/r41-abnormal-close-reconnect`;
`git rev-parse HEAD` equals `origin/fix/r41-abnormal-close-reconnect` after push.