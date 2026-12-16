# Next-candidate harnesses for Issues #5, #6, #7 (design only)

Status: 2026-12-16. These issues remain **next-candidate / open**. This
document defines isolated verification/test-harness work; it does not
change the current 24 h integrated soak target (binary `af7083ba…`,
frozen worktree `/home/makoto/sstp-soak24` at 07bfb0d, Cargo.lock
serde 1.0.230). No production security behavior is weakened. Full
24 h/4096 executions are not claimed here.

## #5 — 24 h single-process saslauthd + VXLAN soak

Goal: one long-running process exercising real saslauthd delegation and
the user-mode VXLAN data path, with the existing short feature-check
soaks as the baseline.

Harness outline:

- Build/use the feature-enabled binary (PAP/saslauthd + VXLAN) from a
  fixed commit; record SHA and worktree/lock.
- Isolated environment: real `saslauthd` (socket/PAM test setup, no
  shared host PAM changes), isolated VTEP/network namespace or the
  existing real-kernel VTEP test rig, and a controlled target. No
  changes to shared PAM/network/existing services.
- Single server process with `[auth] mode = "pap_saslauthd"` and the
  VXLAN section enabled; clients/SSTP/WSTP cycles as appropriate.
- Loop: authenticated sessions, internal/external TCP/UDP (and ICMP
  echo where applicable), reconnection, revocation/key reload if in
  scope; every N cycles sample RSS/FD/threads and log errors.
- End conditions: real elapsed >= 24 h (or an approved shorter
  milestone), exit rc=0, both/expected services cycling, fail=0,
  ports/resources released, serve ERROR count recorded, RSS/FD
  stable/no leak, binary/worktree/lock unchanged during the run.
- Evidence: console/evidence/serve logs, summary line, resource samples,
  per-cycle failures, environment setup, and a manifest distinguishing
  this soak from the PAP/WSTP 24 h soak and from CI short soaks.
- Baseline: feature-check real saslauthd interop, real kernel VXLAN
  VTEP, and 240 s short soaks PASS; the 24 s/24 h single-process run is
  the next step. Environment/setup may require approval/isolated
  equipment; if unavailable, record BLOCKED with the exact missing
  piece rather than weakening the test.

## #6 — 4096 global flow cap real-traffic test

Goal: exercise the global 4096 flow cap (and per-session 128, lazy
expiry, generation/ownership, cleanup) with real traffic, not only unit
logic.

Harness outline:

- Use the existing VXLAN VTEP integration harness/real-kernel VTEP rig
  in an isolated test network. The per-session cap is 128, so a single
  session cannot exhaust 4096; use N sessions/clients (e.g., 33+ with
  128 flows each, or the harness's configured sessions) to approach
  and exceed the global cap.
- Open 4096 distinct allowed flows (TCP and/or UDP; include multiple
  destinations/ports as appropriate), verify the 4097th/new flow is
  rejected/dropped without breaking existing flows, then let flows
  expire/close and verify capacity is recovered and new flows succeed.
- Include generation/ownership checks (no cross-session flow reuse),
  TTL/idle expiry, session teardown/resource release, and a negative
  case (spoofed/foreign flow) if covered by the harness.
- Resource limits: bounded clients/flows/sockets; do not consume
  unlimited test equipment; record counts, RSS/FD, drop/expiry counters,
  and the exact cap behavior.
- Evidence: real-traffic logs/counters, unit/expiry/128 baseline, and
  a clear statement that the 4096 real-traffic result is separate from
  unit-level cap logic. If the isolated rig/resources are unavailable,
  record BLOCKED with the missing piece.

## #7 — WARN teardown classification harness

Goal: distinguish normal session teardown from abnormal termination in
logs, without merely lowering the log level or hiding real errors.

Harness outline:

- Use fault-injection/test hooks (existing `fault-injection` feature or
  a test double) to drive: clean peer close, channel/queue closure,
  cancellation during shutdown, and abnormal errors/panics in base/
  runner/stack tasks.
- Assert the classification: expected/normal teardown at DEBUG/INFO
  with a reason/context; abnormal first failure at WARN/ERROR with the
  root cause and cascade marking; no silent downgrade; no secrets in
  logs; ERROR count remains meaningful.
- Add a regression test for the production log path (or a documented
  equivalent if log capture is test-only) and a fix plan that includes
  the reason/error detail, cascade/root-cause flags, and any test-only
  hooks kept out of release.
- Keep the current 24 h soak binary/worktree untouched; a production
  log-classification fix would create a new candidate binary requiring
  its own CI/soak validation. Until then, #7 remains next-candidate
  with the harness/design, not a claimed fix.
- Baseline: normal teardown WARNs observed with `serve.log` ERROR=0 in
  the 6 h/24 h soaks; the classification/harness is the next step.

## Common rules

- Isolated test equipment/environment; no shared host PAM/network/
  existing-service changes; no privileged production changes.
- Fixed binary/commit/worktree/Cargo.lock per soak; do not modify the
  current 24 h soak target; record CI-generated vs local-soak binary
  identity separately.
- Evidence preserved with manifests, SHAs, run IDs, and explicit
  PASS/BLOCKED/NOT RUN status. Unfinished items are not marked PASS.
- Security requirements (fail-closed, no secrets in logs, resource
  limits, non-privileged server) remain in force.