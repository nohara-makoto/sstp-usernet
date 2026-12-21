# R37 — Seamless session handover PoC design and status

Base: `85e5bc0`. Scope: planned physical-session rotation / make-before-break
to provide continuous logical stream within library limits. Implementation is
an isolated experimental path; existing SSTP/WSTP paths preserved. Yamux PoC
default-off; no formal adoption; no upstream fork/mod; no unsafe; no custom
ACK/retransmit/sequence unless existing APIs provably cannot guarantee a safe
seam (then report).

## Status summary

- P3 make-before-break: **design documented; mid-stream implementation
  BLOCKED** (see BLOCKED reasons). CONNECT-boundary rotation is the current
  model.
- P4 artificial-threshold continuity: **NOT RUN** (requires the P3 handover;
  mid-stream seam BLOCKED). Test matrix defined below.
- P5 seamlessness/resource metrics: **NOT RUN** (no handover implemented).
- P6 Long Polling: **NOT RUN** (after WS; not evaluated; not removed).
- P7 A/B/C/D comparison: **NOT RUN** (C/D need the handover; A baseline and B
  design documented).

## P3 — Make-before-break (design)

1. Physical session A carries the logical stream.
2. Monitor A: cumulative bytes, cumulative packets, elapsed time, library
   update conditions. Queue usage tracked separately (not cumulative).
3. Before A's limit, prepare B (max 2 physical): connect + auth + ready.
4. Stop new data to A; drain A's queued/in-flight data to a safe boundary.
5. Switch logical stream to B at a defined seam.
6. Cleanly end A; repeat.

Failure → explicit error, integrity preserved, no silent drop, no unbounded
sessions. 1 active + 1 prepared max per logical session.

**BLOCKED (mid-stream seam):** a safe ordered seam preserving a *stateful
upstream* across two independent Engine.IO/TLS sessions is not provided by the
current architecture/public APIs. Options: (a) upstream-preserving
multi-session multiplexing (not present), or (b) an explicit seam ordering/
sequence policy (custom; forbidden unless justified). Hence not built; awaiting
reviewer decision. Feasible near-term: rotation at CONNECT boundaries (current)
+ isolated experimental adapter unit-split (P1), not mid-stream surgery.

## P4 — Artificial small-session continuity (defined, NOT RUN)

Artificial thresholds (NOT library limits; for switching verification only):
1MiB / 4MiB / 8MiB / 16MiB. Single upper TCP; sequential physical sessions;
transfers 32MiB / 64MiB / 256MiB / 1GiB; upload/download/full-duplex; e.g.
4MiB threshold × 256MiB ≈ 64 sessions. Integrity: R35 position-dependent
pattern + SHA256, no dup/loss/order/tail errors. Not run because the
mid-stream seam is BLOCKED; a CONNECT-boundary-only variant would change the
upstream per segment and is a different (stateful-incompatible) test.

## P5 — Seamlessness/resources (metrics defined, NOT RUN)

Session prep time, switch time, communication stall time, loss/dup/order,
upper-TCP close, TLS continuity (per-session new TLS expected), auth
consistency, new/old resource use, RSS, post-session release, long-run memory
growth; RTT 50/200ms, slow receiver, full-duplex, half-close, 30min+, new-prep
failure, unexpected old close, stall/resume during switch. Transparent
recovery from abnormal disconnect is separate from planned handover. If
existing APIs cannot guarantee a safe seam, do not add custom ACK/retransmit/
sequence; report needed mechanisms/alternatives.

## P6 — Long Polling (NOT RUN, not removed)

Distinguish HTTP request update (per request, within session) from Engine.IO
session update (physical). Evaluate HTTP payload limit, Base64 expansion,
request completion, next-request prep, concurrent-request limit, session
lifetime, planned session update, using existing library features. Not run
(after WS; blocker same as P3). Long Polling not removed.

## P7 — Comparison with the ~19–20MiB failure (NOT RUN)

A: current plain relay. B: plain relay with strict per-unit capacity
management. C: B + planned physical-session update. D: optionally + Yamux PoC
(after common transport continuity). Start A/B/C; Yamux later. If session
update resolves the ~20MiB failure, verify it is not merely deferring the
failure (bounded memory, no silent drop, resume integrity, actual cumulative
limits respected). Not run: C/D need the handover (BLOCKED); B needs the
boundary/queue attribution still BLOCKED (R36).

## Honest blockers and next step

- Mid-stream handover seam (stateful upstream, ordered bytes) is not available
  via current APIs/architecture → BLOCKED pending reviewer decision. Not
  replaced by custom protocol.
- The ~20MiB close origin (R36) remains BLOCKED, so "does handover resolve
  it" cannot be measured yet.
- Recommended next: (1) finalize the close-origin attribution; (2) implement
  the P1 adapter unit-split in an isolated experimental adapter (not the
  shared adapter) and test oversize writes; (3) if reviewer approves a seam
  policy, implement CONNECT-boundary rotation first, then evaluate upstream-
  preserving multiplexing; (4) then P4/P5/P6/P7.

## Verdict

- Unit-level continuity within a session: library-automatic (WSTP ≤64KiB holds
  for 8KiB callers).
- Mid-stream make-before-break handover: **BLOCKED** (no existing API seam for
  stateful upstream; custom protocol avoided).
- P4/P5/P6/P7: **NOT RUN**.
- Overall: no GO for seamless mid-stream handover at this time; CONDITIONAL
  pending reviewer seam/architecture decision and R36 close-origin attribution.