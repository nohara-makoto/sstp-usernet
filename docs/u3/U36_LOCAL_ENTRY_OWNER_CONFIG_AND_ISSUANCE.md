# U36 — Entry owner lifecycle, static `local_entry` config, and LocalBinding issuance design

- Review: PR #2 comment `8183061204` (owner-based internal SOCKS5 CONNECT entry, unit34 multi-flow context).
- Code commit: `15d039e` (`R42 unit36: bounded entry owner task accounting and static local_entry config`).
- Doc commits: `2ca7bc7`, `c138835`, `d894528` (final HEAD `d894528`).
- Scope: owner/task accounting and static config validation only. **No listener, no serve wiring, no real LocalBinding issuance.** No auth/ACL/encryption/default changes, no new dependencies, sockets, capabilities, or host settings.
- This is a pre-release internal API change; the crate is private/unpublished with no stability promise (see `docs/V0_2_0_U1_IP_REUSE_LIFECYCLE.md` §1). In-tree callers are updated; no external users.

## 1. Entry owner task accounting (implemented)

`InternalSocks5EntryOwner` now owns a `tokio::task::JoinSet` with a fixed task budget of `max_flows + 1`:

- The extra slot is for one transient handshake/refusal per owner; it is bounded by construction (not a queue). It does not raise the data-flow cap.
- The admission permit is not held during the pre-admission SOCKS5 greeting/request. After the greeting/request and the destination/principal checks, a slot is acquired and held through the internal connect + relay; it is dropped on every exit (refusal, resolver error, reply error, relay error, and normal completion). At the data-flow cap, a new CONNECT is refused with the existing `0x05` policy; a fourth spawn is refused by the owner budget with `EntrySpawnError::AtLimit` (unit36). The third concurrent handshake uses the extra slot. unit37 shares the same permit semantics across the fixed destination list (one shared cap, one task budget).
- `spawn` reaps a completed task first, then checks the budget. This keeps `tracked_tasks` bounded after fast close/IO errors.
- Stats: `spawned`, `completed`, `tracked_tasks`; on shutdown `tracked_at_shutdown`, `exited`, `panicked`, `timed_out_aborted`, plus `tracked_at_shutdown`/`spawned`. `TaskCounts::exited` is `completed_ok + io_errors + panicked + timed_out_aborted`. `all_clean` is resource-reclamation clean: `panicked == 0 && timed_out_aborted == 0 && exited == spawned && completed_ok + io_errors == exited && bridge.all_clean`. An I/O-error task counts as exited, so it does not make `all_clean` false (resource reclamation is clean), but it does make `all_ok` false. `all_ok` = `all_clean && io_errors == 0`, i.e. every spawned task returned `Ok` and the bridge is clean. Panic, abort, or timeout always makes both false.
- Shutdown (`shutdown(self)`, exclusive and the shutdown authority): reap completed → join tracked tasks with a 5 s grace (`ENTRY_SHUTDOWN_GRACE`) → if anything remains, abort it and wait up to a separate 5 s abort-drain (`ENTRY_ABORT_DRAIN_GRACE`) before releasing the bridge. If the abort drain expires, return Err and do NOT release the bridge/reservation (fail closed). Only after tasks are joined/drained does it mark the shared closed flag and shut down the bridge (which releases the reservation/IPAM through the existing ownership). Completed tasks are `exited`; cancelled/aborted tasks are `timed_out_aborted`; I/O-error tasks remain `io_errors`, not `timed_out_aborted`. Because `shutdown` consumes the owner, it is not concurrently reachable with `spawn`; `close()` only refuses new spawns.
- Fixed cap: the private constructor is `new_limited(bridge, max_flows)`; `with_max_flows` was removed. The cap is fixed at construction and shared by clones (removed the per-clone cap mutation noted in review 4). Public constructors use the same fixed cap.
- `serve` remains serve-only in this unit; the entry does not listen and has no runtime wiring. The owner is the shutdown authority for its own entry. A single-entry handle is cloneable, but a clone's direct `serve` is not an owner-tracked task: it bypasses the owner's JoinSet/task budget and shutdown authority (it still enforces the fixed data-flow cap/admission, but is not counted by the owner). Do not pass a clone directly to a real listener or use it as the runtime accept path; use `InternalSocks5EntryOwner::spawn` for owner-tracked, shutdown-aware connections. Existing tests that call `entry.serve` directly are fixtures only.

