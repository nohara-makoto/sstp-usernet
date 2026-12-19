# R26 P7 — Architecture review: upstream backpressure vs credit-based stream control (2026-12-19)

Status: design + isolated PoC review. No production wire change, no
integration, no master/tag/Release/production/new 24 h soak, no host
route/DNS/firewall change. R25 HEAD `5165bf9`, candidate `fc1cce9`, R24
commits/manifests/binaries/evidence preserved. No upstream fork/mod, no new
own-code `unsafe`, no auth/ACL/Crypto Binding/privilege weakening.

## 1. Recommendation summary

Use an explicit, versioned credit/stream-control layer **only with a
pause-capable read boundary**. The pinned `engineioxide 0.18.1` /
`engineioxide-core 0.3.0` cannot provide inbound backpressure: the
synchronous `on_binary` is invoked fire-and-forget by the WS/polling loops,
and `Socket::reserve`/Permit is outbound-only. No unmodified Engine.IO
implementation/version checked provides a receive stream/pause. A credit
layer above engineioxide alone therefore bounds the application queue, not
the actual Engine.IO/transport receive memory (proved by the PoC's
non-credit-aware 32 MiB run: RSS ~57.7 MB, queue occupancy ~1,702 buffers,
while the credit-aware path is bounded at the configured window/queue in
passing cases).

Recommended production path (after review, not implemented here): a minimal
unmodified-engine Engine.IO server over the existing transport that owns the
read stream and applies the credit window before reading/enqueuing (or a
future upstream receive-stream/pause API), plus the P2 credit protocol and
P3 negotiation behind an isolated feature/experimental path. Keep the
current R25 wire/behavior and default queue 256 until a reviewed candidate
manifest and approval.

## 2. Alternatives comparison

| Option | Inbound pause | Meets P2 memory bound | Maintenance/footprint | Windows/musl | Verdict |
|---|---|---|---|---|---|
| engineioxide 0.18.1 + credits above | No (fire-and-forget `on_binary`) | No (app queue only; transport grows) | Active, MIT, axum/tower/tokio/tungstenite | Pure Rust app-level | Insufficient alone; keep only as legacy/last-resort bounded queue+close |
| socketioxide 0.19.2 | Not applicable (Socket.IO; outbound reserve only) | No for Engine.IO | Active, MIT | Same class | Not an Engine.IO inbound solution |
| Custom minimal Engine.IO server over the transport (own read stream) | Yes (server controls reads) | Yes, if the credit window bounds the read queue and all buffers | Project-controlled; moderate; must preserve EIO framing/transports | Same async stack; app TLS/provider | Recommended if credits are approved |
| Different unmodified Engine.IO version with receive stream | Unknown/none found | Would if it exposes pause/stream | Re-check on future releases | — | None found; re-check only |
| In-band credits over existing transport without read pause | No | No (does not bound the Engine.IO read queue) | Low wire/integration | — | Only with the custom server/future API |
| Bounded queue + close-on-full (R25) | No | No (last-resort policy, not backpressure) | Existing | — | Documented limitation/last resort for retransmit-allowed cases |

## 3. Proposed protocol (summary; full spec in P2/P3)

- Versioned negotiation (v0 legacy opt-in vs v1 credit); explicit both-way
  SETTINGS; no silent downgrade; fail closed on unsupported/invalid.
- Messages: SETTINGS, DATA, CREDIT (cumulative per direction, nonce),
  FIN (directional), RESET (bounded cleanup, no silent retransmission).
- Independent directional byte credits; credits granted only when bounded
  receive capacity is released (app queue slot/byte freed, plus the
  configured transport write/flush policy); max frame negotiated; per-session
  and global memory budgets; bounded control capacity/priority independent
  of data credits; no overflow/duplicate/unauthorized expansion; no silent
  loss/ambiguous retransmission; fair scheduling; correct directional FIN
  and reverse communication; bounded abnormal termination; existing inner
  TLS 1.3/RPK auth and ACL preserved; compatible with all four EIO
  transports only when the transport can pause/poll-admission control.
- Memory bound (per direction/session, all layers):
  `transport_in_flight <= min(credit_window, transport_bounded_capacity,
  frame/TLS/intermediate buffers)`; `global_in_flight <= sum(windows) +
  headroom <= global_budget`; application-byte credits require a transport
  reserve factor or transport-byte-denominated windows. TLS record expansion,
  EIO fragmentation/frame limits, and intermediate buffers are included in
  the bounded capacity; the PoC measures/configures rather than assumes.

## 4. State diagrams (summary)

Connection: NEW -> NEGOTIATING -> OPEN -> CLOSING -> CLOSED; invalid
transition/control -> ERROR -> CLOSED (bounded cleanup). Version mismatch ->
ERROR/RESET, no fallback. Per-direction sender: IDLE -> OPEN -> EXHAUSTED
(wait for credit) -> OPEN; FIN_SENT -> FIN_WAIT (reverse open) -> CLOSED.
Receiver: READING (grant credits on release) -> EXHAUSTED (pause read) ->
READING; FIN_RECEIVED -> HALF_OPEN -> CLOSED. Stream: OPEN -> half-open ->
CLOSED or RESET/ERROR -> CLOSED. Cleanup cancels tasks/queues/FDs, releases
state, notifies the app with a bounded error; absolute deadlines; delivery
is proven end-to-end, not by a fixed sleep.

## 5. PoC evidence and reproducibility

