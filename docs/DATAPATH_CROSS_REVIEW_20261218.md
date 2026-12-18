# Datapath cross-review — R10–R14 and P2–P5 (2026-12-19)

Scope: cross-cutting data-path work for U-CLIENT (SSTP client + root
netstack), SSTP server, and WSTP. This records branches/commits, before/after,
evidence, and unresolved items. It does not claim a full 100-cell matrix,
Windows native run, or production release.

## Branches and commits (pushed)

- `feature/unified-client` (U-CLIENT), HEAD `c6e9c22`:
  - `0965730` R10 A–F transfer modes (8/16×10 MiB; A circular-wait repro,
    B 16×10 pass, C/D/E 8×10 pass, F 1×10 pass, F 8-parallel hang ignored)
  - `b89a0f1` P2 richer curl/echo staged-event records and timeout classes
  - `1875c42` R11–R14 atomic flush/shutdown wakeups + enqueue wakeup
  - `27e2da6` P2 5 s/15 s focused results doc
  - Common WSTP/P3 code commits were cherry-picked and fast-forwarded:
    `19dfeff` P3 stats, `dcb94b0` W1/W2, `75b48a7` W6, `ed33b06` W3,
    `c6e9c22` W5; verified wstp lib 25, root server build, root lib 204/2
    ignored.
- `feature/unified-usernet` (SSTP/WSTP common), HEAD `233c8eb`:
  - `0becb1e` P3 S1 inject counters/opt-in stats
  - `d04bd60` W1 EOF flush/shutdown propagation + W2 relay-result logging
  - `e0b873e` W6 adapter queue/limit/shutdown/drop tests + W4 bounds doc
  - `e593f32` W3 pending-write flush before EOF
  - `582ab26` W5 one-way half-close keeps reverse open
  - `b36d7ae` P5 addendum doc
  - `233c8eb` P3 S1 stats/interpretation doc
- Root `master` `27817e0` remains protected; no master integration, tags,
  formal release, production deployment, or real-customer use was done.

## Before/after (summary)

- R10: the old in-process 8×10/16×10 MiB "stall" used write-all-then-read
  against an immediate echo (mode A) and reproduced a test-side circular wait;
  B/E 16×10 pass (78 s), C/D/E 8×10 pass, F 1×10 passes, while F 8-parallel
  hangs separately and is ignored/under characterization. The independent
  heavy par16 10 MiB 0-byte stalls remain a separate product/load finding.
- R11–R14: drained/flush-waker and FIN/error/waker state moved under single
  mutexes with atomic check+register/update+wake; deterministic lost-wakeup
  and fail-shutdown tests added; app enqueue now wakes the runner (previously
  could sleep to the 100 ms tick). Lib 31/31, clippy -D warnings clean, musl
  release build OK, concurrent test ×20; B 8×10 pass (21.25 s).
- P2: per-cell curl timings/upload/download/speeds + exit code, echo staged
  events per anonymous UUID, partial vs response vs connect/upload timeout
  classes; 5 s/15 s focused results (below). No timeout extension treated as
  a product fix.
- P3 S1: per-session inject counters (IPv4/ICMP attempts/success/Full/Closed,
  malformed drops, sink errors, queue high-water); 2-rep 5000 snapshot
  595,051/580,739/14,312/0 with 0 malformed/sink errors and queue high-water
  64; completed cells pass integrity/observation. Full drops are pre-stack
  IPv4 enqueue drops, not TCP stream corruption; per-cell attribution remains
  a gap.
- P5 W1–W6: W1 fixed (EOF flush/shutdown errors/timeouts propagate; 4 tests);
  W2 logs previously discarded relay results (no payloads); W3 pending-write
  flush before EOF; W5 one-way half-close keeps reverse open; W6 adapter
  queue-full/backpressure/order, oversized limit, shutdown drain/EOF, drop
  notify, pending-write flush tests + engine_server bounds doc. Gaps:
  engine_server queue-full disconnect count under load; root UDP
  generation/cleanup test under queue-full/drop.

