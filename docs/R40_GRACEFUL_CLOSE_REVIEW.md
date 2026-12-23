# R40 Graceful Close Review

## P1 Audit Results

| ID | Issue | Status | Fix |
|---|---|---|---|
| P1-01 | Close enqueue failure silently ignored | CONFIRMED → FIXED | send() now allows Packet::Close even when graceful_closing; close_gracefully retries send(Packet::Close) with 5ms sleep until deadline, distinguishing Full/Closed/Ok |
| P1-02 | oneshot result and timeout discarded | CONFIRMED → FIXED | close_gracefully returns Result<(), CloseError> with variants: AlreadyClosing, EnqueueTimeout, Closed, WriterTerminated, DrainTimeout |
| P1-03 | Double close interrupts in-flight | CONFIRMED → FIXED | graceful_closing.swap() returns true → delegate to close() and return AlreadyClosing; no forced interrupt |
| P1-04 | Concurrent emit + close race | CONFIRMED → FIXED | send_lock (std::sync::Mutex) held during flag check + try_send; close_gracefully holds send_lock during flag set + enqueue |
| P1-05 | X4 ws-flush-bounded missing emit | CONFIRMED → FIXED | Added emit_ws_message for packets in X4 block; has_close detection added |
| P1-06 | X2 Close detection in try_recv | CONFIRMED → FIXED | has_close now checked against try_recv'd packets in X2 block |
| P1-07 | Flush error / writer abnormal termination | CONFIRMED → FIXED | Result propagated via oneshot (WriterTerminated on sender drop); flush errors propagate via ? |
| P1-08 | Deadline overlap | CONFIRMED → FIXED | close_gracefully uses its own drain_deadline (Duration) for enqueue retry + oneshot wait; WSTP passes 10s |

## Final design (P3-G4 + R40-P1)

- Packet::Close as FIFO terminal marker (no dedicated drain channel, no Notify, no capacity polling).
- close_gracefully returns Result<(), CloseError>.
- send_lock serializes flag check + enqueue (no await under lock).
- send() allows Packet::Close even when graceful_closing.
- Writer signals oneshot after drain+flush of Packet::Close.
- X2/X4 Close detection fixed.

## Test results (R40)

| Test | Build | Result |
|---|---|---|
| 64 MiB PAUSE=20 x3 | x3-graceful | PASS |
| HOLD_SEC=30 | x3-graceful | PASS (data complete, 30.59s) |
| 660s PAUSE=0 x1 | x3-graceful | PASS |
| 1 GiB | x3-graceful | PASS (SHA match) |
| Default build regression | official | PASS |

## Files changed
- fork: crates/engineioxide/src/socket.rs, crates/engineioxide/src/transport/ws.rs, crates/engineioxide/src/transport/polling.rs
- wstp: src/engine_server.rs (cfg-gated close_gracefully)
- wstp: Cargo.toml (engineio-fork feature)
- wstp: tests/x3_build.sh (engineio-fork in x3m)
- patches/R39-engineioxide-graceful-close.patch (258 lines)
