# P1 — IPv4 inject queue: path, callers, instrumentation, and capacity plan (2026-12-19)

## Data path (IPv4 external)

1. PPP IPv4 frame is read by the session receive loop (`serve.rs`).
2. `router.route` classifies Internal/Dropped/GatewayLocal/External/Vxlan.
   Only External (and GatewayLocal to the virtual gateway) may reach the NAT,
   and only if the session gate and egress ACL allow it.
3. `nat.inject(ipv4)` uses `mpsc::Sender::try_send` into a **bounded** channel
   (default 64; diagnostic override
   `SSTP_USERNET_INJECT_QUEUE_CAP`, 1..=4096). Full/Closed are returned to
   the caller, which logs at `debug` and continues the PPP receive loop.
   There is **no `send().await` for IPv4 inject** in this path; a Full does
   not block the shared PPP receive, ACK/LCP handling, or other flows.
4. The `stack-inject` task receives the packet, checks the session gate, and
   sends it into the netstack `stack_sink` (bounded sink; a single malformed
   packet is dropped individually, a sink error is fatal for the session).
5. The netstack/stack runner processes TCP/UDP; TCP accepts are permitted
   (semaphore) and relayed by `tcp_conn` to an OS `TcpStream` with a connect
   timeout and `tokio::io::copy_bidirectional`; UDP uses per-flow OS sockets
   and a flow table with generations/retire. Responses travel back
   `stack_stream` → `stack-output` task → PPP tx queue.
6. ICMPv4 Echo uses `inject_icmp_echo` (separate bounded channel) → ICMP echo
   relay → non-privileged Ping Socket; replies are matched and returned to
   the session. Other ICMP is not NATed.

The Vxlan route uses `send_from_vpn(...).await` on a separate path; it is not
the IPv4 NAT inject and was not changed here.

## Caller handling / non-blocking guarantee

- `serve.rs`: `nat.inject` errors are `debug!` logged and the loop continues;
  no session teardown/blocking on Full. The PPP receive loop also handles LCP
  Echo/control and other protocols; IPv4 inject does not hold the loop while
  Full. The shared PPP output queue is separate; this change does not add an
  unconditional `send().await` to the receive path.
- `inject_icmp_echo` similarly uses try_send and logs/continues.
- The queue and all run states are bounded; no unbounded buffer was added.

## Instrumentation added (this change)

- `InjectStats` now tracks Full-run consecutive attempts, max run, completed
  runs, and total/max completed-run duration (ms), plus the existing
  attempts/success/Full/Closed, malformed drops, sink errors, and queue
  high-water. A Full run ends at the next successful enqueue; Closed resets
  it. The start Instant is locked only at run boundaries.
- `SSTP_USERNET_INJECT_QUEUE_CAP` (1..=4096, default 64) selects the bounded
  channel capacity for isolated comparisons; the effective capacity is logged
  when the override is set, and a zero-valued session-start snapshot is logged
  (`usernet-stats`), alongside the existing periodic 10 s and shutdown logs.
- These counters contain no packet contents and never block the data path
  beyond short atomic/boundary-lock operations.

## Measurement plan / limits

- Run isolated capacities 64/128/256/512 with the same focused 10 MiB par16
  (both fronts, important repeats) and a small 1 KiB par16 interactive set,
  plus a mixed small/large coexistence run. Record Full total/rate, max/avg
  consecutive Full, completed-run duration total/max, queue high-water, cell
  results/integrity, and throughput; separate standard 5 s/60 s from diagnostic
  15 s/120 s.
- Per-session start/end snapshots and periodic logs give deltas for a session
  or interval. The server stats are per session and have no cell IDs, so
  per-cell attribution for parallel cells is NOT_EXPOSED; use single-cell/
  sequential sessions or batch brackets for per-cell/batch deltas. This is
  documented rather than reported as a per-cell number.
- TCP retransmission/ACK counters are NOT_EXPOSED by the available
  netstack-smoltcp API; final progress is measured per cell via curl
  timings/throughput and flow completion, not claimed as retransmit counts.
- S2/S3: continue fault-injection/shutdown/permit/Drop/abnormal recovery
  tests; existing root fault-injection/session-teardown/teardown_cancel tests
  are the regression baseline.