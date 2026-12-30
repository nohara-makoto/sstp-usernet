# R42 UNIT41 — SOCKS5 CONNECT on the shared TCP/UDP common owner

Date: 2026-12-30 (JST)
Component: `src/socks5_internal.rs` (new adapter/config/report),
`src/common_owner.rs` (`CommonOwnerResolver`, accessors, MTU clamp),
`src/udp_owner.rs` (shared destination validation),
`src/tcp_bridge.rs` (unit41 fixtures)
Status: implemented and passing in the isolated worktree
`/home/makoto/wstp-work/repo-r41` (branch
`fix/r41-abnormal-close-reconnect`).

## Scope

U4 unit41 connects the existing internal SOCKS5 CONNECT processing to the
unit40 common owner, without a listener, OS socket, new auth/ACL/issuer,
external/NAT fallback, TUN, or VXLAN:

- one `InternalCommonOwner` (one reservation, registration, sid/client IP,
  TCP stack, and UDP dispatcher) serves SOCKS5 CONNECT and UDP associations;
- the existing SOCKS5 greeting/request parser, fixed-destination allow-list,
  principal/binding check, finite admission, TaskTracker, and bidirectional
  relay are shared with the bridge-backed entry;
- CONNECT resolution goes through `CommonOwnerResolver`, which re-checks the
  per-connection binding/policy against the owner's trusted values and the
  pre-declared destination before calling the owner's TCP stack;
- UDP ASSOCIATE remains the next independent unit and is still answered
  0x07 by the existing parser; raw UDP associations are not treated as a
  successful SOCKS5 UDP ASSOCIATE;
- the adapter's TCP CONNECT list and the owner's UDP association list are
  separate fixed lists, both validated by the same existing
  `validate_allowed_destinations` checks (binding/gate/reservation/subnet/
  not-self/non-zero port/policy/duplicates). No second authorization identity
  or registration is introduced.

## Implementation

- `src/common_owner.rs`
  - `InternalCommonOwner` now exposes `binding()`, `policy()`, `allowed()`,
    `max_flows()`, and `effective_mtu()`, and retains the binding/policy used
    for construction.
  - TCP stack MTU is `min(config.mtu, 1400)`. The router registration and UDP
    associations keep the existing fixed 1400 endpoint contract. 1401..=1500
    requests are effective 1400; 576..=1400 uses the configured value. This
    avoids a TCP path above the shared finite endpoint MRU without a larger
    refactor.
  - `CommonOwnerResolver` implements the existing `LocalResolver` trait: it
    rejects a cancelled/expired context, a destination other than the
    pre-declared CONNECT address, a binding/policy mismatch with the owner, and
    a policy denial; otherwise it returns the owner's TCP flow as a boxed
    stream (`CommonFlow` newtype with non-secret Debug and full
    AsyncRead/AsyncWrite/half-close delegation).
- `src/socks5_internal.rs`
  - `ServeContext` now carries a resolver factory instead of a concrete bridge,
    so the single-entry and multi-entry paths and the new common-owner path all
    call the same `serve_allowed_list` (parser/relay/admission/TaskTracker).
  - `InternalSocks5CommonOwner` builds one common owner from the trusted
    reservation/gate/binding/policy and two fixed lists; `spawn` shares the
    fixed task budget (`max_flows + 1`) and admission cap; `shutdown` joins
    tracked tasks, then releases the shared owner in its fixed order and
    reports both task counts and the owner release. `attach_udp` exposes the
    existing raw UDP association path (not SOCKS5 UDP ASSOCIATE).
  - `InternalCommonOwner::new` validates/creates the owner; failures leave no
    partial registration/task. The adapter's `shutdown` consumes the owner, so
    release is one-time by construction; an unresolved Arc or failed task join
    returns Err and does not release.
- `src/udp_owner.rs`
  - Extracted the existing per-destination checks into
    `validate_allowed_destinations`; `validate_owner` and the SOCKS5 adapter
    both call it. Behavior/messages for the UDP owner are preserved.

## Fixture and assertions

`tcp_bridge::tests::unit41_socks5_connect_on_common_owner_with_udp_and_clean_shutdown`:

- TCP CONNECT #1 through the adapter to B_tcp:12345, data echo;
- one raw UDP association on the same owner/IP (B_udp:12345, local 40000),
  echo with the peer observing `A_ip:40000 -> B_udp_ip:12345` and payload;
- normal TCP client EOF (peer observes EOF) while the UDP association still
  echoes;
- UDP shutdown, then a second SOCKS5 TCP CONNECT on the same owner and data
  echo;
- both CONNECT tasks complete normally (reaped), then owner shutdown:
  `all_ok`, owner `all_clean`, exact release order, 2 spawned/2 completed OK,
  0 I/O errors/panics/aborts, 0 UDP associations at owner shutdown, A
  endpoint/IPAM released, B endpoints still registered until their peers shut
  down.

`tcp_bridge::tests::unit41_common_socks5_mtu_effective_cap_1400`:

- constructs the adapter for MTU 576/1200/1400/1401/1500 and asserts
  `effective_mtu == min(mtu, 1400)` and `max_flows == 4`; each owner shuts
  down cleanly.

The fixture is memory-only: duplex app streams, a passive TCP echo peer, and
a UDP echo peer on the same in-process router. It is not a listener, real OCI,
SSTP/PPP, OS UDP socket, external path, TUN/VXLAN, load, abnormal, kill, or
fuzz test.

## Verification run

```text
cargo fmt --all -- --check
  -> exit 0
cargo test --locked --lib unit41
  -> 2 passed; 0 failed
cargo test --locked --lib
  -> 311 passed; 0 failed; 2 ignored
cargo clippy --locked --all-targets -- -D warnings
  -> exit 0
cargo build --locked --release
  -> exit 0
```

The full lib run includes the pre-existing 309 tests plus the two new unit41
tests (2 ignored perf benches). No new dependencies, sockets, permissions,
host/sysctl/FW changes, auth, crypto, ACL, or default-value changes were
introduced. The existing bridge-backed SOCKS5 entry/owner paths and the full
lib suite pass, so the `ServeContext` resolver-factory refactor is covered by
regression plus the new adapter test.

## Not proven / limits

- Real listener/serve wiring, real OCI, real SSTP/PPP, SOCKS5 UDP ASSOCIATE
  socket, OS UDP/external peers, NAT/GW/DNS fallback, TUN/VXLAN, load,
  abnormal/kill/fuzz, musl rebuild, real Kubernetes/physical/independent
  performance: NOT RUN (not claimed).
- Entry-scoped root-of-trust: `LocalBinding` is reservation-only (id/generation/
  owner/IP) and does not carry WSTP session/authz/entry scope; the fixture
  reservation is not real authenticated use. The adapter is a trusted-component
  fixture, not a product listener/issuance path.
- UDP ASSOCIATE is not implemented; raw UDP associations are not official
  SOCKS5 UDP success. MTU 1401..=1500 is effective 1400 by the fixed 1400
  UDP/registration contract; 576..=1400 uses the configured value.