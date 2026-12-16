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

## 2026-12-16 update (current status; supersedes the 2026-12-15 header for status)

- CI at `390bdb3`: feature-check `49788144588` ALL 5 JOBS PASS; main CI `49788140152` ALL 7 JOBS PASS; feature-check `49788144588` ALL 5 JOBS PASS. Earlier main CI `49523556968` at `75e5cbc` was all 7 PASS.
- Integration HEAD `87ac407` (docs; harness fix `fbf8d9b`; product
  code/binaries unchanged from `5ae5120`);
  master origin `6e07ba2` (local `27817e0` has separate docs commits;
  do not merge/rewrite without approval); feature `ace9889`;
  experimental/wstp `50c676c`; research/usernet-perf `6c62f1e`;
  research/tun-udp `a2d899b`; research/tun-client-distribution
  `b80db1a` (design-only); research/next-candidate-harnesses `9848e78`
  (harness designs).
- Integrated musl `af7083ba…` is unchanged by the gated client-only
  bin/feature (rebuilt/verified). Client-only Linux musl
  `wstp-client` `8da1cb7c…`; Windows client artifact `87bbcb17…`
  (run 49785775997). Standalone WSTP musl current `7616030d…` (TUN
  UDP PoC); old remote-soak `e5f47081…` is a different binary. CI
  integrated artifact `de4e36f7…` is a distinct build variant.
- Windows transport matrix PASS: run `49785775997` (duplicate
  `49785775591` also success) at `5ae5120`, both jobs success,
  `TRANSPORT_MATRIX_FAIL=0`; covers ws/wss/polling/HTTPS polling/HTTP
  CONNECT/UDP ASSOCIATE/negative inner/outer/default CA/after-negatives/
  cleanup. Evidence:
  `/home/makoto/sstp-evidence-archive/20261216-windows-matrix/`
  (MANIFEST, win-run.log, logs, client exe). Earlier failures
  (missing `server.pem`; Windows `-subj` mangling) were test-harness
  issues fixed by `5ae5120`. This is not the Windows standard SSTP
  real-client test.
- Windows harness improvements (a77179d, fbf8d9b): UDP receive
  timeout, TCP timeouts, `tasklist` command-failure detection, and
  privilege/standard-user logging (`privilege.log`). First improved
  run 49815672218 failed only in cleanup because Git Bash/MSYS rewrote
  `/FI` to a path for native `tasklist`; all functional matrix checks
  had passed. Commit `fbf8d9b` uses `MSYS_NO_PATHCONV=1` (and
  `cmd /c` for whoami/net session). Final re-runs `49817380934` and
  `49817382476` are ALL-JOBS SUCCESS (matrix job
  `TRANSPORT_MATRIX_FAIL=0`, cleanup process check passes); raw log:
  run 49817382476, job windows-transport-matrix. Privilege:
  `PRIVILEGE=admin`, `STANDARD_USER_EXECUTION=not-verified` (admin
  runner) — standard-user execution remains NOT VERIFIED and is not
  claimed; the log's cosmetic `whoami /groups` line does not affect the
  admin determination (net session) or the matrix PASS. The original
  matrix PASS at 5ae5120 remains the product transport evidence; this
  is not the Windows standard SSTP real-client test (still NOT RUN).
- Research TUN PoC musl/UDP PASS (`research/tun-udp` a2d899b,
  `docs/tun-udp-verification.md`, `tests/tun-udp-poc.sh`):
  `tun_poc` `0a8de67c…`, WSTP `wstp-e0` `7616030d…`; TCP+UDP content
  match (`TUN_UDP_POC_OK`), server unprivileged/client NET_ADMIN only,
  cleanup verified, licenses documented. Not in the integrated binary;
  client-side research only. A formal client-only distribution design is
  on `research/tun-client-distribution` `b80db1a`
  (`docs/tun-client-distribution-design.md`): separate crate/dependency
  split, client-only privilege separation, license/NOTICE/SBOM,
  packaging, and acceptance; design-only, not built/merged, server and
  soak target untouched.
- Next-candidate harness designs (`research/next-candidate-harnesses`
  `9848e78`, `docs/next-candidate-harnesses.md`) for #5/#6/#7: isolated
  single-process saslauthd+VXLAN 24 h (or approved shorter milestone),
  real-traffic 4096 global-flow test across sessions, and WARN teardown
  fault-injection/regression plan. These are designs, not completed
  runs; they do not change the 24 h soak target/binary/worktree/lock.
- Build reproducibility: local default/`--bin` builds at 75e5cbc with
  the default CARGO_HOME = `af7083ba…`; CI artifact `de4e36f7…` is a
  distinct environment build (path remap alone insufficient:
  828ff59b/ef87402c). Do not transfer soak evidence between them.
- expect() classification: operator-local CLI/config (fail-closed),
  internal invariants, test-only; no network-reachable expect found in
  the reviewed SSTP/PPP/IP paths; the Windows missing-cert panic was
  operator-local and the test now preflights assets. Graceful errors
  are a post-candidate polish. The only credential-like binary string
  is the public RFC 2759 `clientPass` vector; no private-key blocks in
  tracked files or the integrated binary.
- Issues: #4 research PoC musl/TCP/UDP PASS (product TUN not included);
  formal client-only distribution design is on
  `research/tun-client-distribution` `b80db1a` (design-only);
  #5 24 h integrated soak RUNNING/partial with `af7083ba…`
  (88043/8804 cycles, fail=0, RSS 8056 kB, FD 11, threads 9 at
  23:16 JST; started 19:25 JST, frozen worktree
  `/home/makoto/sstp-soak24`), while real saslauthd/VXLAN
  single-process 24 h is NOT RUN (short feature-check soaks PASS);
  #6 4096 global cap real traffic NOT RUN (unit/expiry/per-session 128
  PASS); #7 WARN teardown classification observed (ERROR=0) but not
  fixed (post-candidate binary change); #8 Windows matrix PASS, Windows
  SSTP real client still NOT RUN. Harness/design branches:
  `research/next-candidate-harnesses` `9848e78` for #5/#6/#7 and
  `research/tun-client-distribution` `b80db1a` for #4; Windows harness
  fix `fbf8d9b` with re-run 49817380934 pending/recording.
- Super Crazy: banner/PAP tests pass; release rejects
  `pap_debug_plaintext` without the debug feature (rc=1); normal mode
  unaffected. Distribution: 189 tracked files, no private-key blocks,
  no real NT hashes/user secrets; the public `clientPass` vector is the
  only credential-like string; SBOM/audit valid; master worktree
  untracked `deploy/stage/`/`.deb` are not part of the integration
  release.
- Client commonization policy (next cycle, 2026-12-16): Linux/Windows
  WSTP clients keep common source/CLI/Cargo workspace; OS-specific code
  only via cfg; Linux TUN is a client-only optional feature; Windows TUN
  disabled for now but future-proof; some unused code/deps tolerated for
  maintainability; **server-side TUN dependency/privilege forbidden**;
  Linux musl static and Windows native maintained. Current 24 h soak
  unchanged; applies next cycle. Recorded in
  `docs/client-commonization-policy.md` and `AGENTS.md` §16; no
  implementation/build/soak change yet. Next step: design review/small
  PR on a dedicated branch with dependency-tree/build guardrails.
- Merge candidate: two-step reviewable merge (feature `ace9889` →
  master, then integration `5ae5120` → master), no squash; no master
  merge/tag/release/deployment. TUN UDP is on `research/tun-udp`,
  separate. The 24 h soak continues in the background; record it as
  RUNNING/partial until completion.
