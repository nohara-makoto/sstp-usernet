# Usernet Performance Review — research/usnet-perf (2026-12-15)

Status: **research only**. No product code changes are proposed for
merge by this branch. Base: feature `ace9889` (product code frozen at
`8595eb1`, musl SHA-256 `1f5c93e5…abf`); master `5790d3f` documents
(`docs/USERNET_L2_REFERENCE.md`, `docs/REVIEW_USERNET_L2_VXLAN.md`,
AGENDA §10.1) were read in full.

Document discrepancy (recorded): master AGENDA §10.1 describes
userspace VXLAN as a future candidate, while the feature branch
already contains a production VXLAN implementation
(`src/vxlan.rs`, RFC 7348, fixed VTEP/VNI). This review evaluates
performance of the *implemented* feature code, not the master text.

## 1. Current-code performance issues (measured / inventoried)

### 1.1 VXLAN flow table — O(n) scans per packet (MEASURED)

`insert_flow_capped` (src/vxlan.rs:556) performs, under the flow-table
mutex, on *every* call:

1. `flows.retain(expires > now)` — full-table scan (line 562);
2. per-session count via `flows.values().filter(sid == …)` — second
   full scan (line 572) for new flows.

Additional full retains exist on hot paths: line 621 (send_from_vpn
entry), 755 (inbound TCP), 916 (inbound lookup) — i.e. several O(n)
scans per packet in the worst case, all under the same mutex.

Microbenchmark (release lib test `bench_flow_insert_vs_alt`,
ignored by default; this host: Linux 6.12.121, 6 cores, x86_64):

| flows | current insert (new) | current refresh | alternative insert | alternative refresh |
|---|---|---|---|---|
| 128 | 724 ns | 364 ns | 220 ns | 69 ns |
| 1024 | 5,321 ns | 2,776 ns | 219 ns | 71 ns |
| 4000 | 20,502 ns | 10,853 ns | 208 ns | 69 ns |

Alternative design benched (test-local, not product code):
per-session counters maintained incrementally; expiry checked lazily
for the touched key; full purge only as fallback when a cap would be
exceeded (then recount). Insert/refresh become O(1) amortized.

Invariant check for the alternative (must hold before any adoption):
freshness decisions identical (expired never counted at decision
time — fallback purge guarantees), generation bump on refresh,
sid-ownership rejection, caps (128/session, 4096 global),
`purge_session` on disconnect (still O(n) retain today; a
session→keys index would make it O(k)), rollback gen-guards in
callers unchanged. Residual risk: expired entries linger in the
table until cap pressure or disconnect purge (bounded by the global
4096 cap; memory trivial). Mutex hold time drops from O(n) to O(1)
— the main win at high flow counts is lock contention, not raw ns.

Verdict: **adopt candidate** (simple, safe, no new deps, no unsafe)
— requires separate design approval before touching frozen product
code. Estimated effect: flow-table lock time ~100× lower at 4000
flows; end-to-end effect unmeasured (see §4).

**Candidate implemented on this research branch** (`FlowTable` in
`src/vxlan.rs`): per-session counters maintained under the same lock;
per-key lazy expiry on access; full purge only at cap pressure or
every 1024 operations (amortized); recv-loop idle purge retained.
Measured on the *implementing code path* (bench
`bench_flow_insert_old_vs_new`, release, same host):

| flows | old insert | old refresh | new insert | new refresh |
|---|---|---|---|---|
| 128 | 708 ns | 383 ns | 251 ns | 106 ns |
| 1024 | 5,273 ns | 2,720 ns | 262 ns | 146 ns |
| 4000 | 20,585 ns | 10,777 ns | 285 ns | 217 ns |

Generation-reuse race (found during implementation): the frozen code
assigned gen=0 to fresh flows and `prev.gen + 1` on refresh, so a
delete+recreate could alias a stale rollback's generation check and
remove/restore the wrong entry. The candidate assigns every
insert/refresh a never-reused generation from an uplink counter
(`next_gen`), and rollback compares against the exact applied
generation (`applied_gen` / `remove_if_gen`). Regression test:
`flow_gen_unique_and_sid_conflict_rejected` (stale gen cannot remove
a recreated flow). Counter consistency is asserted in unit tests
(`purge_session_clears_counter`, cap-recovery test).
Full local suite on this branch: 363 tests passed excluding
`idle_30min_tcp_still_works` (the pre-existing 30-minute idle test,
not re-run here; it passes in main CI on the frozen code).
CI dispatch run `49471400776` (feature-check on this branch):
ALL PASS including real-kernel-VTEP interop, real saslauthd, and
both short soaks. The earlier dispatch `49466632838` failed only on
clippy warnings in the new code (fixed; see git history).

### 1.2 Per-packet allocations/copies (INVENTORIED; reuse variant benched)

Candidate implemented on this branch: `build_packet_into` (caller-owned
scratch buffer, taken/returned around the send so no lock is held
across the await) for the VPN->VXLAN and ARP-reply sends, and
`parse_packet_ref` (borrowed payload, zero allocation) on the VXLAN
receive path. Bench (`bench_copy_paths`, release, this host),
build+parse pair per packet:

