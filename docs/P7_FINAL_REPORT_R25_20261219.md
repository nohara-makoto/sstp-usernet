# R25 final report — backpressure/half-close re-evaluation and candidate (2026-12-19)

English report per the R25 language requirement. R24 commits/manifests/
binaries/evidence preserved. No master/tag/Release/production/new 24 h soak/
wire change/host route-DNS-FW/auth/ACL weakening/upstream fork/new unsafe.

## 1. Root causes and evidence

1. **Server receive path lacks bounded backpressure (P1, unresolved).**
   engineioxide 0.18.1/core 0.3.0 calls the synchronous `on_binary` from the
   WebSocket/polling read loops fire-and-forget and keeps reading; there is
   no pause/resume/backpressure handle (the Socket `reserve`/Permit is
   outbound only). The handler's bounded queue + close-on-full is not correct
   backpressure. socketio-next 0.2.1 front→server does await transport writes
   (WebSocket sink send / polling HTTP POST), so that direction backpressures.
   Evidence: q64/256/512 10 MiB upload truncates ~0.39/~1.22/~2.0 MiB;
   q4096 passes (postponement). See `docs/P1_ENGINEIO_BACKPRESSURE_LIMITATION_20261219.md`.
2. **App EOF truncating the response (R24 fix, retained).** The front relay
   terminated the session on app write EOF, cutting the reverse. The
   half-close relay keeps the transport/reverse open; `/echo` Content-Length
   EOF=yes 1 MiB q256 both fronts PASS.
3. **Download tail/unclean close on upstream close (R24 fix, retained).**
   The outbound pump now drains (notify) and uses an absolute cleanup
   deadline (not delivery proof); download close 8/10/32 MiB q4096 6/6 PASS;
   slow-read 10 MiB q256/q4096 4/4 PASS.

## 2. Backpressure architecture and queue/memory bounds

- Correct bounded inbound backpressure is **not available** with the pinned
  engineioxide API. Alternatives for review (not implemented): a different
  unmodified Engine.IO server version/crate with a receive stream; a minimal
  Engine.IO server over the transport with AsyncRead/Write backpressure; an
  in-band WSTP flow-control/credit wire design (versioned, separate
  approval); or bounded queue + close-on-full only as a documented last
  resort for retransmit-allowed cases (not the general reliable-stream fix).
- Queue bounds: candidate default 256; 512 high-load comparison; 4096
  experimental. Bounded per-session Engine.IO message channels; external
  capacity limits (clients/flows/ICMP/UDP/rate) unchanged. A larger queue
  only postpones the full (evidence above); it is not a fix.

## 3. Half-close correctness

- Bounded drains use absolute deadlines; the post-drain peer-close wait is a
  cleanup bound, explicitly not delivery proof (delivery is proven by
  end-to-end hash/final-data tests and the peer closing after drained
  frames). Drop-before-registration is covered by the pumps' registered/
  enabled Notified (W9) and the non-draining channel-None drain path; a
  first-poll window unit test is recommended follow-up.
- TLS 1.3 close_notify is directional/session-level; the half-close mode
  intentionally does not send a TLS shutdown on app EOF (it keeps the
  transport/reverse), so no upstream TCP FIN is sent.
- EOF-dependent upstream `/echo-fin` (responds only after FIN): FAIL 408/
  NO_FIN_TIMEOUT (both fronts, 1 KiB/1 MiB, q256) — the existing wire does
  not propagate TCP FIN in the half-close-preserving mode. Control `/echo`
  (Content-Length) EOF=yes 1 MiB q256 both fronts PASS (reverse preserved).
  A versioned protocol-FIN compatibility design (new control, version
  negotiation, old-client no-op/error, auth/Crypto Binding unchanged, tests)
  is outlined for review; no wire change without approval.

## 4. Before/after (R24 -> R25, candidate default 256 unless noted)

