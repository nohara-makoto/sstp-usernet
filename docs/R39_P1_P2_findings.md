# R39 P1/P2 — non-credit relay large transfer: root cause & backpressure limitation

Status: investigation complete. **P1 root cause pinned. P2 = upstream engineioxide
sync-ingestion API limitation (spec-sanctioned report), not fixable without a fork.**

## 1. The reproduced failure (before any fix)

Non-credit relay upload, WS transport, `--mode relay` server + `socks5` front,
sink target. 20 MiB via `fd_async2.py upload`. Results with the committed
`wstp-diagnostics` feature (on_binary Full/Closed + queue_capacity + cum_bytes):

| server `--queue-capacity` (now applied to the non-credit server) | sink got | relay end | FULLs | first FULL cum_bytes |
|---|---|---|---|---|
| 256 (default) | ~3.07 MiB | `cannot decrypt peer's message` | 2 | ~3.09 MB |
| 1024 | ~12.09 MiB | `peer closed ... close_notify` (EOF) | 1 | ~12.13 MB |
| 4096 | **20 MiB PASS** | none | 0 | — |

**Correction to the prior "qcap-independent ~3 MiB" conclusion:** that was an
artifact — the `--queue-capacity` flag was silently NOT reaching the non-credit
relay server (it used the `WstpHandler::new` default 256). With the flag wired,
truncation scales with channel size. The ~3 MiB was the 256-message channel
filling, not a fixed limit and NOT the decrypt error being primary.

## 2. Causality / ordering (P1-A/B/C)

Decisive controls:
- qcap 4096, fast producer: **PASS 20 MiB, 0 FULLs, no decrypt error.**
- qcap 256/1024: FULLs fire at ~3 MB / ~12 MB, THEN the relay ends with the
  decrypt error. The decrypt error is a **teardown artifact of the close-on-Full**,
  not the primary cause (it disappears at 4096 where there is no fill).
- Slow receiver (sink throttled ~1.3 MB/s), 64 MiB: qcap 4096 **still TRUNCs at
  ~2.5 MB with FULLs=3**. Because the inbound channel is **message-count** and the
  front emits small frames (~600 B), 4096 messages ≈ 2.4 MB — enlargement does
  not save a *sustained* slow receiver.

Conclusion (P1): the failure is **clean truncation at the channel fill** (missing
tail), not mid-stream corruption/duplication/reorder. The preceding data is a
prefix; the DIAG shows FULL→close at a byte offset. No evidence of corruption in
the received prefix (the harness fails on truncation, not a sha mismatch of a
complete prefix). The "cannot decrypt" string is the close/teardown surfacing,
secondary.

## 3. Root cause of the truncation (the mechanism)

Two legs, only one of which has backpressure:

- **Adapter (correct):** `PipeStream` is a bounded in-memory pair with
  `pending_write`/`poll_write` backpressure and cancellation safety (adapter.rs).
  It backpressures **inward** when the sink is slow — it does not grow memory
  unboundedly and does not drop. Correct.
- **WS→adapter leg (BROKEN):** engineioxide's read loop `forward_to_handler`
  (transport/ws.rs:206-238) awaits the next WS frame and calls the **sync**
  `EngineIoHandler::on_binary` (handler.rs:66) immediately, in a tight loop, **not
  throttled by any application channel**. `on_binary` does `tx.try_send(data)` on
  the bounded `in_tx`; on `Full` it **closes the socket** (fail-closed). Because
  `on_binary` is sync, it cannot `.await` the send (blocking a sync callback is
  forbidden), cannot buffer beyond the bounded channel (finite memory), so its
  only non-blocking options are: accept (not full) / close (full = truncate) /
  drop (full = lose data). The correct action — pause the WS read and apply
  backpressure to the producer — is not expressible.

When the adapter can't drain fast enough (slow sink) or the producer bursts, `in_tx`
fills → close-on-Full → truncation. This is a **backpressure gap on the final leg**,
not an adapter bug and not a fixed-size limit.

## 4. Why enlargement is not the fix (P2 constraint)

- 4096 passes 20 MiB burst but still TRUNCs 64 MiB under a genuinely slow receiver
  (~2.5 MB, FULLs=3) — message-count channel with small frames.
