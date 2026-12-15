# WSTP E0 Addendum — formal adoption assessment (2026-12-15)

Supplements `E0_REPORT.md`. The earlier "E0 PASS" referred to the
evaluated items; this addendum records the remaining §19 conditions.

## Residual conditions — evidence

| Condition | Result | Evidence |
|---|---|---|
| HTTP connector via upstream public API: CONNECT proxy (ws) | PASS | socketio-next raw engineio + env proxy (`HTTP_PROXY`): stub CONNECT proxy logged `CONNECT 127.0.0.1:18081`, inner TLS + echo succeeded (`WSTP_E0_CONNECT_OK transport=ws`). Explicit proxy URL API does not exist in the raw module (`ProxyMode::Env` only, `engineio/http.rs`); env-based selection is the upstream public behaviour. |
| Normal HTTP proxy (polling, absolute-form) | PASS | Stub forward proxy logged absolute-form `GET/POST http://127.0.0.1:18081/engine.io/...`; polling connect + echo succeeded. |
| Proxy authentication | PASS (polling) | Env credentials `user:pass@` → `Proxy-Authorization: Basic ...` observed by stub (`PROXY_AUTH ok`), tunnel succeeded. WS proxy-auth: NOT RUN separately (same reqwest proxy stack). |
| Proxy refusal → no route change | PASS | Deny stub (403): polling client failed `server answered HTTP 403`; server log showed no session. No direct-connection fallback in our client code (single explicit transport build). |
| Independent Engine.IO implementation interop | PASS | python-engineio 4.11.2 client (Debian `python3-engineio`, independent implementation) vs engineioxide server: websocket binary echo PASS (1044 B incl. 0x1e), polling binary echo PASS. |
| Inner-TLS boundary in isolated capture | PASS | TCP tap between client and server (ws transport): Engine.IO/WS handshake observable in cleartext (`GET /engine.io/?EIO=4&transport=websocket`, WS masking client→server), TLS records present server→client (and masked client→server), application marker (`secret-marker-9f3k2`, HTTP request line) absent from both captured directions. |
| Bad signature rejection | PARTIAL | Valid-path signature verification is upstream rustls (`verify_tls13_signature_with_raw_key`); wrong-key pin rejections are tested. A forged-signature wire test was not constructed (would require a malicious TLS peer implementation). |
| Unregistered key / wrong server key rejection | PASS | `rpk_wrong_server_pin_rejected`, `rpk_wrong_client_pin_rejected` (TCP), bin negative E2E (`UnknownIssuer` / `UnknownCA`). |
| TLS 1.2 rejection | PASS | `tests/negative.rs::tls12_client_rejected`. |
| Anonymous client rejection | PASS | `tests/negative.rs::anonymous_client_rejected` (server requires client RPK). |
| Resumption / 0-RTT disabled | PASS (code-verified) | Server `NoServerSessionStorage`, `send_tls13_tickets=0`, `max_early_data_size=0`; client `Resumption::disabled()`, `enable_early_data=false`. Second-connection test succeeds with full handshakes. rustls 0.23 exposes no `is_resumed` query, so wire-level ticket observation is NOT RUN. |
| Vulnerability/license audit | PASS | `cargo audit --deny warnings` rc=0 (RustSec DB, 258 crates in lock). All 201 resolved packages carry license metadata (MIT/Apache-2.0 dominant; full list via `cargo metadata`). |
| Non-privileged OCI both sides | PASS | Server container + client (socks5) container, both `FROM scratch`, cap-drop ALL, read-only, non-root: SOCKS fetch of hello.txt and 1 MiB bulk (SHA-256 match `28ca52aa…`) through wstp-net. Client container shares the target-fetch probe via its netns because the SOCKS listener is loopback-only by design. |
| PT_INTERP / DT_NEEDED absence | PASS | musl release binary: `readelf -lW` INTERP count 0, `readelf -d` NEEDED count 0 (static-pie, stripped). |
| rust_engineio minimal repro | DONE | `wstp/tests/rust_engineio_repro.rs` (feature `rust-engineio-repro`, TLS-independent): asserts the 0x1e-splitting corruption using only Engine.IO binary echo. Upstream issue text: in `asynchronous/async_socket.rs::stream()`/`parse_payload`, binary WS frames get a synthetic Message prefix (`websocket_general.rs::poll_next`) and are then run through polling `Payload::try_from` splitting on 0x1e; fix = skip payload splitting for binary-framed packets (or parse WS binary frames as single packets). `rust_engineio` 0.6.0, MIT. Posting upstream requires separate approval (not done). |
| OpenSSL static-link claim | CORRECTED | Earlier report implied openssl-sys makes musl static impossible for rust_engineio; correct statement: with system OpenSSL it is not statically linkable into the musl binary without a vendored/cross OpenSSL build, which was **not evaluated**. The rejection rests on the WS binary defect above. |

## Formal verdict

**E0 PASS** (adoption of engineioxide 0.18.1 + socketio-next 0.2.1 raw
`engineio` for the E1+ PoC line), with recorded limitations:
proxy configuration is environment-based only in the raw client API
(explicit per-connection proxy/Auth API → E3 evaluation), bad-signature
wire test and ticket-observation are NOT RUN, WS proxy-auth NOT RUN,
performance/T50 load measurements NOT RUN.

These limitations do not block E1 (already implemented as a preserved
PoC) or E2 work inside the independent crate; they must be closed or
explicitly deferred before any product integration decision.

## E1 hardening applied in this update (spec §5)

- Adapter: empty binary messages skipped (never EOF); oversized
  messages rejected before queueing on both pumps and in the adapter;
  `poll_flush` completes pending reserved writes; `poll_shutdown`
  drains pending write then drops sender (peer EOF/close_notify path).
- Server: Engine.IO session cap at `on_connect` (default 64,
  excess closed immediately); client: SOCKS5 flow cap (default 256,
  excess accepted-then-closed), loopback-only enforced in
  `run_socks5_limited` (non-loopback rejected pre-bind), handshake
  read timeouts on greeting/request.
- genkey: `create_new` (never overwrite), private key mode 0600 from
  creation, key/SPKI correspondence verified via upstream provider at
  generation and load.
- CLI/ACL strictness: unknown `--transport`/`--mode` rejected (no
  silent fallback), `--allow-cidr` validated (prefix ≤32, host bits
  zero = network address), loopback egress denied unless explicitly
  allowlisted, resolved-IP re-check retained.
- musl regression: SOCKS5 over ws and polling, 1 MiB bulk SHA-256
  match both transports (binary SHA-256
  `9baa0fd5ddad84df74df13d68af1aca5635b610ddd51c3191505f0adbf4a646a`
  at the time of measurement; rebuilds may differ).