| payload | allocating build+parse | reuse+borrowed parse |
|---|---|---|
| 64 B | 42 ns | 16 ns |
| 512 B | 70 ns | 28 ns |
| 1400 B | 171 ns | 56 ns |

~2.5-3x for the VXLAN encode/decode stage only; not an end-to-end
claim. Remaining copies on the path (router rewrite `to_vec`,
PPP/SSTP framing allocation, TLS record copies) are unchanged.


Hot path (VPN→VXLAN): SSTP frame parse (slice, no copy) → PPP split
(slice) → Router classify (may `to_vec()` the IPv4 packet when
rewriting TTL/checksum: router.rs:355/433/489/502) → VXLAN
`build_packet` allocates a fresh `Vec` per packet (vxlan.rs:37) →
UDP send. PPP-framing for internal delivery allocates a fresh Vec
for the PPP header then the SSTP data frame (`build_data`,
sstp.rs:254, allocates per packet) → TLS record copy inside rustls.

Inbound VXLAN: `parse_packet` copies the payload (`to_vec`,
vxlan.rs:84) — one allocation per packet.

Candidate reductions (independent experiments only):
- Reuse a per-session/per-task scratch buffer for VXLAN build/parse
  outputs (ownership transfer instead of allocation).
- Build PPP+SSTP framing in one allocation with header reserve
  (avoid header-Vec + frame-Vec double copy).
- Router: mutate TTL/checksum in place only when the buffer is
  uniquely owned (ownership transfer from RX buffer); otherwise copy
  only the header word, not the whole packet, where the API allows.
No "zero-copy" claim is made: TLS and UDP syscalls necessarily copy
into kernel/TLS buffers; gains are limited to eliminating
intermediate heap copies.

### 1.3 Batching / vector I/O (evaluated, not adopted)

- Tokio/socket2 public safe APIs offer no `sendmmsg`/`recvmmsg`
  wrapper (socket2 0.6). `nix` provides them over libc (unsafe inside
  the crate), with musl support expected but **not evaluated** here;
  adding any dependency to the product needs separate approval.
- Per-packet channel operations and wakeups dominate at small packet
  sizes; batching would need a bounded coalescing window, which adds
  latency under low load and risks cross-session head-of-line delays
  if misapplied. Any future batching must be per-session, bounded,
  and flushed immediately on control packets/EOF.
- Status: NEEDS VERIFICATION (no batching implemented; no latency
  measurements taken).

### 1.4 Internal L3 router

Router classification is direct L3 (no smoltcp, no Ethernet), which
this review endorses keeping. Session lookup is by sid/IP maps;
per-packet costs are header validation + TTL/checksum + one
conditional copy (§1.2). A standalone router microbenchmark was
**not** built (setup requires full sessions); isolated numbers are
therefore NOT RUN. End-to-end harness numbers exist (§4).

## 2. Prior-art design knowledge (adopted as ideas only)

Source: master `docs/USERNET_L2_REFERENCE.md` (R1–R7/S1–S5, fixed
revisions). No third-party code was copied or vendored; licenses
noted there (incl. LGPL-2.1-or-later headers in vdeplug4 vxlan/
seqpacket modules) are one reason direct embedding is rejected.

Adopt:
- VDE2: finite packet queues with explicit drop/backpressure policy,
  port lifecycle management, shared-buffer discipline.
- VDE4: clean separation of connection abstraction from packet
  processing; fixed-endpoint models.
- BESS: batched packet processing as a *concept* (bounded batches,
  buffer pools), module/port separation of concerns.
- UML Vector: vector I/O, per-transport processing budgets, queue
  depth management.
- RFC 7348 standard VXLAN interop (already implemented).

Reject now: VDE2/VDE4/BESS embedding, VXVDE distributed scheme,
dynamic plugins, DPDK/AF_XDP/privileged paths, generic L2 switch,
dynamic MAC learning/flooding/EV registration, new mandatory
external daemons. BESS-compatible port: future candidate only.

## 3. BESS-compatible port — future design notes (no implementation)

Contract comparison to resolve before any design approval:

| Aspect | BESS UnixSocketPort / UML BESS | slirp4netns BESS mode | VDE4 seqpacket | sstp-usernet (current) |
|---|---|---|---|---|
| Framing | SOCK_SEQPACKET preserves frame boundaries | one BESS server per UML instance (upstream constraint) | SOCK_SEQPACKET | PPP/IP packets, no Ethernet |
| Connect notify | transport-specific (verify per upstream docs) | verify | verify | n/a |
| Reconnect | verify | verify | verify | sessions are ephemeral |
| Peer auth | SO_PEERCRED available on Unix sockets (verify semantics) | verify | verify | n/a (TLS RPK for VPN side) |
| Port ownership/isolation | per-port queues in BESS | single-instance constraint noted upstream | per-connection | per-session sid + generation |
| Frame size | Ethernet MTU-sized | verify | verify | IPv4 ≤ MRU-50 (VXLAN) |
| Queue/backpressure | BESS bounded queues | verify | verify | bounded mpsc everywhere |
| L3 boundary | Ethernet port | Ethernet | Ethernet | would need new L2 boundary design (out of scope) |

