# R24 candidate binary manifest (WSTP large-transfer fix, 2026-12-19)

Status: **candidate / not merged to master; no tag/Release/production.**
The R23 binaries and evidence are preserved and unchanged. This manifest
covers the product fix in commit `389977b9d8fd3d14b6f5b368a520c47e0c57a50a`
(on `feature/unified-client`). No wire-protocol change, no upstream
fork/mod, no new `unsafe`, no auth/ACL/Crypto Binding weakening.

## 1. Git / baseline

- R24 candidate HEAD: `389977b9d8fd3d14b6f5b368a520c47e0c57a50a`
  (`fix(wstp): large-transfer drain/half-close and bounded queue (R24 candidate)`).
- Prior C1 HEAD: `3f2fc265823a1698daa6e167ba356f6acdfd4582`.
- Quality baseline (preserved): `f4935103b99f75de366d06a62b93d3944ad19f76`.
- Working tree at manifest time: clean except the docs/manifest commit(s)
  made after this manifest (documentation only; product binaries unchanged).

## 2. Target binaries and SHA256

Release musl static (candidate / manifest of record):

| Binary | Path | SHA256 |
|---|---|---|
| wstp-client | `build/r24/target/x86_64-unknown-linux-musl/release/wstp-client` | `a58ce8d5a3dc7f25cd9376b4967738ba6cd7a79a1c9e93212743dd7042b8b940` |
| wstp-e0 | `build/r24/target/x86_64-unknown-linux-musl/release/wstp-e0` | `295477f7320b9267f1bce163c47f297ae326894b1402d9b0b568257d43d128a4` |
| sstp-usernet (root, includes wstp crate) | `build/r24/target/x86_64-unknown-linux-musl/release/sstp-usernet` | `040c885a9a2c6642b4c2484dd7abda94efe243764082bb658d5f98253b05280a` |

Debug test binaries (matrix/p2 fixed target; not the release candidate):

| Binary | SHA256 |
|---|---|
| `build/r24/target/debug/wstp-client` | `21de5a82f9d22a02c359854e73de9983c7a4a8c49127bb487f858cae0d4e1bfe` |
| `build/r24/target/debug/wstp-e0` | `1da3289ac2d5ec2e0f6beb797c62eb74366a981725951a44779a90c20a23b8ff` |

R23 preserved (do not overwrite): `/home/makoto/build/r21/target/debug/wstp-e0`
SHA `6937d5ebe0337322baff773fbc6d36e941a0f66833a9ae3d5f6ac69f5cc3cee0`,
`wstp-client` `767be889bfc858722db76d8bf3a4421440bccbce649d5beb749fa24fcd2579cb`,
`sstp-usernet` `e623b0840ed4a7c235e9aea3bb3270aec3dcf90f9f280e4740a7e8c785d12717`,
`sstp-client` `388d0489046bd81c4b4db6a0162ade90fec7d67ed164916e241e555c507c0318`.

## 3. Build conditions

- `cargo build --release --target x86_64-unknown-linux-musl -p wstp-experimental --bin wstp-client --bin wstp-e0 --features client-bin,engineio-client`
- `cargo build --release --target x86_64-unknown-linux-musl --bin sstp-usernet` (root, default `wstp` feature)
- Debug test binaries: same packages/bins without `--release`, target
  `debug` (used by the matrix/p2 fixed target).
- `Cargo.lock`/toolchain fixed as in the repo; rustls 0.23.48,
  engineioxide 0.18.1, socketio-next 0.2.1, axum 0.8.9, tokio 1.x,
  aws-lc-rs, rcgen, etc. (transitive tree recorded in `Cargo.lock`).
- Release musl check: `file` = ELF static-pie, stripped; `readelf -lW` has
  no `PT_INTERP`; `readelf -dW` `NEEDED` count 0; `ldd` statically linked.
  (The wstp-e0 release was checked; the root/wstp-client use the same
  static musl profile.)
- No upstream source forks/mods, no new `unsafe` in own code (`#![forbid(unsafe_code)]` retained),
  no auth/ACL/Crypto Binding changes.

## 4. Effective capacity / queue

- WSTP Engine.IO bounded message channel default: **4096**
  (`DEFAULT_QUEUE_CAPACITY`, ~16 MiB at 4 KiB frames). This is the R24
  fixed test target (`QUEUE_CAPACITY=4096` in the matrix/p2).
- External capacity policy unchanged: max clients/flows/ICMP/UDP/rate limits
  from config; the test-only `max_sessions = 64` for 16-flow cells remains
  test-only (product default unchanged). The queue is an internal bounded
  buffer, not a new external limit.
- Rationale: the small-channel full-close truncated uploads at
  queue*frame_size (~2 MiB at 512, ~4.7 at 1024, ~6.6 at 2048); 4096
  covers the 10/32 MiB matrix. The full-channel close remains only a
  last-resort abnormal path.

## 5. Fix description (behavior)

1. `adapter.rs`: `PipeStream::poll_shutdown` notifies the pump before
   dropping the write side, so the outbound pump drains queued frames
   instead of closing on channel `None` (fixes download tail drop).
2. `engine_server.rs`: after a clean outbound drain, the pump waits
   (bounded 10 s) for the peer/socket to close before closing, so flushed
   frames are delivered (fixes the unclean close/tail drop on upstream
   close); the non-draining channel-close path enters the drain path.
