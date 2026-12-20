# R33 Candidate Manifest — Relay-Credit Truncation Fix + Qualification

Date: 2026-12-20. Branch: `feature/unified-client`. Scope: R33 continuation
(Option A) — qualify the default-off credit relay (R32 HEAD `4c99ad6`) by
root-causing and fixing the intermittent max_frame truncation, restoring CI,
and producing a per-subsystem GO / CONDITIONAL GO / NO-GO manifest.

**This is an experimental qualification manifest. It does NOT activate production,
integrate to master, tag, cut a Release, or deploy. Production queue default
stays 256. No production activation, master integration, tag, Release,
deployment, host network modification, Engine.IO fork/replacement, new `unsafe`,
SSTP data-path change, or security weakening is performed or claimed.**

## 1. Headline

- R32's classification of the in-process large-transfer truncation as a
  "harness artifact" was **WRONG**. It is a **real relay-credit defect**, also
  present in the real binary. Root-caused and fixed (`44bb89e`). R32 docs
  corrected (`a68f4c1`).
- The fix passes all 4 CI jobs (Windows-native incl. real-comms) on both the
  fix commit and the doc commit.
- Deterministic in-process regression fails ~40%/iter on old code, passes 40/40
  + 20/20 on the fix. Real-binary full-duplex window 1 MiB: old 7/8 (intermittent)
  → fixed 8/8. Large matrix 13/13. Full wstp suite green. clippy/fmt clean.
  Default-off (no `relay-credits`) still refuses `--mode relay-credit` with exit 2.

## 2. The defect and the fix

**Symptom.** Large downloads truncated at exactly 65536 (= max_frame) when
max_frame=65536 AND credit window ≳512 KiB AND an early upload FIN raced the
download (client half-closes write while a large download is in flight).
Real binary: intermittent (full-duplex window 1 MiB 2 MiB: old 7/8, earlier
2/6 and 1/8). Harness: ~40%/iter.

**Root cause (confirmed).** `credit_inner` drove a multi-step `read_frame`
future inside a `tokio::select!`. That future was re-created each iteration and
**dropped mid-frame** when another branch (`read_raw`/EOF or `sleep`) completed
first, consuming partial frame bytes (header + payload) and losing the frame
state. The next frame parse read a payload byte as an opcode → desync → truncate.
Decisive instrumentation: every truncation logged `ABANDONED read_frame mid-frame:
+32768 bytes (last_done=65542, now=98310)` with the next opcode `0xCD` (F2
payload); every success had no abandonment. (Instrumentation was removed after
diagnosis; the shipped fix carries no debug scaffolding.)

**Fix (`44bb89e`, `wstp/src/relay_credit.rs`).** Replace the stream `read_frame`
with a persistent `BytesMut` reassembly buffer + cancellation-safe `read_buf`,
and parse/process frames outside any cancellable read future (`parse_frame_from_buf`
+ `process_frame`), so partial frame state survives across `select!` iterations.
This is the standard cancellation-safe pattern; no unsafe, no behavior change
to framing/semantics, production CONNECT/relay/UDP paths untouched.

**Regression (`tests/relay_credit_fix_regression.rs`, gated `relay-credits`).**
In-process real `credit_bridge`, content-verified (not just length):
- `regression_early_fin_large_download`: 224360 B payload, mf 65536, window
  1 MiB, early upload FIN, no echo — 40 iters, all must pass.
- `regression_fullduplex_early_fin`: 300000 B download + 100000 B upload,
  early FIN, target drains upload — 20 iters, all must pass, upload delivery
  asserted.
Validation: fails on old code (download iter 0/2 truncation; fd 15/20) and
passes 40/40 + 20/20 on the fix. Compiles empty (0 tests) under the Windows
`build-wstp-client` feature set (`engineio-client` only) — no CI breakage.

## 3. Verification evidence (this session)

