# P5 — path isolation, virtual router/session management (2026-12-19)

Status: design/evidence record; dedicated negative "front stopped → no
direct path" and a WSTP 100-cell path matrix are **not run** (gap, see
below). The R22 matrix (SSTP/WSTP, queues 64/256/512) and the qa_suite
matrix/mixed results are the primary evidence.

## Design constraints verified by construction

- Single unprivileged userspace process; no TUN/TAP, `/dev/ppp`, pppd,
  raw/packet sockets, kTLS, eBPF, IP forwarding, routing or firewall
  changes by the app. External TCP/UDP uses per-session userspace stacks
  and normal OS sockets; internal VPN-to-VPN traffic is L3 forwarding
  (no external socket). External ICMP Echo only via the non-privileged
  Ping Socket when enabled; other ICMP is not relayed.
- Fronts are loopback-only (`sstp-client` binds loopback; `wstp-client`
  asserts the listen IP is loopback). No new inbound/port forwarding;
  external new connections are not accepted.
- Egress policy (loopback/link-local/unspecified/broadcast/multicast/
  virtual subnet blocked by default; private LAN only via explicit
  `allow_cidrs`) is re-checked immediately before each socket is created,
  not only from the packet source. Internal source-IP spoofing is
  validated against the session's assigned IP.
- Per-session ownership: IP + session ID, one session per user in v0.1,
  cleanup of sockets/tasks/IP on disconnect; IP reuse does not deliver old
  session packets.

## Evidence

- `qa_suite.sh matrix/mixed`: hostile proxy/NO_PROXY environment, explicit
  front, and a harness-invalid result if the front was not used; per-cell
  unique payload/SHA256 and echo-server UUID observation (full reception
  and response completion), so cross-connection mixing/partial reception
  cannot PASS. Internal ping/external ACL cases (T06/T08) and teardown/
  IP-reuse/limits (T09/T10) are covered by the suite/unit tests.
- `tests/session_teardown.rs`, `idle_long.rs`, `stability.rs`,
  `fault_injection.rs`: session cleanup, idle release, abnormal termination
  recovery, no leaked tasks/sockets in the covered scenarios.
- R22 (this day, r20/r21 bins): 10 MiB×16 load + interactive; 0 timeouts,
  0 duplicates/reorder/content mismatches across SSTP q64/q256/q512 and
  WSTP cells; same-front vs cross-front isolation is observable (same-front
  q64 had Full/1 s outlier; cross-front did not), confirming flows are not
  silently shared across fronts/sessions.
- No OS route/DNS/firewall changes, no privileged helper, no raw socket
  fallback; Ping Socket unavailability degrades only external ICMP (auto),
  never TCP/UDP or internal ping.

## Gaps / not claimed

- A dedicated negative test that stops the front and attempts a direct
  path is not scripted as a separate PASS/FAIL; the qa_suite hostile-env
  + explicit-front invalid-if-not-via-front check is the closest evidence.
- A WSTP 100-cell size/parallelism matrix is not run (the R22 WSTP cells
  cover interactive/load and queue 64/256/512, not the full 5 sizes ×
  5 pars grid). This is recorded as a gap, not a PASS.
- TCP retransmit/progress stalls and queue dwell are NOT_EXPOSED by the
  current metrics; absence of evidence is not claimed as proof of absence.

## Reproduction

- `bash client/qa_suite.sh matrix` (SSTP, 5×5×2 grid, important repeats)
  and `bash client/qa_suite.sh mixed` (large par16 + small interactive).
- R22: `BIN_DIR=.../r20/target/debug OUT_ROOT=... bash tests/r22_run.sh`.