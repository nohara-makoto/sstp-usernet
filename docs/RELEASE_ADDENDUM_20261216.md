# Release addendum — 2026-12-16 (integration candidate, not a release)

This addendum supplements `RELEASE_DECISION.md`. It records the
2026-12-16 work: Windows transport matrix PASS, client-only binary,
research TUN PoC musl/UDP PASS, build-reproducibility investigation,
expect() classification, issue status, the running 24 h soak, and
distribution/Super Crazy checks. It does not create a release, tag, or
deployment. Formal release/master merge remain the project owner's
decision.

## Recommendation update

Still **CONDITIONAL GO for an experimental pre-release candidate** and
**NO-GO for production/trusted release**. The new evidence improves the
candidate but does not close the production blockers: real WAN interop
(BLOCKED by the cloud firewall), Windows standard SSTP real client
(NOT RUN), real saslauthd/VXLAN single-process 24 h soak (NOT RUN),
4096-global-flow real traffic (NOT RUN), and real Kubernetes (excluded
from required conditions by policy; NOT RUN). The Windows transport
matrix PASS is a client/harness test on a Windows runner; it is not a
Windows standard SSTP client test with the integrated server.

## Heads and artifacts at this addendum

| Item | Value |
|---|---|
| Integration HEAD | `87ac407` (docs; harness fix `fbf8d9b`; product code/binaries unchanged from `5ae5120`) |
| master (origin) | `6e07ba2` (local master `27817e0` has separate docs commits; do not merge/rewrite without approval) |
| SSTP feature (frozen) | `ace9889` (product code `8595eb1`) |
| experimental/wstp | `50c676c` |
| research/usernet-perf | `6c62f1e` |
| research/tun-udp | `a2d899b` (new branch; TUN musl/UDP verification) |
| research/tun-client-distribution | `b80db1a` (design-only; formal client TUN distribution) |
| research/next-candidate-harnesses | `9848e78` (harness designs for #5/#6/#7) |
| Integrated musl `sstp-usernet` | `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c` (unchanged by the client-only bin/feature; 6 h/24 h soak binary) |
| Client-only Linux musl `wstp-client` | `8da1cb7cbc70ac9814610020600eb4511d48328d9ed990c05fd2a92c17d09b9e` |
| Windows client artifact `wstp-client.exe` | `87bbcb17104c6c30e45f2cfd42b7e2fc7142d4a65ca72c78203d2aff8455ef95` (CI run 49785775997) |
| Standalone WSTP musl `wstp-e0` (current) | `7616030d072fdb9550ba80c28c2366d22a0c4ad781267dd5b514de391f1837d9` (used by TUN UDP PoC) |
| Standalone WSTP musl `wstp-e0` (old remote soak) | `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` (different binary; do not transfer evidence) |
| CI integrated artifact (run 49659084995, 75e5cbc) | `de4e36f730d17b5aec9da87930e39ddcfaddab98a7b15bde803ee6f3aa15df34` (distinct CI build variant; see reproducibility) |

The client-only Linux bin was built with
`--features engineio-client,client-bin`; the server/integrated builds do
not enable `client-bin`. The integrated binary hash remained `af7083ba…`
after adding the gated client module/bin and rebuilding (verified).

## Windows transport matrix — PASS

Run `49785775997` (push-triggered; duplicate dispatch run
`49785775591` also success) at `5ae5120`, both jobs success. The matrix
covers plaintext WebSocket, WSS, plaintext HTTP long polling, HTTPS long
polling, HTTP CONNECT over HTTPS polling, SOCKS5 UDP ASSOCIATE over TLS
WebSocket, negative unregistered-inner-key, negative wrong outer CA,
negative default-CA rejection, server health after negatives, and
port/process cleanup. Result line: `TRANSPORT_MATRIX_FAIL=0`.

Evidence:
`/home/makoto/sstp-evidence-archive/20261216-windows-matrix/`
(`MANIFEST.txt`, `win-run.log`, `logs/`, `client/wstp-client.exe`).
Earlier failures were test-harness issues, not product failures:
run `49781168865` (cf3481a) could not find `server.pem` because openssl
errors were suppressed; run `49783296232` (bf42afc) had Windows openssl
mangle a leading slash in `-subj` (`C:/Program Files/Git/CN=...`).
Commit `5ae5120` uses explicit cert config files (no `-subj`) plus the
asset preflight. The `windows-client` job (build, unit tests,
client-only serve rejection, key mgmt, loopback fetch) also passes.

## Client-only distribution

- New gated `wstp-client` bin (Linux musl static, SHA above) and Windows
  artifact. It rejects `serve`, supports genkey/pubkey/admin,
  SOCKS5, HTTP CONNECT, and connects/echo; the Linux matrix-adapted run
  passes all transports/negatives/cleanup with the musl client.
- The client-only code is gated behind the `client-bin` feature and a
  separate bin; the integrated/server build does not compile it, and the
  integrated binary hash is unchanged. `wstp-e0` remains the standalone
  server/client binary.
- This does not add server-side TUN or change the unprivileged server
  requirement. A client-only TUN artifact would remain a separate,
  explicitly privileged research/tooling binary (see TUN section).

## Research TUN PoC — musl static + UDP-over-TUN PASS

Branch `research/tun-udp` at `a2d899b`, doc
`docs/tun-udp-verification.md`, script `tests/tun-udp-poc.sh`.

- musl static `tun_poc` SHA-256
  `0a8de67c797c3bcbd192cf686da2f2d33d74579169a82b61b79db924412c49c3`;
  current standalone WSTP musl `wstp-e0` SHA-256
  `7616030d072fdb9550ba80c28c2366d22a0c4ad781267dd5b514de391f1837d9`.
- Isolated Podman test: server/target unprivileged (cap-drop ALL,
  no-new-privileges, read-only); client only gets `NET_ADMIN` and
  `/dev/net/tun`. TCP fetch (`tun-poc-ok`) and UDP echo
  (`UDP_REPLY tun-udp-ok`) both match; final `TUN_UDP_POC_OK`.
- Cleanup verified (no leftover containers/networks). Licenses:
  tun2socks 0.1.12 MIT (bundled impl MIT), tun 0.8.17 WTFPL, bundled
  lwip/hev-task-system/yaml/wintun permissive (wintun Windows-only);
  full tree in `Cargo.lock`.
- This is a client-side research PoC, not a product feature. The
  integrated SSTP binary does not include TUN and remains unprivileged
  on the server. The PoC does not change routes itself (the test adds an
  isolated `/32`); real deployment needs operator-managed routing.
  Limitations: IPv4 test scope, simple echo/boundary UDP (no NAT/
  performance/concurrency claim), no TAP/L2/generic IP protocols.

## Build reproducibility / artifact identity

- At commit `75e5cbc` (same source/lock/toolchain 1.100.1 as the CI
  artifact), a clean local default build (`cargo build --release
  --target x86_64-unknown-linux-musl`, no `--bin`) and a `--bin`
  build both reproduce `af7083ba…` with the default CARGO_HOME. The
  `--bin` vs default unit graph is not the cause.
- The CI artifact from run `49659084995` (`de4e36f7…`) is a distinct
  build. Path-remap builds produced `828ff59b…` (with `--bin`/remap)
  and `ef87402c…` (default, alternate CARGO_HOME), so a single path
  remap does not reproduce it. The remaining difference is the CI
  runner environment (runner image, installed musl-tools/linker/binutils
  and absolute paths), not the source/lock/features.
- Scope: `af7083ba…` is the local/soak binary (6 h and the running
  24 h soak); `de4e36f7…` is the CI build variant (CI jobs PASS, no
  long soak). They must not be used as each other's soak evidence. To
  reproduce `de4e36f7…` bit-for-bit, match the CI image/toolchain/linker/
  paths (or use a fixed container build); otherwise record the hash as
  environment-specific. The documented host rebuild reproduces
  `af7083ba…`; the CI artifact is labeled as the CI-path build.
- This is a build-environment/reproducibility finding, not a functional
  difference; no behavioral change is claimed between the two.

## expect()/panic classification

- `src` has 307 and `wstp/src` 54 `expect`/`unwrap` matches including
  `#[cfg(test)]` modules. Production-relevant categories:
  1. Operator-local CLI/config input (file paths, addresses, CIDR,
     key files, users file): fail-closed (nonzero exit/panic), no
     network reachability. The Windows matrix exposed an operator-local
     panic when `--outer-tls-cert` was missing; the test harness now
     preflights the assets. Graceful error conversion is a
     post-candidate polish, not a security relaxation.
  2. Internal invariants (e.g., HMAC key construction, bounded-queue
     test asserts, config resolution after validation): not reachable
     with validated external input; fail-closed if violated.
  3. Test-only unwraps/expects: not production paths.
- No network-reachable expect was found in the reviewed SSTP/PPP/IP
  packet/data paths; those use checked/try_into/checked APIs. The
  `clientPass` string in the binary is the public RFC 2759 test vector
  used by phase0-selftest, not a credential. Tracked files: 189, no
  private-key blocks, no real NT hashes/user secrets (example
  placeholders only); the integrated binary has 0 private-key blocks.
  CI/research test logs and keys are dummy/test material.

## Issue status after this work

- #4 Linux TUN: research PoC musl static TCP+UDP PASS
  (`research/tun-udp` a2d899b). Integrated product TUN still not
  included/not a product feature. A formal client-only distribution
  design (dependency/workspace split, client-only privilege separation,
  license/NOTICE/SBOM, packaging, acceptance) is on branch
  `research/tun-client-distribution` at `b80db1a`
  (`docs/tun-client-distribution-design.md`); it is design-only, not
  built/merged, and does not change the server or the soak target.
- #5 Long soak: 24 h integrated soak (SSTP PAP + WSTP) is RUNNING with
  `af7083ba…` (started 19:25 JST, 86400 s, frozen worktree
  `/home/makoto/sstp-soak24` at 07bfb0d). At 23:16 JST:
  88043 WSTP / 8804 SSTP cycles, fail=0, RSS 8056 kB, FD 11,
  threads 9. Partial/RUNNING at reporting time; the harness/binary are
  fixed and the process continues. Real saslauthd/VXLAN single-process
  24 h soak: NOT RUN (feature-check real saslauthd/VXLAN and 240 s
  short soaks PASS; a 24 h single-process harness/setup was not
  available without environment changes). A harness/design for the
  isolated single-process soak is on branch
  `research/next-candidate-harnesses` at `9848e78`
  (`docs/next-candidate-harnesses.md`).
- #6 T42 4096 global flow cap: real-traffic 4096 test NOT RUN.
  Unit cap logic, lazy expiry, per-session 128 cap, and real-traffic
  expiry (68 s) PASS; filling 4096 real flows across sessions was not
  attempted. The same `research/next-candidate-harnesses` doc defines
  an isolated real-traffic 4096 harness (multiple sessions, since the
  per-session cap is 128), including 4097th drop, expiry/recovery,
  generation/ownership and resource release.
- #7 WARN teardown logs: observed normal-teardown WARNs with
  `serve.log` ERROR=0; root-cause/cascade classification exists for
  base tasks but the shutdown path still logs generic errors. A proper
  reason-classified fix is a post-candidate binary change (not applied,
  to preserve the 24 h soak binary identity). Not claimed fixed. The
  next-candidate harness doc covers fault-injection coverage and a
  regression test plan.
- #8 Windows transport matrix: PASS (run 49785775997 at 5ae5120) for
  the WSTP client/harness, including UDP/negative/cleanup. Windows
  standard SSTP real client with the integrated server remains NOT RUN
  (no Windows machine; sstpc blocked by `/dev/ppp` permissions on the
  Linux host). Do not conflate the matrix with the real SSTP client.
  The harness was then improved (UDP receive timeout, process-check
  command failure detection, privilege logging); the first improved
  run 49815672218 (a77179d) failed only in the cleanup process check
  because Git Bash/MSYS rewrote `/FI` to a path for native `tasklist`;
  the functional matrix had passed. Commit `fbf8d9b` fixes the
  invocation (`MSYS_NO_PATHCONV=1` for `tasklist`/`cmd /c`); final
  re-runs `49817380934`/`49817382476` at `fbf8d9b` are ALL-jobs
  success (`TRANSPORT_MATRIX_FAIL=0`). Privilege: `PRIVILEGE=admin`,
  `STANDARD_USER_EXECUTION=not-verified` — standard-user execution
  remains NOT VERIFIED (admin runner), not claimed.

## Windows harness improvements and re-run (a77179d, fbf8d9b)

The matrix script was extended with: a UDP ASSOCIATE receive timeout
(fail fast instead of blocking), TCP SOCKS5/read timeouts, a Windows
process check via `tasklist` that distinguishes "command failed" from
"process remains", and recorded privilege/standard-user evidence
(`privilege.log`: whoami/groups, `net session`, admin vs standard
execution; GitHub-hosted runners are admin, so standard-user execution
is recorded as not-verified there, not claimed).

First improved run `49815672218` at `a77179d`: the functional matrix
passed (all negative tests PASS, port cleanup OK) but the job failed
in the cleanup process check with
`PROCESS_CHECK_COMMAND_FAILED tasklist ...: ERROR: Invalid argument/option
- 'C:/Program Files/Git/FI'` — MSYS2 path conversion rewrote the native
`/FI` switch to a Windows path. This is a harness invocation bug, not a
product failure. Commit `fbf8d9b` prefixes the native commands with
`MSYS_NO_PATHCONV=1` (and uses `cmd /c` for `whoami`/`net session`).

Final re-run at `fbf8d9b`: runs `49817380934` and `49817382476`
(both triggered after the fix) completed with ALL jobs success —
`windows-client` and `windows-transport-matrix`; the matrix job ends
with `TRANSPORT_MATRIX_FAIL=0` and the cleanup process check passes.
Raw log: run `49817382476`, job `windows-transport-matrix`.

Privilege limitation (maintained, not claimed): the runner records
`PRIVILEGE=admin` and `STANDARD_USER_EXECUTION=not-verified` (the
GitHub-hosted runner is an administrator). Standard-user execution is
therefore NOT VERIFIED; a dedicated standard-user runner/job would be
required. The captured privilege log also shows a cosmetic
`whoami /groups` line from the logging block; the admin determination
uses `net session` and is unaffected, and the matrix PASS does not
depend on that line.

The original matrix PASS at `5ae5120` remains the product transport
evidence; the re-run validates the harness fixes. The Windows standard
SSTP real client remains NOT RUN (no Windows machine; sstpc blocked by
`/dev/ppp` permissions on the Linux host); this is not that test.

## Next-candidate harness designs (#5/#6/#7) and TUN client design branch

Branch `research/next-candidate-harnesses` at `9848e78`,
`docs/next-candidate-harnesses.md`, defines isolated harnesses (no
changes to the 24 h soak target/binary/worktree/Cargo.lock):

- #5: single-process 24 h (or approved shorter milestone) soak with
  real saslauthd in an isolated environment and the real-kernel VXLAN
  VTEP rig, fixed binary/worktree/lock, resource sampling, exit/port/
  ERROR evidence; explicit BLOCKED if the isolated equipment is
  unavailable. Baseline: feature-check real saslauthd/VXLAN and 240 s
  short soaks PASS.
- #6: real-traffic 4096-global-flow test using the VXLAN VTEP rig and
  multiple sessions (per-session cap is 128), verifying the 4097th
  drop, expiry/recovery, generation/ownership, teardown/resource
  release, and bounded resources. Baseline: unit/expiry/per-session 128
  PASS.
- #7: fault-injection/test-double coverage for clean close, channel
  closure, cancellation, and abnormal errors/panics, asserting
  expected teardown vs abnormal WARN/ERROR classification, no log-level
  hiding, no secrets, and a meaningful ERROR count. The production fix
  would be a separate candidate binary with its own CI/soak validation.

Issue comments were added to #4 (PoC acceptance met; formal
distribution design branch), #5/#6/#7 (baselines + harness design +
NOT RUN/next-candidate status). These are design/harness steps, not
claims of the unfinished long runs.

