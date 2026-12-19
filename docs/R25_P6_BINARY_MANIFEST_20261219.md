# R25 candidate binary manifest (WSTP queue default/shutdown/P1-P2 docs and tests, 2026-12-19)

Status: **candidate / not merged to master; no tag/Release/production.**
R24 commits `389977b` and `60515c2`, their manifests, binaries, and all
evidence are preserved. This manifest covers the R25 candidate commit
`fc1cce986467f909025c9f97ffe6569acb3f8014` on `feature/unified-client`.
No wire-protocol change, no upstream fork/mod, no new `unsafe`, no
auth/ACL/Crypto Binding weakening.

## 1. Git / baseline

- R25 candidate HEAD: `fc1cce986467f909025c9f97ffe6569acb3f8014`.
- R24 commits: `389977b9d8fd3d14b6f5b368a520c47e0c57a50a` (fix),
  `60515c2ed904c8e77819b29dee6a0efba5028064` (docs/manifest).
- Prior C1 HEAD: `3f2fc265823a1698daa6e167ba356f6acdfd4582`.
- Quality baseline (preserved): `f4935103b99f75de366d06a62b93d3944ad19f76`.

## 2. P0 queue decision (explicit)

- Candidate default: **256** (restored).
- 512: high-load comparison only.
- 4096: experimental comparison only; **not** claimed as a root-cause fix.
- Evidence that a larger queue only postpones: 10 MiB upload EOF=no truncates
  at ~0.39 MiB (q64), ~1.22 MiB (q256), ~2.0 MiB (q512); q4096 passes 10/32
  MiB. Full-duplex 10 MiB fails at q256, passes at q4096 (postponement).
- The root cause is the Engine.IO server receive path lacking bounded
  backpressure (P1); see `docs/P1_ENGINEIO_BACKPRESSURE_LIMITATION_20261219.md`.

## 3. Target binaries and SHA256

Release musl static (manifest of record):

| Binary | Path | SHA256 |
|---|---|---|
| wstp-client | `build/r25/target/x86_64-unknown-linux-musl/release/wstp-client` | `f6fd2d07b600873c13e17040777887266a5ca3786ea322919775942d0113d15b` |
| wstp-e0 | `build/r25/target/x86_64-unknown-linux-musl/release/wstp-e0` | `e723efd67247688bd1f7d957036ca986dc6727320f50c98ce13819b5b4fa4ef3` |
| sstp-usernet (root) | `build/r25/target/x86_64-unknown-linux-musl/release/sstp-usernet` | `443c251edd746c3d00a516c97cb568ddc5e2c230f7246cc64596232af7f21dd3` |

Debug test binaries (matrix/p2 fixed target):

| Binary | SHA256 |
|---|---|
| `build/r25/target/debug/wstp-client` | `bbfa417fe05c16412f99d8f673eae0cec594ad71558a87063d83f11b44077bb3` |
| `build/r25/target/debug/wstp-e0` | `1ff5286ce938b7002f050a007a2ac82f3f22d18dd3224f4c493c0d7401aadceb` |
| `build/r25/target/debug/sstp-usernet` | `96ba6d8e77b82bbf15af2b5b8b0b0f7e000dcd8ebd7af4fec0eea5f1f375508f` |
| `build/r25/target/debug/sstp-client` | `87ecefcb379c10035eee16d63acbc48f31ca9ba2cff1a8d0754591562a44ea30` |
| `build/r25/target/debug/qa_setup` | `61bdb9b28f3c29b2ee84f101b920bdd62b8a91bfddc14a5fc20fcc55002a95a4` |

R24 preserved: `389977b`/`60515c2`, R24 release SHAs
(`a58ce8d5…`, `295477f7…`, `040c885a…`), R23 binaries/SHAs, all evidence.

## 4. Build conditions / static check

- `cargo build --release --target x86_64-unknown-linux-musl -p wstp-experimental
  --bin wstp-client --bin wstp-e0 --features client-bin,engineio-client`
- `cargo build --release --target x86_64-unknown-linux-musl --bin sstp-usernet`
- Debug test bins: same without `--release`, target `debug`.
- `Cargo.lock`/toolchain fixed; rustls 0.23.48, engineioxide 0.18.1,
  socketio-next 0.2.1, axum 0.8.9, tokio 1.x, aws-lc-rs, etc.
- Release musl: static-pie, no PT_INTERP, 0 NEEDED (same profile as R24;
  re-checked for wstp-e0/root in the R24 static check; R25 rebuilt with the
  same profile).
- No upstream forks/mods, no new own-code `unsafe`, no auth/ACL/Crypto
  Binding/privilege changes.

## 5. Fix scope (R24 fixes retained; R25 P0/P2)

- R24 retained: adapter poll_shutdown notify+drain; engine_server post-drain
  bounded cleanup; relay half-close mode for app EOF (reverse preserved);
  default queue was 4096 (now restored to 256 per P0).
- R25 P0: candidate default 256; 512 high-load; 4096 experimental.
- R25 P2: post-drain cleanup uses an absolute `tokio::time::Instant` deadline
  and is explicitly **not** delivery proof; delivery is proven by end-to-end
  final-data/hash tests and the peer closing after drained frames.