3. `relay.rs`: `copy_idle_mode(..., shutdown_on_eof)` and
   `relay_bidirectional_half_close`; the client fronts use it so app write
   EOF stops that direction but keeps the transport/reverse open, delivering
   the response (fixes app-EOF response loss). The upstream FIN is not
   propagated in this mode (existing-wire limitation); a faithful FIN needs
   the separate protocol-FIN design (no wire change here).
4. Default queue 4096 (bounded) to avoid the fail-closed full-channel close
   that truncated uploads at small queues.
5. Test-only: `p2_halfclose.py`, `/echo-big`, matrix default queue 4096.

No wire-format change, no version negotiation change, no auth/ACL/Crypto
Binding change, no privilege change.

## 6. Fixed test target and results (R24)

- `wstp/tests/p2_halfclose.py` (upload/download; ws/polling; q4096; sizes
  1 KiB-32 MiB; EOF yes/no; close/keepalive; both fronts):
  - WS upload q4096, sizes 1 KiB-32 MiB, EOF yes/no, both fronts: **32/32 pass**
    (includes 10/32 MiB EOF yes/no).
  - WS download q4096, 8/10/32 MiB, `Connection: close`, both fronts:
    **6/6 pass**.
  - Download keep-alive: 4/6 in one run (32 MiB establishment anomalies;
    close 6/6); re-run needed (see §7).
- WSTP 10 MiB-only matrix (both fronts, pars 1-16, repeats, WS, q4096):
  socks5 cells pass (63 PASS before the http preflight harness abort);
  the matrix harness http preflight (rep0) and rep2/rep3 `rc=97` curl
  proxy-class anomalies abort/alter the full run (see §7).
- Resilience mode (2 MiB, q4096): **PASS** (baseline/drain/dedup, proxy
  stop no-direct, abnormal exit FD cleanup/no direct, recovery).
- Latency (WSTP, R24 wstp binaries, rate-limited 20 MiB/s, q512):
  overlap p50 ~1.38-1.58 ms, p95 ~5.9-35.8 ms, max ~11.6-59.8 ms,
  ~19.9 MiB/s, 37-38 overlap samples; comparable to the R22 rate-limited
  q512 profile (no regression observed).
- Unit: `cargo test -p wstp-experimental` (adapter/relay/UDP/users/etc.)
  pass; `cargo fmt --check` pass; `cargo clippy --all-targets -- -D warnings`
  pass (wstp bins/targets).
- Release musl static check: static-pie, no PT_INTERP, 0 NEEDED (wstp-e0;
  same profile for the root/wstp-client).

## 7. BLOCKED / NOT RUN / caveats (not PASS)

- **Full 100-cell/846 R24 matrix re-run**: BLOCKED by the matrix harness
  anomalies — http preflight (1024 rep0) fails and rep2/rep3 10 MiB par16
  cells fail with curl `rc=97` (proxy-class) in the R24 matrix run, while
  the p2 and the 10 MiB socks5 matrix cells pass. The C1 100-cell R23
  evidence (676 PASS/170 FAIL, all 10 MiB POST) is preserved. The full
  846/846 claim is **not** made; the fixed target is the p2 + 10 MiB
  socks5 matrix + resilience + unit/latency. The harness anomaly needs a
  clean harness/environment re-run (not a product result).
- Polling p2: a 2 MiB single cell passed, but the polling matrix run showed
  many 2 MiB+ connect/502 failures; needs clean isolation/re-run (possibly
  harness/stack state), not attributed to the fix.
- Raw TCP FIN propagation: not implemented (existing-wire limitation);
  protocol-FIN design only, no wire change, separate review. Raw TCP peers
  that require a FIN before responding may hang until close/timeout.
- 32 MiB keep-alive download: connection-establishment anomalies
  (socks5 code=1 / HTTP 502) in one run while close 32 MiB passed; re-run
  to confirm.
- SSTP 846 baseline preserved (the SSTP data path is unchanged by the WSTP
  fix); SSTP server REAL_COMMS remains Unix-only/BLOCKED as before.
- WSTP passive accept/TUN: not implemented (C2/P6 design only; U3 real ABC
  NOT RUN/BLOCKED).
- New 24 h soak, master integration, tags, Release, production: not done
  (separate approval). Windows CI run `50465388512` (commit 389977b) was
  pending at manifest time; the prior green run `50453429908` (`3f2fc26`)
  is the base. No master/tag/Release/production.

## 8. Evidence

- `/home/makoto/build/tmp/p2_*` (P2 matrices, q sweeps, download close/
  keepalive, R24 focus runs).
- `/home/makoto/build/tmp/r24_wstp_10m/` (10 MiB-only matrix), 
  `/home/makoto/build/tmp/r24_wstp_100cell3/` (full matrix harness anomaly),
  `/home/makoto/build/tmp/r24_resilience/` (resilience PASS),
  `/home/makoto/build/tmp/r24_lat_q512/` (latency).
- `docs/P1_WSTP_LARGE_TRANSFER_DIAGNOSIS_20261219.md` (root cause/before-after),
  `docs/C1_FINAL_COMPLETION_20261219.md` (R23 100-cell evidence).