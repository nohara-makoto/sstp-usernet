# R41 Connection Architecture (Design Facts)

## Verified structure (current design, v0.2.0)

1 SOCKS5 CONNECT
  = 1 Engine.IO session
  = 1 Yamux connection
  = 1 logical stream

- Front (socks5): resident process, accept loop (`run_socks5_limited`), `DEFAULT_MAX_FLOWS=256` semaphore. One CONNECT = one accepted TCP conn -> Engine.IO handshake on that conn.
- Engine.IO session: per CONNECT. Handshake then WS/SSE stream.
- Yamux connection: per Engine.IO session (one), opened/closed with it.
- Yamux logical stream: one per Engine.IO session (the PoC `run_session` passes a single stream to the relay; `max_num_streams=2` is headroom but only 1 stream is used).
- Front process: resident (long-lived), handles multiple CONNECTs sequentially/parallel (accept loop). NOT one-shot.
- Server process: resident (TLS/Engine.IO/Yamux/relay per session).

## Yamux purpose in this design

- Yamux is used mainly for flow control / framing per connection (and as the multiplexed transport layer), NOT for multiplexing multiple CONNECTs into one connection.
- Single-Yamux multi-STREAM multi-CONNECT aggregation: NOT IMPLEMENTED (v0.2.0 out of scope). 1 CONNECT = 1 Yamux conn = 1 stream.

## Product default vs test config

- Product default: same architecture (socks5 front resident, server resident, per-CONNECT Engine.IO/Yamux/stream).
- Test-only: `--mode relay-yamux` (requires `--features yamux-poc`), front one-shot is NOT a product default; the harness observed resident front via the accept loop.
- The harness's `--parallel-n`/R41.5 uses the resident front/server; it does not change product defaults.

## Files

- `wstp/src/socks5.rs`: accept loop (resident), `DEFAULT_MAX_FLOWS`.
- `wstp/src/engine_server.rs`: `WstpHandler`, router per Engine.IO session.
- `wstp/src/yamux_poc.rs`: `yamux_config()` (max_num_streams=2, receive window 4MiB), `run_session` (1 stream).
- `wstp/src/relay.rs`: `RelayKind::Yamux` -> `run_session`.
