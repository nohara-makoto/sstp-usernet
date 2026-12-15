# WSTP Phase E3/E4 Report (2026-12-15)

Preconditions: E0 formal verdict (`E0_ADDENDUM.md`), E1 hardening,
E2 user management integrated in `serve --users`.

## Implemented (independent crate only)

- **Local HTTP CONNECT front** (`src/http_connect.rs`, bin
  `http-connect`): loopback-only, CONNECT only, bounded/timed header
  parsing (16 KiB), `Proxy-Authorization` rejected with 407 (no silent
  credential ignoring), one flow = one inner-TLS session via the
  shared `socks5::open_tunnel`, then bounded relay.
  Evidence: `curl --proxytunnel -x http://127.0.0.1:1081
  http://127.0.0.1:18090/hello.txt` over Polling returned the target
  body; 1 MiB bulk SHA-256 matched. Plain GET absolute-form requests
  are rejected 405 (CONNECT-only front).
- **Upstream forward proxy (env-based)**: evaluated with a local stub
  proxy — CONNECT (ws tunnel), absolute-form GET/POST (polling), and
  Proxy-Authorization from env credentials all succeed; a denying
  proxy (403) fails the connect with no direct fallback.
- **Proxy-required gate**: `--proxy-required` on connect/socks5/
  http-connect refuses to start when no proxy env is configured or
  when the target matches NO_PROXY (would bypass). Verified exit-1 in
  both negative cases.
  Limitation (recorded): the raw `socketio_next::engineio` builder
  exposes no explicit proxy-URL setter (its HTTP layer is
  `pub(crate)` with `ProxyMode::Env`); explicit per-connection proxy
  configuration is therefore **not** available via upstream public
  API today. Env-based selection + our startup gate is the available
  mechanism; an explicit-proxy upstream API is the minimal-upstream-
  change candidate (no fork made).
- **Outer TLS (wss/https)**: server side via axum-server
  `bind_rustls` (`--outer-tls-cert/--outer-tls-key` PEM) in the PoC
  binary; client side via socketio-next `TlsConfig` with optional
  pinned CA (`--outer-ca` PEM, else default public roots).
  Evidence: `tests/outer_tls.rs` — wss with pinned self-signed CA +
  inner RPK echo PASS; wss without pinning rejected. Certificate
  verification is never skipped; inner RPK is always required.
- **Reverse proxy**: not separately tested with Caddy/nginx in this
  session (NOT RUN). The outer transport is plain HTTP/WS or
  TLS-terminated HTTP/WS at a TCP/HTTP layer, so a TLS-terminating
  reverse proxy in front is architecturally compatible, but no
  interop claim is made without a test.

## Not done

- Explicit (non-env) upstream proxy configuration: BLOCKED on
  upstream public API (see above); repro = inspect
  `socketio_next::engineio::builder` (only `tls_config`/`headers`
  setters; HTTP/proxy settings are `pub(crate)`).
- E5 UDP: not started (deferred per instructions until E0–E4 quality
  gates; E3 items above are PoC-level).