## Focused 5 s vs 15 s results

- 6 reps × 2 fronts, 10 MiB par16, 5000, old server: 190 PASS / 2
  MISSING_RESULT; the 2 missing were the 1100 s outer harness timeout, not
  rc97/timeouts; all 190 had early connect/start and long totals.
- 2 reps, 5000, stats server: 63 PASS / 1 MISSING_RESULT (http i=11 rep1,
  no TSV/curl error); http-only 16/16 at both 5000 and 15000.
- 2 reps, 15000, same matrix: 64 PASS / 0 fail.
- Conclusion: the 5 s client connect timeout did not bind in focused screens;
  the earlier 16/846 rc97 cluster was not reproduced; the single 5000
  missing-result is a harness/transient artifact, not a 5 s rc97. The 15 s
  run is diagnostic only; standard 5 s remains the official baseline.

## Unresolved / next

- F 8×1/8×10 HTTP full-receive-then-respond hang: ignored, under
  characterization (test HTTP server vs product flow/backpressure).
- Heavy par16 10 MiB 0-byte stalls: 7/288 high-cap diagnostic real stalls;
  not reproduced in focused 64/192-cell screens; full 846-run cumulative
  conditions not re-executed.
- P4 staged memory completed (debug, par8 10 MiB, 5 repeat rounds): baseline
  25,380 KB / 11 FD / 7 threads; transfer 30,916 → 35,092; initial idle
  27,896; repeated-load round5 54,688 / 25 FD / 19 sockets; post-repeat idle
  41,032 → 46,456; all 6 batches integrity-0. PSS/logical tasks/permits/queues
  NOT_EXPOSED; RSS high-water vs continuous growth not separable; no leak
  conclusion. Full table in `DATAPATH_RESOURCE_REPORT.md`.
- P6: U-CLIENT focused runs done (50-cell history, R10 modes, 5 s/15 s,
  P3 stats); the full 100-cell matrix and a WSTP matrix are not run. WSTP
  existing suite passes 57/57 (lib 25 + integration 32: acl 2, adapter_rpk
  4, custom_path 3, engineio_rpk 2, fuzz_smoke 3, gateway_relay 7, negative
  5, outer_tls 1, rpk_tcp 3, socks5 3, udp_engineio 2, udp_relay 2, users 7)
  as partial evidence; next is a WSTP matrix harness for WS/WSS/HTTP
  Polling/HTTPS Polling deployable scope, low-speed/immediate termination/
  partial disconnect, and the required metrics.
- P7 Windows native GitHub Actions runner not run/verified; Linux MSVC
  cross-build failure is environmental (aws-lc-sys host cc). Next: native
  Windows build/self-test/unit tests/isolated loopback E2E and a WSTP
  Windows CI regression.
- P8 docs/branches: this doc + transfer matrix + resource report (P4 table
  included); staged-memory script fix committed; common WSTP/P3 code fixes
  merged into U-CLIENT by scoped cherry-pick + fast-forward (HEAD c6e9c22)
  and pushed; temp worktree/branch removed; no master integration/tag/release.
- P9 constraints honored: no auth/SessionGate/Crypto Binding weakening, no
  limit expansion/unbounded buffers/condition relaxation for fake PASS, no
  master/tag/release/production/real customers/dependency forks/new 24 h
  soak without approval, isolated managed environment, dummy credentials,
  no unsafe/upstream changes, preserve Maildir/capacity/other projects.

## Correction to R1–R9 report

The R1–R9 report listed the in-process 8×10/16×10 MiB stall alongside the
high-cap 7/288 stalls. R10 established that the in-process A-mode stall is a
test-side circular wait (write-all-then-read vs immediate echo), not product;
the independent high-cap par16 0-byte stalls remain the product/load finding.
This doc and the report addendum reflect that separation.