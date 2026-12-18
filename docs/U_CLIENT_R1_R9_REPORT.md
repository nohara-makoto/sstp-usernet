# U-CLIENT R1–R9 Report — TCP relay fixes, 50-cell QA, and remaining heavy-load constraint (2026-12-18)

Status: the R1–R9 code/harness/docs changes are implemented, committed, and
verified. The **50-cell standard-cap matrix is not fully clean**: heavy
par=16 10 MiB 0-byte stalls remain (7/288 in the high-cap diagnostic).
  The earlier in-process 8×10/16×10 MiB A-mode stall was the test-side
  circular wait (R10), not product evidence. A high-cap diagnostic classifies the rest as
the 5 s connect-timeout artifact and the 60 s cap/throughput, with **no
integrity mismatches, partial bodies, or corruption** in any run. The R1–R9
specific defects are fixed and verified; the heavy 10 MiB par=16 stall is a
separate remaining constraint, not claimed fixed.

## 1. Commits (feature/unified-client, pushed)

- `f271070` fix(client): TCP waker loss, half-close EOF, clean shutdown (R1/R2/R4)
- `bc60f02` feat(client): proxy relay exit logging + byte counters (R3)
- `ac252a2` docs(u-client): DNS/OS-resolver PoC constraint (R6)
- `ccd066e` test(u-client): QA matrix SOCKS5+HTTP, per-connection SHA256 (R5)
- `15f2c19` test(u-client): parameterize client connect timeout for diagnosis (R5)
- This report + the ignored default stress test (report commit)

## 2. R1–R9 results

| ID | Result | Evidence |
|---|---|---|
| R1 FlowWrite waker loss/races | Fixed/verified | Single-mutex `BoundedQueue` (`reserve_push` push-or-register atomically, `pop_and_wake` pop+wake under the same lock); runner owns in-flight chunks; 4 deterministic unit tests (lock atomicity, pop-then-push space, full-queue pending+wake, flush/shutdown completion). |
| R2 reinsert data loss/partial send | Fixed/verified | Runner-owned `pending_send`/`pending_to_app`; remainders retained byte-exactly; no reinsert/double-send/discard; bounded queues/backpressure; normal and shutdown drain; reverse `recv_slice`/`try_send` audited (pending retained, no overwrite). Large/parallel in-process and matrix passes. |
| R3 proxy relay results | Fixed/verified | `copy_bidirectional` results returned/logged; counting adapters give per-direction bytes on error too; logs anonymized flow/epoch, elapsed, bytes, exit reason (clean EOF/reset/timeout/broken pipe/other), ErrorKind; `PROXY_RELAY_LOG=1` sample verified; no targets/secrets/bodies. |
| R4 flush/shutdown/drop/drain/reclaim | Fixed/verified | `poll_shutdown` Pending until FIN or error; no clean completion with unsent data; half-close keeps reverse receive; abnormal removal sets abort/reset vs clean EOF/removal; `tcp_half_close_then_eof` passes (previously hung/aborted). |
| R5 QA matrix | Fixed/verified | SOCKS5+HTTP, 5 sizes×5 pars×2 fronts=50 combos, per-connection unique payload+SHA256, echo path token, hostile proxy/NO_PROXY + per-front preflight, failure classes, important-cell repeats, whole-matrix RSS/FD, payload cleanup, `CONNECT_TIMEOUT_MS`/`CURL_MAX_TIME` diagnostic overrides. Smoke 12/12, repeat 16/16, lead-up 158/158. |
| R6 DNS constraint | Fixed/verified | OS resolver/DOMAINNAME + IPv4 allow documented as PoC-only; no per-profile DNS/DNS-through-tunnel; internal-name OS queries recorded as pre-production resolution/leakage requirement (`U_CLIENT_C1_3_REPORT.md` §6, `U_CLIENT_C1_REPORT.md`). |
| R7 50-cell rerun/classify | Partial: R1–R9 targets fixed; heavy par16 real stall remains | Runs 1–3 + focused/controls/rep1-only + high-cap diagnostic + in-process threshold; classification below. Not a clean 50-cell PASS for heavy par16. |
| R8 regressions/builds | Verified (Windows NOT RUN) | Client 41/41, root lib 204/2 ignored, targeted root integration 38/38, musl static-pie both, fmt/clippy clean; Windows native NOT RUN (no toolchain/hardware), Linux MSVC cross-build environmental (aws-lc-sys host cc), use GitHub Actions native; full root soak/idle_long targets exceed time (pre-existing), targeted subset used. |
| R9 autonomous evidence/constraints | Followed | Root-cause analysis, before/after, isolated env, dummy creds, no upstream changes/forks/unsafe, no master integration/release/real customers; commits and report. |