Tests (`src/tcp_bridge.rs`, `#[cfg(test)]`, `cfg(wstp)`):

- `unit36_repeated_cycles_reap_and_fixed_budget`: 10 cycles; 2/3/4 spawns with max_flows=2; the third handshake is admitted, the fourth is `AtLimit`; `tracked_tasks` returns to 0 and `all_clean` holds after each cycle; after the final shutdown it asserts `router.entry(a_sid) == None` and `reg.deliver_if_current(...).is_err()` (IPAM release), plus B's three tasks `NormalExited`.
- `unit36_shutdown_counts_completed_and_io_error_not_timeout`: both the completed-but-not-reaped case and the I/O-error case assert `spawned`/`exited`/`panicked`/`timed_out_aborted`/`tracked_at_shutdown`, `all_clean`, `router.entry(...) == None`, and IPAM release; the I/O-error task is counted `exited`, not `timed_out_aborted`.

## 2. Static `local_entry` config (implemented, check-config only)

`[local_entry]` (defaults disabled; an absent section changes nothing and is skipped in TOML output so `init`/existing configs keep their shape):

| Field | Rule |
| --- | --- |
| `enabled` | bool, default false. `true` requires non-empty `allow` and a valid `principal`. |
| `bind` | IPv4 loopback only, port 1024..=65535. `0.0.0.0`, wildcard, privileged, and ephemeral ports are rejected. |
| `principal` | ASCII alphanumeric start, then ASCII alphanumeric/`_`/`-`, 1..=64. Shared with the CLI/user validation. |
| `max_flows` | 1..=1024, fixed at construction. |
| `allow` | Non-empty when enabled; each entry is an explicit IPv4 host + port inside the configured VPN subnet. |

Composition and limits:

- `allow` entries are inside the VPN subnet and exclude `server_ip`, the network/broadcast addresses (prefix < 31), and any `egress.deny_cidrs` target. The existing deny policy takes precedence; there is no 127/8-only design and no destination-only allowance.
- The host loopback bind address is separate from the internal destination allow list; binding loopback does not authorize an internal destination, and an allow entry does not authorize the bind address.
- `check-config` calls the same `ResolvedConfig::load` used by normal startup; it opens no sockets and does not create listeners. This is static validation only. It is not authorization: runtime serving must still enforce the existing internal route/ACL, the entry's own allow/max_flows/principal, and the PPP/auth/crypto/IPCP gate. The config section must never be treated as a complete authorization or as a substitute for the existing policy.
- Existing configs without `[local_entry]` load and behave unchanged. `init` output is unchanged because the section is skipped while disabled.
- `enabled = true` is static configuration validation only: it does not open a listener, wire a runtime accept path, or authorize issuance. With no real issuance boundary, an enabled config cannot establish a connection; its functional status remains NOT RUN.

Real `check-config` fixture (temporary, `/home/makoto/.hermes/cache/scratch/le-check`; self-signed test cert 3650 days, SAN `localhost`, serverAuth EKU; dummy users file with an all-zero NT hash; no real credentials):

- valid enabled `[local_entry]` with `127.0.0.1:8444`, `principal = "local-user"`, `max_flows = 8`, allow `10.100.0.20:12345` → exit 0 (`configuration OK`).
- allow `8.8.8.8:12345` → exit 1, `local_entry.allow[0].ip 8.8.8.8 is not a host address inside the VPN subnet`.
- `bind = "0.0.0.0:8444"` → exit 1, `local_entry.bind must be 127.0.0.1 (IPv4 loopback)`.
- config with no `[local_entry]` → exit 0 (`configuration OK`).

Unit coverage: `config::local_entry_tests` — valid enabled, absent section unchanged, and 11 invalid cases (wildcard/privileged/ephemeral bind, non-loopback, bad principal, max_flows 0/1025, external/loopback/network/broadcast/denied/server_ip allow, empty allow, enabled without allow/principal).

## 3. LocalBinding issuance design (not implemented)

Current boundary: `LocalPrincipal` is caller-supplied; an entry requires `binding.principal == principal`; the reservation comes from an already-authorized PPP-ready fixture/gate; `serve` has `internal_resolver = None`; no real listener exists. Loopback, a plain string, or `PPP true` alone are not authorization.

Options, for an owner decision before any listener work:

