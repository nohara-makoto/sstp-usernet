# U3 Accept-only/yield FIN — minimal reproduction and upstream note (2026-12-18)

Status: characterization/research, **not** a product pass/fail gate. Branch
`research/u3-candidate4`. No fork, `unsafe`, or netstack-smoltcp 0.2.5 change.

Scope: the passive-accept path of netstack-smoltcp 0.2.5 / smoltcp 0.14.0,
specifically why `accept_only`/`accept_yield` do not emit FIN or complete
`poll_shutdown` within the observation window, while read/write/data and a
short wait do (~10.0–10.1 s, TIME-WAIT).

## 1. Minimal reproduction test

- New: `tests/lifecycle.rs::accept_only_fin_minimal_reproduction`.
  Uses a 3 s peer/shutdown window for `accept_only` and `accept_yield`. It
  asserts only stable invariants (`parse_failures == 0`, `followup_ok`,
  `peer_data_len == 0`) and prints a `TIMING_MIN` line with
  `shutdown_completed`, `shutdown_ms`, `peer_eof`, `server_fin_before/after`.
  It does **not** assert the known gap as a pass/fail criterion and does not
  encode a fixed sleep as a product fix.
- `run_shutdown_scenario` was parameterized with `peer_observe` and
  `shutdown_timeout`; `shutdown_timing_matrix` still uses the 15 s/15 s
  constants and now prints per-group denominators.
- Run:
  - `cargo test --test lifecycle accept_only_fin_minimal_reproduction -- --nocapture`
  - `cargo test --test lifecycle shutdown_timing_matrix -- --nocapture`

## 2. Results (this run)

Minimal 3 s window:

| Scenario | shutdown_completed | shutdown_ms | peer_eof | server_fin before/after | parse_failures | followup_ok | peer_data | peer_states |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| accept_only_min | false | 3000 | false | 0 / 0 | 0 | true | 0 | SYN-SENT,ESTABLISHED |
| accept_yield_min | false | 3001 | false | 0 / 0 | 0 | true | 0 | SYN-SENT,ESTABLISHED |

15 s matrix:

| Scenario | shutdown_completed | shutdown_ms | peer_eof | server_fin before/after | peer_data | followup_ok | elapsed_ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| accept_only | false | 15000 | false | 0 / 0 | 0 | true | 15205 |
| accept_yield | false | 15001 | false | 0 / 0 | 0 | true | 15206 |
| accept_short_wait (50 ms) | true | 10002 | true | 1 / 1 | 0 | true | 10257 |
| read_wait (200 ms read) | true | 10003 | true | 1 / 1 | 0 | true | 10410 |
| small_data (256 B) | true | 10004 | true | 1 / 1 | 256 | true | 10209 |
| large_data (256 KiB) | true | 10089 | true | 1 / 1 | 262144 | true | 10294 |

`TIMING_SUMMARY no_write_fin=2/4 data_fin=2/2 no_write_shutdown_done=2/4
data_shutdown_done=2/2`.

Interpretation: the gap is specific to accept-only/yield with no write, read,
or short wait. Those extra actions exercise the send/shutdown path and complete
in ~10.0–10.1 s (TIME-WAIT) with FIN observed and peer EOF. Follow-up
connections recover in every scenario (no cross-contamination observed in this
run). This is a characterization, not a proof of the exact socket leftover.

## 3. Upstream code note (netstack-smoltcp 0.2.5)

- `src/tcp.rs::AsyncWrite::poll_shutdown` (around line 560): if
  `send_state != Closed`, it maps `Normal → Close`, replaces the send waker,
  notifies, and returns `Poll::Pending` immediately. It does not enqueue a FIN
  or return `Ready`.
- Completion/wakeup goes through the worker/send path: `handle_socket` polls
  the smoltcp socket and wakes `control.send_waker` when
  `socket.can_send()`/the send buffer advances (around lines 300–340). An
  accepted stream that is not otherwise read/written/waited may not progress
  that path within the window, so the shutdown future stays Pending and no FIN
  is observed.
- Read/write/data and a short wait exercise the write/read/flush path and the
  socket progresses (~10 s TIME-WAIT completion, FIN observed).
- The exact smoltcp socket state/leftover (whether a FIN is queued but
  unobserved, or the socket is not advanced) is **not fully isolated**; this
  remains a partial investigation gap. No 0.2.5/fork/unsafe change.
- Candidate next steps (separate approval): upstream issue/report; test whether
  an extra poll of the stream after shutdown or a newer upstream version
  changes it. Do not encode a fixed sleep as a product fix.

### 3.1 Static path vs observed gap (follow-up, 2026-12-18)

Static reading shows the worker can process the Close state and emit FIN:

- netstack-smoltcp 0.2.5 `handle_socket` (around lines 242–250) checks
  `send_state == Close && send_buffer.is_empty()` and then calls smoltcp
  `socket.close()` (setting `send_state = Closing`). So `poll_shutdown` alone
  is not the whole story; the worker has a Close→`socket.close` path.
- smoltcp 0.14.0 `TcpSocket` transition to FIN-WAIT-1/`want_fin` and FIN
  emission when the transmit buffer drains (`want_fin` around line 2351;
  `TcpControl::Fin` when the buffer is drained around line 2727).

Therefore the empirical accept-only/yield no-FIN is **not fully explained** by
"`poll_shutdown` does not enqueue a FIN." Candidate runtime causes include the
worker not being woken/polling that socket, socket removal/control association,
the shutdown future/stream/control mapping, or the harness observation. Whether
`socket.close()`/FIN emission is actually reached, and the exact smoltcp socket
state/leftover, remain partially isolated (partial gap). No 0.2.5/fork/unsafe
change.

Next: instrument/log the worker (whether `socket.close()` is reached, smoltcp
state, socket-map membership), test an extra stream poll after shutdown, and
verify the accepted-stream/control association in the worker map; file an
upstream issue/report with the minimal reproduction if the gap persists. Keep
the test as characterization and do not encode a fixed sleep as a product fix.

## 4. Relation to formal product acceptance

- Formal criteria remain the existing required cases (normal teardown/reuse,
  new-port reconnect, no stale data, resource limits, no long block). This
  characterization does not relax them.
- The matrix retains intentional reds/characterizations and history. This test
  asserts only stable invariants; it neither asserts the gap as a pass nor
  turns it into a product gate.
- U3 0.2.5 maintenance / fork-free constraint is unchanged. Product adoption
  remains separate owner approval.

## 5. Artifacts

- Test diff: parameterized helper, new minimal reproduction test, corrected
  summary denominators.
- Logs: the `TIMING_MIN` / `TIMING` / `TIMING_SUMMARY` lines above; rerun the
  two commands in §1 for a fresh record.