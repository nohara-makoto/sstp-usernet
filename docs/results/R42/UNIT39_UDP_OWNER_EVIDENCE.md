# R42 unit39: multi-association internal UDP owner (review 8200729260)

- Review: dot-review:v1 `8200729260` (report `8200705320`, unit38 partial acceptance)
- Scope: unit39 only. One owner / one reservation / one registration, multiple fixed-destination associations demuxed by client-local UDP port, memory-only normal communication. No listener, SOCKS5 UDP relay socket, OS UDP socket, real endpoint, TUN/VXLAN, real auth, external NAT/GW/DNS target.
- Start: worktree `/home/makoto/wstp-work/repo-r41`, branch `fix/r41-abnormal-close-reconnect`, parent HEAD `fb39fedc6b2ca58e1ae661808dba34086b7a0057` (clean, origin equal). This unit's commit hash is in the report/commit; after commit, `HEAD == origin/...` and worktree clean are re-verified.
- Model: upstage/solar-mini-4-5:free (free model only).

## 1. Implementation

- New `src/udp_owner.rs` (`#[cfg(feature = "wstp")]`, exported from `src/lib.rs`):
  - `InternalUdpOwner::new(router, reservation, gate, binding, policy, allowed, max_associations)` validates gate/binding/policy and the fixed duplicate-free IPv4 allowed list (inside the VPN subnet, not client/server, non-zero ports, policy-allowed), with `max_associations` in 1..=64. It registers one client endpoint with a 64-frame inbound queue and spawns one inbound dispatcher.
  - `attach(destination, local_port)` adds one association: destination must be in the fixed allowed list, local port non-zero/unique, and count < max. Each association gets a 64-slot reply queue. The inbox dispatcher demultiplexes by `dst_port` and delivers only replies whose source is that association's authorized `SocketAddr` and whose UDP checksum is valid; anything else is dropped/counted.
  - `send` enforces `MAX_UDP_PAYLOAD = 1400 - 28 = 1372` before queueing/builder. It builds IPv4/UDP with the existing `build_udp_packet` and routes with the existing `Router::route_ipv4` using the client sid. `Internal` increments sent; `Dropped`/`GatewayLocal`/`Vxlan`/`External` count dropped with no NAT/GW/VXLAN/external fallback.
  - Individual `handle::shutdown` removes only that association (sets inactive, removes the map entry, returns `removed`/`owner_closed`/counters). The shared reservation/registration/IPAM and other associations remain. Handle `Drop` also removes it best-effort.
  - `owner::shutdown` closes new associations, clears association state, drops the registration (unregisters/closes inbound), drops the reservation (IPAM release), then joins/aborts the dispatcher within 2 s. It reports `associations_before/removed`, dispatcher normal/abort, endpoint/reservation released, and owner totals. Resource lifecycle is reported separately from sent/replied/dropped communication counters.
  - `UdpOwnerStats`/`UdpAssocStats` expose sent/replied/dropped; `handle::stats()` returns per-association counters (zeros after removal).
- `src/udp_internal.rs`: made `ENDPOINT_MRU` and added `MAX_UDP_PAYLOAD` `pub(crate)`; `InternalUdpAssociation::send` now rejects oversized payloads before queueing with the same 1372 budget. The one-association component/API remains; its fixtures pass.
- `src/tcp_bridge.rs`: added `unit39_udp_owner_multi_association_release_and_owner_shutdown`; no TCP owner changes.
- `src/lib.rs`: exported `udp_owner` under the `wstp` feature.

## 2. Target test (actual commands, env.sh, toolchain 1.100.1, host debug)

| Test | Measured |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib unit39` ×3 | 1/1 PASS each (0.00s; in-memory echo) |
| `cargo test --locked -p sstp-usernet --lib unit3` | 17/17 PASS (unit35-39, 293 filtered, 8.62s) |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/udp_owner.rs src/udp_internal.rs src/tcp_bridge.rs src/lib.rs` | exit 0 |
| `cargo check --locked -p sstp-usernet --lib --no-default-features` | exit 0 |
| `cargo check --locked --workspace --all-targets` | exit 0 (pre-existing `unused_mut` warning in wstp-experimental lib test, outside this change) |

Fixture: A = owner client, B = echo peer on UDP 12345/12346, memory-only, no external I/O. The test:

1. Creates the owner with allowed `[B:12345, B:12346]`, max 2.
2. Attaches associations on local ports 40000/40001; sends distinct payloads, receives echoes, and verifies the peer observed the exact A IP/source port/destination/payload for both.
3. Rejects duplicate local port (40000), unauthorized destination (8.8.8.8:53), and a third association (limit 2/2) without partial state; active stays 2.
4. Shuts down assoc1: report `removed`, `owner_closed=false`, 1 sent/1 replied/0 dropped; assoc2 still echoes `u9-two-after`; A registration/IPAM still alive.
5. Rejects a 1373-byte payload before counting a send.
6. Owner shutdown with assoc2 active: `associations_before/removed=1`, dispatcher normal (no abort), endpoint/reservation released, owner totals 3 sent/3 replied/0 dropped; A endpoint/IPAM released; B still registered/IPAM alive; after peer shutdown, B released.

## 3. Not achieved / not measured (not PASS)

- No real UDP listener, SOCKS5 UDP ASSOCIATE relay socket, OS UDP socket, real endpoint/VXLAN/TUN, external NAT/GW/DNS/Internet, load, abnormal/abort/panic reproduction, fuzz, musl rebuild, real OCI/SSTP/PPP, real cluster/physical/independent performance.
- No full-suite repetition/fuzz_smoke/abnormal/load per the review; unit35-39 targeted suite only. The old 8088238748 investigations are preserved, not re-run.
- No TCP stack transplant; a common TCP/UDP owner boundary is documented but not implemented. No new auth/ACL/encryption/default/dependency/socket/permission/host-setting changes. PR #1/merge/tag/release/publicization untouched.

## 4. U36 report typo correction

The U36 report (`8200705320`) said an I/O error "does not make `all_ok` false" — that is wrong. `all_ok` requires `io_errors == 0`, so an I/O-error task makes `all_ok` false (while it may still be `all_clean` for resource reclamation). The U36 doc already states this; no code/doc change was needed for the typo, and no re-commit/re-test was done for it. Recorded here per review 8200729260.

## 5. Posting

- Local report: `/home/makoto/.hermes/cache/scratch/hermes-report-r42-8200729260.md`
- `review=8200729260` in the first two lines; commit/push after this evidence; posted once with `gh pr comment 2 --repo nohara-makoto/nohara-notebook --body-file <file>` and verified (first two lines, real ID, body equality, new comment ID).