## 3. Root causes and fixes (R1/R2/R4)

- **Lost wakeup / Pending without waker (R1):** the old queue checked capacity
  and registered the waker separately, so a pop could slip between the checks
  and a writer could sleep with no registered waker. Replaced with one mutex:
  `reserve_push` pushes or registers the current waker atomically and never
  returns Pending without a waker; `pop_and_wake` pops and wakes under the
  same lock. The runner owns the in-flight chunk instead of reinserting it,
  removing the full-queue reinsert/drop path.
- **Partial send/reinsert loss (R2):** the runner could reinsert or drop a
  remainder, risking loss/reordering and unbounded buffering. The runner now
  owns `pending_send`/`pending_to_app`, retains remainders byte-exactly, and
  never overwrites a pending chunk; bounded item/flow counts and backpressure
  remain. Send/receive paths audited; shutdown drains rather than discards.
- **Post-FIN abort (R4):** after a local FIN, smoltcp `TimeWait/Closed`
  `InvalidState` was treated as an abort. The runner now marks the peer FIN
  and, only when the socket rx buffer is empty and no send/to-app data is
  pending, drops the app sender, sets the flow EOF, and removes cleanly.
  An earlier clean-EOF path dropped the sender before draining and did not set
  the flow EOF, causing data loss/busy-loop/no removal; that is fixed.
- **Flush/shutdown (R4):** `poll_flush`/`poll_shutdown` return Pending until
  the runner drains or observes an error; shutdown cannot complete with
  unsent data; half-close keeps the reverse receive open; abnormal close is
  distinct from clean EOF/removal.

## 4. Verification (R8)

- Client: **41/41 pass** — 31 lib (23 existing + 7 queue/shutdown/flush/wake
  unit + 1 exit-classification), 5 `tcp_relay` (incl. half-close), 6 `wire_handshake`,
  2 `proxy_fronts` (~0.4 s). `cargo fmt --check` and
  `cargo clippy --all-targets -- -D warnings` clean.
- Root server lib: **204 pass / 0 failed / 2 ignored**.
- Root targeted integration (`--test-threads=1`): `phase2_auth` 2,
  `ppp_auth` 1, `serve_handshake` 3, `session_teardown` 10, `tcp_close` 5,
  `teardown_cancel` 2, `tls_generation` 8, `usernet_integration` 4,
  `router_integration` 1, `writer_backpressure` 2 = **38/38 pass**.
- musl release static-pie: both `sstp-usernet` and `sstp-client` are
  `static-pie linked`, **no PT_INTERP, no DT_NEEDED**, `ldd` statically
  linked, `--version` OK (client musl binary not stripped; size secondary).
- Windows: **NOT RUN** (no MSVC/Windows hardware). The Linux MSVC
  `cargo check` failure is in aws-lc-sys C compilation with the host `cc`
  (environmental), not a Windows product bug; use the existing GitHub Actions
  Windows native runner. Full root `cargo test` exceeds/hangs on
  soak/idle_long-style targets (pre-existing); the targeted subset above is
  the R8 integration evidence.

## 5. QA matrix (R5/R7)

### Harness

`qa_suite.sh` runs the real server/client/echo processes with both fronts,
5 sizes (1 KiB–10 MiB) × 5 parallelisms (1–16) × 2 fronts = **50 combos**,
per-connection unique random payloads with SHA256, a unique echo path token
verified in the echo log, response size/SHA256 comparison, deliberately
bogus proxy/all_proxy/NO_PROXY env plus `--noproxy ""` and an explicit front
with a per-front preflight, failure classification (TIMEOUT, CONNECTION_RESET,
EMPTY_REPLY, CURL_ERROR/rc97, INTEGRITY_MISMATCH, PROXY_ENV_LEAK, …),
important-cell repeats (default 3), whole-matrix RSS/FD sampling, and
payload/output cleanup after PASS (TSV keeps hashes/tokens).
`CONNECT_TIMEOUT_MS` (default 5000) and `CURL_MAX_TIME` (default 60) allow
diagnostic overrides; the official 50-cell results use the defaults.

### Standard-cap full runs

