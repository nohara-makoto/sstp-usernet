# Integration HANDOFF — sstp-usernet + WSTP (2026-12-15)

Branch: `integration/sstp-wstp` (from feature `ace9889`, merged
master `640a4a7` docs). Product code: SSTP frozen at `8595eb1` plus
the approved VXLAN performance candidate (see below). No merge to
master has been performed.

## HEADs and binaries

| Item | Value |
|---|---|
| Integration HEAD | this commit (see git log) |
| master | `640a4a7` |
| SSTP feature (frozen) | `ace9889` (product code `8595eb1`) |
| experimental/wstp | `6a8585b` |
| research/usernet-perf | `29b8715` |
| Integrated musl binary SHA-256 | `d968eabf6a1b0c56e6caf6a5483e6e9c5e9d5d4d9634af663a7338edfcf1fa89` (13 MiB, static-pie, PT_INTERP/DT_NEEDED absent verified locally + CI) |
| WSTP standalone musl SHA-256 | `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` |

## CI at integration HEAD (code-identical commits noted)

- Main CI run `49501854499` (at `e60b598`): ALL 7 PASS (host+musl full
  regression incl. 30-min idle test, fault-injection, clippy x2,
  scratch container). NOTE: an earlier dispatch at `f9d6bcc`
  (`49496770425`) FAILED only because the `engineioxide` optional
  dependency declaration had not been committed yet at dispatch time;
  fixed by committing Cargo.toml/lock. Do not cite the failed run as
  a code verdict.
- Feature-check run `49501859543` (at `e60b598`): ALL PASS (real
  saslauthd, real kernel VTEP, both short soaks).
- Windows client run `49497576864` (at `e60b598`): PASS (native
  build, tests, keymgmt smoke, loopback serve+socks fetch, artifact).

## Configuration modes (verified manually + by CI suites)

1. **SSTP only** (old config, no `[wstp]`): WSTP port never opened
   (verified: only SSTP listener). `--no-default-features` builds an
   SSTP-only binary without the wstp dep tree.
2. **Combined** (`[server] enabled` default + `[wstp] enabled=true`):
   both listeners up; WSTP fetch PASS. WSTP task failure is logged
   and does not stop SSTP (isolation), but wstp *configuration*
   errors (bad key pair/users file) fail startup closed.
3. **WSTP-only** (`[server] enabled=false` + `[wstp] enabled=true`):
   only WSTP listener; SSTP TLS material not loaded; fetch PASS.
   Neither enabled is a config error.

Common `users.toml`: SSTP credentials and WSTP keys/grants coexist
per user. `enabled` (SSTP) and `disabled` (WSTP alias) unify as
`enabled && !disabled` (`sstp_authorized` in src/users.rs, applied in
MS-CHAPv2, PAP/Argon2id, PAP/saslauthd and debug-plaintext paths).
SSTP authorization rule: effectively-enabled AND (explicit `sstp`
grant OR any SSTP credential present OR no grants at all) — adding a
WSTP grant to an existing SSTP account must not lock it out
(regression-tested), while a WSTP-only account (grants without
`sstp`, no credential) is rejected by every SSTP mode. Claiming the
`sstp` grant without a mode-valid credential is a config error.
Admin CLI edits preserve SSTP fields (round-trip tested); SSTP
loader validates WSTP key formats/duplicates/grants.

## VXLAN performance candidate (adopted on this branch)

Cherry-picked from `research/usernet-perf` (`FlowTable` counters +
lazy expiry + never-reused generations + scratch-buffer reuse +
borrowed parse). Verified: 363 lib tests + vxlan_integration +
real-kernel-VTEP CI; real-traffic expiry test PASS (68 s).
Bench: insert 20,585ns→285ns, refresh 10,777ns→217ns at 4000 flows
(microbenchmark, not an end-to-end claim). Adoption beyond this
integration branch still needs separate review.

## Remaining BLOCKED / NOT RUN

- Real Kubernetes cluster (manifest validated as YAML only) — BLOCKED (no cluster).
- HAProxy interop — BLOCKED (Debian package deps unsatisfiable in this env); nginx + Caddy verified.
- Explicit upstream-proxy configuration API — BLOCKED upstream (env-only); `--proxy-required` gate mitigates silent bypass.
- Windows: GUI/Wintun/service — NOT RUN (out of scope this round); WSS/Polling/UDP on Windows exercised only via shared code + loopback WS fetch in CI.
- Linux TUN: PoC PASS for TCP (glibc, container, `research/usernet-perf` examples/tun_poc.rs); musl build of the C stack and UDP-over-TUN NOT RUN. Not in the integrated binary.
- SSTP: Windows real client, physical VTEP, independent iperf3 — BLOCKED (no equipment).
- Integrated-binary long soak: RUNNING (started 2026-12-15 evening,
  musl SHA `5ff1adf3…`, SSTP PAP + WSTP combined cycles; result to be
  recorded on completion — do not transfer pre-integration claims).

## Resume commands

```bash
git fetch origin && git checkout integration/sstp-wstp
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --all -- --check
cargo clippy --locked --all-targets --features wstp -- -D warnings
cargo test --locked --features wstp -- --skip idle_30min_tcp_still_works
cargo build --locked --release --target x86_64-unknown-linux-musl
./target/x86_64-unknown-linux-musl/release/sstp-usernet --help
gh workflow run ci.yml --ref integration/sstp-wstp
gh workflow run feature-check.yml --ref integration/sstp-wstp
gh workflow run windows-client.yml --ref integration/sstp-wstp
```
