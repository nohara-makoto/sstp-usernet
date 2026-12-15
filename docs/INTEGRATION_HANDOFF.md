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
| Integrated musl binary SHA-256 | `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c` (serde 1.0.230 lock; static-pie, PT_INTERP/DT_NEEDED absent verified locally + CI) |
| WSTP standalone musl SHA-256 | `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` |

## CI at integration HEAD (code-identical commits noted)

- Main CI run `49523556968` (at `18af983`): ALL 7 PASS (host+musl full
  regression incl. 30-min idle test, fault-injection, clippy x2,
  scratch container). Earlier dispatches: `49501854499` PASS at
  `e60b598` (pre-authz-fix code); `49496770425` FAILED only because
  the `engineioxide` dependency declaration had not been committed
  yet at dispatch time — not a code verdict, superseded by the two
  PASS runs above.
- Feature-check run `49523562974` (at `18af983`): ALL PASS (real
  saslauthd, real kernel VTEP, both short soaks).
- `cargo audit --deny warnings` rc=0 at `18af983` (serde yanked
  1.0.229 -> 1.0.230 lock bump; no advisories).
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

## Known minor issues

- WSTP CLI subcommands (standalone-derived) still use `expect()` for
  operator-supplied local file/argument errors (startup-time only;
  no network-reachable path). Graceful-error conversion is future work.
- Pre-existing WARN teardown logs on SSTP session end (see SSTP HANDOFF
  WARN classification; ERROR=0 in soaks).

## Remaining BLOCKED / NOT RUN

- Real Kubernetes: excluded from required completion conditions
  (2026-12-15 policy change); Docker/rootless-Podman OCI on a real
  host is the completion criterion instead. K8s-specific behaviour
  remains NOT RUN (manifest validated as YAML only). Real-host OCI
  verification on rd.aristowork.com: SSH access provisioned (sstpuser,
  key auth); integrated container server verified locally on that host.
  Test-environment policy (2026-12-15): local Podman/dev host is the
  primary regression + performance environment; rd.aristowork.com is
  for real-WAN interop (dev PC <-> remote, ~2 Mbps dev uplink —
  connectivity/stability/compat focus, no bulk perf over WAN).
  Local-only successes do not count as WAN interop PASS.
- HAProxy interop — BLOCKED (Debian package deps unsatisfiable in this env); nginx + Caddy verified.
- Explicit upstream-proxy configuration API — BLOCKED upstream (env-only); `--proxy-required` gate mitigates silent bypass.
- Windows: GUI/Wintun/service — NOT RUN (out of scope this round); WSS/Polling/UDP on Windows exercised only via shared code + loopback WS fetch in CI.
- Linux TUN: PoC PASS for TCP (glibc, container, `research/usernet-perf` examples/tun_poc.rs); musl build of the C stack and UDP-over-TUN NOT RUN. Not in the integrated binary.
- SSTP: Windows real client, physical VTEP, independent iperf3 — BLOCKED (no equipment).
- Integrated-binary long soak: attempt 1 was INVALIDATED at 2382s by an
  operator-side Cargo.lock change (serde yanked bump) disturbing the
  harness's `cargo test --locked` cycles (server itself clean:
  1497 SSTP + 14980 WSTP cycles ok before abort). Attempt 2 on the
  final binary (SHA `af7083ba…`, HEAD `18af983` code): **PASS** —
  wstp_ok=23030, sstp_ok=2303, fail=0, real elapsed 3601s,
  RSS 11344–12280 kB, FD=11 constant, threads 7–8, exit rc=0,
  both ports released. Evidence:
  `/home/makoto/sstp-evidence-archive/20261215-final-8595eb1/integrated-soak-attempt2/`.
  Do not transfer pre-integration soak claims to this binary.
- **6-hour integrated soak PASS** (same binary SHA `af7083ba…`):
  wstp_ok=138607, sstp_ok=13860, fail=0, real elapsed 21601s,
  RSS 11384→12276 kB, FD=11 constant, threads 7–8, serve ERROR=0,
  exit rc=0, both ports released. Evidence:
  `/home/makoto/sstp-evidence-archive/20261215-final-8595eb1/integrated-soak-6h/`.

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