- The spec forbids "queue-enlargement alone" as the fix, and the mandatory
  regressions include slow-receiver and sustained/long-lived, which a larger
  message-count channel does not satisfy under sustained overload.
- Real fix = **read backpressure**: when the adapter can't drain, pause the WS read
  so the producer slows. That requires the ingestion to be **await-send** (async),
  which engineioxide 0.18.1 does not expose.

## 5. API limitation (compat-preserving report, per spec)

Verified facts (engineioxide 0.18.1, the **latest** upstream per crates.io):

- `EngineIoHandler::on_binary` is **sync**: `fn on_binary(self: &Arc<Self>, data: Bytes, socket: Arc<Socket<Self::Data>>)` (handler.rs:66). No async variant.
- The only inbound data path is the private `forward_to_handler` (transport/ws.rs:206), which calls `on_binary` in a loop not gated on any app bounded channel.
- **No** pause / backpressure / read-limit / flow-control API on the transport or socket (grep for pause|throttle|read_limit|set_read|backpressure|flow_control|capacity → only `max_buffer_size` config and unrelated buffers).
- **No** public async inbound stream / receive to replace the sync callback (socket.rs exposes only outbound `internal_rx` + heartbeat; `forward_to_handler` is private and owns the WS stream).
- No newer upstream engineioxide with async ingestion (0.18.1 is latest; only 0.18.1 + engineioxide-core 0.3.0 cached; crates.io shows 0.18.1 as newest).

Therefore: **inbound read backpressure is not expressible with unmodified
engineioxide 0.18.1**, and adding it requires a fork (forbidden by R39/spec) or an
upstream async-ingestion / read-pause API that does not exist. Lower-TCP
backpressure cannot help because the read loop is not throttled by our channel.
WS vs Polling: polling has the same sync handler and is worse for streaming.
Adapter internals: the adapter already backpressures inward correctly; the gap is
the engineioxide leg.

**Compat-preserving alternatives (requires upstream/design decision):**
1. An upstream engineioxide release exposing async ingestion or a read-pause/stop-read hook (none exists today).
2. Drive ingestion by consuming the WS stream in our own async task with await-send — requires engineioxide to expose the stream (not present publicly without fork).
3. Approve a design change to own the WebSocket frame loop with a flow-controlled bounded queue (outside the current engineioxide-handler architecture).

Until one of these, the non-credit relay **cannot** reliably sustain large upload
under slow receiver / burst with true backpressure; close-on-Full truncation is the
only fail-safe the sync API permits. **GO/NO-GO for v0.2.0 non-credit large
transfer: NO-GO on true backpressure with engineioxide 0.18.1 sync API** —
mandatory regressions are locked failing (demonstrating the limitation, not
relaxing any assertion).

## 6. Legitimate fix shipped separately (not the backpressure fix)

The `--queue-capacity` flag was silently ignored by the non-credit server
(it used the `WstpHandler::new` default 256). Wired it to
`WstpHandler::with_limits(queue_capacity, ...)` in cli.rs so the operator's
setting actually applies. This is a **correctness bug fix** (flag honored), NOT
the backpressure fix: with a large channel the 20 MiB burst passes, but a
sustained slow receiver still truncates (no backpressure). Default remains 256;
the documented safe operating point for non-credit large upload still requires an
upstream async-ingestion engineioxide.

## 7. Locked regressions (not relaxed)

`wstp/tests/p1_regressions.sh` keeps the failing cases (non-credit upload / full
duplex RST; credit asymmetric timeout). They fail on the current engineioxide
sync API by demonstration. No assertion, size, timeout, or test-condition was
relaxed. Fix requires item 5 alternative 1/2/3.

## 8. What would unblock (for v0.2.0)

- Upstream engineioxide with async/stream ingestion or a read-pause API, then wire
  `on_binary` to an async `in_tx.send().await` (true backpressure), keeping the
  adapter's correct inward backpressure; re-run the full mandatory matrix
  (32/128/256 up/down/full-duplex, slow receiver, transient stop/resume, small
  queue, qcap256, parallel, long-lived, reclamation).
- Or an approved design change to own the WS frame loop with a flow-controlled
  bounded queue (no engineioxide sync callback for the data path).