Branch `research/tun-client-distribution` at `b80db1a`,
`docs/tun-client-distribution-design.md`, defines the formal client-only
TUN distribution (separate `tun-client` crate with optional TUN
dependencies, server/TUN dependency-tree and binary-hash checks,
client-only `CAP_NET_ADMIN`/`/dev/net/tun` with no server privilege,
route/sysctl/firewall changes left to the operator, license/NOTICE and
a separate client-only SBOM, musl static packaging, and acceptance
tests). It is design-only: not built/merged, and the integrated server
binary and soak target are untouched. The research PoC (`a2d899b`)
remains the baseline evidence; product TUN integration still requires a
separate approval/merge decision.

## 24 h soak status (RUNNING/partial at reporting)

- Binary `af7083ba…`, frozen worktree `/home/makoto/sstp-soak24`
  (07bfb0d + copied binary), 86400 s, started 2026-12-16 19:25 JST.
- Latest: 26109 WSTP / 2610 SSTP cycles, fail=0, RSS ~7992 kB,
  FD 11, threads 9. Evidence: `/home/makoto/sstp-soak24/console.log`
  and `/home/makoto/sstp-soak-results/integrated-<ts>/`.
- The soak is not complete at reporting time; record it as RUNNING/
  partial, not PASS/FAIL. It continues in the background. The new
  client-only/docs commits do not modify the frozen soak binary or
  worktree.

