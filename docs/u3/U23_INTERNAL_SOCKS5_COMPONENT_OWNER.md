# U23: trusted internal SOCKS5 CONNECT component and its owner (unit33/34)

Status: implementation complete for the component-level contract (unit33
7/7 rejection cases + roundtrip, unit34 two concurrent flows + owner shutdown).
This is still a **component, not a product listener**: no `serve` wiring, no
listener, no new socket, no real WSTP/PPP issuance.

Related: `docs/V0_2_0_U21_OWNED_ACTIVE_ENDPOINT_LIFECYCLE.md`,
`docs/V0_2_0_U22_ADDRESS_PLAN_AND_RESOLVER_LIFETIME.md`,
`docs/OCI_LOCAL_SOCKS5.md` (CONNECT component, pin
`87590c3c7ee01b6759df81a6ddb8093be25b9866`).

## 1. What exists

`src/socks5_internal.rs` (cfg `wstp`):

- `LocalPrincipal`: a caller-supplied trusted principal string (not minted here).
- `InternalSocks5Entry`: one trusted owner holding
  - the `Arc<TcpRouterBridge>` it may serve,
  - the pre-declared IPv4 destination (`allowed`: address+port),
  - the `LocalPrincipal` it must match,
  - the `LocalBinding` (reservation id/generation, owner, ip, principal) whose
    reservation the bridge owns. This is reservation-only: it carries no WSTP
    session id and no WSTP authz generation, and the entry does not fabricate
    them;
  - the `EgressPolicy` used for the internal decision,
  - handshake/connect timeouts and `RelayLimits`,
  - `active_flows` / `peak_flows` counters.
- `InternalSocks5Entry::serve(app)`:
  1. read the existing SOCKS5 greeting; if the no-auth method is not offered,
     reply 0xFF and close **without reading a request** (same termination
     contract as the client front);
  2. read the request; only an explicit IPv4 CONNECT whose address and port
     equal `allowed` proceeds (no DNS, no alternate destination); UDP ASSOCIATE
     and other CMD -> 0x07, unsupported ATYP -> 0x08, wrong destination or
     principal mismatch -> 0x02;
  3. build a `LocalResolverContext` (addr/port/local binding/policy/deadline/
     cancel) and call the dedicated internal-only resolver
     (`LocalResolver::resolve_local` on the existing `InternalFlowResolver`),
     which has no gateway/external argument and never falls through to the
     external path; `Ok(None)`/`Err` terminates with 0x02 (or 0x01 on internal
     failure) after releasing the flow counter;
  4. on `Ok(Some(stream))` reply 0x00 and run the existing
     `relay_bidirectional`; on `Ok(None)`/PermissionDenied -> 0x02, other error
     -> 0x01, always releasing the flow counter;
  5. `shutdown()` consumes the entry and shuts the bridge down only when the
     entry is the last `Arc` owner (otherwise `Err`, so a caller that still
     holds clones cannot silently drop the reservation).
- `wstp/src/socks5.rs` (client front, unchanged behavior): `Socks5Target` now
  carries ATYP; `read_greeting` returns `GreetingOutcome` so the original
  rejection path stays 0xFF + close without reading a request; `handle_socks5_conn`
  keeps the same 0x00/0x01/0x02/0x07/0x08 behavior and the existing
  UDP ASSOCIATE path.

The entry is deliberately **not** a listener: it must be called only after the
caller has authorized the local principal and holds a legitimately owned bridge
plus the matching reservation binding.

## 2. Ownership / issuance limitation (explicit, unit34)

The component does **not** mint WSTP sessions, PPP readiness, or reservation
ownership, and it does not claim independent authorization. `LocalPrincipal`
and `LocalBinding` are trusted inputs; the component only checks that they
agree with each other and with the bridge's reservation snapshot. The real
contract (local principal -> reservation issuance/lifetime, bridge ownership
at connection setup, authz generation change) is still to be implemented and
wired in `serve`; a memory fixture shows correct operation with the trusted
parts. Until that exists, this must not be exposed as a product listener.

## 3. Tests (all in-memory, no sockets/TUN/VTEP/NIC/external I/O)

- `unit33_internal_socks5_connect_roundtrip_and_release`: greeting -> 0x00 only
  after the internal connection is established -> 22-byte echo both ways ->
  client half-close -> entry exits `Ok` -> bridge shutdown releases A's
  registration and IPAM, B's tasks/registration/IPAM.
- `unit33_internal_socks5_rejects_undeclared_udp_and_bad_binding` (now 8 cases):
  1) allowed dst with a closed port -> 0x01, never 0x00 first;
  2) domain ATYP -> 0x02 (no resolution);
  3) UDP ASSOCIATE -> 0x07;
  4) BIND (0x02) -> 0x07;
  5) binding reservation id mismatch -> 0x02 before any flow;
  6) policy deny -> 0x02 before any flow;
  7) greeting without no-auth -> 0xFF then close, CONNECT not processed;
  8) (extra) unsupported ATYP in a CONNECT -> 0x08, no flow.
  Finally A's normal release and IPAM release.