**(a) Existing authorized reservation + entry-specific gate.** Bind the entry to a reservation already authorized for this entry (e.g., a WSTP CONNECT sid/IP/owner), and add entry-specific issuance conditions (principal, allow list, max_flows, single entry scope) at that issuance boundary. Changes: reservation issuance/registry, session gate, entry construction, serve wiring. Lifetime = the reservation lifetime. Failure = refuse at issuance; no dynamic fallback and no new trust boundary if the existing authorization already covers the scope. This is smaller but depends on the existing authorization being able to express an entry-scoped reservation.

**(b) Dedicated local principal issuer + capability token.** A separate issuer authorized for OCI/local entry mints a short-lived, single-use token bound to (principal, allow list, max_flows, reservation/IP if any); the entry verifies the token and issuance context. Changes: new issuer/token type, issuer trust/config/CLI, entry verification, revocation/lifetime. More code and a new trust boundary, but isolates issuance from the generic reservation path and makes the entry scope explicit.

Recommendation: use (a) if the existing authorization can express the entry scope; otherwise (b) with an explicit owner decision. Do not enable the listener until one is chosen and implemented. No real OCI/loopback deployment, SSTP/PPP, or external target is tested in this unit.

## 4. Test evidence (this round)

- `cargo test -p sstp-usernet --lib unit36` × 3: PASS both tests each time (5.37s).
- `cargo test -p sstp-usernet --lib unit35`: PASS 2.
- `cargo test -p sstp-usernet --lib`: 301 passed, 0 failed, 2 ignored (full crate, includes unit36/unit35/unit31-34).
- `cargo test -p wstp-experimental --test socks5_relay`: 4/4.
- `cargo test -p wstp-experimental --test gateway_relay`: 7/7.
- `cargo test -p sstp-usernet --test fuzz_smoke`: 7/7; `cargo test -p wstp-experimental --test fuzz_smoke`: 3/3.
- `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings`: exit 0.
- `rustfmt --edition 2021 --check` on the four changed source files: exit 0.
- `cargo check --locked --workspace --all-targets`: exit 0 (pre-existing `heartbeat_starvation` warning only).
- `cargo check --locked -p sstp-usernet --no-default-features`: exit 0.
- `check-config` fixture: valid enabled OK, external allow fail, wildcard/privileged/ephemeral bind fail, no-section OK (details in §2).

Not run/not measured: real listener/OCI, actual issuance, real SSTP/PPP/PPP→entry wiring, external network, TUN/VTEP, load, abnormal/fuzz beyond the existing smoke targets, musl rebuild. No new dependencies, sockets, capabilities, host settings, or auth/ACL/encryption/default changes.

## 5. Remaining decisions

1. Choose issuance option (a) or (b) (owner) before any listener/serve wiring; §6 records the one-time existing-root check.
2. After that, implement the issuance boundary and entry-specific gate with its own tests, then wire the listener only behind the existing authorization; keep the static config as configuration, not authorization.
3. Re-run the crate suite and check-config fixture after any wiring change; do not weaken the `0x05` cap refusal or closed-owner spawn refusal.

## 6. Entry-scoped issuance root-of-trust check (review 8195258326)

One concrete check of the existing authorization path for real local_entry issuance option (a):

- `LocalBinding` (`src/tcp_bridge.rs`) contains only `reservation_id`, `reservation_generation`, `owner`, `ip`, and `principal`. There is no WSTP session id, authz generation, or explicit entry-scope/entry-id field; WSTP identity is intentionally kept separate from the local reservation binding.
- `ReservationBinding` has the same four reservation fields (id, generation, owner, ip) and is the immutable snapshot captured at bridge spawn.
- `TcpRouterBridge::local_binding(principal)` issues the binding only when `principal == binding.owner` (the reservation owner); the caller must already legitimately hold that reservation (in the real path an authenticated, ready SSTP session). It does not authenticate, mint a reservation, or express a separate entry scope.
- Therefore no existing root of trust currently binds a reservation to an explicit entry scope. Principal-string equality, PPP readiness, and the absence of same-name users are not an entry scope. Option (a) cannot be justified as-is without adding an entry-scoped issuance boundary (a new reservation/binding field or issuance gate); option (b) (a dedicated issuer + single-use capability token bound to principal/allow/max_flows/reservation) remains the design that makes the scope explicit.
- Do not create an unconditional loopback authorization. The enabled `[local_entry]` config is check-config-only and does not function; the next decision is (a) with a new entry scope or (b), by the owner, before any listener/serve work.