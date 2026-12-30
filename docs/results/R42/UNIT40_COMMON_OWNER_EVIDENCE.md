# R42 UNIT40 — shared TCP/UDP internal owner boundary

Date: 2026-12-30 (JST)
Component: `src/common_owner.rs` (new), `src/udp_owner.rs` (helpers/close hook),
`src/tcp_bridge.rs` (unit40 fixture)
Status: implemented and passing in the isolated worktree `/home/makoto/wstp-work/repo-r41`
(branch `fix/r41-abnormal-close-reconnect`).

## Scope

U4 unit40 proves the shared-owner boundary without a listener, OS socket,
external NAT, new authorization/ACL, TUN, or VXLAN:

- one `Reservation`, one `Registration`, one sid/client IP shared by the TCP
  stack and the UDP dispatcher;
- one internal TCP connection and two fixed-destination UDP associations on the
  same shared endpoint;
- individual UDP association shutdown must not disturb the shared TCP path;
- individual TCP shutdown must not disturb a later UDP association;
- owner shutdown is one-time, ordered (gate/registration/input/TCP stack/TCP
  output/UDP dispatcher/reservation), with clean task outcomes and release
  accounting;
- after owner shutdown the shared endpoint/IPAM is released while unrelated B
  sessions remain registered until their own peers shut down.

## Regression found and fixed

The new first-run fixture exposed an integration bug in the shared input
demultiplexer: it forwarded the **IP-only** packet to the UDP dispatcher, but
the dispatcher (shared with the standalone `InternalUdpOwner`) expects the
**full PPP frame** on its inbound channel and calls `ppp::split_ipv4` first.
The reply was therefore dropped and `unit40` timed out on the first UDP echo.

Fix: the shared input task still demultiplexes by next header, sends the full
PPP frame to the UDP dispatcher (`frame.clone()`), and sends IP-only frames to
the TCP stack. The fixture also asserts the UDP peer observed the exact
`10.100.0.100:40000 -> 10.100.0.102:12345` mapping and payload.

## C — UDP owner shutdown accounting/order (same review)

`InternalUdpOwner::shutdown` now reports an ordered release vector
(`UdpOwnerReleaseStep`: AssociationsCleared, GateClosed, EndpointReleased,
DispatcherJoined, ReservationReleased) plus `all_clean`. `all_clean` requires
the gate closed, the endpoint actually absent from the router after the
registration is dropped (not just the Option being present), the reservation
dropped, associations removed == before, and the dispatcher outcome
NormalExited. The sent/replied/dropped communication counts remain separate
from this resource-recovery verdict. Unit39 asserts the exact order/all_clean;
unit40 asserts the common owner's order/all_clean.

## Fixture and assertions

`tcp_bridge::tests::unit40_common_owner_tcp_udp_shared_reservation_and_individual_shutdown`:

- TCP echo `common-tcp` before/after UDP1 shutdown;
- UDP echo `common-udp` from B_udp:12345 with source A_ip:40000 and payload;
- UDP1 shutdown report (`removed`, `owner_closed=false`, sent/replied counts);
- TCP continues with `common-tcp-after-udp1`;
- UDP2 (B_udp:12346, local 40001) echoes before and after TCP1 shutdown;
- owner shutdown report: `associations_before=1`, `associations_removed=1`,
  `all_clean`, all three tasks `NormalExited`, stack clean, exact
  `release_order`, A endpoint/IPAM released, B endpoints still registered;
- after explicit peer shutdown, B endpoints/IPAM released.

## Verification run

```text
cargo fmt --all
cargo test --locked -p sstp-usernet --lib unit39
  -> 1 passed; 0 failed (includes release_order/all_clean assertions)
cargo test --locked -p sstp-usernet --lib unit40
  -> 1 passed; 0 failed

cargo test --locked -p sstp-usernet --lib
  -> 309 passed; 0 failed; 2 ignored

cargo clippy --locked -p sstp-usernet --lib --all-targets -- -D warnings
  -> exit 0

cargo build --locked --release
  -> exit 0
```

The full lib run includes unit37/38/39 and the prior TCP/UDP owner suites; no
regression was observed. The release build compiles the new component with the
existing features.

## Residual limits

This is an in-memory component test with loopback peers. It does not exercise a
real TCP/UDP socket, external NAT/GW/DNS, authentication, or TUN/VXLAN. It is
not a product end-to-end PASS; those remain separate acceptance cases.