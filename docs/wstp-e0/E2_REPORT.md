# WSTP Phase E2 (minimal, independent crate) — 2026-12-15

Preconditions: E0 formal verdict PASS with limitations
(`E0_ADDENDUM.md`), E1 hardening applied. No SSTP integration.

Implemented in `wstp/src/users.rs` (+ `rpk.rs` multi-key verifier):

- Multiple users, multiple SPKI keys per user.
- Per-user disable; per-key revocation (revoked keys retained in the
  record and rejected on re-add collision checks).
- Same SPKI registered to two users rejected at snapshot build;
  duplicate key within a user rejected; empty key rejected.
- Authentication (`authenticate`: enabled, non-revoked key → user)
  separated from authorization (`authorize`: service grant required).
- Immutable snapshots with generation counter; `UserStore::update`
  builds/validates a candidate and swaps only on success — invalid
  updates keep the previous snapshot (Arc identity tested).
- `SessionTracker`: per-user session limits; `sessions_for_key`
  returns exactly the sessions to terminate when a key is revoked.
- RPK server verifier accepts any enabled SPKI from the snapshot
  (`server_config_multi`); per-user authorization remains above TLS.

Evidence: `wstp/tests/users.rs` 5 tests PASS; full crate tests PASS;
CI run `49414175939` (all jobs incl. musl + E2E) PASS at `b6ce770`.

Not done / deferred: persistent users.toml format (spec §8 design is
for the future common store), config hot-reload from files, wiring
the tracker into the live SOCKS5/server paths, SSTP integration
(explicitly reserved for separate review).
