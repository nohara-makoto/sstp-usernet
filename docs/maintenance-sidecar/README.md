# WSTP Maintenance Sidecar — deployment guide

WSTP is an add-on maintenance tunnel: an existing web application
keeps running unchanged; a small static binary (`wstp-e0`, musl,
FROM scratch) runs beside it and carries authenticated maintenance
TCP/UDP flows for registered client keys. It is **not** an SSH
daemon, does not provide OS logins or shells, and does not replace
the maintenance target's own authentication/authorization.

Properties kept from the SSTP project principles: unprivileged
(non-root, no capabilities), single static binary, no TUN/TAP, no
raw sockets, upstream libraries unmodified.

## 1. Standalone OCI (single container)

Build the image from the musl binary (keys are mounted, never baked
in for real deployments):

```bash
cargo build --release --target x86_64-unknown-linux-musl --features engineio-client
BIN=target/x86_64-unknown-linux-musl/release/wstp-e0
$BIN genkey --out server        # on the operator machine
$BIN genkey --out alice         # on the client's machine (keep private!)
# admin registers alice's PUBLIC key:
$BIN admin-add-user --users users.toml --user alice --key alice \
    --grant socks5-e1 --allow-cidr 10.0.0.0/8

podman build -t localhost/wstp-experimental:latest -f - . <<EOF
FROM scratch
COPY wstp-e0 /wstp-e0
USER 65532:65532
ENTRYPOINT ["/wstp-e0"]
EOF

podman run -d --name wstp --cap-drop=ALL --security-opt=no-new-privileges \
    --read-only -p 127.0.0.1:18081:18081 \
    -v "$PWD/users.toml:/config/users.toml:ro" \
    -v "$PWD/server.pkcs8.der:/keys/server.pkcs8.der:ro" \
    -v "$PWD/server.spki.der:/keys/server.spki.der:ro" \
    localhost/wstp-experimental:latest \
    serve --listen 0.0.0.0:18081 --transport both --path /maint/eio \
    --users /config/users.toml --key /keys/server
```

Client (outside): generate your key pair once, give the admin only
the public part, then:

```bash
./wstp-e0 pubkey --key alice --user alice     # PEM + fingerprint + fragment
./wstp-e0 socks5 --listen 127.0.0.1:1080 --url http://host:18081 \
    --transport ws --path /maint/eio --key alice --peer-spki server.spki.der
curl --socks5-hostname 127.0.0.1:1080 http://maintenance-target:8080/
```

## 2. Beside an existing web server

Two supported shapes, both tested (`wstp/tests/nginx-interop.sh`):

- **TCP passthrough**: nginx `stream` block forwards a dedicated
  port (or SNI) to wstp; inner TLS 1.3 RPK does all authentication.
- **HTTP reverse proxy**: nginx `location /maint/eio` proxies to
  wstp with Upgrade headers for WebSocket and plain proxying for
  polling, on the *same* listener as the normal web app (static
  content verified unaffected). Use a dedicated, unguessable-by-policy
  maintenance path configured identically on both sides
  (`--path /maint/eio`); the path is routing configuration, not a
  secret and not an authentication factor.

Outer TLS (wss/https) termination can be done by the proxy
(standard certificate verification by clients) or by wstp itself
(`--outer-tls-cert/--outer-tls-key`); inner RPK is always required
in addition. Never expose the plain-HTTP listener beyond operators
who accept that headers/URLs/session ids are observable (payloads
stay inside inner TLS).

## 3. Kubernetes sidecar

See `k8s/wstp-sidecar.yaml`. Key points:

- Sidecar and app share the Pod network namespace: loopback ports
  are the clean local boundary. NetworkPolicy **cannot** isolate
  same-Pod containers from each other — do not claim otherwise.
- Public keys live in a ConfigMap (`users.toml`, no secrets);
  server private key in a Secret mounted read-only (`0400`).
- Replicas/session affinity: Engine.IO sessions (especially HTTP
  polling with `sid`) are **pod-local** in this implementation.
  Use `replicas: 1`, or sticky sessions at the ingress, or expect
  polling sessions to break when the load balancer moves them.
  WebSocket sessions likewise pin to one pod. There is no shared
  session store in this PoC line.
- Ingress must allow long-lived upgraded connections (timeouts
  above the Engine.IO ping interval) on the maintenance path only.
- Real-cluster verification was NOT RUN in this session (manifest
  validated as YAML + local OCI interop only). Treat the manifest
  as a reviewed starting point, not a proven deployment.

## 4. Key management runbook (operator)

Client (device):

```bash
wstp-e0 genkey --out alice            # private key 0600, refuses overwrite
wstp-e0 pubkey --key alice --user alice   # PEM + SHA-256 fingerprint + fragment
```

Send the **public** part (PEM or fingerprint) to the admin over a
trusted channel; verify the fingerprint out-of-band. Never send the
private key anywhere.

Admin(`wstp-e0 admin-*`, all writes are atomic and validated;
concurrent editors are detected by content comparison — run edits
from one operator host at a time):

```bash
wstp-e0 admin-add-user --users users.toml --user alice --pubkey-file alice-pub.pem \
    --grant socks5-e1 --allow-cidr 10.0.0.0/8
wstp-e0 admin-list --users users.toml
wstp-e0 admin-revoke --users users.toml --user alice --key alice   # device lost/retired
wstp-e0 admin-disable --users users.toml --user alice
```

Key rotation: generate a new pair on the device, add the new public
key, test, then revoke the old one. Server-key rollover: replace the
server key files, distribute the new server SPKI to clients over a
trusted channel, clients update `--peer-spki`; unknown server keys
are always rejected. The server reloads `users.toml` (and
re-verifies) on an interval (`--users-reload-sec`); a bad edit keeps
the previous generation and logs the rejection. Revocation,
disable, and grant removal terminate affected live sessions.

## 5. Audit logging (specification vs current state)

Target audit events (one structured line per event):
`session_start{ts,sid,user,spki_sha256,peer}`, 
`session_end{sid,user,bytes_in,bytes_out,duration,reason}`,
`auth_denied{spki_sha256,reason}`, `reload{Ok(gen)|Rejected(err)}`,
`flow_denied{user,dst_ip,dst_port}`.

Current implementation emits human-readable stderr lines for
listener start, TLS established, auth failures, per-user limit,
reload success/rejection, and revocation terminations — it does
**not** yet emit per-flow byte counters or structured audit records.
Treat the format above as the agreed spec for the next logging
iteration; do not claim audit completeness today.

## 6. Limits you must keep

- Egress is default-deny for non-global destinations; maintenance
  targets in private ranges need explicit `--allow-cidr`/user CIDRs.
- VNI-style trust: outer cleartext transports expose metadata;
  use wss/https or a trusted network for anything sensitive.
- Explicit upstream-proxy configuration is env-based only (see
  E0_ADDENDUM); `--proxy-required` refuses silent direct fallback.
