# R26 P6 — Independent regression / CI / TUN prep status (2026-12-19)

Status: independent regression work continued. No master integration, tag,
Release, production, new 24 h soak, wire change, or host route/DNS/firewall
change. R25 HEAD `5165bf9`, product candidate `fc1cce9`, and all prior
manifests/evidence preserved. No auth/ACL/Crypto Binding/privilege weakening.

## 1. CI verification

- `50478325745` (fc1cce9, R25 product/tests/docs) — **success**.
- `50478468663` (5165bf9, R25 manifest/report/P6 addendum) — **success**.
- R24: `50465388512` (389977b) success, `50465714072` (60515c2) success.
- Base: `50453429908` (3f2fc26) success.
- No new CI is required for design-only R26 docs/PoC until a product commit
  is made; any product change will trigger a new run and be recorded.

## 2. SSTP baseline preservation

- R25 SSTP matrix on the R25 root binaries: **846/846 PASS, 0 fail,
  0 status_mismatch, 0 missing_reconciled** (client RSS 21 MB / server RSS
  93 MB / FDs 28/27), evidence in `/home/makoto/build/tmp/r25_sstp_matrix`.
- `git diff fc1cce9 HEAD -- src/ client/src/` is empty for the SSTP data
  path (R25 changes are WSTP/test/docs only). The R26 design/PoC does not
  modify the production SSTP data path.
- The SSTP baseline is preserved; no SSTP data-path change was made in R26.

## 3. Full parallel WSTP matrix — isolated R25 cells

Fixed R25 debug binaries: `/home/makoto/build/r25/target/debug/{wstp-e0,
wstp-client}` (SHAs in the R25 manifest). Matrix script:
`wstp/tests/wstp_matrix.sh`, queue 4096 (experimental comparison) or 256
(candidate default), WS transport, SOCKS5/HTTP CONNECT fronts, loopback echo.

- Clean 10 MiB-only rep1, q4096, pars 2–16, both fronts: **62/62 PASS/0
  FAIL** (R25 evidence, `r25_10m_rep1`).
- Full pars1 rep1: q4096 **10/10**, q256 **8/10**; the two q256 failures
  are the 10 MiB POST cells, the known P1 Engine.IO receive-path
  architectural limitation (not a harness-only classification).
- Full matrix with pars 1–16 and all sizes in one run: two attempts were
  made. The first overlapped with a 32 MiB nofire PoC load and showed
  immediate `rc=97`/CURL_ERROR cells at 10 MiB par 4/8/16 plus an HTTP
  preflight failure (64 PASS / 158 rows including harness errors). A clean
  re-run with no concurrent load (`r26_full_q4096_clean`, q4096, pars 1–16,
  important repeat 1, both fronts) reproduced the same class of failure:
  92 CURL_ERROR `rc=97` cells concentrated at 262,144 (and other large
  sizes) at par >= 2, 1 CONNECTION_RESET, 1 HARNESS_ERROR, 64 PASS, plus an
  HTTP preflight failure. The anomaly is therefore **reproducible without
  the PoC load**, and per R26 P6 it is **not classified as harness-only**.
  It is reported as an unexplained full-parallel anomaly / NOT GREEN. The
  clean 10 MiB-only rep1 q4096 62/62 (par 2–16) and the pars1 full q4096
  10/10 remain separate clean evidence; they do not explain the 262,144
  par>=2 failures. Recommended next step: isolate the matrix (serial pars,
  single front, explicit preflight, FD/port/memory limits, one cell at a
  time) and determine whether the 262,144 par>=2 `rc=97` is a product
  concurrency issue or a harness/resource defect; do not claim the full
  parallel matrix green until that is resolved.
- q256 full parallel is not claimed green: the 10 MiB POST cells are the
  known P1 architectural limitation at the candidate default (larger queue
  4096 experimental only postpones; see R25 P1/P2 docs).

## 4. Linux TUN preparation (independent)

`docs/P6_TUN_CONCRETE_PLAN_20261219.md` and
`docs/C2_TUN_INTEGRATION_DESIGN_20261219.md` remain the design/plan. R26
added no product TUN code, dependency, CLI, route/DNS/firewall change, or
server behavior. The common packet/flow engine and the unprivileged server
architecture are preserved.

R26 addendum:
- The isolated harness preparation (dedicated network namespace/interface,
  controlled allowed/denied targets, no host route/DNS/firewall changes by
  the app, no production ACL weakening) is independent of the unresolved
  WSTP backpressure defect and can proceed.
- Harness items: T57–T59 (TCP/UDP integrity, ACL/limits/teardown,
  IP re-use/generation), full-duplex/slow-consumer/cancellation/abrupt
  cleanup, FD/RSS/PSS/queue/task recovery, TUN-off non-privileged regression
  (socket mode/server OCI unchanged), musl static/scratch OCI, Windows native
  build/real comms only if a spike is approved.
- Mock/isolated results are labeled and never substituted for real underlay
  evidence. Real passive-accept/ABC 12-direction remains NOT RUN/BLOCKED
  (the current Client Core lacks a public passive-accept API; candidate 4
  netstack-smoltcp direct IP + TUN is the research lead).
- Windows Wintun investigation items unchanged (driver/distribution/signing,
  privileges/service vs standard user, WFP/firewall, naming/routes/MTU, DNS,
  cleanup, CI/build packaging, unmodified upstream TUN library); no
  implementation/claim.
- Any implementation is a product change: rebuild affected binaries, issue an
  R26+ manifest before measurement. Master/tag/Release/production/new
  24 h soak/wire change/host route-DNS-FW changes remain separate approvals.

## 5. Explicit status

- PASS: CI runs listed success; SSTP 846/846 baseline preserved; clean
  10 MiB-only q4096 62/62; pars1 full q4096 10/10 and q256 8/10 (known P1
  cells); no SSTP data-path diff; TUN design/plan intact, no product TUN code.
- ANOMALY / NOT GREEN: two full pars1–16 all-size q4096 runs (one with a
  concurrent 32 MiB PoC load, one clean) reproducibly show 92 CURL_ERROR
  `rc=97` cells at 262,144 par>=2 (plus larger sizes), 1 CONNECTION_RESET,
  1 HARNESS_ERROR, 64 PASS, and an HTTP preflight failure. Not classified
  as harness-only; the full parallel matrix is NOT GREEN pending isolation
  and root-cause. Clean 10 MiB-only rep1 q4096 62/62 and pars1 full q4096
  10/10 remain separate evidence.
- NOT RUN/BLOCKED: q256 full parallel green (known P1 10 MiB POST cells);
  real passive/ABC 12-direction; Windows real comms; new soak/master/tag/
  Release/production; any TUN implementation (design only).