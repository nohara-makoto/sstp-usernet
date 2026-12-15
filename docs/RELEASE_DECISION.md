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
| Code commit (CI-verified) | `75e5cbc` (docs-only commits after; binary code identical to `18af983`) |
| Integrated musl binary SHA-256 | `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c` |
| Standalone wstp musl SHA-256 | `e5f470815496abf3920a2c19e85607697eac0df55d6013c4888a06dc432d0c0f` |
| Reproducibility | Clean-copy rebuild in a different directory reproduced `af7083ba…` bit-for-bit (rustc 1.100.1, locked deps, `--release --target x86_64-unknown-linux-musl`). PT_INTERP and DT_NEEDED absent (verified locally and in CI). |

Rebuild procedure (third-party check):

```bash
tar --exclude=target --exclude=.git -cf - . | tar -xf - -C /tmp/cleanbuild-test
cd /tmp/cleanbuild-test
cargo build --locked --release --target x86_64-unknown-linux-musl --bin sstp-usernet
sha256sum target/x86_64-unknown-linux-musl/release/sstp-usernet
# expect af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c
```

Environment used for that check: rustc/cargo 1.100.1 (rust-toolchain.toml),
x86_64 Linux host, `CARGO_BUILD_JOBS=2` (jobs do not affect output).
Note: the binary contains the public RFC 2759 test string
`clientPass` inside phase0-selftest vector labels — a published test
vector, not a credential.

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