| Run | Runs | Pass | Fail | Failure profile |
|---|---|---|---|---|
| 1 (partial, stopped after 1 MiB par8) | 266 | 264 | 2 | 2 SOCKS5 256 KiB par8 rep1 0 B/60 s; not reproducible (5 fresh isolated 40/40; lead-up 158/158) |
| 2 | 846 | 835 | 11 | 11 TIMEOUT, all HTTP par16 rep2/3 (9×256 KiB rep3, 1×1 MiB rep3, 1×10 MiB rep2), 0 B/60 s |
| 3 | 846 | 808 | 38 | all par16: 16 curl rc97 ~5.004 s 0 B (5 s connect timeout → generic SOCKS5 error), 22 60 s 0 B/partial (37 socks5, 1 http) |

Focused HTTP 256 KiB/1 MiB/10 MiB par16 ×3 reps: 144 runs, 125 pass/19 fail
(13 TIMEOUT, 5 CONNECTION_RESET ~5 s 0 B, 1 EMPTY_REPLY), mostly 10 MiB;
10 MiB rep1 13/16 fail, rep2 5/16 reset, rep3 0/16; one near-complete
timeout (10,485,130/10,485,760) and one 2.4 MB-at-60 s.
Fresh controls: 10 MiB par16 3-rep HTTP 45/48 (3 rep1 0 B), SOCKS5 45/48
(2 rep1 + 1 rep3 0 B); fresh rep1-only HTTP 10 MiB par16 48/48, 1 MiB par16
48/48, 10 MiB par8 24/24; lead-up 158/158.

### High-cap diagnostic (classification, not PASS evidence)

`CONNECT_TIMEOUT_MS=15000 CURL_MAX_TIME=120`, 256 KiB/1 MiB/10 MiB par16
×3 reps ×2 fronts = 288 runs: **281 pass / 7 TIMEOUT**, all 10 MiB par16
SOCKS5 0 B at 120 s. The 16 rc97 5 s connect-timeout artifacts disappear;
most 60 s stalls complete within 120 s; 7 real 0-byte 10 MiB par16 stalls
remain. Max client 21.7 MB/35 FD, server 137.6 MB/90 FD.

### In-process threshold (combined client + root-server-library path; ignored diagnostic)

| Config | Result |
|---|---|
| 1×10 MiB | pass 6.6 s |
| 4×10 MiB | pass 12.5 s (one later repeat stalled at 120 s, so borderline) |
| 8×1 MiB | pass 4.15 s |
| 16×1 MiB | pass 6.9 s (ignored test default) |
| 8×10 MiB | **stall all 8** at 120 s |
| 16×10 MiB | **stall 4+** at 120 s |

The committed `tcp_par16_large_stress` is `#[ignore]` with default 16×1 MiB
(pass); the heavy configs reproduce the stall via `STRESS_N=8
STRESS_SIZE=10485760` / `STRESS_N=16 STRESS_SIZE=10485760` (documented, not
claimed passing). Independent 10 MiB par8 passes 24/24 rep1-only, so the
in-process stall is not simply the product under independent processes.

### Classification

- **5 s rc97:** client `connect_timeout_ms=5000` artifact under par16; gone
  at 15 s. Harness/config, not corruption.
- **Most 60 s stalls:** cap/throughput; complete within 120 s in the
  high-cap diagnostic.
- **Real remaining:** 10 MiB par16 0-byte stalls (7/288 high-cap, SOCKS5) and
  the in-process 8×10 MiB/16×10 MiB stalls. Heavy 10 MiB multi-flow 0-byte
  stalls; no integrity mismatch/partial body/corruption in any run, and all
  passes verify per-connection SHA256 + echo token.
- **Attribution:** client RSS stays ≤24.3 MB/44 FD while server RSS grows to
  ~197–202 MB/118–139 FD over 846 runs (FDs released; allocator high-water
  and/or retained state). The in-process path uses the root server library;
  independent 10 MiB par8 passes but par16 real-stalls. Client runner vs root
  netstack attribution is **not complete**; root-server soak/memory and
  further isolation are follow-ups. This is not a regression from R1–R9
  (client resources stable; ≤4×10 MiB or ≤16×1 MiB in-process pass; 10 MiB
  par8 independent 24/24 rep1-only).

### Before/after

Pre-R1–R9 independent matrix: 1 KiB/64 KiB all pass, but 256 KiB par≥4
(3/4, 4/8, 6/16), 1 MiB/10 MiB fail/flaky, partial bodies, echo
`BrokenPipeError` ~3.25 MiB. After: no INTEGRITY_MISMATCH/partial body in
runs 2/3; 1 MiB + 8×256 KiB in-process 10/10; 16×1 MiB/4×10 MiB/8×1 MiB
in-process pass; 10 MiB par8 independent 24/24 rep1-only; remaining heavy
10 MiB par16 real stalls and the 5 s/60s cap artifacts. The R1–R9 specific
bugs are fixed; the heavy par16 stall is a separate remaining finding.

