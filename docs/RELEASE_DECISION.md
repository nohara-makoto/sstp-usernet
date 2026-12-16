# Release decision (integration candidate, 2026-12-16)

Prepared for the project owner's morning review. This document does
**not** create a release, tag, or deployment. It records the technical
state of the integration candidate and the remaining gates.

## Recommendation: CONDITIONAL GO for a *pre-release* candidate

The integrated product (SSTP + PAP/VXLAN features + WSTP sidecar) is
ready to be published as an **experimental release candidate** for
further field testing. It is **not** recommended for production
deployment yet (see blockers/conditions below). Formal release and
master merge remain the project owner's decision.

## Candidate identity

| Item | Value |
|---|---|
| Integration branch | `integration/sstp-wstp` |
| Code commit (CI-verified) | `5ae5120` (Windows cert preflight/config fix; integrated Rust binary code identical to `18af983`/`75e5cbc`; the client-only bin is gated and does not change the integrated hash) |
| Integrated musl binary SHA-256 | `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c` (unchanged; 6 h/24 h soak binary) |
| Standalone wstp musl SHA-256 (current) | `7616030d072fdb9550ba80c28c2366d22a0c4ad781267dd5b514de391f1837d9` (TUN UDP PoC); the old remote-soak binary `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` is a different binary |
| Client-only Linux musl `wstp-client` | `8da1cb7cbc70ac9814610020600eb4511d48328d9ed990c05fd2a92c17d09b9e` |
| Windows client artifact `wstp-client.exe` | `87bbcb17104c6c30e45f2cfd42b7e2fc7142d4a65ca72c78203d2aff8455ef95` (CI run 49785775997) |
| Research TUN PoC musl `tun_poc` | `0a8de67c797c3bcbd192cf686da2f2d33d74579169a82b61b79db924412c49c3` (research/tun-udp a2d899b) |
| CI integrated artifact (run 49659084995, 75e5cbc) | `de4e36f730d17b5aec9da87930e39ddcfaddab98a7b15bde803ee6f3aa15df34` (distinct CI build variant; see reproducibility) |
| Reproducibility | Local clean rebuild at 75e5cbc (default build and `--bin`, default CARGO_HOME) reproduces `af7083ba…`. The CI artifact `de4e36f7…` differs due to the CI runner environment (paths/musl-tools/linker), not source/lock/features; path remap alone does not reproduce it (828ff59b/ef87402c). Scope: af7083ba = local/soak; de4e36f7 = CI variant; do not transfer soak evidence. PT_INTERP/DT_NEEDED absent. |

Rebuild procedure (third-party check; default build, also reproducible
with `--bin sstp-usernet`):

```bash
tar --exclude=target --exclude=.git -cf - . | tar -xf - -C /tmp/cleanbuild-test
cd /tmp/cleanbuild-test
cargo build --locked --release --target x86_64-unknown-linux-musl
sha256sum target/x86_64-unknown-linux-musl/release/sstp-usernet
# expect af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c
```

Environment used for that check: rustc/cargo 1.100.1 (rust-toolchain.toml),
x86_64 Linux host, default CARGO_HOME, `CARGO_BUILD_JOBS=2` (jobs do not
affect output). This reproduces the local/soak binary `af7083ba…`.
The CI artifact `de4e36f7…` (run 49659084995, 75e5cbc) is a distinct
build: the same source/lock/toolchain but the CI runner environment
(absolute paths, installed musl-tools/linker/binutils) differs. Path
remap alone produced 828ff59b…/ef87402c…, so exact CI-artifact
reproduction requires matching the CI image/toolchain/linker/paths (or a
fixed container build); otherwise label the hash environment-specific.
The 6 h/24 h soak evidence applies to `af7083ba…` only; do not transfer
it to `de4e36f7…`. Note: the binary contains the public RFC 2759 test
string `clientPass` inside phase0-selftest vector labels — a published
test vector, not a credential.

## Verification evidence (this candidate)

