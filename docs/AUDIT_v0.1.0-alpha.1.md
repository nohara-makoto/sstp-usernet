# Dependency audit report — v0.1.0-alpha.1 (2026-12-10)

Scope: the Windows-verified binary built from commit `4553ca4`
(`src/` and `Cargo.lock` unchanged since; SHA-256
`e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`,
musl static-pie, 7,504,448 bytes). No product code was changed for
this audit; only CI configuration (`deny.toml`, `audit.yml`) and
documentation.

## Results (GitHub Actions `audit.yml`, run 48572743412)

All steps passed:

- `cargo audit` (RustSec advisories): **PASS** — no known advisories
  for the locked dependency graph. (Also passed in run 48568833727.)
- `cargo deny check` (advisories / licenses / bans / sources): **PASS**
  after adding `0BSD` to the license allow-list in `deny.toml`
  (used by `managed` and `smoltcp`; previously the only rejection).
- SBOM: generated with `cargo-sbom` (SPDX JSON, 159 packages) and
  uploaded as the `sbom` workflow artifact (90-day retention);
  a local copy is kept with the release assets (`sbom-v0.1.0-alpha.1.spdx.json`).

Local environment note: `cargo-audit`/`cargo-deny` binaries cannot be
installed in the low-memory sandbox used for development, so the
authoritative audit execution is the hosted GitHub Actions run above.
Local license inventory from `cargo metadata --locked` (171 packages
in the full graph, every package carrying a license expression):
dominant expressions are `MIT OR Apache-2.0` (113), `MIT` (23),
`Apache-2.0 OR MIT` / `MIT/Apache-2.0` (6 each), plus small numbers of
`0BSD` (2), `ISC`, BSD-2/3-Clause, `Apache-2.0 WITH LLVM-exception`
and `Unicode-3.0` combinations — all covered by `deny.toml` after the
`0BSD` addition. No copyleft-only expressions were present (an
`LGPL-2.1-or-later` appears only as one alternative in OR-expressions
that also offer MIT/Apache-2.0).

## Warnings / known issues (not vulnerabilities)

1. **Yanked lockfile entries**: `cargo deny` reported warnings (not
   failures) that `serde`/`serde_core`/`serde_derive` 1.0.229 in
   `Cargo.lock` are yanked upstream. Yanked crates remain available
   to existing lockfiles, and `cargo audit` reports no advisory for
   them. Recommendation for a future release: `cargo update -p serde`
   and rebuild + re-verify. The alpha.1 binary is the Windows-verified
   build and was **not** rebuilt for this audit.
2. **CI clippy job fails** on current master: 4 clippy lint errors
   (in `src/usernet.rs`: unnecessary cast, manual `is_multiple_of`,
   two `too_many_arguments`) under `-D warnings` with the pinned
   toolchain. Pre-existing style lints, not runtime defects; fixing
   them requires product-code changes, which were out of scope here.
3. **CI test jobs intermittently fail** on a temp-directory race in
   test setup (`create dir: File exists (os error 17)` in
   `gateway_invalid_pkt` init generation, seen on the musl job;
   the same tests pass locally and in the fault-injection job).
   Harness flake, not a product defect; a unique-tempdir fix is
   recommended later.
4. CI jobs `release-musl`, `fault-injection` and `rustfmt` pass.

## Conclusion

- Vulnerability audit: **PASS** (no advisories).
- License check: **PASS** after the `0BSD` allow-list fix.
- SBOM: **generated and uploaded** (Actions run 48572743412).
- Publication hold items: yanked-`serde` lockfile refresh (future
  rebuild), CI clippy/test-harness fixes (separate changes), plus
  the standing approval gate for tag/GitHub Release creation.
  No audit finding blocks distributing the already-verified
  alpha.1 binary as an experimental pre-release, provided the
  warnings above are disclosed (see release notes).