| Check | Old (pre-fix) | Fixed (`44bb89e`) |
|---|---|---|
| in-process regression (fd 20 + dl 40) | 15/20 fd fail, dl trunc | 40/40 + 20/20 pass |
| harness diag_single (itertools) | ~40% trunc (16/40) | 200/200 full |
| real-binary full-duplex win 1 MiB 2 MiB | 7/8 (intermittent) | 8/8 (earlier 6/6) |
| real-binary early-download win 1 MiB 2 MiB | — | 3/3 |
| p32 large matrix (13 cases, w64K/2MiB/1K) | — | 13/13 |
| sustained bulk e2e (fixed, window 2 MiB) | — | 16 MiB download cap was the default `max_total` (R34 P1, fixed in 24b7fce: default 1 GiB + `--relay-credit-max-total` flag). With the fix: early/download 32 MiB PASS; full-duplex 16 MiB PASS. Full-duplex ≥24 MiB shows intermittent corruption/timeout with varying byte counts — a SEPARATE observation from the 16 MiB download cap, not fixed here, needs isolated re-test |
| TLS hot reload (local, 5.1.1) | — | 5/5 PASS: swap cert → new connection uses new cert after reload interval (no restart); invalid/garbage update rejected keeping last valid cert (`local_hotreload.sh`) |
| full wstp suite (feature) | — | all green, exit 0 |
| clippy `-D warnings` / fmt | — | clean |
| default-off (no feature) relay-credit | exit 2 | exit 2 (preserved) |

Real-binary fixed binary sha256:
`7add4e1baccf212607a0b3a11fcfc7766ca7d67b65ea954247e3e05697d0a513`
No-feature (default-off) binary sha256:
`faea9a87d69701df1feb888be009ffffafc4011274aed660f684a149afc78951`

Build: `cargo build --release --features client-bin,engineio-client,relay-credits
--bin wstp-e0` (and the no-feature equivalent). Static musl via workspace target.

## 4. CI

- `50595564006` (fix `44bb89e`): **success** — build-root-server,
  build-wstp-client, build-sstp-client, real-comms all success.
- `50595690518` (doc `a68f4c1`): **success** — all 4 jobs success.
- Prior P0 green `50574921943` (`292a465`): success (baseline).

## 5. Per-subsystem verdict

| Subsystem | Verdict | Basis |
|---|---|---|
| credit_bridge truncation fix (R33 P1) | **GO** | root-caused, fixed, deterministic regression, real-binary 8/8, CI green |
| relay-credit coexistence (R32) | **GO (experimental)** | large window p50 336µs/p99 755µs; small p50 328µs/p99 1208µs; 13/13 large matrix; 24-concurrent isolation; 40-cycle recovery; negatives budget boundaries |
| relay-credit fuzz/property | **GO (experimental)** | 2000 prelude (812/1188), 200 frame fuzz terminate, no panic/overflow |
| resource recovery / isolation | **GO (experimental)** | mass-disconnect recovery, IP-reuse isolation, 40 cycles |
| security negatives | **GO (experimental)** | direction/budget/oversize/reset fail-closed, exact boundaries |
| default-off behavior | **GO** | no-feature build compiles; `--mode relay-credit` exits 2; production paths untouched |
| TLS hot reload (R32 5.1.1) | **GO (core + OCI T31; K8s NOT RUN)** | local 5/5 + OCI T31 7/7 (24b7fce-era): swap cert → new connection uses new cert after reload, no restart (PID unchanged); invalid update rejected keeping last valid. OCI read-only mount, non-root 65532 caps-dropped, container PID unchanged across reload. K8s Secret propagation NOT RUN (no cluster) |
| init / hash-password / check-config | **CONDITIONAL GO** | implemented; Windows-hardware SSTP end-to-end (T21/T26) not run here |
| 4-transport correctness (ws/wss/polling/https-polling) | **CONDITIONAL GO** | matrix_big.sh covers 4 transports; sustained-bulk extension (P2) in progress |
| rc97/par16 curl-front SOCKS5 anomaly | **NO-GO / OPEN (pre-existing, separate)** | pre-existing WSTP-client curl-front par16 intermittent rc97; NOT the relay-credit path; bounded repro running; not root-caused here |
| Windows-hardware SSTP interop (T21/T26) | **NO-GO / UNVERIFIED** | requires Windows; not run; test-CA trust/revocation behavior unverified |