`docs/R26_P4_ISOLATED_POC_RESULTS_20261219.md`; source under
`r26_poc/` (experimental, TCP loopback, credit vs nofire, metrics). Key
results:
- Credit-aware 256 KiB echo/upload/download: PASS with hash integrity and
  release-based credits.
- Non-credit-aware 32 MiB discard: client sent 32 MiB; server peak RSS
  57,708 KB / PSS 46,639 KB vs ~23 MB baseline, peak queue+hold 1,702
  buffers (~27 MiB at 16 KiB) with a slow reader — the integration gap:
  logical credits do not bound transport/queue memory without a read pause.
- BLOCKED in this pass: 1 MiB+/32 MiB echo final FIN/result/hash assertion
  did not complete within the harness timeout despite credits/bytes reaching
  the full size (32 MiB log shows credits to 33,456,128 in both directions);
  >window upload (300,000 > 262,144) client path did not process server
  credits (server logged credits 16K..262,144; client logged none) while the
  concurrent echo path did process credits — treated as a PoC app/harness
  defect, not a product claim; WS/WSS/HTTP Polling/HTTPS Polling adapters,
  cancellation/RESET/invalid-credit/oversized-frame scenarios, and 128 MiB/
  1 GiB were NOT IMPLEMENTED/RUN. The full P4 matrix is not green.

## 6. Compatibility/security analysis

- Version negotiation/fail closed/no silent downgrade/legacy opt-in: P3.
- Auth/ACL/Crypto Binding unchanged; control inside TLS 1.3/RPK; no new
  egress; control integrity inherited; RESET reasons non-sensitive; DoS
  budgets/rates/absolute deadlines; no secrets in logs.
- Four-transport accounting: EIO v3/v4, WS/WSS/HTTP(S) polling boundaries,
  fragmentation/frame limits, TLS expansion, intermediate buffers; polling
  must bound/withhold long-polls rather than accept unbounded requests. The
  PoC only implemented TCP; the four-transport requirement is unmet here.
- Legacy limitations separated from new guarantees; mixed mode explicit/opt-in.

## 7. Recommended implementation plan

1. Fix the PoC harness finalization/final-FIN and the >window upload client
   path; implement the four transport adapters and the negative scenarios
   (cancellation/RESET/invalid credit/oversized frame), then rerun the full
   P4 matrix with metrics and PASS/FAIL/BLOCKED.
2. Build/select a pause-capable Engine.IO read boundary (minimal unmodified
   server over the transport, or a future upstream receive-stream/pause
   API); do not fork upstream; preserve EIO framing/transports/TLS.
3. Implement the P2 credit protocol and P3 negotiation behind an isolated
   experimental path/feature flag, with the memory-bound accounting and
   control-priority/overflow/duplicate tests; keep the production wire
   unchanged until a candidate manifest/review.
4. Run P5 window sweep (64 KiB/256 KiB/512 KiB/1 MiB/4 MiB; BDP, credit
   batching, control overhead, interactive latency with an app-level delay
   harness, not host network changes) and P6 isolated matrices (clean
   full parallel, q256 known P1 cells separate) on fixed binaries; verify
   CI and the SSTP 846/846 baseline; keep TUN prep independent.
5. Candidate manifest + architecture/security review before any production
   wire change/integration; then master/tag/Release/production/soak only
   with separate approval.

## 8. Explicit PASS/FAIL/BLOCKED

- PASS (design/analysis): P1 upstream investigation (no unmodified
  Engine.IO inbound pause found); P2/P3 designs; P4 small credit-aware
  256 KiB integrity/upload/download and the non-credit-aware 32 MiB memory
  gap; P5 small byte-window sweep 64 KiB–4 MiB at 256 KiB payload (all
  PASS, queue elements fixed at 256, ~0.10 s, server RSS ~23.4 MB, queue
  occupancy 0) with the caveat that BDP/latency/control-overhead and
  32/128 MiB/1 GiB sweeps are BLOCKED/NOT RUN (PoC large finalization and
  >window upload client-path issues); P6 CI success/SSTP 846/846
  baseline/no SSTP diff/TUN plan intact; clean 10 MiB-only q4096 62/62 and
  pars1 clean cells.
- FAIL/BLOCKED (known, explained): pinned engineioxide inbound pause absent
  (P1); P4 full matrix not green (large final-FIN/result, >window upload
  client path, four transports, negative scenarios, 128 MiB/1 GiB not
  run); P5 large 32/128 MiB/1 GiB and BDP/latency/control-overhead
  evaluation BLOCKED/NOT RUN (PoC harness finalization/final-FIN and
  >window upload client-path issues); the full pars1–16 all-size q4096
  matrix is NOT GREEN and the anomaly is reproducible without concurrent
  load (92 CURL_ERROR `rc=97` at 262,144 par>=2 plus larger sizes, 1
  CONNECTION_RESET, 1 HARNESS_ERROR, 64 PASS, HTTP preflight failure); it
  is not classified harness-only pending isolation/root-cause. Clean
  10 MiB-only q4096 62/62 and pars1 full q4096 10/10 remain separate
  evidence; q256 full parallel has the known P1 10 MiB POST cells; raw TCP
  FIN propagation not implemented (design only); WSTP passive/TUN and U3
  real ABC NOT RUN/BLOCKED; new soak/master/tag/Release/production.
- No production wire change or integration; no unsafe/fork/auth weakening.