# R42 R5 B/C evidence — review 8284799896

Date: 2027-01-02 (JST)
Base: `1b68015` (r5: single Core, shared clock, dynamic flood FDB)
Scope: review items B1–B4 and C (core/l2-runtime unit tests only; no sockets,
VTEP, external I/O, release build, or long suites).

## Changes

- **B1 single shared clock.** The lifecycle/bridge advances one virtual clock
  per tick and every VNI link shares it; expiry/stats are evaluated once per
  sweep instead of per-link doubled clocks. Injected-clock result: 59 s OK,
  61 s exactly 2 entries expired (before: entries expired at ~30 s under the
  old per-link 2x clock).
- **B2 finite global FDB.** `max_fdb = 8192` global bound; the core's optional
  per-port dynamic cap is not used. 512-MAC flood learns/forwards with no cap
  false positive; overflow drops are counted explicitly.
- **B3 transactional attach/register.** A failed static add/detach/register
  rolls back the new attach/terminal; a pre-existing attach survives a failed
  static add; the attach contract (attached ports forward/learn, unregistered
  ports reject) is covered by runtime tests.
- **B4 outcome enum + single encapsulation.** `PortForwardOutcome` classifies
  from accepted copies (not recomputed candidates):
  `DeliveredLearned` / `DeliveredFlooded` / `Broadcasted` /
  `DroppedInboxFull` / `DroppedUnknown` / `DroppedFoldback`. VXLAN
  encapsulation/de-encapsulation uses one implementation in `vxlan.rs`
  (header + verbatim inner copy); `vxlan_link` delegates instead of a local
  copy. Fixed a test-only helper that built the VXLAN header with the VNI in
  the wrong offset (now uses `vxlan::vxlan_header`).
- **C fixtures.**
  - `core_bridge_partial_queue_full_drops_one_port_only`: fills port 2's
    per-port queue (256) without draining; the next frame to port 2 yields
    `DroppedInboxFull` with no accepted copy, while a frame to port 1's
    static pin is delivered on the other port.
  - `l2_runtime_three_port_ether_vxlan_outer_bytes`: 3 ports (ETHER/VXLAN/
    ETHER) plus isolated VNI 200; learns C, known unicast A→C single egress
    with the VXLAN port idle, reverse C→A, VXLAN→ETHER inner byte-exact,
    ETHER→VXLAN broadcast outer+plain byte-exact, VNI isolation, close
    release (`links_removed=2`, `segments_remaining=0`).
  - `l2_runtime_fdb_expiry_relearn_with_injected_clock` (fixed): second
    window re-learns A/C and pumps with a static-D barrier; asserts both
    entries expire twice. Not weakened — the old setup could not observe a
    second expiry under the corrected 1x clock.
  - `l2_runtime_attach_static_pin_after_build` (fixed): attach/register
    rollback and the old-config-no-attach negative case.

## Measurements

- `cargo test --locked --lib`: **434 passed / 0 failed / 2 ignored** (was
  432; +2 new C tests; clock/attach tests fixed).
- `cargo test --locked --test gateway_relay`: **9 passed / 0 failed**.
- `cargo clippy --locked --lib --tests -- -D warnings`: exit 0, no new
  warnings.
- `rustfmt --edition 2021 --check` on the six touched files: clean.
- `git diff --check`: clean.
- RED before the fix: the clock test failed at 61 s (expired early) and the
  fdb-expiry second window did not increase the expiry count. After the
  single-clock fix both pass.
- New/changed test count: 2 new C tests, 2 existing tests corrected (clock,
  attach) without changing their acceptance intent.

## OpenBSD source mapping / ISC

The global finite FDB, per-port queue/backpressure, static-vs-dynamic
precedence, unknown-unicast flooding, and transactional attach/register
semantics follow OpenBSD `if_etherbridge.c` / `if_veb.c`; ISC copyright and
permission are retained. Upstream is unmodified. Differences are limited to
Rust ownership, 24-bit VNI/SegmentId, per-port frame bounds, and the absence
of kernel interfaces (per §0.2). No new dependencies, no new `unsafe`, and
no TUN/socket/VTEP/external I/O in these tests.

## NOT RUN / limits

- Real runtime integration with sockets/VTEP/external peer; long suites;
  musl release/static-link re-check; fuzz of the new paths; 512-MAC and
  partial-queue at production scale (unit only); production-rate clock
  (injected clock only); Kubernetes/OCI.
- The runtime helper does not auto-register config MACs (documented in code);
  the C fixture attaches/registers explicitly. This is a harness contract,
  not a product behavior change.
- The partial-queue test is bridge-level; the runtime 3-port fixture covers
  encapsulation/isolation but not per-port queue fullness at runtime.

## Tracker

- Commit: `2ea4d4f` (review 8284799896)