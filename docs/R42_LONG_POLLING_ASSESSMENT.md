# R42 Long Polling — Current-State Assessment

## 1. Current implementation and dependencies (source-confirmed)

- Per CONNECT: a new Engine.IO client is created (engine_client::connect_with_outer_ca -> ClientBuilder::new(url) -> build_polling).
- Long Polling transport uses a reqwest HTTP client built per CONNECT (socketio-next 0.2.1: Http::new -> reqwest::ClientBuilder::new() -> new Client per CONNECT; redirect disabled, optional cookie jar). The reqwest Client pools connections within that CONNECT's polling GET/POST.
- Same CONNECT: handshake GET, long-poll GET, POST use that one client/pool. HTTP connection reuse within the session is allowed.
- Different CONNECTs: separate client/pool (source). Runtime TCP-socket independence to be confirmed in R42 (see 5).
- Yamux: requires Cargo feature `yamux-poc` and runtime `--yamux` (NOT the unconditional product default). Documented separately.
- WebSocket: separate transport path (ClientTransport::WebSocket).

## 2. Existing normal / large-transfer / WS comparison / known constraints / unverified
(To be filled from R42 baseline tests; initially UNVERIFIED.)

## 3. Independence checks (per CONNECT, per reviewer)
- 2/4/8/16 CONNECTs simultaneous, Polling, anonymous session ids, HTTP version, GET/POST, TCP conn ids/lifetimes.
- Confirm different CONNECTs do not share a TCP connection; same-port reuse at different times is a new connection.
- One connection paused: others continue (record throughput/latency); recovery of paused conn.
- Direct vs proxied aggregated separately; unobservable spans = unconfirmed.
- Same port-number time-reuse counted as separate connection.

## 4. Long Polling features to verify
Normal, large transfer, Yamux flow control, backpressure, heartbeat, half-close, graceful close, abnormal/reconnect, multi-CONNECT independence, lower-TCP independence.

## 5. Runtime TCP observation (to run)
Use /proc/net/tcp + per-CONNECT conn tracking to confirm distinct lower-TCP per CONNECT; log via harness. (Implement in R42.)

## 6. Product default vs test config
- Yamux: NOT default; requires `yamux-poc` + `--yamux`. v0.2.0 default to be settled after R42/R43; do not change default now.
- Long Polling vs WebSocket: configuration-dependent; distinguish.

## Sources
- socketio-next 0.2.1 src/engineio/builder.rs, http.rs, transports/polling.rs
- reqwest 0.13.5 src/async_impl/client.rs
- wstp/src/engine_client.rs, cli.rs (feature engineio-client)