Feasibility without BESS itself: a local SOCK_SEQPACKET port
compatible with UML's BESS transport *might* be implementable with
socket2/Tokio UnixStream (seqpacket) alone, but compatibility is
**NEEDS VERIFICATION** against the pinned upstream revisions —
no claim is made here. No implementation was started (per instruction).

## 4. Measurements taken

Conditions recorded per run: host `mail` (Debian 12, kernel
6.12.121, 6 cores), loopback unless noted, release builds.

| Measurement | Result | Conditions |
|---|---|---|
| VXLAN flow insert/refresh vs table size | §1.1 table (724ns→20.5µs current; ~210ns alt) | lib bench, release, this host |
| SSTP E2E throughput (harness) | 0.826 MiB/s (4 MiB piggyback) | `tests/oci/throughput-test.sh`, musl binary SHA `1f5c93e5…`, in-process scripted client — harness-bound, NOT independent-client performance |
| WSTP WS throughput | 64 MiB in ~0.41 s ≈ 156 MiB/s | curl via SOCKS5, python http.server source; system-level loopback number, not a product guarantee |
| WSTP Polling throughput | 64 MiB in ~0.69 s ≈ 93 MiB/s | same rig |
| Direct loopback baseline | 64 MiB in ~0.01–0.08 s | same rig (page-cache/sendfile effects dominate) |

NOT RUN: independent-client iperf3 baselines, router-isolated
microbench, batching experiments, syscall counting (strace/perf not
used), latency p50/p95/p99 distributions, CPU-per-packet accounting.
GitHub-hosted numbers (if any) would be same-environment references
only, never product guarantees. No improvement percentages are
claimed for unimplemented changes.

## 5. Safety / dependency impact of candidates

- Flow-table counters + lazy expiry: no new deps, no unsafe, mutex
  hold strictly shorter; expiry semantics must be preserved exactly
  (see §1.1 checklist). Rollback/gen-guards unchanged.
- Buffer reuse: must respect per-session ownership (no shared mutable
  buffers across sessions; caps unchanged).
- Batching via new crates: **not approved** in this round; any future
  proposal needs dependency + musl-static review.
- BESS port: would add a Unix-socket listener (new attack surface);
  needs peer-credential checks, per-port caps, and fuzzing before
  any consideration.

## 6. Prioritized future candidates (need design approval)

1. VXLAN flow-table O(1) counters + lazy expiry (measured win, low risk).
2. `purge_session` via session→keys index (disconnect cost + IP-reuse safety).
3. One-allocation PPP/SSTP framing and VXLAN scratch-buffer reuse.
4. Independent-client baseline + router-isolated bench (measurement first).
5. Bounded per-session batching study (no deps) — only if 1–4 show channel/syscall dominance.
6. BESS-compatible local port design review (documentation only until separately approved).

## 7. Linux client TUN PoC (E8, research branch)

Implemented as an isolated example (`examples/tun_poc.rs`, dev-only
dependencies `tun` + `tun2socks` on this research branch only):
creates a TUN device (client-side CAP_NET_ADMIN only), pumps IP
packets into HevSocks5Tunnel (via the upstream `tun2socks` Rust
bindings, unmodified) pointing at our wstp SOCKS5 front; the server
side is the unchanged unprivileged relay. Reproduction:
`tests/tun-poc.sh` (result: **TUN_POC_OK** — plain `curl` to the
target IP routed via the TUN device returned the target body;
container counters showed tun traffic).

Scope honesty: PoC used a glibc build of the example (musl build of
the C-backed tun2socks stack NOT verified); TCP proven, UDP-over-TUN
NOT RUN (hev `udp: 'udp'` mode configured but untested); route
installation is done by the operator script for exactly one target
/32 (poison-route avoidance is operator responsibility); no
DNS/ICMP/IPv6 claims. Product integration would need: musl-static
verification of the C stack, device-setup privilege separation
(pre-created device handed to unprivileged process), route/DNS
safety review, and fuzzing. Status: **PoC PASS (TCP), NOT a product
feature**.

## 8. NEEDS VERIFICATION / BLOCKED / NOT RUN

- Independent-client (iperf3) throughput — BLOCKED (no sstpc/pppd/iperf3 rig on this host).
- Router-isolated and batching measurements — NOT RUN.
- sendmmsg/recvmmsg via nix or others — NOT EVALUATED (dependency approval needed).
- BESS/UML/slirp4netns wire compatibility — NEEDS VERIFICATION against pinned revisions S2–S4.
- T42 real-traffic expiry: PASS on the candidate (`flow_expiry_frees_cap_after_ttl`, ignored long test, 68s: 128 flows fill cap, 129th dropped, same tuple delivered again after the 60s UDP TTL). 4096 global-cap direct test — NOT RUN (unit-level cap logic covered; filling 4096 real flows not attempted).
- Windows real-client, physical VTEP, real Kubernetes — BLOCKED (no equipment).