### Resources/throughput

Run 2 max client 23.9 MB/37 FD, server 197 MB/139 FD; run 3 max client
24.3 MB/44 FD, server 202 MB/118 FD; diagnostic max client 21.7 MB/35 FD,
server 137.6 MB/90 FD. Each full run passed ~2.03–2.08 GiB across 846 runs;
10 MiB par16 passes typically 16–43 s. The TSV sum-of-per-connection-times
(~0.4 MiB/s) is not a throughput metric (it sums parallel cell times); use
per-cell times and total bytes.

## 6. Remaining constraints / follow-ups

1. **Real heavy 10 MiB par16 0-byte stalls** (7/288 high-cap; in-process
   8×10 MiB/16×10 MiB): attribute the client runner vs the root server
   netstack, run a root-server soak/memory test, and fix if product-side. Not
   claimed fixed.
2. Harness standard 5 s connect/60 s caps produce artifacts under par16;
   `CONNECT_TIMEOUT_MS`/`CURL_MAX_TIME` diagnostic overrides are available
   (defaults unchanged). Classify standard-cap results with the diagnostic.
3. Root server RSS growth/allocator high-water/leak check under long load
   (202 MB/846 runs; FDs released). 
4. DNS OS-resolver PoC constraint and internal-name pre-production
   resolution/leakage requirement (R6).
5. Windows native NOT RUN; use GitHub Actions Windows native; Linux MSVC
   cross-build is environmental (aws-lc-sys host cc).
6. No formal release, no upstream changes/forks/unsafe, no master integration,
   no real customers/external networks.

## 7. Reproduction

```bash
# standard 50-cell matrix (both fronts, defaults 5 s/60 s, important reps 3)
./qa_suite.sh matrix

# high-cap diagnostic for the par16 256 KiB/1 MiB/10 MiB cells
CONNECT_TIMEOUT_MS=15000 CURL_MAX_TIME=120 \
MATRIX_SIZES="262144 1048576 10485760" MATRIX_PARS=16 \
MATRIX_IMPORTANT_REPEAT=3 ./qa_suite.sh matrix

# isolated fresh heavy cell / lead-up
MATRIX_SIZES=262144 MATRIX_PARS=8 MATRIX_IMPORTANT_REPEAT=1 ./qa_suite.sh matrix
MATRIX_SIZES="65536 262144" MATRIX_PARS="1 2 4 8 16" \
MATRIX_IMPORTANT_REPEAT=3 MATRIX_FRONS=socks5 ./qa_suite.sh matrix

# proxy relay logging
PROXY_RELAY_LOG=1 cargo test --test proxy_fronts -- --nocapture

# ignored in-process stress default (16x1 MiB, passes) and heavy stall configs
cargo test --test tcp_relay -- --ignored --nocapture
STRESS_N=8 STRESS_SIZE=10485760 cargo test --test tcp_relay -- --ignored --nocapture
```

Keep artifacts with `KEEP=1` and `MATRIX_OUT=...`; the TSV records
front/size/par/i/rep/rc/http/time/bytes/result/class/expected SHA256/token,
and the resources log records RSS/FD samples. Failures are classified by the
TSV/log, not by extending the standard caps; the high-cap run is diagnostic
only.

## 8. Conclusion

R1–R9 specific fixes and verification are complete: the queue/waker, runner
ownership/partial-send, half-close/clean-shutdown, proxy relay logging, QA
matrix, DNS documentation, regressions/builds, and evidence/constraints
findings are addressed. The 50-cell standard-cap matrix is **not** a clean
PASS for heavy par=16 10 MiB: the high-cap diagnostic isolates 7 real
0-byte stalls (10 MiB par16 SOCKS5), while the earlier in-process
8×10/16×10 MiB A-mode stall was the test-side circular wait (R10), not
product; the independent high-cap 7/288 remains the product/load finding.
The 5 s rc97 and most 60 s failures are timeout/cap artifacts.
No integrity mismatches/partial bodies/corruption occurred, and the prior
large/parallel corruption is resolved. The heavy 10 MiB par16 stall remains
an open constraint with evidence and follow-ups (client runner vs root
netstack attribution, root-server soak/memory, harness classification), not
a claim of full 50-cell cleanliness.
## 9. R10 addendum (2026-12-19) — transfer-mode separation