- `unit34_internal_socks5_entry_multi_flow_and_owner_shutdown`: same entry,
  two CONNECTs to the same pre-declared destination concurrently -> both 0x00,
  peak 2, per-flow byte isolation; one flow ends normally and the other
  continues with new payload (shared reservation stays alive); counters
  2 -> 1 -> 0; owner `shutdown()` releases A and B registrations/IPAM and all
  B echo tasks exit normally.
- Client-front regression: `socks5_rejected_method_gets_0xff_and_closes`
  (factory must not run; 0xFF; CONNECT not processed; close).

## 4. Measurements

Code commit `df4250d`, parser commit `77c3212` (branch
`fix/r41-abnormal-close-reconnect`, pushed).

- `cargo test --locked -p sstp-usernet --lib`: 293 passed / 0 failed / 2 ignored
  (2 ignored perf bench; was 290 before unit33/34).
- `cargo test --locked -p wstp-experimental --test socks5_relay`: 4/4 (new
  rejection test + 3 existing).
- `cargo test --locked -p sstp-usernet --lib unit33` / `unit34`: pass; the two
  fixtures are deterministic across repeated runs.
- `cargo clippy --locked --all-targets -- -D warnings`: exit 0 (one scoped
  allow for the trusted constructor's argument count).
- `cargo fmt --all -- --check`: clean.
- `cargo check --locked -p sstp-usernet --no-default-features`: exit 0.

## 5. Review round (dot-review 8173952830 / report 8173927246) addendum

- Implemented the CONTINUE's required changes: the entry now holds a
  `LocalBinding` (reservation-only: id/generation/owner/ip/principal, no WSTP
  session id/authz) instead of the WSTP `SessionBinding`, and calls the
  dedicated internal-only `LocalResolver::resolve_local` path (no gateway
  argument, no external fallback; the general `connect_egress_with_internal`
  is not used by this entry). The WSTP `InternalResolver` path is unchanged
  and still checks the WSTP session id/authz generation.
- Fixture bindings are built from the actual reservations (no fabricated
  WSTP sid/PPP flags); the rejection cases still cover reservation id
  mismatch, policy deny, undeclared/domain/UDP/BIND/unsupported ATYP, greeting
  rejection (0xFF + close) and connect failure (0x01, never 0x00 first).
- Docs: moved the canonical supplement to `docs/OCI_LOCAL_SOCKS5.md` (byte
  identical content, parent link resolved from docs/), added the back-link in
  `docs/V0_2_0_USERNET_INTEGRATION.md`, corrected the tracker LOC-07 line to
  distinguish the measured client-front regressions (3/3, now 4/4) from the
  not-run real-path items, and appended this addendum. Past evidence was not
  rewritten.
- Measurements (code commit after this addendum): lib 293/0/2 (2 ignored perf
  bench), `socks5_relay` 4/4, `cargo clippy --locked --all-targets -- -D
  warnings` exit 0 (two scoped allows: the trusted constructor's argument
  count and the internal-only helper's), `cargo fmt --all -- --check` clean,
  `cargo check --locked -p sstp-usernet --no-default-features` exit 0.
- Not claimed/not measured: real `serve` wiring (`internal_resolver` remains
  None), listener/product exposure, real WSTP/PPP principal/reservation
  issuance and lifetime, real OCI/rootless run, UDP ASSOCIATE, real SSTP/PPP/
  WSTP/VXLAN, load/RSS/memory, fuzz/abnormal input, musl rebuild/static
  checks. A memory fixture with trusted parts is not a product PASS and not an
  authorization/PASS for the issuance contract. Existing unresolved items
  unchanged (Yamux isolation, Soak INTERRUPTED, R41.2/R41.3-B, client-initiated
  clean EOF, no-Yamux 64MiB SHA mismatch, fuzz_smoke E0433, musl artifact not
  rechecked). No new privileges/sockets/dependencies/host settings/ACL/defaults.

## 6. Non-goals / not measured

- Real `serve` wiring (`internal_resolver` remains `None`), real listener, real
  WSTP/PPP/SSTP/VXLAN/UDP ASSOCIATE, real OCI/rootless run, load/RSS/memory,
  fuzz/abnormal input, musl rebuild/static checks (PT_INTERP/DT_NEEDED): not
  done. No new privileges, sockets, dependencies, host settings, ACL/default
  changes, or secrets.
- Real principal/reservation issuance and lifetime: not implemented (see §2);
  a memory fixture is not a product PASS.
- `relay_bidirectional` (non-half-close) is used: with this fixture the
  half-close variant does not terminate cleanly, so the normal bidirectional
  relay is chosen for CONNECT both-direction EOF. A strict half-close variant
  is a separate decision.
- Existing unresolved items unchanged (Yamux isolation, Soak INTERRUPTED,
  R41.2/R41.3-B, client-initiated clean EOF, no-Yamux 64MiB SHA mismatch,
  fuzz_smoke E0433, musl artifact not rechecked).