Legend: GO = qualified for experimental use with evidence; CONDITIONAL GO =
implemented with evidence but a named environment/interop check remains;
NO-GO / OPEN = pre-existing separate issue or not run, not claimed.

## 6. Remaining defects / limitations (honest)

- **rc97/par16 curl-front SOCKS5 anomaly**: pre-existing intermittent rc97
  (proxy-class) under full pars1–16 all-size q4096 on the WSTP client front.
  Separate from the relay-credit path (which this fix addresses). Bounded
  16-parallel repro attempted (`/tmp/opencode/par16_curl.sh`) but flaky/inconclusive
  in this environment (10 MiB×16×2 too slow; 1 MiB bounded run killed by
  cleanup interference) — **not root-caused here, not fixed, not claimed**.
- **TLS hot reload (5.1.1)**: reload MECHANISM locally validated (T27 core +
  T28 invalid-rejection) 5/5 via `local_hotreload.sh`: new connections use the
  swapped cert after the reload interval with no restart, and an invalid/garbage
  update is rejected keeping the last valid cert. Remaining: T31 container
  read-only directory mount + K8s Secret propagation (OCI T31 / cluster) not
  re-run here — podman is available but the containerized/K8s refresh path was
  not executed in this pass.
- **Windows-hardware SSTP** (T21/T26): native Windows standard-client interop,
  test-CA trust/revocation, MPPE-optional behavior — not run (no Windows).
- **Sustained-bulk / 16 MiB limitation (P1, fixed in 24b7fce; P2 partial)**: the
  16 MiB e2e cap was the experimental credit relay's default per-session
  `max_total` budget (16 MiB, hardcoded in cli.rs), NOT the fixture and NOT the
  R33 cancellation bug — confirmed via in-process (16 caps / 64 allows at
  32 MiB) and e2e (32 MiB early-download passes with the raised default; caps
  at 16 MiB when `--relay-credit-max-total 16MiB` is set). Fixed: default
  max_total raised to 1 GiB + override flags (24b7fce); maxtotal regression
  added. Now: early/download 32 MiB PASS, full-duplex 16 MiB PASS. SEPARATE
  open observation: full-duplex ≥24 MiB shows intermittent corruption/timeout
  with varying byte counts (not the 16 MiB cap, not fixed here) — needs
  isolated re-test and fixture-vs-impl isolation. 32/128/256 MiB sustained and
  the full-duplex large path remain to be re-validated cleanly.
- **e2e bounded-buffering/resource accounting**: to be quantified per P2/P5.

## 7. Reproducible commands

```bash
# fix build (relay-credits enabled)
cargo build --release --features client-bin,engineio-client,relay-credits --bin wstp-e0
# regression (in-process, content-verified)
cargo test --features client-bin,engineio-client,relay-credits \
  --test relay_credit_fix_regression
# full suite
cargo test --features client-bin,engineio-client,relay-credits
# clippy/fmt (CI gate)
cargo clippy --locked --features client-bin,engineio-client,relay-credits \
  --all-targets -- -D warnings && cargo fmt --all -- --check
# real-binary full-duplex window 1 MiB (fixed vs old)
bash /tmp/opencode/fulldup_w1m.sh <BIN> 1048576 2000000 8
# p32 large matrix
bash wstp/tests/p32_relay_credit_large.sh <FIXED_BIN> <OUT_DIR>
```

## 8. Non-claims (explicit)

- No production activation, master integration, tag, Release, or deployment.
- No security weakening, no new `unsafe`, no Engine.IO fork/replacement, no SSTP
  data-path change, no host network modification. Production queue default stays
  256.
- The fix is default-off (`relay-credits` feature); production builds that do not
  enable it are unaffected (default-off exit 2 preserved).
- Bounded/par16 and Windows-hardware results above are either in-progress or
  explicitly not run; they are not claimed as passing.