The in-process 8×10/16×10 MiB “stall” used the old `echo_roundtrip`
(write-all-then-read against an immediate-echo server), which can self-deadlock
(test-side circular wait). R10 adds modes A–F in `client/tests/tcp_relay.rs`:

- A (old write-all-then-read/immediate echo): 8×10 MiB repro confirmed — flows
  time out and the ignored test now fails with “A repro confirmed: … circular
  wait … (test-side, not product evidence)”. A is not product evidence.
- B (concurrent send/receive): 8×10 MiB pass; **16×10 MiB pass (78 s)**.
- C (upload-only), D (download-only), E (bidirectional simultaneous): 8×10 MiB
  pass (server counts uploaded bytes; download pattern integrity; bidirectional
  server stream + echo integrity).
- F (HTTP full-receive-then-respond): 1×10 MiB pass; **8×1 MiB and 8×10 MiB
  hang** (ignored, under characterization). This is separate from A; B/E 16×10
  pass shows the product handles 16×10 concurrent/bidirectional, so the F 8-
  parallel write-then-read hang needs its own attribution (test HTTP server
  vs product flow/backpressure).
- Default `tcp_relay` suite: 10 passed / 10 ignored / 0 failed (the heavy 16×10
  B–F and A/F 8-parallel repros are ignored; run with `--ignored`). The earlier
  in-process 8×10/16×10 A “stall” was the test-side circular wait, not a
  product stall; the independent heavy par=16 0-byte stalls remain a separate
  product/load finding (high-cap diagnostic: 7/288 real 10 MiB par16 SOCKS5
  0 B stalls; B 16×10 in-process passes).

## 10. R11–R14 addendum (2026-12-19) — flush/shutdown state atomicity, notifications, and the 100 ms tick

- **R11–R13 state/waker consolidation (fixed/verified):** the app→socket
  drained flag and flush waker now live in `BoundedInner` under the queue's
  existing mutex; FIN/error/shutdown waker live in `FlowShared::shutdown`
  (`ShutdownState`) under one mutex. `poll_flush` and `poll_shutdown` check
  and register under that same lock; `complete_shutdown`/`fail_shutdown`
  take and wake the registered waker under the same lock; queue lock is
  taken before the shutdown lock consistently (no lock-order inversion, no
  `.await` under a lock). Removed the separate atomic drained flag, separate
  flush/shutdown waker mutexes, and the `set_send_drained` call sites.
  Deterministic regressions added: `fail_shutdown_wakes_flush_and_shutdown_
  waiters` (both waiters woken; polling surfaces the abort), a 200-iteration
  `concurrent_flush_and_drain_wake_is_not_lost` test (per-iteration wake
  channel with a 2 s bound; a lost wakeup would fail), and
  `app_push_wakes_runner`. Existing lock-atomicity/full-queue/pop-then-push/
  flush-completion tests remain.
- **R14 notification audit and enqueue wakeup (fixed):** `FlowWrite::poll_write`
  now notifies the runner when it accepts a chunk. Previously an app→socket
  enqueue could leave the runner asleep until its 100 ms fallback tick, so
  enqueue latency was timer-dependent even though this is not a timer event.
  Audit: reader_loop notifies after every IPv4 input enqueue to the stack;
  writer_loop notifies after outbound writes; `connect` notifies after
  enqueuing a request; flow drops/abort/removal notify; send space is covered
  by the writer consuming/writing outbound packets and the runner retrying
  `try_reserve` on the next poll. The 100 ms `next_tick` remains only as the
  fallback for smoltcp retransmit/idle/connect-deadline resolution (and the
  maximum idle sleep, ≤10 wakeups/s); it is not on the app→socket or network
  data path and was not shortened. Residual limitation: smoltcp timer-granular
  events can resolve up to ~100 ms late; this is documented, not hidden.
- **Evidence after the change:** lib **31/31 pass** (was 28; +3 new tests);
  `concurrent_flush_and_drain_wake_is_not_lost` x20 consecutive runs ok;
  `cargo clippy --all-targets -- -D warnings` clean; musl release build OK;
  default `tcp_relay` 10 passed / 10 ignored / 0 failed; B 8×10 MiB pass
  (21.25 s for 80 MiB aggregate after the enqueue wakeup). The F 8×1/8×10
  HTTP full-receive-then-respond hang from R10 remains ignored/under
  characterization and is **not** claimed fixed by this change; the heavy
  par=16 10 MiB 0-byte stalls remain a separate product/load finding.
