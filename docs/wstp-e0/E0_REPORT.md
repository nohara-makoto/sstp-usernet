# WSTP Phase E0 Report (experimental/wstp)

Date: 2026-12-15 (JST). Base: master `64b7a0d`. Independent crate:
`wstp/` (own Cargo.toml/Cargo.lock; SSTP `Cargo.toml`/`Cargo.lock` and
product code untouched).

## Verdict

**E0 PASS** for the evaluated candidate combination below, with the
first-candidate client (`rust_engineio`) formally **rejected** with
evidence (see "Client candidate evaluation"). No upstream code was
modified; no patches are carried.

Adopted combination (all unmodified upstream):

| Role | Crate | Version | License |
|---|---|---|---|
| Inner TLS | rustls + tokio-rustls (aws-lc-rs provider) | 0.23.48 / 0.26.x | MIT/Apache-2.0 |
| Key generation | rcgen (Ed25519, PKCS#8 + SPKI DER) | 0.14.x | MIT/Apache-2.0 |
| Engine.IO server | engineioxide (axum 0.8 host) | 0.18.1 | MIT |
| Engine.IO client | socketio-next raw `engineio` module (rustls) | 0.2.1 | MIT |

## What was proven (evidence)

1. **TLS 1.3 RPK mutual authentication** (`wstp/tests/rpk_tcp.rs`, 3 tests):
   - valid mutual handshake + echo over TCP, both sides report `TLSv1_3`;
   - wrong pinned server SPKI rejected;
   - wrong pinned client SPKI rejected (server: `UnknownIssuer`).
   - Server/client verifiers pin exact SPKI, reject TLS 1.2 signatures,
     run upstream `verify_tls13_signature_with_raw_key`; resumption
     disabled both sides (`NoServerSessionStorage`, `Resumption::disabled()`,
     `send_tls13_tickets=0`); early data disabled.
2. **Ordered byte-stream adapter** (`wstp/tests/adapter_rpk.rs`, 3 tests):
   split/coalesce round-trip (50x1B writes, 500B read in 64B chunks),
   oversized message fails closed, RPK echo over the adapter.
   Adapter: bounded mpsc (default 64 msgs), `poll_write` backpressure via
   owned-permit reserve (no silent drops), max message 64 KiB default.
   Known limitation: server-side `on_binary` is a sync callback; on queue
   full it closes the Engine.IO socket (fail-closed) instead of applying
   backpressure into engineioxide. Outbound server pump retries on
   `Full` (engineioxide exposes only try-reserve upstream).
3. **Real Engine.IO v4 interop** (`wstp/tests/engineio_rpk.rs`, 2 tests):
   engineioxide server + client, WebSocket transport and HTTP Polling
   transport, each carrying inner TLS 1.3 RPK with 5,000-byte echo
   verified byte-exact. Explicit transport selection only
   (`build_websocket` / `build_polling`); no upgrade/fallback used.
4. **musl fully-static binary**: 
   `cargo build --release --target x86_64-unknown-linux-musl --features engineio-client`
   → `wstp-e0` 6.8 MiB, `static-pie linked, stripped`, no `DT_NEEDED`.
   SHA-256 (this build): `fb9519b0b5156a9c5fedce82df20c940041985de23c58bc2f7940bb049d37c95`.
   Host E2E with the musl binary: ws PASS, polling PASS (5,000 B echo,
   `Some(TLSv1_3)` both sides); wrong client pin → server
   `UnknownIssuer`, client read fails `AlertReceived(UnknownCA)`.
5. **GitHub Actions CI**: run `49348956304` (HEAD `defe250`) — fmt, clippy
   (`-D warnings`), all 8 tests, musl release build + no-DT_NEEDED check,
   and musl-binary E2E (ws PASS, polling PASS, wrong-pin rejected) all PASS.
   First CI attempt `49348500821` failed only on missing `musl-tools` in the
   runner (ring cross-build); fixed by installing musl-tools, no code change.
6. **Non-privileged OCI**: `FROM scratch` image (image id prefix
   `768fb1397a19...`), `--cap-drop=ALL --security-opt=no-new-privileges
   --read-only`, USER 65532: server in container + musl client on host:
   ws PASS and polling PASS.

## Client candidate evaluation (why not rust_engineio)

First candidate per spec §10.1.1 was `rust_engineio` 0.6.0 (async).
Evaluation results (glibc host, `OPENSSL_DIR` pointing at extracted
libssl-dev headers):

- HTTP Polling transport: **PASS** (RPK echo 5,000 B) — same test rig.
- WebSocket transport: **FAIL (upstream bug)**. The async WebSocket
  receive path prepends a Message byte to binary frames and then runs
  polling `Payload` splitting on `0x1e` over the result
  (`async_socket.rs::parse_payload` → `Payload::try_from`). Arbitrary
  TLS ciphertext contains `0x1e`; the following byte is then parsed as a
  packet id. Observed error: `Invalid packet id: 216`, handshake EOF.
  This corrupts arbitrary binary streams — unusable for WSTP WS mode
  without an upstream fix. (Fork `tf-rust-engineio` 0.9.4 contains the
  same `parse_payload`/`Payload::try_from` structure.)
- musl: `rust_engineio` unconditionally depends on reqwest + native-tls
  (`openssl-sys`), incompatible with clean fully-static musl linking
  (no vendored OpenSSL evaluated; static OpenSSL would also contradict
  §1.6's spirit of upstream standard crypto — the inner TLS is rustls).

Disposition per spec §1.7: problem documented here with reproduction
(`cargo test --features engineio-client` with the rust_engineio-based
client at commit history). An upstream issue/PR against
1c3t3a/rust-socketio (skip payload splitting for binary WS frames) is
the recommended follow-up; it is **not** a condition of this E0 verdict
because an unmodified alternative raw-Engine.IO client
(`socketio-next::engineio`, rustls-based, no Socket.IO layer used)
satisfies all E0 criteria including musl.

Note on `socketio-next`: only its raw `engineio` module is used
(`socketio_next::engineio::{ClientBuilder, Packet, PacketId}`);
Socket.IO namespaces/events/rooms are not used, per spec §10.1.1.

## Not covered by E0 (by design, later phases)

- SOCKS5 / TCP relay semantics, ACL, half-close propagation to a real
  destination (E1).
- HTTP CONNECT / forward-proxy client paths and proxy auth (E3);
  plain-http polling E2E here used a direct loopback HTTP path.
- Cleartext-boundary observation test (outer HTTP/WS visible, inner
  TLS ciphertext): partially evidenced by construction (outer transport
  is unmodified Engine.IO over ws:// and http:// polling; inner bytes
  are TLS records on the wire). A packet-capture artifact is **not**
  recorded — marked NOT RUN, to be captured in E4/T52.
- Independent third-party Engine.IO implementation interop (T50):
  NOT RUN in E0; both sides are Rust upstream crates. The frame formats
  used are spec-standard Engine.IO v4 (polling base64 binary, WS binary
  frames), but cross-implementation matrix testing remains open.
- Performance measurements (T50 load part): NOT RUN.

## Reproduction

```bash
cd wstp
cargo test --features engineio-client            # glibc: 8 tests PASS
cargo build --release --target x86_64-unknown-linux-musl --features engineio-client
BIN=target/x86_64-unknown-linux-musl/release/wstp-e0
$BIN genkey --out server && $BIN genkey --out client
$BIN serve --listen 127.0.0.1:18081 --transport ws --key server --peer-spki client.spki.der &
$BIN connect --url http://127.0.0.1:18081 --transport ws --key client --peer-spki server.spki.der
# repeat with --transport polling
```
