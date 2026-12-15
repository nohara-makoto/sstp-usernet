# WSTP Phase E1 Report (experimental, standalone SOCKS5 relay)

Date: 2026-12-15. Precondition: E0 PASS (`docs/wstp-e0/E0_REPORT.md`,
CI run `49348956304`). SSTP product code untouched.

## Implemented (in `wstp/` crate only)

- `src/socks5.rs`: loopback-only SOCKS5 server (RFC 1928 CONNECT,
  no-auth). One app flow = one fresh inner-TLS session from the
  supplied factory = one Engine.IO session. BIND/UDP refused.
  Address forms: IPv4 and domain name (IPv6 refused in E1).
- `src/relay.rs`: minimal control protocol over the inner TLS stream
  (`0x01 || addr_len || addr || port`, status byte reply), egress
  policy (default deny loopback/private/CGNAT/special ranges; explicit
  CIDR allowlist may open e.g. a LAN; link-local/multicast/unspecified/
  broadcast hard-denied; resolved addresses re-checked before connect),
  connect timeout, then `copy_bidirectional` relay (half-close
  propagated by tokio).
- Bin `wstp-e0`: `serve --mode relay --allow-cidr NET/PREFIX`,
  `socks5 --listen 127.0.0.1:PORT` (asserts loopback).

## Evidence

- `wstp/tests/socks5_relay.rs` (2 tests PASS):
  - SOCKS5 CONNECT → inner TLS → relay → TCP echo target, 3,000-byte
    payload byte-exact after client half-close (`shutdown` then read
    to EOF) — half-close propagation verified;
  - default-policy denial of 127.0.0.1 target returns SOCKS5 error
    reply (no success).
- Real-transport E2E (debug bin, loopback): engineioxide serve
  `--transport ws --mode relay --allow-cidr 127.0.0.0/8`, wstp socks5
  client, `curl --socks5-hostname 127.0.0.1:1080
  http://127.0.0.1:18090/hello.txt` returned `hello-wstp-e1`.
  Caution discovered during verification: on this host curl initially
  bypassed the proxy via `no_proxy=127.0.0.1`, giving a false positive;
  the result above was re-verified with `env -u no_proxy -u NO_PROXY`
  (curl verbose shows `SOCKS5 request granted`) and the CI step does
  the same. (A related false start also exposed that the bin's
  `--mode relay` branch had not been wired; fixed and re-verified.)
- Full crate tests with `--features engineio-client`: PASS
  (10 tests: rpk_tcp 3, adapter_rpk 3, engineio_rpk 2, socks5_relay 2).
  clippy `-D warnings` clean.
- GitHub Actions run `49351958054` (HEAD `0f8c79b`): fmt/clippy/tests,
  musl build, E0 E2E and the E1 SOCKS5 curl E2E all PASS.

## Known E1 limitations (not hidden)

- IPv4 only (SOCKS5 domain names resolved server-side; IPv6 refused).
- Server-side adapter inbound queue full closes the Engine.IO session
  (sync `on_binary` cannot await; fail-closed, documented in E0).
- Polling transport for the SOCKS5 relay path: covered by E0 adapter
  tests over polling; a dedicated SOCKS5-over-polling E2E is NOT RUN
  in E1 (WS E2E above). The factory is transport-agnostic.
- No musl/OCI re-verification specifically for the new `socks5`
  subcommand in this commit; the E0 musl+OCI evidence covers the same
  binary/deps. CI re-runs musl build + E0 E2E every push.
- Resource accounting beyond adapter queue bounds (per-flow task
  reclamation relies on `copy_bidirectional` completion + drop).
