# WSTP dependency licenses (independent crate `wstp/`)

> NOTE (2026-12-15): the integrated product's authoritative SBOM is now
> `docs/INTEGRATION_SBOM.json` in the integration branch (283 components,
> unified lock). Counts below describe the standalone wstp lock at
> generation time and may differ slightly.

Generated 2026-12-15 from `cargo metadata --features engineio-client`
(201 resolved packages, all with license metadata; `cargo audit
--deny warnings` exits 0). This file records license *categories* and
distribution obligations; the authoritative per-crate texts ship in
each crate's source/license files and must be included (notices) when
distributing binaries.

## Categories present

| License expression | Count | Notes / obligations |
|---|---|---|
| MIT OR Apache-2.0 (incl. MIT/Apache-2.0 spellings) | ~139 | Permissive; retain copyright + license notices in distributions. |
| MIT | 36 | Retain notice. |
| Apache-2.0 OR MIT / Apache-2.0 | ~14 | Retain notices; Apache-2.0 §4 attribution/NOTICE if present. |
| Unicode-3.0 | 18 | Unicode license; retain notice with binary/data distributions. |
| CDLA-Permissive-2.0 | 3 | Permissive data/content license; retain attribution. |
| ISC (incl. combinations) | ~7 | ISC license; retain notice. |
| BSD-3-Clause (incl. combinations) | ~3 | Retain notice, no endorsement. |
| Unlicense OR MIT / Unlicense/MIT | 4 | Public-domain style; retain MIT alternative notice where applicable. |
| CC0-1.0 OR MIT-0 OR Apache-2.0 | 1 | Permissive. |
| Apache-2.0 OR BSL-1.0 | 1 | Dual; choose either at distribution. |
| Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 1 | LLVM exception variant (compiler-rt style); retain notices. |
| MIT OR Apache-2.0 OR LGPL-2.1-or-later | 1 | Dual/triple choice; choosing MIT/Apache avoids LGPL obligations — record the choice in release notes if distributed. |
| (MIT OR Apache-2.0) AND Unicode-3.0 | 1 | Both apply. |

No GPL/AGPL-licensed packages are present in the resolved graph.

## Key direct dependencies

- rustls / rustls-pki-types / tokio-rustls — MIT OR Apache-2.0
- aws-lc-rs (via rustls default provider) — Apache-2.0 (with the
  crate's own NOTICE obligations; see crate license files)
- rcgen — MIT OR Apache-2.0
- engineioxide / engineioxide-core — MIT
- socketio-next — MIT
- axum / axum-server / hyper / tower ecosystem — MIT
- tokio / futures-util / bytes — MIT
- serde / toml / hex — MIT OR Apache-2.0 (toml: MIT OR Apache-2.0)

## Distribution obligations checklist (for any future release)

1. Include LICENSE-APACHE / LICENSE-MIT texts (repo root) with the binary.
2. Preserve upstream copyright notices for MIT/ISC/BSD components
   (the static binary embeds them via crate license files; a NOTICE
   file listing direct dependencies should accompany releases).
3. Unicode-3.0: include the Unicode license text where Unicode data
   tables are redistributed.
4. Record the license-choice for any OR-combined crate (no copyleft
   election intended).
