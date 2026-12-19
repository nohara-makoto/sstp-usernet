# Final report — C1 WSTP large-transfer fix / R24 candidate / C2-P6 TUN prep (2026-12-19)

## 1. Objective and constraints

Autonomously investigate/fix the WSTP large-transfer data loss (P1-P5),
prepare the concrete Linux TUN integration plan (P6), and report (P7), while
preserving the R23 binaries/evidence, not deleting/relaxing failing tests,
keeping R23/R24 binaries separate, and maintaining the existing capacity
policy. No master integration, tag, Release, production deployment, new
24 h soak, wire-protocol change, or host route/DNS/FW change was made
(separate approvals). No auth/ACL/Crypto Binding weakening, no upstream
fork/mod, no new `unsafe`, no privilege escalation; dummy credentials only;
Maildir/old soak/evidence protected.

## 2. Root cause (P1/P2)

Three distinct defects, identified with a new test-only harness
(`wstp/tests/p2_halfclose.py`, `/echo-big`):

1. **Upload truncation at small queues** — the server's bounded Engine.IO
   inbound channel filled and `on_binary` closed the socket (fail-closed but
   dropped in-flight data). Truncation scaled with queue*frame_size
   (~2 MiB at q512, ~4.7 at q1024, ~6.6 at q2048; q4096 passed 10/32 MiB).
   This occurred with app EOF=no, so half-close alone was not the cause.
2. **Download tail drop / unclean close on upstream close** — the outbound
   pump closed immediately after draining/abruptly, dropping the tail and
   producing `peer closed connection without sending TLS close_notify`; the
   echo had `RESP_DONE` with the full body.
3. **App EOF truncating the response** — the front relay terminated the
   Engine.IO/TLS session on app write EOF, cutting the reverse direction
   before the echo responded.

The C1 "half-close is the cause" was true for #3 but incomplete: #1 occurred
with EOF=no and #2 was a separate close/drain defect.

## 3. Fix (R24 candidate `389977b`)

- `adapter.rs`: `poll_shutdown` notifies the pump so it drains before close;
  default bounded queue 256 -> 4096 (~16 MiB at 4 KiB frames).
- `engine_server.rs`: after a clean outbound drain, wait (bounded 10 s) for
  the peer/socket close before closing; the non-draining close enters the
  drain path.
- `relay.rs`: `copy_idle_mode(..., shutdown_on_eof)` and
  `relay_bidirectional_half_close`; the client fronts use it so app EOF
  keeps the transport/reverse open and delivers the response. The upstream
  FIN is not propagated in this mode (existing-wire limitation; faithful FIN
  needs the separate protocol-FIN design, no wire change).
- Test-only: `p2_halfclose.py`, `/echo-big`, matrix default queue 4096.
- No wire change, no upstream fork/mod, no new unsafe, no auth/ACL/Crypto
  Binding change, no privilege change.

## 4. Before/after (WS, q4096, both fronts unless noted)

| Scenario | R23 | R24 |
|---|---|---|
| upload 10 MiB EOF=no, SOCKS5 | fail (~3 MiB/reset) | pass |
| upload 10 MiB EOF=yes, HTTP | fail (response lost) | pass |
| upload 32 MiB EOF=no, SOCKS5 | not run in C1 | pass (p2 q4096) |
| download 10 MiB close, both fronts | fail (tail/unclean close) | pass 6/6 (8/10/32 MiB close) |
| WS upload q4096 sizes 1 KiB-32 MiB, EOF yes/no, both fronts | 10 MiB POST fail | **32/32 pass** |
| Resilience 2 MiB (q4096) | (R23 2 MiB PASS) | **PASS** (drain/dedup/proxy stop/abnormal/recovery) |
| Latency WSTP rate-limited 20 MiB/s, q512 | R22 q512 p50 ~1.6/p95 ~5-40 ms | p50 ~1.38-1.58/p95 ~5.9-35.8/max ~11.6-59.8 ms (no regression observed) |

## 5. Test results (R24)

- P2 upload/download matrices: WS q4096 32/32 upload (incl. 10/32 MiB EOF
  yes/no, both fronts); download close 6/6 (8/10/32 MiB, both fronts);
  download keep-alive 4/6 in one run (32 MiB establishment anomalies;
  close 6/6) — re-run needed.
- WSTP 10 MiB-only matrix (both fronts, pars 1-16, repeats, WS, q4096):
  socks5 cells pass (63 PASS before the http preflight harness abort).