- P1: documented architectural limitation (engineioxide 0.18.1/core 0.3.0
  `on_binary` is fire-and-forget with no pause/backpressure; socketio-next
  front→server does await transport writes). No code backpressure fix without
  an approved alternative (different unmodified Engine.IO version, a custom
  Engine.IO server over the transport, or an in-band flow-control wire design
  for review). Queue size is not claimed to fix it.
- Test-only: `/echo-fin` (FIN-dependent upstream), `p2_duplex.py`
  (full-duplex), p2 `--slow-read-ms`/`--cancel-after`/`--fin-upstream`,
  matrix default 256.

## 6. Fixed test target and results (R25)

- SSTP matrix (R25 root sstp-usernet/sstp-client/qa_setup): **846/846 PASS,
  0 fail, 0 status_mismatch, 0 missing_reconciled**; max client RSS 21 MB,
  server RSS 93 MB, FDs 28/27.
- WSTP full matrix pars1 rep1: q4096 **10/10 PASS/0 FAIL**; q256 **8/10**
  with the only 2 failures the 10 MiB POST cells (`rc=56` reset) — the P1
  architectural limitation at the candidate default.
- WSTP 10 MiB-only matrix q4096 rep1 (pars 1-16, both fronts): **62/62
  PASS/0 FAIL** (parallel coverage).
- p2 upload q4096 ws sizes 1 KiB-32 MiB, EOF yes/no, both fronts: **32/32**.
- p2 download close 8/10/32 MiB q4096 both fronts: **6/6**; polling 2/10 MiB
  q4096 both fronts **4/4**; 32 MiB keep-alive q256/q4096 both fronts
  **2/2 each**.
- Slow-read download 10 MiB q256/q4096 both fronts: **4/4**; slow-send upload
  10 MiB q4096 both fronts: **2/2**.
- Full-duplex (`p2_duplex.py`): q256 1 MiB both fronts PASS, 10 MiB both
  fronts FAIL (reset, P1 architectural); q4096 1 MiB/10 MiB both fronts
  **4/4**.
- Cancellation + recovery: q4096 10 MiB mid-upload cancel -> client
  `CANCELLED`, followed by 1 KiB **OK** (recovery); q256 10 MiB reset is the
  P1 architectural limit (server closed ~1.2 MiB before the 5 MiB cancel),
  1 KiB recovery OK.
- Resilience (2 MiB, q4096): **PASS** (drain/dedup/proxy stop no-direct/
  abnormal exit FD cleanup/no direct/recovery).
- Latency (WSTP, R24/R25 wstp binaries, rate-limited 20 MiB/s, q512):
  p50 ~1.38-1.58 ms, p95 ~5.9-35.8 ms, max ~11.6-59.8 ms, ~19.9 MiB/s,
  no regression vs R22 q512.
- `cargo test -p wstp-experimental` pass; `cargo fmt --check` pass;
  `cargo clippy --all-targets -- -D warnings` (wstp + root) pass;
  release musl static check (static-pie/no PT_INTERP/0 NEEDED).
- P2 FIN-dependent upstream (`/echo-fin`): FAIL 408/NO_FIN_TIMEOUT (both
  fronts, 1 KiB/1 MiB, q256) — the existing wire does not propagate TCP FIN
  in the half-close-preserving mode; control `/echo` (Content-Length) EOF=yes
  1 MiB q256 both fronts PASS (reverse preserved). Protocol-FIN design
  outlined for review (no wire change).

## 7. BLOCKED / NOT RUN / caveats (not PASS)

- **P1 backpressure root cause unresolved** with the pinned upstream APIs:
  q256 large upload/full-duplex 10 MiB FAIL/BLOCKED (close-on-full,
  explained by P1). 4096 experimental passes but is postponement, not a fix.
- Full WSTP matrix pars>1 (rep2/rep3, par>1) showed harness `rc=97`
  immediate/proxy-class failures under concurrent execution; the pars1 full
  and 10 MiB-only rep1 (par2-16) are clean, and p2/polling/32 MiB/slow/
  duplex/cancel pass. A clean serial/parallel-isolated full matrix re-run
  with no concurrent load is needed before claiming 846/846; the harness
  anomaly is evidenced (pars1 clean, 10 MiB-only rep1 62/62, p2 pass), but
  the full pars>1 matrix is not claimed green.
- Raw TCP FIN propagation not implemented; protocol-FIN versioned design
  outlined, no wire change, separate review/approval.
- WSTP passive accept/TUN not implemented (C2/P6 design; U3 real ABC
  NOT RUN/BLOCKED).
- New 24 h soak, master integration, tags, Release, production: not done
  (separate approval). Windows CI run `50478325745` (fc1cce9) was pending at
  manifest time; R24 runs `50465388512`/`50465714072` are success; base
  `50453429908` (3f2fc26) success. No master/tag/Release/production.

## 8. Evidence

`/home/makoto/build/tmp/r25_p2/` (FIN/reverse/queue/duplex/cancel/slow-read/
slow-send), `r25_full_q{4096,256}_pars1`, `r25_10m_rep1`,
`r25_sstp_matrix` (846/846), `r25_resilience` (R24), `r24_lat_q512` (latency),
`r25_release_build.log`; docs P1/P2/P6/P7 and the R24 manifest.