- Main CI `49523556968` (at dispatch HEAD `75e5cbc`, code = `18af983`):
  all 7 jobs PASS — fmt, clippy×2, host+musl full regression
  (incl. 30-min idle TCP test), fault-injection, musl static verify,
  scratch-container TLS.
- Feature-check `49523562974`: all PASS — real saslauthd, real kernel
  VXLAN VTEP, both 240 s short soaks (MS-CHAPv2 and feature-enabled).
- Windows client CI `49497576864` / `49513146708`: native build,
  wstp unit tests, key-management smoke, loopback serve+socks fetch,
  artifact uploaded. (WSS/Polling/UDP-on-Windows matrix: NOT RUN — issue #8.)
- Integrated 6 h soak (binary `af7083ba…`): wstp_ok=138607,
  sstp_ok=13860, fail=0, real elapsed 21601 s, RSS 11384→12276 kB
  (plateau after warmup), FD=11 constant, threads 7–8, exit rc=0,
  both ports released, serve.log ERROR=0. Evidence:
  `/home/makoto/sstp-evidence-archive/20261215-final-8595eb1/integrated-soak-6h/`
  (dev-host copy; hashes in MANIFEST.txt).
- Remote-host OCI interop (rd.aristowork.com, rootless Podman,
  cap-drop ALL, read-only, non-root): integrated server container
  verified (SSTP listener + WSTP fetch through relay). HAProxy
  (passthrough + HTTP polling) PASS; Caddy PASS (local rig);
  sslh demux PASS (local rig). Direct WAN to the remote host:
  **BLOCKED** — cloud firewall drops inbound ports ≥18085
  (connect timeouts observed; no host firewall changes made).
  Remote-host-internal Soak (43813 cycles, standalone wstp binary,
  evidence preserved) is **not** WAN evidence.
- Dependency audit: `cargo audit --deny warnings` rc=0
  (serde yanked 1.0.229→1.0.230). SBOM: `docs/INTEGRATION_SBOM.json`
  (283 components). Licenses/NOTICE: `docs/wstp-e0/LICENSES.md`, `NOTICE`.

## Conditions / blockers before a *production* release

1. **Real WAN interop not demonstrated** (cloud firewall blocks the
   test ports; no inbound-port change was made without approval).
2. **Windows SSTP real client** with the integrated server — NOT RUN
   (no Windows machine; sstpc on the Linux test host is blocked by
   `/dev/ppp` permissions for the unprivileged user — see Issue #5
   context in SSTP HANDOFF).
3. **Integrated-binary soak at production durations** (24 h class)
   and **real saslauthd / VXLAN single-process long soaks** — NOT RUN.
4. **Real Kubernetes** — excluded from required conditions by
   2026-12-15 policy; manifest is YAML-validated only.

None of the above blocks an *experimental* candidate publication;
all of them block a production/trusted release claim.

## Merge recommendation (for the owner's decision)

Two-step merge keeps reviewable units:

1. `feature/pap-saslauthd-vxlan` (`ace9889`) → master
   (PAP/Argon2id/saslauthd/VXLAN; already CI-verified standalone,
   main CI run `49443102415` at product code `8595eb1`).
2. `integration/sstp-wstp` (this branch) → master
   (workspace merge of master docs, WSTP crate, unified users/config,
   VXLAN performance candidate).

`git diff --stat master...integration/sstp-wstp` is the full
candidate delta; expect conflicts only in docs (AGENDA/AGENTS
headers) and `Cargo.lock` (regenerate with `cargo build --locked`
after merge). Do not squash the integration history away — the
per-branch CI evidence chains are referenced from HANDOFFs.

## Open issues (GitHub #1–#8 at writing)

- #1 Explicit proxy API (upstream BLOCKED, env-only workaround) — non-blocking for candidate.
- #2 HAProxy — CLOSED (verified).
- #3 Kubernetes — CLOSED as policy-excluded (not verified).
- #4 TUN musl/UDP — open, post-candidate.
- #5 saslauthd/VXLAN single-process long soak — open, post-candidate.
- #6 T42 4096 global cap real-traffic — open (128/session + expiry verified).
- #7 WARN teardown log wording — open (observability; product frozen at `8595eb1` for SSTP side).
- #8 Windows transport matrix — open (WS verified; WSS/Polling/UDP on Windows runner pending).

## 2026-12-16 addendum (current status; supersedes the issue list above)

See `RELEASE_ADDENDUM_20261216.md` for full evidence. Summary:

- **CI at `390bdb3`**: main `49788140152` 7/7 PASS; feature-check `49788144588` 5/5 PASS.
- **Windows transport matrix PASS**: run `49785775997` (duplicate
  `49785775591` also success) at `5ae5120`, both jobs success,
  `TRANSPORT_MATRIX_FAIL=0`; covers ws/wss/polling/HTTPS polling/HTTP
  CONNECT/UDP ASSOCIATE/negative inner/outer/default CA/after-negatives/
  cleanup. Evidence:
  `/home/makoto/sstp-evidence-archive/20261216-windows-matrix/`
  (MANIFEST, win-run.log, logs, client exe SHA `87bbcb17…`). Earlier
  failures were test-harness certificate generation (missing
  `server.pem`; Windows `-subj` mangling), fixed by `5ae5120`. This is
  not the Windows standard SSTP real-client test.
- **Client-only `wstp-client`**: Linux musl SHA `8da1cb7c…`, Windows
  artifact `87bbcb17…`; gated feature/bin, rejects `serve`, integrated
  binary unchanged at `af7083ba…`.
- **Research TUN PoC**: `research/tun-udp` a2d899b, musl `tun_poc`
  `0a8de67c…`, WSTP `wstp-e0` `7616030d…`, TCP+UDP content match PASS
  (`TUN_UDP_POC_OK`), server unprivileged/client NET_ADMIN only,
  cleanup verified, licenses documented. Not in the integrated binary;
  client-side research only.
- **Build reproducibility**: local default/`--bin` builds at 75e5cbc =
  `af7083ba…`; CI artifact `de4e36f7…` is a distinct environment build
  (path remap alone insufficient: 828ff59b/ef87402c). Do not transfer
  soak evidence between them.
- **expect() classification**: operator-local CLI/config (fail-closed),
  internal invariants, test-only; no network-reachable expect found in
  the reviewed SSTP/PPP/IP paths; the Windows missing-cert panic was
  operator-local and is preflighted by the test. Graceful errors are a
  post-candidate polish. The only credential-like binary string is the
  public RFC 2759 `clientPass` vector; no private-key blocks in tracked
  files or the integrated binary.
- **Issue status**: #4 research PoC musl/TCP/UDP PASS (product TUN not
  included); #5 24 h integrated soak RUNNING/partial with `af7083ba…`
  (26109/2610 cycles, fail=0, RSS ~7992 kB, FD 11, threads 9 at
  20:36 JST; started 19:25 JST, frozen worktree), while real
  saslauthd/VXLAN single-process 24 h is NOT RUN (short feature-check
  soaks PASS); #6 4096 global cap real traffic NOT RUN (unit/expiry/
  per-session 128 PASS); #7 WARN teardown classification observed
  (ERROR=0) but not fixed (post-candidate binary change); #8 Windows
  matrix PASS, Windows SSTP real client still NOT RUN.
- **Super Crazy**: banner verbatim test passes, PAP flag test passes,
  release rejects `pap_debug_plaintext` without the debug feature (rc=1),
  normal mode unaffected. Distribution scan: 189 tracked files, no
  private-key blocks, no real NT hashes/user secrets; the only
  credential-like string is the public `clientPass` vector; SBOM/audit
  remain valid. Master worktree untracked `deploy/stage/`/`.deb` are not
  part of the integration release.
- **Merge candidate**: two-step reviewable merge (feature `ace9889` →
  master, then integration `5ae5120` → master), no squash; no master
  merge/tag/release/deployment performed. TUN UDP is on
  `research/tun-udp`, separate.