## Distribution / Super Crazy / merge candidate checks

- Distribution scan: 189 tracked integration files; no private-key
  blocks in tracked files or the integrated binary (0); no real
  `nt_hash`/user secrets in tracked TOML (placeholders only); the only
  credential-like binary string is the public RFC 2759 `clientPass`
  test vector (not a secret). SBOM 283 components / `cargo audit
  --deny warnings` rc=0 remain valid; the client-only bin adds no new
  dependencies. The research TUN PoC adds tun2socks/tun only in the
  research tree (licenses documented). The master worktree untracked
  `deploy/stage/` and `.deb` are not part of the integration release.
- Super Crazy: verbatim banner test passes; PAP super-crazy flag test
  passes; release build rejects `pap_debug_plaintext` without the debug
  feature (rc=1, clear error); normal mode non-interference (24 h soak
  PAP cycles and the suite). The flag/banner remain exactly as approved.
- Merge candidate: two-step reviewable merge
  (`feature/pap-saslauthd-vxlan` ace9889 → master, then
  `integration/sstp-wstp` 5ae5120 → master), no squash, regenerate
  Cargo.lock if needed. No master merge, tag, release, or deployment
  performed. The TUN UDP work is on `research/tun-udp`, separate from
  the integration release candidate.
## CI at 390bdb3 (2026-12-16)

- feature-check `49788144588` at `390bdb3`: **ALL 5 jobs PASS**
  (feature-enabled 240 s soak, fmt/clippy/unit+pap+saslauthd, short
  soak, real kernel VXLAN VTEP interop, real saslauthd interop).
- main CI `49788140152` at `390bdb3`: **ALL 7 JOBS PASS**
  (fault-injection, rustfmt, release musl static build/verify,
  tests host/gnu, tests musl, clippy default+fault-injection,
  non-privileged scratch container). Earlier main CI
  `49523556968` at `75e5cbc` was all 7 PASS. The code/binary changes
  since 75e5cbc are the gated client-only bin/feature and docs; the
  integrated binary remains `af7083ba…`.
