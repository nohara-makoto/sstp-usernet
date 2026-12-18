# U-CLIENT Linux Quickstart (C1.3/C1.4 research PoC)

This is an isolated research PoC, not a production VPN/proxy product. It uses a
dedicated test CA and dummy credentials, loopback-only fronts, and no OS network
changes. Do not expose it to untrusted networks or use real credentials.

## Prerequisites

- Linux x86_64 (aarch64 follow-up), Rust stable with the musl target for the
  static build, and the workspace dependencies fetched once.
- The C1.2/C1.3 server and the C1.4 client are built from the same source
  tree/workspaces. The client is the active TCP client; the server keeps the
  upstream user-mode NAT (netstack-smoltcp) and the virtual gateway relay.

## Build

```bash
# Client workspace (includes the server library and the QA helpers)
cd client
cargo build --bin sstp-client --bin qa_setup

# Server binary (root workspace; the client depends on the server library)
cd ..
cargo build --bin sstp-usernet
```

For the musl static-pie release binary (preferred artifact):

```bash
cargo build --release --target x86_64-unknown-linux-musl --bin sstp-usernet
cd client && cargo build --release --target x86_64-unknown-linux-musl \
  --bin sstp-client --bin qa_setup
```

Verify the executable is static (no `PT_INTERP`/dynamic library dependency as
appropriate for static-pie) before deployment. See the main report for the
exact `file`/`readelf` results.

## Configure and start a dedicated test environment

Use a temporary directory, a dedicated test CA, and loopback listeners. The
server generates a test CA/server certificate; the client trusts that CA.

```bash
TMP=$(mktemp -d /tmp/sstp-quickstart.XXXXXX)

# 1) Create a server config with one user and a virtual-gateway TCP port that
#    points at a test echo server. qa_setup is a QA helper (not a runtime path).
./client/target/debug/qa_setup \
  --output-dir "$TMP/server" \
  --listen "127.0.0.1:8443" \
  --gateway-port 9000 \
  --username alice --password clientPass

# 2) Start a trivial echo server on 127.0.0.1:9000 (test only). For example a
#    one-shot Python HTTP server that returns the request body, or any TCP echo.
python3 - <<'PY' &
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(n)
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a): pass
ThreadingHTTPServer(("127.0.0.1", 9000), H).serve_forever()
PY
ECHO_PID=$!

# 3) Start the server.
./target/debug/sstp-usernet serve --config "$TMP/server/config.toml" &
SERVER_PID=$!
sleep 1

# 4) Write the client password to a 0600 file (automation/QA only; production
#    should use a credential store/TTY, not a file).
printf 'clientPass\n' > "$TMP/pw"; chmod 600 "$TMP/pw"

# 5) Client profile: one SSTP session, both loopback fronts, explicit allow list.
cat > "$TMP/client.toml" <<EOF
name = "quickstart"
server = "127.0.0.1:8443"
username = "alice"
credential_ref = "file:$TMP/pw"
socks5_listen = "127.0.0.1:1080"
http_connect_listen = "127.0.0.1:3128"
max_flows = 64
connect_timeout_ms = 5000
server_name = "localhost"
ca_file = "$TMP/server/test-ca.crt"
vpn_subnet = "10.100.0.0/24"
gateway_ip = "10.100.0.1"
mtu = 1400
idle_timeout_ms = 300000
allow_cidrs = ["10.100.0.1/32"]
EOF

./client/target/debug/sstp-client run --profile "$TMP/client.toml" &
CLIENT_PID=$!
```

The client prints `READY socks5=... http=... server=... allow_cidrs=...` once
the session is Ready and both listeners are bound. The virtual gateway is
`10.100.0.1`; the test server's `[network.gateway] tcp_ports` maps that IP/port
to the local echo port. Use free ports if 8443/1080/3128/9000 are already in
use, and keep the gateway port and echo port consistent.

## Verify with independent clients

Use a separate process/client (curl, a SOCKS5 client, or an HTTP CONNECT
client) — not the client under test — to prove the tunnel:

```bash
# SOCKS5 CONNECT through the client's SOCKS5 listener.
head -c 65536 /dev/urandom > "$TMP/payload.bin"
curl --max-time 20 --socks5-hostname 127.0.0.1:1080 \
  -X POST --data-binary @"$TMP/payload.bin" \
  "http://10.100.0.1:9000/echo" -o "$TMP/out.socks"
cmp "$TMP/payload.bin" "$TMP/out.socks" && echo "SOCKS5 PASS"

# HTTP CONNECT through the client's HTTP listener (--proxytunnel forces CONNECT
# even for an http:// URL; the front implements CONNECT only).
curl --max-time 20 --proxytunnel -x http://127.0.0.1:3128 \
  -X POST --data-binary @"$TMP/payload.bin" \
  "http://10.100.0.1:9000/echo" -o "$TMP/out.http"
cmp "$TMP/payload.bin" "$TMP/out.http" && echo "HTTP CONNECT PASS"
```

Authorization and refusal checks:

- A destination not in `allow_cidrs` must be refused (SOCKS5 REP `0x02`,
  HTTP `403`), not connected.
- SOCKS5 `UDP ASSOCIATE` (`0x03`) and `BIND` (`0x02`) must be refused
  (`0x07`), never reported as success. UDP ASSOCIATE is a later increment.
- IPv6 literals/destinations are not supported by the IPv4 C1 stack and must
  fail, not succeed.
- If the SSTP session is not established, the fronts must refuse new
  connections and existing flows must end on session close.

## Stop and clean up

```bash
kill -TERM "$CLIENT_PID" "$SERVER_PID" "$ECHO_PID" 2>/dev/null || true
wait "$CLIENT_PID" "$SERVER_PID" "$ECHO_PID" 2>/dev/null || true
rm -rf "$TMP"
```

The client exits when the server disconnects (bounded liveness watcher) and
closes its loopback listeners. The server closes sessions on shutdown. No
TUN, routing, DNS, firewall, sysctl, capability, or privileged helper is used.

## Automated QA suite

From `client/`:

```bash
# Builds both binaries, starts separate echo/server/client processes, checks
# 64 KiB bidirectional data through SOCKS5 and HTTP CONNECT, authorization/
# UDP refusal, the size x parallelism matrix (default 5 sizes x 5 parallelisms),
# resource samples, and server-disconnect teardown.
MODE=all BUILD=1 ./qa_suite.sh all
```

The matrix writes a TSV and resource log when `MATRIX_OUT` is set. The suite is
a QA harness, not a product runtime dependency; it uses only loopback/test
credentials and a dedicated test CA.

## Known limitations (v0.1 PoC)

- IPv4 only; no IPv6, UDP ASSOCIATE, arbitrary ICMP, or inbound/forwarded
  connections. External ICMP Echo is a separate increment (not part of C1.4).
- The client profile requires an explicit allow list (empty = deny all).
  DOMAINNAME targets are resolved with the OS resolver and only allowed IPv4
  results connect; DNS leak/retry behavior is documented separately.
- `credential_ref` supports `tty` (interactive) and `file:<path>` (automation/
  QA, recommend 0600). Production should use an OS credential store; the
  profile must not contain passwords/NT hashes.
- The client is an active TCP client; the server remains the passive
  user-mode NAT endpoint. This is not a TUN/TAP or kernel-forwarding setup.
- Windows native MSVC build/real-client testing is tracked separately; this
  quickstart covers the Linux path.