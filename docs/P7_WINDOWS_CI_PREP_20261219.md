# P7 — Windows native CI preparation (2026-12-19, draft/unverified)

Status: preparation only. Windows host-runner access and real Windows
execution are **not verified** in this environment. This document and the
workflow draft must not be reported as a green CI result until the workflow
runs on a Windows runner and the evidence is recorded.

## Separation required by P7

Every result must state one of:

- `BUILD_ONLY`: the Windows target compiled, but runtime/real comms not run
  (or blocked).
- `REAL_COMMS`: the Windows-native client/server performed real loopback or
  isolated comms with the observed results.
- `BLOCKED`: a specific blocker (runner access, missing target/toolchain,
  platform-specific API) with the reason.

Do not conflate build success with real comms, and do not use admin rights as
a substitute for a standard non-admin runtime test.

## Planned native targets/tools

- Windows host runner (`windows-latest`), x86_64-pc-windows-msvc, stable Rust.
- Build (release): root `sstp-usernet`, `sstp-client` (client workspace),
  `wstp-e0` (`--features client-bin,engineio-client`).
- The product v0.1 targets Linux (native/Docker/rootless Podman/Kubernetes);
  Windows native is a CI/interop verification path. If the SSTP server uses
  Unix-only APIs, record that as a platform constraint and use the WSTP
  native pair for REAL_COMMS, with the SSTP server BUILD_ONLY/blocked reason
  explicit.

## Real-comms scenarios (when a runner is available)

1. WSTP native client ↔ WSTP native server over loopback (WS and WSS where
   TLS is available), SOCKS5/HTTP CONNECT, parallel, small/large, integrity.
2. SSTP native client ↔ SSTP server if the server runs on Windows: connect,
   IP assignment, internal/external TCP/UDP, wrong-password rejection,
   disconnect/reconnect, process/port cleanup.
3. Proxy mode: verify no OS route/DNS changes; explicit front only.
4. Cert rejection (untrusted/name mismatch) and auth failure fail closed.

## Workflow draft (`.github/workflows/windows-native.yml`)

- Job `build` (windows-latest, MSVC): install toolchain/target, `cargo build
  --release` for the root bins and the client workspace bins, build
  `wstp-e0` with the client features, upload artifacts, and emit
  BUILD_ONLY if any build step is unavailable.
- Job `real-comms` (separate, `needs: build`): run the native WSTP pair on
  loopback for real comms; attempt the SSTP pair only if the server runs on
  Windows. Record REAL_COMMS vs BUILD_ONLY vs BLOCKED per scenario. Do not
  weaken auth/ACL/Crypto Binding; no OS route/DNS/FW changes; cleanup
  processes/ports in a trap.
- The workflow must not use `--privileged`-style or host-network assumptions;
  Windows runner isolation is the default.

## Constraints

No master integration/tags/Release/production, no real customers/third-party
devices, no auth/ACL/Crypto Binding weakening, no new unsafe/upstream forks,
no host route/DNS/FW changes, preserve Maildir/mail/old soak/evidence, and
do not report unverified Windows execution as passed.