| Scenario | R24 (q4096) | R25 (q256 default) | R25 (q4096 experimental) |
|---|---|---|---|
| SSTP 846 | (R23 baseline PASS) | **846/846 PASS** | n/a |
| WSTP full pars1 rep1 10 MiB POST | pass (q4096) | **FAIL (2 cells, P1 architectural)** | pass 10/10 |
| WSTP 10 MiB-only rep1 pars2-16 | pass 62/62 (q4096) | not the default | 62/62 (q4096) |
| p2 upload q4096 1 KiB-32 MiB EOF yes/no | 32/32 | same binaries | 32/32 |
| p2 download close 8/10/32 MiB | 6/6 | same | 6/6 |
| slow-read 10 MiB / slow-send 10 MiB | pass | 4/4 / 2/2 | pass |
| full-duplex 10 MiB | q4096 pass | **FAIL (P1 architectural)** | pass 4/4 |
| cancel + 1 KiB recovery | q4096 cancel/recovery | same | pass |
| resilience 2 MiB | PASS | PASS (q4096) | PASS |
| latency q512 rate-limited | no regression | no regression | no regression |

## 5. Test results / fixed target

- SSTP 846/846 PASS (0 fail/status_mismatch/missing); RSS/FD recorded.
- WSTP full pars1 q4096 10/10, q256 8/10 (10 MiB POST architectural FAIL);
  10 MiB-only rep1 q4096 62/62 (par2-16).
- p2 upload 32/32 q4096; download close 6/6; polling 4/4; 32 MiB keep-alive
  2/2 q256/q4096; slow-read 4/4; slow-send 2/2; full-duplex q256 1 MiB
  pass/10 MiB fail, q4096 4/4; cancel q4096 + 1 KiB recovery; resilience
  PASS; latency no regression; unit/fmt/clippy/release-static pass.
- P2 FIN test FAIL (limitation) + control PASS; P1 limitation documented.
- fmt/clippy/unit pass; release musl static-pie/no PT_INTERP/0 NEEDED.

## 6. Manifest / Git / CI

- R25 manifest: `docs/R25_P6_BINARY_MANIFEST_20261219.md`; Git SHA
  `fc1cce986467f909025c9f97ffe6569acb3f8014`; release musl SHAs
  wstp-client `f6fd2d07…d15b`, wstp-e0 `e723efd6…4ef3`, root
  sstp-usernet `443c251e…2af7f21dd3`; debug test bins listed in the manifest.
- CI: `50478325745` (fc1cce9) pending at report time; R24
  `50465388512`/`50465714072` success; base `50453429908` success.
- R24 commits `389977b`/`60515c2`, R24/R23 binaries/evidence preserved.

## 7. Limitations / explicit PASS-FAIL-BLOCKED

- PASS: SSTP 846/846; WSTP 10 MiB-only q4096 rep1 62/62; full pars1 q4096
  10/10; p2 upload/download/polling/32 MiB/slow-read/slow-send q4096;
  full-duplex q4096 4/4; cancel q4096 + recovery; resilience; latency;
  unit/fmt/clippy/static.
- FAIL/BLOCKED (known, explained): q256 large upload/full-duplex 10 MiB
  (P1 backpressure architectural); full pars>1 matrix harness rc=97 under
  concurrency (pars1 clean, 10 MiB-only rep1 62/62, p2 pass; a clean
  isolated full re-run is needed before 846/846); FIN-dependent upstream
  (existing wire cannot propagate FIN; protocol-FIN design pending).
- NOT RUN/BLOCKED: raw TCP FIN implementation (design only); WSTP passive/
  TUN (C2/P6 design; U3 real ABC NOT RUN); new soak/master/tag/Release/
  production; new CI conclusion pending.

## 8. P6 independent TUN prep

`docs/P6_TUN_CONCRETE_PLAN_20261219.md` stands (common packet/flow engine,
OS-specific TUN/route/DNS isolated, SSTP reuses PPP/IP, WSTP reuses the L4
relay, no server TUN/raw/extra capability, TUN-off preserved, dependencies/
phases/harness T57-T59, Windows Wintun investigation, U3 passive-accept
alignment). R25 added no product TUN code; the common engines and
unprivileged server architecture are preserved. Isolated harness preparation
(clean network/controls, mock vs real underlay, resource/cleanup, TUN-off
regression) remains independent of the unresolved WSTP backpressure defect;
real passive/ABC 12-direction remains NOT RUN/BLOCKED.