- Resilience (2 MiB, q4096): PASS (baseline/drain/dedup, proxy stop
  no-direct, abnormal exit FD cleanup/no direct, recovery).
- Latency q512 rate-limited: overlap p50 ~1.38-1.58 ms, p95 ~5.9-35.8 ms,
  max ~11.6-59.8 ms, ~19.9 MiB/s, 37-38 overlap samples; no regression
  vs R22 q512 profile.
- `cargo test -p wstp-experimental` pass; `cargo fmt --check` pass;
  `cargo clippy --all-targets -- -D warnings` (wstp bins/targets) pass.
- Release musl: static-pie, no PT_INTERP, 0 NEEDED (wstp-e0 checked; same
  profile for root/wstp-client). R24 release SHAs in the manifest.
- Windows CI: new run `50465388512` (commit 389977b) was pending at report
  time; the prior green run `50453429908` (`3f2fc26`) is the base. No
  master/tag/Release/production.

## 6. R24 manifest

`docs/R24_P6_BINARY_MANIFEST_20261219.md`: Git SHA `389977b9d8fd3d14b6f5b368a520c47e0c57a50a`,
release musl SHA256 for wstp-client `a58ce8d5...b940`, wstp-e0
`295477f7...128a4`, root sstp-usernet `040c885a...253b05280a`, debug test
binaries, build conditions, dependency tree/Cargo.lock, effective queue
4096, fix description, fixed test target, and BLOCKED items. R23 binaries/
SHAs preserved separately.

## 7. BLOCKED / NOT RUN / caveats (not PASS)

- Full 100-cell/846 R24 matrix re-run: BLOCKED by matrix harness anomalies
  (http preflight rep0; rep2/rep3 10 MiB par16 curl `rc=97` proxy-class)
  while the p2 and 10 MiB socks5 matrix cells pass. The C1 100-cell R23
  evidence (676 PASS/170 FAIL, all 10 MiB POST) is preserved. The 846/846
  claim is **not** made; the fixed target is p2 + 10 MiB socks5 matrix +
  resilience + unit/latency. The harness anomaly needs a clean re-run.
- Polling p2: single 2 MiB pass vs matrix 2 MiB+ connect/502 failures;
  needs clean isolation/re-run (not attributed to the fix).
- Raw TCP FIN propagation not implemented (existing-wire limitation);
  protocol-FIN design only, no wire change, separate review.
- 32 MiB keep-alive download connection-establishment anomalies (one run;
  close 32 MiB passed); re-run to confirm.
- SSTP 846 baseline preserved (SSTP data path unchanged by the WSTP fix);
  SSTP server REAL_COMMS remains Unix-only/BLOCKED.
- WSTP passive accept/TUN not implemented (C2/P6 design only; U3 real ABC
  NOT RUN/BLOCKED).
- New 24 h soak, master integration, tags, Release, production: not done
  (separate approval).

## 8. P6 TUN prep

`docs/P6_TUN_CONCRETE_PLAN_20261219.md` (and `docs/C2_TUN_INTEGRATION_DESIGN_20261219.md`):
common packet/flow engine API with OS-specific TUN/route/DNS isolated;
SSTP reuses PPP/IP, WSTP reuses the L4 relay; no server TUN/raw/extra
capability; TUN-off default preserved; dependencies (unmodified upstream,
musl/static/license/unsafe review) and phases; test harness (T57-T59,
mock vs real underlay, isolated network, FD/RSS/cleanup, TUN-off regression,
musl/scratch, Windows only if approved); Windows Wintun investigation
(driver/signing/privileges/WFP/CI) with no implementation/claim; U3 alignment
(current Client Core lacks passive accept; candidate 4 netstack-smoltcp
direct IP + TUN research lead; real ABC 12-direction NOT RUN/BLOCKED);
approval gates (product change -> rebuild + R24+ manifest before measurement;
master/tag/Release/production/new soak/wire/host changes separate).

## 9. Constraints maintained

R23 binaries/evidence preserved; R24 built separately; failing tests not
deleted/relaxed; capacity policy external limits unchanged (internal bounded
queue 4096 documented); no master/tag/Release/production/new soak/wire
change/host route-DNS-FW; no auth/ACL/Crypto Binding weakening; no upstream
fork/mod; no new unsafe; dummy credentials; evidence/Maildir/old soak
protected. Individual BLOCKED items did not stop the work; they are reported,
not claimed as PASS.