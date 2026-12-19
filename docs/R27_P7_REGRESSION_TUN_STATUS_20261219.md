# R27 P7 — Independent regression / WSTP full-parallel anomaly / TUN prep (2026-12-19)

Status: investigation continued; the full parallel matrix remains NOT GREEN
but controlled single-front/par2 runs are clean for the tested cells. No
production wire/data-path change; no Engine.IO replacement; no new
unsafe/auth/ACL weakening; no master/tag/Release/production/soak/host network
change. R26 HEAD `cbcfa5e`, R25 candidate `fc1cce9`, R24 evidence preserved.

## 1. Controlled single-front / par2 comparisons (q4096, WS, both fronts tested separately)

- SOCKS5 only, pars=2, sizes 262,144 / 1 MiB / 10 MiB, important repeat 1:
  **7 PASS, 1 HARNESS_ERROR** (8 rows). The HARNESS_ERROR is a malformed
  `cell.?.?.?.?.?.tsv` artifact (unknown tag), not a product cell; no
  `rc=97`/CURL_ERROR cells at 262,144 par2 in this controlled run.
- HTTP only, pars=2, same sizes: **6/6 PASS**, matrix PASS; the HTTP preflight
  passed in this controlled run.
- These controlled runs do **not** reproduce the full-matrix 262,144 par>=2
  `rc=97` cluster or the full-run HTTP preflight failure.

## 2. Full-matrix status

The earlier full pars1–16 all-size q4096 runs (one with concurrent PoC load,
one clean) reproducibly showed 92 CURL_ERROR `rc=97` at 262,144 par>=2 plus
larger sizes, 1 CONNECTION_RESET, 1 HARNESS_ERROR, 64 PASS, and an HTTP
preflight failure. The controlled single-front/par2 runs above pass the
tested cells, so the anomaly is associated with the full matrix's combined
fronts/par/resource/preflight setup or the harness artifact, not shown to be
a reproducible 262,144 par2 product defect in isolation. Per R27 P7, this is
**not** classified as harness-only solely; the full matrix remains NOT GREEN
pending a clean full re-run with per-front/per-par isolation, resource/FD/
port limits, the malformed-row/preflight fixes, and a controlled repeat.
Recommended: run each front/par in an isolated process/limit, single-front
first, then combine; capture the preflight and every TSV; do not claim green
until the full matrix and the controlled runs agree.

## 3. CI

R25: `50478325745` (fc1cce9) and `50478468663` (5165bf9) success; R24/base
success. R26 docs/evidence runs `50485104861`/`50485180100` were in progress
(design-only; not required by the R26 spec). New R27 commits will trigger CI;
relevant results will be recorded when concluded. No CI result is claimed for
the R27 design/docs beyond the R25 successes until the new runs finish.

## 4. Linux TUN preparation (independent)

`docs/P6_TUN_CONCRETE_PLAN_20261219.md` / `C2_TUN_INTEGRATION_DESIGN_20261219.md`
stand. R27 added no product TUN code/dependency/CLI/route-DNS-firewall
change; the common packet/flow engine and unprivileged server architecture
are preserved. Isolated harness prep continues: dedicated namespace/interface,
controlled allowed/denied targets, no host changes by the app, no production
ACL weakening; T57–T59 (TCP/UDP integrity, ACL/limits/teardown, IP re-use),
full-duplex/slow-consumer/cancellation/abrupt cleanup, FD/RSS/PSS/queue/task
recovery, TUN-off non-privileged regression, musl static/scratch OCI, Windows
spike only if approved. Real passive-accept/ABC 12-direction and Windows real
comms remain NOT RUN/BLOCKED (Client Core lacks a public passive-accept API;
candidate 4 netstack-smoltcp direct IP + TUN is the research lead). Wintun
investigation unchanged. Any TUN implementation is a product change: rebuild
affected binaries, issue an R27+ manifest before measurement; master/tag/
Release/production/soak/wire/host network changes remain separate approvals.

## 5. Explicit status

PASS: controlled single-front par2 SOCKS5 7 PASS/1 harness artifact; HTTP
6/6 PASS; full-run anomaly not reproduced in controlled isolation (narrowed,
not classified harness-only solely); TUN design/plan intact, no product TUN
code. NOT GREEN/BLOCKED: full parallel matrix (needs clean isolated re-run
and root-cause); real passive/ABC, Windows real comms, any TUN implementation;
new soak/master/tag/Release/production.